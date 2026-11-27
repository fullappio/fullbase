//! Query parsing and paginated reads for the reviews collections.
//!
//! The reference validates `queries` against the collection schema, orders by `$sequence` when
//! no order is given, and pages by cursor. Each collection here is exposed as a catalog view
//! whose `response` column is the public model, next to the columns a query may filter on.

use serde::Deserialize;
use serde_json::{Map, Value};
use worker::{
    Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{account::iso, databases::valid_id, http};

pub(crate) const MAX_LIMIT: i32 = 5000;
const MAX_VALUES: usize = 500;
const MAX_QUERIES: usize = 100;
const MAX_QUERY_BYTES: usize = 4096;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Text,
    Integer,
    Boolean,
}

#[derive(Clone, Copy)]
pub(crate) struct Field {
    pub name: &'static str,
    /// Column of the catalog view the predicate is evaluated on.
    pub sql: &'static str,
    pub kind: Kind,
}

pub(crate) struct Source {
    /// Catalog view the read runs on.
    pub view: &'static str,
    /// Entity name used in cursor-not-found messages.
    pub entity: &'static str,
    /// Attributes the reference query validator lets a caller filter and order by.
    pub fields: &'static [Field],
}

/// Attributes every collection document has, accepted next to the model attributes.
pub(crate) const INTERNAL_FIELDS: &[Field] = &[
    Field { name: "$id", sql: "cursor_key", kind: Kind::Text },
    Field { name: "$sequence", sql: "sequence", kind: Kind::Integer },
    Field { name: "$createdAt", sql: "created_at", kind: Kind::Text },
    Field { name: "$updatedAt", sql: "updated_at", kind: Kind::Text },
];

#[derive(Clone, Copy)]
pub(crate) struct Order {
    field: Field,
    descending: bool,
}

struct Cursor {
    id: String,
    before: bool,
}

struct Plan {
    /// Parameters the fixed WHERE clause binds before the plan's own.
    fixed_parameters: usize,
    predicates: Vec<String>,
    values: Vec<String>,
    order: Vec<Order>,
    cursor: Option<Cursor>,
    limit: i32,
    offset: i32,
    total: bool,
}

pub(crate) struct Page {
    pub total: u32,
    pub documents: Vec<Map<String, Value>>,
    /// Project sequence of each document, in the same order. Not part of the model.
    pub sequences: Vec<i64>,
}

#[derive(Debug)]
enum QueryError {
    Invalid,
    Unsupported,
}

impl QueryError {
    fn response(self) -> Result<Response> {
        match self {
            Self::Invalid => http::error(400, "general_query_invalid", "Invalid query"),
            Self::Unsupported => {
                http::error(501, "general_query_unsupported", "This query method has not been ported to D1.")
            }
        }
    }
}

#[derive(Deserialize)]
struct Wire {
    method: String,
    #[serde(default)]
    attribute: String,
    #[serde(default)]
    values: Vec<Value>,
}

#[derive(Deserialize)]
struct Row {
    response: String,
    sequence: i64,
}

#[derive(Deserialize)]
struct TotalRow {
    total: u32,
}

fn lookup(source: &Source, name: &str) -> Option<Field> {
    source.fields.iter().chain(INTERNAL_FIELDS).copied().find(|field| field.name == name)
}

