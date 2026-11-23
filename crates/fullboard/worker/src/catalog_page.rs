use serde_json::{Map, Value};
use worker::{
    Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{
    database_queries::{Catalog, Order, QueryError, QueryPlan},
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
    let plan = match QueryPlan::parse(request, catalog, fixed_args.len()) {
        Ok(plan) => plan,
        Err(error) => return rejected(error),
    };
    if plan.cursor.is_some() || plan.offset != 0 {
        return rejected(QueryError::Unsupported);
    }
    let mut args: Vec<_> =
        fixed_args.iter().copied().chain(plan.values.iter().map(String::as_str)).map(D1Type::Text).collect();
    let parameter = args.len() + 1;
    args.push(D1Type::Text(id));
    let conditions = conditions(&plan);
    let sql = format!("SELECT response FROM ({source}) WHERE {conditions} AND cursor_key = ?{parameter}");
    let row = db.prepare(sql).bind_refs(args.iter())?.first::<CatalogRow>(None).await?;
    let documents = row.into_iter().map(|row| project(row, &plan)).collect::<Result<Vec<_>>>()?;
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
    let plan = match QueryPlan::parse(request, catalog, fixed_args.len()) {
        Ok(plan) => plan,
        Err(error) => return rejected(error),
    };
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
                404,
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
        where_clause.push_str(&cursor_gate(&plan.order, &format!("?{cursor_parameter}"), before));
    }
    let cursor_binding = cursor_values.as_deref().map(D1Type::Text);
    if let Some(binding) = &cursor_binding {
        page_args.push(binding);
    }

    let order = plan
        .order
        .iter()
        .map(|item| {
            let direction = if item.descending != before { "DESC" } else { "ASC" };
            format!("{} {direction}", item.field.sql())
        })
        .collect::<Vec<_>>()
        .join(", ");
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
            plan.project(&mut record);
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

fn project(row: CatalogRow, plan: &QueryPlan<'_>) -> Result<Map<String, Value>> {
    let mut document = serde_json::from_str(&row.response)?;
    plan.project(&mut document);
    Ok(document)
}

fn rejected(error: QueryError) -> Result<Page> {
    let response = match error {
        QueryError::Invalid => http::error(400, "general_query_invalid", "Invalid query"),
        QueryError::Unsupported => {
            http::error(501, "general_query_unsupported", "This catalog query method has not been ported to D1.")
        }
    }?;
    Ok(Page::Rejected(response))
}

pub(crate) fn cursor_gate(order: &[Order], anchor_json: &str, before: bool) -> String {
    let mut equal = Vec::new();
    let mut clauses = Vec::with_capacity(order.len());
    for (index, item) in order.iter().enumerate() {
        let field = item.field.sql();
        let anchor = format!("json_extract({anchor_json}, '$[{index}]')");
        let comparison = if item.descending != before { "<" } else { ">" };
        let mut parts = equal.clone();
        parts.push(format!("{field} {comparison} {anchor}"));
        clauses.push(format!("({})", parts.join(" AND ")));
        equal.push(format!("{field} = {anchor}"));
    }
    format!("({})", clauses.join(" OR "))
}
