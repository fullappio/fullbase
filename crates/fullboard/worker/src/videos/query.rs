use serde::Deserialize;
use serde_json::{Map, Value};
use worker::{
    Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{databases::valid_id, http};

pub(super) enum Page {
    Rows { total: u32, documents: Vec<Map<String, Value>> },
    Rejected(Response),
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Entity {
    Videos,
    Renditions,
    Captions,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Text,
    Integer,
    Boolean,
}

#[derive(Clone, Copy)]
struct Field {
    sql: &'static str,
    kind: Kind,
}

impl Field {
    const fn text(sql: &'static str) -> Self {
        Self { sql, kind: Kind::Text }
    }
    const fn integer(sql: &'static str) -> Self {
        Self { sql, kind: Kind::Integer }
    }
    const fn boolean(sql: &'static str) -> Self {
        Self { sql, kind: Kind::Boolean }
    }
}

impl Entity {
    fn table(self) -> &'static str {
        match self {
            Self::Videos => "platform_videos",
            Self::Renditions => "platform_video_renditions",
            Self::Captions => "platform_video_captions",
        }
    }

    fn select(self) -> &'static str {
        match self {
            Self::Captions => "response, file_id",
            _ => "response",
        }
    }

    fn base(self) -> &'static str {
        match self {
            Self::Videos => "project_id = ?1",
            Self::Renditions | Self::Captions => "project_id = ?1 AND video_id = ?2",
        }
    }

    fn default_limit(self) -> i64 {
        match self {
            Self::Videos => 25,
            // Child lists mirror APP_LIMIT_SUBQUERY when the caller sends no limit.
            Self::Renditions | Self::Captions => 1_000,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Videos => "Video",
            Self::Renditions => "Rendition",
            Self::Captions => "Caption",
        }
    }

    fn field(self, name: &str) -> Option<Field> {
        let field = match (self, name) {
            (_, "$id") => Field::text("id"),
            (_, "$sequence") => Field::integer("sequence"),
            (_, "$createdAt") => Field::text("created_at"),
            (_, "$updatedAt") => Field::text("updated_at"),
            (Self::Videos, "bucketId") => Field::text("bucket_id"),
            (Self::Videos, "fileId") => Field::text("file_id"),
            (Self::Videos, "name") => Field::text("name"),
            (Self::Videos, "size") => Field::integer("size"),
            (Self::Videos, "format") => Field::text("format"),
            (Self::Videos, "duration") => Field::integer("duration"),
            (Self::Videos, "width") => Field::integer("width"),
            (Self::Videos, "height") => Field::integer("height"),
            (Self::Videos, "videoCodec") => Field::text("video_codec"),
            (Self::Videos, "videoBitRate") => Field::integer("video_bit_rate"),
            (Self::Videos, "audioCodec") => Field::text("audio_codec"),
            (Self::Videos, "audioBitRate") => Field::integer("audio_bit_rate"),
            (Self::Videos, "search") => Field::text("search"),
            (Self::Renditions, "profileId") => Field::text("profile_id"),
            (Self::Renditions, "name") => Field::text("name"),
            (Self::Renditions, "status") => Field::text("status"),
            (Self::Renditions, "output") => Field::text("output"),
            (Self::Renditions, "codec") => Field::text("codec"),
            (Self::Renditions, "width") => Field::integer("width"),
            (Self::Renditions, "height") => Field::integer("height"),
            (Self::Renditions, "videoBitRate") => Field::integer("video_bit_rate"),
            (Self::Renditions, "audioBitRate") => Field::integer("audio_bit_rate"),
            (Self::Renditions, "progress") => Field::text("progress"),
            (Self::Renditions, "targetDuration") => Field::text("target_duration"),
            (Self::Renditions, "size") => Field::integer("size"),
            (Self::Renditions, "startedAt") => Field::text("started_at"),
            (Self::Renditions, "endedAt") => Field::text("ended_at"),
            (Self::Captions, "name") => Field::text("name"),
            (Self::Captions, "code") => Field::text("code"),
            (Self::Captions, "default") => Field::boolean("default_flag"),
            (Self::Captions, "status") => Field::text("status"),
            (Self::Captions, "size") => Field::integer("size"),
            (Self::Captions, "bucketId") => Field::text("bucket_id"),
            (Self::Captions, "fileId") => Field::text("file_id"),
            (Self::Captions, "targetDuration") => Field::text("target_duration"),
            _ => return None,
        };
        Some(field)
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

struct Order {
    name: String,
    field: Field,
    descending: bool,
}

struct Cursor {
    id: String,
    before: bool,
}

#[derive(Default)]
struct Plan {
    conditions: Vec<String>,
    values: Vec<String>,
    order: Vec<Order>,
    cursor: Option<Cursor>,
    limit: Option<i64>,
    offset: i64,
    include_total: bool,
    selections: Vec<String>,
    select_all: bool,
}

impl Plan {
    fn new() -> Self {
        Self { include_total: true, ..Self::default() }
    }
}

#[derive(Debug)]
enum QueryError {
    Invalid,
    Unsupported,
}

#[derive(Deserialize)]
struct CatalogRow {
    response: String,
    #[serde(default)]
    file_id: Option<String>,
}

#[derive(Deserialize)]
struct TotalRow {
    total: u32,
}

pub(super) async fn read(
    request: &Request,
    db: &D1Database,
    entity: Entity,
    fixed: &[&str],
    acl: Option<&[String]>,
) -> Result<Page> {
    let mut plan = Plan::new();
    let mut bindings = fixed.iter().map(|value| (*value).to_owned()).collect::<Vec<_>>();
    let mut conditions = vec![entity.base().to_owned()];
    if let Some(roles) = acl {
        let parameter = bindings.len() + 1;
        conditions.push(format!(
            "EXISTS (SELECT 1 FROM json_each(response, '$.\"$permissions\"') p \
             JOIN json_each(?{parameter}) r ON p.value = 'read(\"' || r.value || '\")')"
        ));
        bindings.push(serde_json::to_string(roles)?);
    }
    let base = bindings.len();
    let acl_parameter = acl.map(|_| fixed.len() + 1);

    let url = match request.url() {
        Ok(url) => url,
        Err(_) => return rejected(QueryError::Invalid),
    };
    let mut count = 0;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "total" => {
                plan.include_total = match value.as_ref() {
                    "true" | "1" => true,
                    "false" | "0" => false,
                    _ => return rejected(QueryError::Invalid),
                };
            }
            "search" if !value.is_empty() => {
                if entity != Entity::Videos {
                    return rejected(QueryError::Invalid);
                }
                match search(&value, base, &mut plan.values) {
                    Ok(condition) => plan.conditions.push(condition),
                    Err(error) => return rejected(error),
                }
            }
            name if name == "queries" || (name.starts_with("queries[") && name.ends_with(']')) => {
                count += 1;
                if count > 100 || value.len() > 4_096 {
                    return rejected(QueryError::Invalid);
                }
                let wire = match serde_json::from_str::<Wire>(&value) {
                    Ok(wire) => wire,
                    Err(_) => return rejected(QueryError::Invalid),
                };
                if let Err(error) = plan.push(wire, entity, base) {
                    return rejected(error);
                }
            }
            _ => (),
        }
    }
    if plan.order.len() > 16 {
        return rejected(QueryError::Unsupported);
    }
    if plan.order.is_empty() {
        plan.order.push(Order { name: "$sequence".to_owned(), field: Field::integer("sequence"), descending: false });
    }
    if !plan.order.iter().any(|order| order.field.sql == "id") {
        let descending = plan.order[0].descending;
        plan.order.push(Order { name: "$id".to_owned(), field: Field::text("id"), descending });
    }

    let base_bindings = bindings.clone();
    bindings.extend(std::mem::take(&mut plan.values));
    let where_clause =
        conditions.into_iter().chain(std::mem::take(&mut plan.conditions)).collect::<Vec<_>>().join(" AND ");
    let filter_bindings = bindings;
    let count_query = if plan.include_total {
        let sql = format!(
            "SELECT count(*) AS total FROM (
               SELECT 1 FROM {} WHERE {where_clause} LIMIT 5000
             )",
            entity.table()
        );
        let args = filter_bindings.iter().map(|value| D1Type::Text(value)).collect::<Vec<_>>();
        Some(db.prepare(sql).bind_refs(&args)?)
    } else {
        None
    };

    let mut page_bindings = filter_bindings;
    if let Some(cursor) = &plan.cursor {
        let attributes = plan.order.iter().map(|order| order.field.sql).collect::<Vec<_>>().join(", ");
        let parameter = base_bindings.len() + 1;
        let acl_clause = acl_parameter.map_or_else(String::new, |parameter| {
            format!(
                " AND EXISTS (SELECT 1 FROM json_each(response, '$.\"$permissions\"') p \
                 JOIN json_each(?{parameter}) r ON p.value = 'read(\"' || r.value || '\")')"
            )
        });
        let sql = format!(
            "SELECT json_array({attributes}) AS sort FROM {} WHERE {}{acl_clause} AND id = ?{parameter}",
            entity.table(),
            entity.base()
        );
        let args =
            base_bindings.iter().map(|value| D1Type::Text(value)).chain([D1Type::Text(&cursor.id)]).collect::<Vec<_>>();
        let sort = db.prepare(sql).bind_refs(&args)?.first::<String>(Some("sort")).await?;
        let Some(sort) = sort else {
            return Ok(Page::Rejected(http::error(
                400,
                "general_cursor_not_found",
                &format!("{} '{}' for the 'cursor' value not found.", entity.label(), cursor.id),
            )?));
        };
        let values: Vec<Value> = serde_json::from_str(&sort)?;
        if let Some((index, _)) = values.iter().enumerate().find(|(_, value)| value.is_null()) {
            let attribute = plan.order.get(index).map_or("$sequence", |order| order.name.as_str());
            return Ok(Page::Rejected(http::error(
                400,
                "database_query_order_null",
                &format!(
                    "The order attribute '{attribute}' had a null value. \
                     Cursor pagination requires all documents order attribute values are non-null."
                ),
            )?));
        }
        let parameter = page_bindings.len() + 1;
        page_bindings.push(sort);
        let mut equal = Vec::new();
        let mut clauses = Vec::new();
        for (index, order) in plan.order.iter().enumerate() {
            let anchor = format!("json_extract(?{parameter}, '$[{index}]')");
            let comparison = if order.descending != cursor.before { "<" } else { ">" };
            let mut parts = equal.clone();
            parts.push(format!("{} {comparison} {anchor}", order.field.sql));
            clauses.push(format!("({})", parts.join(" AND ")));
            equal.push(format!("{} = {anchor}", order.field.sql));
        }
        plan.conditions = vec![format!("({})", clauses.join(" OR "))];
    }

    let order = plan
        .order
        .iter()
        .map(|item| format!("{} {}", item.field.sql, if item.descending { "DESC" } else { "ASC" }))
        .collect::<Vec<_>>()
        .join(", ");
    let cursor_clause = plan.conditions.join(" AND ");
    let page_where =
        if cursor_clause.is_empty() { where_clause } else { format!("{where_clause} AND {cursor_clause}") };
    let limit_parameter = page_bindings.len() + 1;
    let offset_parameter = limit_parameter + 1;
    let limit = plan.limit.unwrap_or_else(|| entity.default_limit());
    let sql = format!(
        "SELECT {} FROM {} WHERE {page_where} ORDER BY {order} LIMIT ?{limit_parameter} OFFSET ?{offset_parameter}",
        entity.select(),
        entity.table()
    );
    let mut args = page_bindings.iter().map(|value| D1Type::Text(value)).collect::<Vec<_>>();
    args.push(D1Type::Integer(i32::try_from(limit).unwrap_or(i32::MAX)));
    args.push(D1Type::Integer(i32::try_from(plan.offset).unwrap_or(i32::MAX)));
    let page = db.prepare(sql).bind_refs(&args)?;

    let (rows, total) = if let Some(count) = count_query {
        let result = db.batch(vec![page, count]).await?;
        let [rows, count] = result.as_slice() else {
            return Err(worker::Error::RustError("unexpected videos catalog result count".to_owned()));
        };
        let count = count.results::<TotalRow>()?;
        let total = count.first().map_or(0, |record| record.total);
        (rows.results::<CatalogRow>()?, total)
    } else {
        (page.all().await?.results::<CatalogRow>()?, 0)
    };
    let documents = rows
        .into_iter()
        .map(|row| {
            let mut document: Map<String, Value> = serde_json::from_str(&row.response)?;
            if entity == Entity::Captions {
                document.insert("embedded".to_owned(), Value::Bool(row.file_id.unwrap_or_default().is_empty()));
            }
            if !plan.select_all && !plan.selections.is_empty() {
                document.retain(|name, _| plan.selections.iter().any(|selected| selected == name));
            }
            Ok(document)
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Page::Rows { total, documents })
}