impl Plan {
    /// Parses `queries` (`queries`, `queries[0]`, ...) and `total` from the request URL.
    fn parse(
        request: &Request,
        source: &Source,
        default_order: (&str, bool),
        default_limit: i32,
        fixed_parameters: usize,
    ) -> Result<Self, QueryError> {
        let url = request.url().map_err(|_| QueryError::Invalid)?;
        let mut plan = Self {
            fixed_parameters,
            predicates: Vec::new(),
            values: Vec::new(),
            order: Vec::new(),
            cursor: None,
            limit: default_limit,
            offset: 0,
            total: true,
        };
        let mut limit_set = false;
        let mut offset_set = false;
        let mut queries = 0;
        for (key, value) in url.query_pairs() {
            let value = value.as_ref();
            match key.as_ref() {
                "total" => {
                    plan.total = match value {
                        "true" | "1" => true,
                        "false" | "0" => false,
                        _ => return Err(QueryError::Invalid),
                    };
                }
                name if name == "queries" || (name.starts_with("queries[") && name.ends_with(']')) => {
                    queries += 1;
                    if queries > MAX_QUERIES || value.len() > MAX_QUERY_BYTES {
                        return Err(QueryError::Invalid);
                    }
                    let wire = serde_json::from_str::<Wire>(value).map_err(|_| QueryError::Invalid)?;
                    match wire.method.as_str() {
                        "limit" => {
                            let limit = integer(&wire, 1)?;
                            if limit > MAX_LIMIT {
                                return Err(QueryError::Invalid);
                            }
                            if !limit_set {
                                plan.limit = limit;
                                limit_set = true;
                            }
                        }
                        "offset" => {
                            let offset = integer(&wire, 0)?;
                            if !offset_set {
                                plan.offset = offset;
                                offset_set = true;
                            }
                        }
                        "orderAsc" | "orderDesc" => {
                            let field = if wire.attribute.is_empty() {
                                lookup(source, "$sequence").ok_or(QueryError::Invalid)?
                            } else {
                                lookup(source, &wire.attribute).ok_or(QueryError::Invalid)?
                            };
                            plan.order.push(Order { field, descending: wire.method == "orderDesc" });
                        }
                        "cursorAfter" | "cursorBefore" => {
                            let [Value::String(id)] = wire.values.as_slice() else {
                                return Err(QueryError::Invalid);
                            };
                            if !valid_id(id) {
                                return Err(QueryError::Invalid);
                            }
                            if plan.cursor.is_none() {
                                plan.cursor = Some(Cursor { id: id.clone(), before: wire.method == "cursorBefore" });
                            }
                        }
                        // The reference query validators leave select out, so it is rejected there too.
                        "select" => return Err(QueryError::Invalid),
                        _ => {
                            let predicate = plan.compile(source, wire, 0)?;
                            plan.predicates.push(predicate);
                        }
                    }
                }
                _ => (),
            }
        }
        if plan.order.len() > 16 {
            return Err(QueryError::Invalid);
        }
        if plan.order.is_empty() {
            let field = lookup(source, default_order.0).ok_or(QueryError::Invalid)?;
            plan.order.push(Order { field, descending: default_order.1 });
        }
        if !plan.order.iter().any(|order| order.field.sql == "cursor_key") {
            let descending = plan.order.first().is_some_and(|order| order.descending);
            plan.order.push(Order { field: Field { name: "$id", sql: "cursor_key", kind: Kind::Text }, descending });
        }
        Ok(plan)
    }

    fn compile(&mut self, source: &Source, query: Wire, depth: usize) -> Result<String, QueryError> {
        if depth > 12 {
            return Err(QueryError::Invalid);
        }
        if matches!(query.method.as_str(), "and" | "or") {
            if query.values.len() < 2 {
                return Err(QueryError::Invalid);
            }
            let connector = if query.method == "and" { " AND " } else { " OR " };
            let children = query
                .values
                .into_iter()
                .map(|value| {
                    let nested = match value {
                        Value::String(encoded) => serde_json::from_str(&encoded),
                        value => serde_json::from_value(value),
                    }
                    .map_err(|_| QueryError::Invalid)?;
                    self.compile(source, nested, depth + 1)
                })
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(format!("({})", children.join(connector)));
        }
        if matches!(
            query.method.as_str(),
            "search"
                | "notSearch"
                | "regex"
                | "orderRandom"
                | "select"
                | "join"
                | "innerJoin"
                | "leftJoin"
                | "distinct"
                | "groupBy"
                | "count"
                | "sum"
                | "min"
                | "max"
                | "avg"
        ) {
            return Err(QueryError::Unsupported);
        }
        let field = lookup(source, &query.attribute).ok_or(QueryError::Invalid)?;
        let column = field.sql;
        let quantity = query.values.len();
        if quantity > MAX_VALUES || !query.values.iter().all(|value| matches(field.kind, value)) {
            return Err(QueryError::Invalid);
        }
        if matches!(query.method.as_str(), "containsAny" | "notContainsAny" | "containsAll" | "notContainsAll") {
            // No reviews attribute is an array, so the reference validator refuses these too.
            return Err(QueryError::Invalid);
        }
        let text_predicate = match query.method.as_str() {
            "startsWith" | "notStartsWith" => Some("substr({column}, 1, length(needle.value)) = needle.value"),
            "endsWith" | "notEndsWith" => Some(
                "length({column}) >= length(needle.value) AND \
                 substr({column}, length({column}) - length(needle.value) + 1) = needle.value",
            ),
            "contains" | "notContains" => Some("instr({column}, needle.value) > 0"),
            _ => None,
        };
        if let Some(predicate) = text_predicate {
            if quantity == 0 || field.kind != Kind::Text || !query.values.iter().all(Value::is_string) {
                return Err(QueryError::Invalid);
            }
            let index = self.bind(&query.values)?;
            let negation = if query.method.starts_with("not") { "NOT " } else { "" };
            let predicate = predicate.replace("{column}", column);
            return Ok(format!(
                "({column} IS NOT NULL AND {negation}EXISTS (SELECT 1 FROM json_each(?{index}) AS needle WHERE {predicate}))"
            ));
        }
        let operator = match query.method.as_str() {
            "isNull" if quantity == 0 => return Ok(format!("{column} IS NULL")),
            "isNotNull" if quantity == 0 => return Ok(format!("{column} IS NOT NULL")),
            "equal" if quantity > 0 => "IN",
            "notEqual" if quantity > 0 => "NOT IN",
            "lessThan" if quantity == 1 => "<",
            "lessThanEqual" if quantity == 1 => "<=",
            "greaterThan" if quantity == 1 => ">",
            "greaterThanEqual" if quantity == 1 => ">=",
            "between" if quantity == 2 => "BETWEEN",
            "notBetween" if quantity == 2 => "NOT BETWEEN",
            _ => return Err(QueryError::Invalid),
        };
        let index = self.bind(&query.values)?;
        Ok(match operator {
            "IN" | "NOT IN" => format!("{column} {operator} (SELECT value FROM json_each(?{index}))"),
            "BETWEEN" | "NOT BETWEEN" => {
                format!("{column} {operator} json_extract(?{index}, '$[0]') AND json_extract(?{index}, '$[1]')")
            }
            _ => format!("{column} {operator} json_extract(?{index}, '$[0]')"),
        })
    }

