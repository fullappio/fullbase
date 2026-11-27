use serde_json::{Map, Value};
use worker::{
    Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{
    database_queries::{self, Catalog, Order, QueryError, QueryPlan},
    http,
};

pub enum Page {
    Rows { total: u32, documents: Vec<Map<String, Value>> },
    Rejected(Response),
}

#[derive(serde::Deserialize)]
struct CatalogRow {
    response: String,
}

#[derive(serde::Deserialize)]
struct TotalRow {
    total: u32,
}

pub async fn first(
    request: &Request,
    db: &D1Database,
    catalog: Catalog<'_>,
    source: &str,
    fixed_args: &[&str],
    id: &str,
) -> Result<Page> {
    if over_limit(request) {
        return Ok(Page::Rejected(http::error(
            400,
            "general_query_invalid",
            "Limit must be less than or equal to 5000.",
        )?));
    }
    let plan = match QueryPlan::parse(request, catalog, fixed_args.len()) {
        Ok(plan) => plan,
        Err(error) => return rejected(error, request, catalog),
    };
    if plan.cursor.is_some() || plan.offset != 0 {
        return rejected(QueryError::Unsupported, request, catalog);
    }
    let mut args: Vec<_> =
        fixed_args.iter().copied().chain(plan.values.iter().map(String::as_str)).map(D1Type::Text).collect();
    let parameter = args.len() + 1;
    args.push(D1Type::Text(id));
    let conditions = conditions(&plan);
    let sql = format!("SELECT response FROM ({source}) WHERE {conditions} AND cursor_key = ?{parameter}");
    let row = db.prepare(sql).bind_refs(args.iter())?.first::<CatalogRow>(None).await?;
    let documents = row
        .into_iter()
        .filter(|row| plan.matches_response(&row.response))
        .map(|row| project(row, &plan))
        .collect::<Result<Vec<_>>>()?;
    Ok(Page::Rows { total: documents.len() as u32, documents })
}

pub async fn read(
    request: &Request,
    db: &D1Database,
    catalog: Catalog<'_>,
    source: &str,
    fixed_args: &[&str],
    entity: &'static str,
) -> Result<Page> {
    let args: Vec<_> = fixed_args.iter().copied().map(D1Type::Text).collect();
    read_bound(request, db, catalog, source, &args, entity).await
}

pub async fn read_bound(
    request: &Request,
    db: &D1Database,
    catalog: Catalog<'_>,
    source: &str,
    fixed_args: &[D1Type<'_>],
    entity: &'static str,
) -> Result<Page> {
    read_mapped(request, db, catalog, source, fixed_args, entity, |response| Ok(serde_json::from_str(response)?)).await
}

pub async fn read_mapped(
    request: &Request,
    db: &D1Database,
    catalog: Catalog<'_>,
    source: &str,
    fixed_args: &[D1Type<'_>],
    entity: &'static str,
    model: impl Fn(&str) -> Result<Map<String, Value>>,
) -> Result<Page> {
    read_mapped_inner(request, db, catalog, source, fixed_args, entity, true, model).await
}

/// Same as [`read_mapped`] but leaves the raw source document untouched. The
/// caller rebuilds a model whose keys differ from the stored JSON and applies
/// the `select` projection to that model; filtering the raw document would
/// drop every field (`id`/`display_name` versus `$id`/`name`).
pub async fn read_mapped_unprojected(
    request: &Request,
    db: &D1Database,
    catalog: Catalog<'_>,
    source: &str,
    fixed_args: &[D1Type<'_>],
    entity: &'static str,
    model: impl Fn(&str) -> Result<Map<String, Value>>,
) -> Result<Page> {
    read_mapped_inner(request, db, catalog, source, fixed_args, entity, false, model).await
}

#[allow(clippy::too_many_arguments)]
async fn read_mapped_inner(
    request: &Request,
    db: &D1Database,
    catalog: Catalog<'_>,
    source: &str,
    fixed_args: &[D1Type<'_>],
    entity: &'static str,
    project_response: bool,
    model: impl Fn(&str) -> Result<Map<String, Value>>,
) -> Result<Page> {
    if over_limit(request) {
        return Ok(Page::Rejected(http::error(
            400,
            "general_query_invalid",
            "Limit must be less than or equal to 5000.",
        )?));
    }
    let plan = match QueryPlan::parse(request, catalog, fixed_args.len()) {
        Ok(plan) => plan,
        Err(error) => return rejected(error, request, catalog),
    };
    if plan.post_filtered() {
        return read_filtered(db, plan, source, fixed_args, entity, model).await;
    }
    let mut where_clause = conditions(&plan);

    let dynamic: Vec<_> = plan.values.iter().map(|value| D1Type::Text(value)).collect();
    let query_args: Vec<_> = fixed_args.iter().chain(dynamic.iter()).collect();
    let count_query = if plan.include_total {
        let count_sql = format!(
            "SELECT count(*) AS total FROM (
               SELECT 1 FROM ({source}) WHERE {where_clause} LIMIT 5000
             )"
        );
        Some(db.prepare(count_sql).bind_refs(query_args.iter().copied())?)
    } else {
        None
    };

    let mut page_args = query_args;
    let mut cursor_values = None;
    let before = plan.cursor.as_ref().is_some_and(|cursor| cursor.before);
    if let Some(cursor) = &plan.cursor {
        let attributes = plan.order.iter().map(|item| item.field.sql()).collect::<Vec<_>>().join(", ");
        let cursor_parameter = fixed_args.len() + 1;
        let cursor_sql =
            format!("SELECT json_array({attributes}) AS sort FROM ({source}) WHERE cursor_key = ?{cursor_parameter}");
        let values = db
            .prepare(cursor_sql)
            .bind_refs(fixed_args.iter().chain([&D1Type::Text(&cursor.id)]))?
            .first::<String>(Some("sort"))
            .await?;
        let Some(values) = values else {
            return Ok(Page::Rejected(http::error(
                400,
                "general_cursor_not_found",
                &format!("{entity} '{}' for the 'cursor' value not found.", cursor.id),
            )?));
        };
        let value: Vec<Value> = serde_json::from_str(&values)?;
        if value.iter().any(Value::is_null) {
            return Ok(Page::Rejected(http::error(
                400,
                "database_query_order_null",
                "Cursor pagination requires non-null order values.",
            )?));
        }
        cursor_values = Some(values);
        let cursor_parameter = page_args.len() + 1;
        where_clause.push_str(" AND ");
        where_clause.push_str(&cursor_gate(&plan.order, cursor_parameter, before));
    }
    let cursor_binding = cursor_values.as_deref().map(D1Type::Text);
    if let Some(binding) = &cursor_binding {
        page_args.push(binding);
    }

    let order = order_clause(&plan, before);
    let limit_parameter = page_args.len() + 1;
    let offset_parameter = limit_parameter + 1;
    let limit = D1Type::Integer(plan.limit);
    let offset = D1Type::Integer(plan.offset);
    page_args.extend([&limit, &offset]);
    let sql = format!(
        "SELECT response FROM ({source}) WHERE {where_clause}
         ORDER BY {order} LIMIT ?{limit_parameter} OFFSET ?{offset_parameter}"
    );
    let page = db.prepare(sql).bind_refs(page_args)?;
    let (rows, total) = if let Some(count) = count_query {
        let result = db.batch(vec![page, count]).await?;
        let [rows, count] = result.as_slice() else {
            return Err(worker::Error::RustError("unexpected catalog result count".to_owned()));
        };
        let count = count.results::<TotalRow>()?;
        let total = count.first().map_or(0, |record| record.total);
        (rows.results::<CatalogRow>()?, total)
    } else {
        (page.all().await?.results::<CatalogRow>()?, 0)
    };
    let mut documents = rows
        .into_iter()
        .map(|row| {
            let mut record = model(&row.response)?;
            if project_response {
                plan.project(&mut record);
            }
            Ok(record)
        })
        .collect::<Result<Vec<_>>>()?;
    if before {
        documents.reverse();
    }
    Ok(Page::Rows { total, documents })
}

fn conditions(plan: &QueryPlan<'_>) -> String {
    std::iter::once("eligible").chain(plan.predicates.iter().map(String::as_str)).collect::<Vec<_>>().join(" AND ")
}

fn order_clause(plan: &QueryPlan<'_>, before: bool) -> String {
    let mut parts = Vec::with_capacity(plan.order.len() + usize::from(plan.random));
    if plan.random {
        parts.push("RANDOM()".to_owned());
    }
    for item in &plan.order {
        let direction = if item.descending != before { "DESC" } else { "ASC" };
        parts.push(format!("{} {direction}", item.field.sql()));
    }
    parts.join(", ")
}

/// A read with at least one `regex` filter. D1 has no `REGEXP` function, so
/// the plan's SQL predicates (including a literal prefilter per pattern) pick
/// candidates and the patterns decide the rows here. The reference counts and
/// pages the filtered rows; this scan is bounded to the 5000 rows the
/// reference reports as its total cap, which is also why the count is exact up
/// to that cap.
async fn read_filtered(
    db: &D1Database,
    plan: QueryPlan<'_>,
    source: &str,
    fixed_args: &[D1Type<'_>],
    entity: &'static str,
    model: impl Fn(&str) -> Result<Map<String, Value>>,
) -> Result<Page> {
    let where_clause = conditions(&plan);
    let dynamic: Vec<_> = plan.values.iter().map(|value| D1Type::Text(value)).collect();
    let args: Vec<_> = fixed_args.iter().chain(dynamic.iter()).collect();
    let total = if plan.include_total {
        let rows = db
            .prepare(format!("SELECT response FROM ({source}) WHERE {where_clause} LIMIT 5000"))
            .bind_refs(args.iter().copied())?
            .all()
            .await?
            .results::<CatalogRow>()?;
        rows.iter().filter(|row| plan.matches_response(&row.response)).count() as u32
    } else {
        0
    };
    let before = plan.cursor.as_ref().is_some_and(|cursor| cursor.before);
    let mut where_clause = where_clause;
    let mut page_args = args;
    let mut cursor_values = None;
    if let Some(cursor) = &plan.cursor {
        let attributes = plan.order.iter().map(|item| item.field.sql()).collect::<Vec<_>>().join(", ");
        let cursor_parameter = fixed_args.len() + 1;
        let values = db
            .prepare(format!(
                "SELECT json_array({attributes}) AS sort FROM ({source}) WHERE cursor_key = ?{cursor_parameter}"
            ))
            .bind_refs(fixed_args.iter().chain([&D1Type::Text(&cursor.id)]))?
            .first::<String>(Some("sort"))
            .await?;
        let Some(values) = values else {
            return Ok(Page::Rejected(http::error(
                400,
                "general_cursor_not_found",
                &format!("{entity} '{}' for the 'cursor' value not found.", cursor.id),
            )?));
        };
        let value: Vec<Value> = serde_json::from_str(&values)?;
        if value.iter().any(Value::is_null) {
            return Ok(Page::Rejected(http::error(
                400,
                "database_query_order_null",
                "Cursor pagination requires non-null order values.",
            )?));
        }
        cursor_values = Some(values);
        let cursor_parameter = page_args.len() + 1;
        where_clause.push_str(" AND ");
        where_clause.push_str(&cursor_gate(&plan.order, cursor_parameter, before));
    }
    let cursor_binding = cursor_values.as_deref().map(D1Type::Text);
    if let Some(binding) = &cursor_binding {
        page_args.push(binding);
    }
    let order = order_clause(&plan, before);
    let rows = db
        .prepare(format!("SELECT response FROM ({source}) WHERE {where_clause} ORDER BY {order} LIMIT 5000"))
        .bind_refs(page_args)?
        .all()
        .await?
        .results::<CatalogRow>()?;
    let mut documents = rows
        .into_iter()
        .filter(|row| plan.matches_response(&row.response))
        .skip(usize::try_from(plan.offset).unwrap_or(usize::MAX))
        .take(usize::try_from(plan.limit).unwrap_or(0))
        .map(|row| {
            let mut record = model(&row.response)?;
            plan.project(&mut record);
            Ok(record)
        })
        .collect::<Result<Vec<_>>>()?;
    if before {
        documents.reverse();
    }
    Ok(Page::Rows { total, documents })
}

fn project(row: CatalogRow, plan: &QueryPlan<'_>) -> Result<Map<String, Value>> {
    let mut document = serde_json::from_str(&row.response)?;
    plan.project(&mut document);
    Ok(document)
}

fn rejected(error: QueryError, request: &Request, catalog: Catalog<'_>) -> Result<Page> {
    let response = match error {
        QueryError::Invalid => {
            http::error(400, "general_query_invalid", &database_queries::invalid_message(request, catalog))
        }
        // `Queries\Platforms` validates the `queries` param before the action runs, so
        // the reference answers a schema miss as a param error
        // ("Invalid `queries` param: Invalid query: ...", general_argument_invalid).
        QueryError::Reason(reason) if matches!(catalog, Catalog::ProjectPlatforms) => {
            http::error(400, "general_argument_invalid", &format!("Invalid `queries` param: Invalid query: {reason}"))
        }
        QueryError::Reason(reason) => http::error(400, "general_query_invalid", &format!("Invalid query: {reason}")),
        QueryError::Unsupported => {
            http::error(501, "general_query_unsupported", "This catalog query method has not been ported to D1.")
        }
    }?;
    Ok(Page::Rejected(response))
}

/// The reference `Query\Limit` validator rejects a page above the product
/// count limit with a value error. `QueryPlan` currently reports the same case
/// as an unported method, so the catalog layer answers the value error before
/// the plan is built. Only a syntactically valid `limit` query is matched; an
/// unreadable query keeps the plan's own invalid-query response.
fn over_limit(request: &Request) -> bool {
    const MAX: i64 = 5000;
    let Ok(url) = request.url() else { return false };
    url.query_pairs().any(|(key, value)| {
        if key != "queries" && !(key.starts_with("queries[") && key.ends_with(']')) {
            return false;
        }
        let Ok(wire) = serde_json::from_str::<Value>(&value) else { return false };
        wire.get("method").and_then(Value::as_str) == Some("limit")
            && wire
                .get("values")
                .and_then(Value::as_array)
                .is_some_and(|values| values.len() == 1 && values[0].as_i64().is_some_and(|limit| limit > MAX))
    })
}

fn cursor_gate(order: &[Order], parameter: usize, before: bool) -> String {
    let mut equal = Vec::new();
    let mut clauses = Vec::with_capacity(order.len());
    for (index, item) in order.iter().enumerate() {
        let field = item.field.sql();
        let anchor = format!("json_extract(?{parameter}, '$[{index}]')");
        let comparison = if item.descending != before { "<" } else { ">" };
        let mut parts = equal.clone();
        parts.push(format!("{field} {comparison} {anchor}"));
        clauses.push(format!("({})", parts.join(" AND ")));
        equal.push(format!("{field} = {anchor}"));
    }
    format!("({})", clauses.join(" OR "))
}