impl Plan {
    fn push(&mut self, wire: Wire, entity: Entity, base: usize) -> std::result::Result<(), QueryError> {
        match wire.method.as_str() {
            "limit" => {
                let limit = wire_integer(&wire).ok_or(QueryError::Invalid)?;
                if limit < 1 {
                    return Err(QueryError::Invalid);
                }
                if limit > 5_000 {
                    return Err(QueryError::Unsupported);
                }
                if self.limit.is_none() {
                    self.limit = Some(limit);
                }
            }
            "offset" => {
                let offset = wire_integer(&wire).ok_or(QueryError::Invalid)?;
                if offset < 0 {
                    return Err(QueryError::Invalid);
                }
                self.offset = offset;
            }
            "orderAsc" | "orderDesc" => {
                let field = if wire.attribute.is_empty() {
                    Field::integer("sequence")
                } else {
                    entity.field(&wire.attribute).ok_or(QueryError::Invalid)?
                };
                if field.kind == Kind::Boolean {
                    return Err(QueryError::Invalid);
                }
                self.order.push(Order {
                    name: if wire.attribute.is_empty() { "$sequence".to_owned() } else { wire.attribute },
                    field,
                    descending: wire.method == "orderDesc",
                });
            }
            "cursorAfter" | "cursorBefore" => {
                let [Value::String(id)] = wire.values.as_slice() else {
                    return Err(QueryError::Invalid);
                };
                if !valid_id(id) {
                    return Err(QueryError::Invalid);
                }
                if self.cursor.is_none() {
                    self.cursor = Some(Cursor { id: id.clone(), before: wire.method == "cursorBefore" });
                }
            }
            "select" => {
                if wire.values.is_empty() {
                    return Err(QueryError::Invalid);
                }
                for value in &wire.values {
                    let name = value.as_str().ok_or(QueryError::Invalid)?;
                    if name == "*" {
                        self.select_all = true;
                        self.selections.clear();
                        continue;
                    }
                    if name != "$id"
                        && name != "$sequence"
                        && name != "$createdAt"
                        && name != "$updatedAt"
                        && name != "$permissions"
                        && entity.field(name).is_none()
                    {
                        return Err(QueryError::Invalid);
                    }
                    if !self.selections.iter().any(|selected| selected == name) {
                        self.selections.push(name.to_owned());
                    }
                }
            }
            "search" | "notSearch" => {
                if !wire.attribute.is_empty() && wire.attribute != "search" {
                    return Err(QueryError::Invalid);
                }
                let [Value::String(terms)] = wire.values.as_slice() else {
                    return Err(QueryError::Invalid);
                };
                if entity != Entity::Videos {
                    return Err(QueryError::Invalid);
                }
                let condition = search(terms, base, &mut self.values)?;
                self.conditions.push(if wire.method == "notSearch" { format!("NOT ({condition})") } else { condition });
            }
            "orderRandom" | "regex" | "join" | "innerJoin" | "leftJoin" | "distinct" | "groupBy" | "count" | "sum"
            | "min" | "max" | "avg" => return Err(QueryError::Unsupported),
            _ => {
                let condition = compile(&wire, entity, base, &mut self.values, 0)?;
                self.conditions.push(condition);
            }
        }
        Ok(())
    }
}