    fn bind(&mut self, values: &[Value]) -> Result<usize, QueryError> {
        if self.fixed_parameters + self.values.len() >= 90 {
            return Err(QueryError::Unsupported);
        }
        self.values.push(serde_json::to_string(values).map_err(|_| QueryError::Invalid)?);
        Ok(self.fixed_parameters + self.values.len())
    }
}

fn matches(kind: Kind, value: &Value) -> bool {
    match kind {
        Kind::Text => value.is_string(),
        Kind::Integer => value.is_i64(),
        Kind::Boolean => value.is_boolean(),
    }
}

fn integer(wire: &Wire, minimum: i64) -> Result<i32, QueryError> {
    let [value] = wire.values.as_slice() else {
        return Err(QueryError::Invalid);
    };
    let value = value.as_i64().filter(|value| *value >= minimum).ok_or(QueryError::Invalid)?;
    i32::try_from(value).map_err(|_| QueryError::Invalid)
}

fn rebind<'a>(value: &D1Type<'a>) -> D1Type<'a> {
    match value {
        D1Type::Null => D1Type::Null,
        D1Type::Real(value) => D1Type::Real(*value),
        D1Type::Integer(value) => D1Type::Integer(*value),
        D1Type::Text(value) => D1Type::Text(value),
        D1Type::Boolean(value) => D1Type::Boolean(*value),
        D1Type::Blob(value) => D1Type::Blob(value),
    }
}

fn conditions(fixed_where: &str, plan: &Plan) -> String {
    std::iter::once(fixed_where).chain(plan.predicates.iter().map(String::as_str)).collect::<Vec<_>>().join(" AND ")
}