fn compile(
    wire: &Wire,
    entity: Entity,
    parameter: usize,
    values: &mut Vec<String>,
    depth: usize,
) -> std::result::Result<String, QueryError> {
    if depth > 12 {
        return Err(QueryError::Invalid);
    }
    if matches!(wire.method.as_str(), "and" | "or") {
        if wire.values.len() < 2 {
            return Err(QueryError::Invalid);
        }
        let connector = if wire.method == "and" { " AND " } else { " OR " };
        let mut children = Vec::with_capacity(wire.values.len());
        for value in &wire.values {
            let nested = match value {
                Value::String(encoded) => serde_json::from_str::<Wire>(encoded).map_err(|_| QueryError::Invalid)?,
                value => serde_json::from_value::<Wire>(value.clone()).map_err(|_| QueryError::Invalid)?,
            };
            children.push(compile(&nested, entity, parameter, values, depth + 1)?);
        }
        return Ok(format!("({})", children.join(connector)));
    }

    let field = entity.field(&wire.attribute).ok_or(QueryError::Invalid)?;
    if wire.values.len() > 100 {
        return Err(QueryError::Invalid);
    }
    if !wire.values.iter().all(|value| matches_kind(field.kind, value)) {
        return Err(QueryError::Invalid);
    }
    let bind = |value: &Value, values: &mut Vec<String>| -> std::result::Result<String, QueryError> {
        let placeholder = format!("?{}", parameter + values.len() + 1);
        values.push(bind_value(value)?);
        Ok(placeholder)
    };
    match wire.method.as_str() {
        "equal" | "notEqual" => {
            if wire.values.is_empty() {
                return Err(QueryError::Invalid);
            }
            let mut placeholders = Vec::with_capacity(wire.values.len());
            for value in &wire.values {
                placeholders.push(bind(value, values)?);
            }
            let list = placeholders.join(", ");
            Ok(if wire.values.len() == 1 {
                format!("{} {} {list}", field.sql, if wire.method == "equal" { "=" } else { "!=" })
            } else {
                format!("{} {} ({list})", field.sql, if wire.method == "equal" { "IN" } else { "NOT IN" })
            })
        }
        "lessThan" | "lessThanEqual" | "greaterThan" | "greaterThanEqual" => {
            let [value] = wire.values.as_slice() else { return Err(QueryError::Invalid) };
            let operator = match wire.method.as_str() {
                "lessThan" => "<",
                "lessThanEqual" => "<=",
                "greaterThan" => ">",
                _ => ">=",
            };
            Ok(format!("{} {operator} {}", field.sql, bind(value, values)?))
        }
        "between" | "notBetween" => {
            let [first, second] = wire.values.as_slice() else { return Err(QueryError::Invalid) };
            Ok(format!(
                "{} {} {} AND {}",
                field.sql,
                if wire.method == "between" { "BETWEEN" } else { "NOT BETWEEN" },
                bind(first, values)?,
                bind(second, values)?
            ))
        }
        "isNull" | "isNotNull" => {
            if !wire.values.is_empty() {
                return Err(QueryError::Invalid);
            }
            Ok(format!("{} IS {}NULL", field.sql, if wire.method == "isNull" { "" } else { "NOT " }))
        }
        "startsWith" | "endsWith" | "contains" | "notStartsWith" | "notEndsWith" | "notContains" => {
            if field.kind != Kind::Text {
                return Err(QueryError::Invalid);
            }
            let [Value::String(value)] = wire.values.as_slice() else { return Err(QueryError::Invalid) };
            let escaped = escape_like(value);
            let pattern = match wire.method.as_str() {
                "startsWith" | "notStartsWith" => format!("{escaped}%"),
                "endsWith" | "notEndsWith" => format!("%{escaped}"),
                _ => format!("%{escaped}%"),
            };
            let placeholder = format!("?{}", parameter + values.len() + 1);
            values.push(pattern);
            let negate = wire.method.starts_with("not");
            Ok(format!("{}{} LIKE {placeholder} ESCAPE '\\'", if negate { "NOT " } else { "" }, field.sql))
        }
        "containsAny" | "containsAll" | "notContainsAny" | "notContainsAll" => Err(QueryError::Unsupported),
        _ => Err(QueryError::Invalid),
    }
}