/// Reads one page of a catalog view, scoped by the fixed conditions and the caller's filters.
///
/// `fixed_where` binds `fixed_args` in order starting at `?1`.
pub(crate) async fn page(
    request: &Request,
    db: &D1Database,
    source: &Source,
    fixed_where: &str,
    fixed_args: &[D1Type<'_>],
    default_order: (&str, bool),
) -> Result<std::result::Result<Page, Response>> {
    let plan = match Plan::parse(request, source, default_order, 25, fixed_args.len()) {
        Ok(plan) => plan,
        Err(error) => return Ok(Err(error.response()?)),
    };
    let where_clause = conditions(fixed_where, &plan);
    let before = plan.cursor.as_ref().is_some_and(|cursor| cursor.before);
    let order = order_clause(&plan.order, before);

    let mut args: Vec<D1Type<'_>> = fixed_args.iter().map(rebind).collect();
    args.extend(plan.values.iter().map(|value| D1Type::Text(value)));

    let count = if plan.total {
        let sql = format!(
            "SELECT count(*) AS total FROM (SELECT 1 FROM {view} WHERE {where_clause} LIMIT {MAX_LIMIT})",
            view = source.view
        );
        Some(db.prepare(sql).bind_refs(args.iter())?)
    } else {
        None
    };

    let mut where_page = where_clause.clone();
    let mut cursor_values = None;
    if let Some(cursor) = &plan.cursor {
        let attributes = plan.order.iter().map(|item| item.field.sql).collect::<Vec<_>>().join(", ");
        let parameter = args.len() + 1;
        let sql = format!(
            "SELECT json_array({attributes}) AS sort FROM {view} WHERE {where_clause} AND cursor_key = ?{parameter}",
            view = source.view
        );
        let id = D1Type::Text(&cursor.id);
        let values = db.prepare(sql).bind_refs(args.iter().chain([&id]))?.first::<String>(Some("sort")).await?;
        let Some(values) = values else {
            // GENERAL_CURSOR_NOT_FOUND is a 400 (app/config/errors.php).
            return Ok(Err(http::error(
                400,
                "general_cursor_not_found",
                &format!("{} '{}' for the 'cursor' value not found.", source.entity, cursor.id),
            )?));
        };
        let value: Vec<Value> = serde_json::from_str(&values)?;
        if value.iter().any(Value::is_null) {
            return Ok(Err(http::error(
                400,
                "database_query_order_null",
                "Cursor pagination requires non-null order values.",
            )?));
        }
        let parameter = args.len() + 1;
        where_page = format!("{where_clause} AND {}", cursor_gate(&plan.order, parameter, before));
        cursor_values = Some(values);
    }

    let limit_parameter = args.len() + usize::from(cursor_values.is_some()) + 1;
    let offset_parameter = limit_parameter + 1;
    if let Some(values) = cursor_values.as_deref() {
        args.push(D1Type::Text(values));
    }
    args.push(D1Type::Integer(plan.limit));
    args.push(D1Type::Integer(plan.offset));
    let sql = format!(
        "SELECT response, sequence FROM {view} WHERE {where_page} ORDER BY {order} LIMIT ?{limit_parameter} OFFSET ?{offset_parameter}",
        view = source.view
    );
    let page = db.prepare(sql).bind_refs(args.iter())?;
    let (rows, total) = match count {
        Some(count) => {
            let result = db.batch(vec![page, count]).await?;
            let [rows, count] = result.as_slice() else {
                return Err(worker::Error::RustError("unexpected catalog result count".to_owned()));
            };
            let total = count.results::<TotalRow>()?.first().map_or(0, |row| row.total);
            (rows.results::<Row>()?, total)
        }
        None => (page.all().await?.results::<Row>()?, 0),
    };
    let mut sequences: Vec<i64> = rows.iter().map(|row| row.sequence).collect();
    let mut documents = rows
        .into_iter()
        .map(|row| serde_json::from_str::<Map<String, Value>>(&row.response).map_err(worker::Error::from))
        .collect::<Result<Vec<_>>>()?;
    if before {
        documents.reverse();
        sequences.reverse();
    }
    Ok(Ok(Page { total, documents, sequences }))
}

fn order_clause(order: &[Order], before: bool) -> String {
    order
        .iter()
        .map(|item| {
            let direction = if item.descending != before { "DESC" } else { "ASC" };
            format!("{} {direction}", item.field.sql)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn cursor_gate(order: &[Order], parameter: usize, before: bool) -> String {
    let mut equal = Vec::new();
    let mut clauses = Vec::with_capacity(order.len());
    for (index, item) in order.iter().enumerate() {
        let field = item.field.sql;
        let anchor = format!("json_extract(?{parameter}, '$[{index}]')");
        let comparison = if item.descending != before { "<" } else { ">" };
        let mut parts = equal.clone();
        parts.push(format!("{field} {comparison} {anchor}"));
        clauses.push(format!("({})", parts.join(" AND ")));
        equal.push(format!("{field} = {anchor}"));
    }
    format!("({})", clauses.join(" OR "))
}

/// Reads rows from a table without the query engine, for endpoints that aggregate themselves.
pub(crate) async fn rows<T: for<'de> Deserialize<'de>>(
    db: &D1Database,
    sql: &str,
    args: &[D1Type<'_>],
) -> Result<Vec<T>> {
    Ok(db.prepare(sql).bind_refs(args.iter())?.all().await?.results::<T>()?)
}

pub(crate) fn now() -> Result<String> {
    iso(worker::Date::now().as_millis() as i64)
}