fn search(terms: &str, parameter: usize, values: &mut Vec<String>) -> std::result::Result<String, QueryError> {
    let terms = terms.split_whitespace().collect::<Vec<_>>();
    if terms.is_empty() {
        return Err(QueryError::Invalid);
    }
    let mut conditions = Vec::with_capacity(terms.len());
    for term in terms {
        let placeholder = format!("?{}", parameter + values.len() + 1);
        values.push(format!("%{}%", escape_like(term)));
        conditions.push(format!("search LIKE {placeholder} ESCAPE '\\'"));
    }
    Ok(conditions.join(" AND "))
}

fn wire_integer(wire: &Wire) -> Option<i64> {
    match wire.values.as_slice() {
        [Value::Number(number)] => number.as_i64(),
        [Value::String(value)] => value.parse().ok(),
        _ => None,
    }
}

fn matches_kind(kind: Kind, value: &Value) -> bool {
    match kind {
        Kind::Text => value.is_string(),
        Kind::Integer => value.as_i64().is_some() || value.as_str().is_some_and(|value| value.parse::<i64>().is_ok()),
        Kind::Boolean => {
            value.is_boolean() || value.as_str().is_some_and(|value| matches!(value, "true" | "false" | "1" | "0"))
        }
    }
}

fn bind_value(value: &Value) -> std::result::Result<String, QueryError> {
    match value {
        Value::String(value) => Ok(value.clone()),
        Value::Number(value) => Ok(value.to_string()),
        Value::Bool(value) => Ok(if *value { "1".to_owned() } else { "0".to_owned() }),
        _ => Err(QueryError::Invalid),
    }
}

fn escape_like(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        if matches!(character, '\\' | '%' | '_') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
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
