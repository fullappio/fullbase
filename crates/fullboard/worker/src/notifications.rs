//! `/v1/notifications` — the console notification center.
//!
//! The reference keeps notifications in the platform database: a row belongs to
//! the console tenant, names the project it is about (`projectId`), and is
//! addressed to a user or a team through `resourceType` / `resourceId`. The
//! list route returns the caller's own console notifications; update follows
//! the stored reference permissions so a team alert can only be marked read by
//! a role the reference grants `update`.
//!
//! The Appwrite logo route is public, always answers the same SVG, and only
//! touches D1 when a valid `notification_track` token is presented.
//!
//! Rows are produced locally from the project events the Worker already
//! records: [`producer`] turns deployment outcomes, monitor firing and
//! resolution, team invitations, transfers and backup or usage-threshold
//! outbox events into notifications for the project's confirmed console
//! members. The producer is incremental, bounded and idempotent; a list
//! request drains the next batch before reading, so the Console bell fills
//! from real events without an import.

mod producer;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2_11::Sha256;
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1Result, D1Type},
};

use crate::{
    access::{self, Access, Denial, Scope},
    account::{input_named_fields, invalid_parameter, iso},
    collections::decode_id,
    databases::valid_id,
    http, permissions,
    session::SessionUser,
};

const DEFAULT_LIMIT: i64 = 25;
const MAX_LIMIT: i64 = 5000;
const MAX_OFFSET: i64 = 100_000;
const MAX_QUERIES: usize = 100;
const MAX_QUERY_LENGTH: usize = 4096;
const MAX_TOTAL: i64 = 5000;
const MAX_VALUES: usize = 100;
const MAX_TOKEN_LENGTH: usize = 2048;

const COLUMNS: &str = "sequence,id,created_at,updated_at,message_id,type,channel,resource_type,resource_id,\
                       parent_resource_type,parent_resource_id,target_project_id,title,body,read,first_seen,last_seen";

/// Attributes the reference `NotificationQueries` validator accepts as filters,
/// plus the internal attributes every collection exposes.
const FILTER_FIELDS: &[&str] = &[
    "read",
    "type",
    "channel",
    "messageId",
    "projectId",
    "resourceType",
    "resourceId",
    "parentResourceType",
    "parentResourceId",
    "firstSeen",
    "lastSeen",
    "$id",
    "$createdAt",
    "$updatedAt",
    "$sequence",
];

/// Attributes the reference validator accepts for ordering.
const ORDER_FIELDS: &[&str] = FILTER_FIELDS;

pub fn matches(path: &str) -> bool {
    path == "/v1/notifications" || path.starts_with("/v1/notifications/")
}

pub async fn respond(request: &mut Request, env: &Env) -> Result<Response> {
    let path = request.path();
    if path == "/v1/notifications/logos/appwrite" {
        return logo(request, env).await;
    }
    let method = request.method();
    if path == "/v1/notifications" {
        return match method {
            Method::Get => list(request, env).await,
            _ => http::route_not_found(),
        };
    }
    let Some(raw) = path.strip_prefix("/v1/notifications/").filter(|raw| !raw.contains('/')) else {
        return http::route_not_found();
    };
    if raw.is_empty() {
        return http::route_not_found();
    }
    let Some(id) = decode_id(raw) else {
        return invalid_parameter("notificationId", "Value must be a valid UID");
    };
    match method {
        Method::Get => get(request, env, &id).await,
        Method::Patch => update(request, env, &id).await,
        _ => http::route_not_found(),
    }
}

async fn console_user(request: &Request, env: &Env) -> Result<std::result::Result<SessionUser, Denial>> {
    match access::require(request, env, Scope::Account).await? {
        Access::Granted { project, session: Some(user), .. } if project == "console" => Ok(Ok(user)),
        Access::Granted { .. } => Ok(Err(Denial::Unauthorized)),
        Access::Denied(denial) => Ok(Err(denial)),
    }
}

async fn list(request: &mut Request, env: &Env) -> Result<Response> {
    let user = match console_user(request, env).await? {
        Ok(user) => user,
        Err(denial) => return denial.response(),
    };
    let plan = match Plan::parse(request)? {
        Ok(plan) => plan,
        Err(response) => return Ok(response),
    };
    let db = env.d1("PLATFORM")?;
    if let Err(error) = producer::drain(&db).await {
        worker::console_error!("Failed to produce console notifications: {error}");
    }
    let mut args: Vec<D1Type> = plan.values.iter().map(|value| D1Type::Text(value.as_str())).collect();
    args.insert(0, D1Type::Text(&user.user_id));
    args.insert(0, D1Type::Text("console"));
    let filters = plan.conditions();

    let total = if plan.include_total {
        db.prepare(format!(
            "SELECT count(*) AS total FROM (
               SELECT 1 FROM platform_notifications
               WHERE project_id=?1 AND channel='console' AND resource_type='users' AND resource_id=?2 AND {filters}
               LIMIT {MAX_TOTAL}
             )"
        ))
        .bind_refs(args.iter())?
        .first::<u32>(Some("total"))
        .await?
        .unwrap_or(0)
    } else {
        0
    };

    let mut before = false;
    let cursor_values: Option<String>;
    if let Some(cursor) = &plan.cursor {
        let sort = db
            .prepare(format!(
                "SELECT json_array({}) AS sort FROM platform_notifications
                 WHERE project_id=?1 AND channel='console' AND resource_type='users' AND resource_id=?2 AND id=?3",
                plan.order_columns(),
            ))
            .bind_refs([D1Type::Text("console"), D1Type::Text(&user.user_id), D1Type::Text(&cursor.id)].iter())?
            .first::<String>(Some("sort"))
            .await?;
        let Some(sort) = sort else {
            return http::error(
                404,
                "general_cursor_not_found",
                &format!("Notification '{}' for the 'cursor' value not found.", cursor.id),
            );
        };
        let values: Vec<Value> = serde_json::from_str(&sort)?;
        if let Some(index) = values.iter().position(Value::is_null) {
            return http::error(
                400,
                "database_query_order_null",
                &format!(
                    "The order attribute '{}' had a null value. Cursor pagination requires all documents order attribute values are non-null.",
                    plan.attribute(index)
                ),
            );
        }
        before = cursor.before;
        cursor_values = Some(serde_json::to_string(&values)?);
    } else {
        cursor_values = None;
    }
    if let Some(values) = cursor_values.as_deref() {
        args.push(D1Type::Text(values));
    }
    let cursor = if plan.cursor.is_some() {
        let parameter = plan.values.len() + 3;
        Some(plan.keyset(parameter, before))
    } else {
        None
    };
    let condition = cursor.map_or_else(String::new, |keyset| format!(" AND ({keyset})"));
    let limit = args.len() + 1;
    let offset = args.len() + 2;
    let sql = format!(
        "SELECT {COLUMNS} FROM platform_notifications
         WHERE project_id=?1 AND channel='console' AND resource_type='users' AND resource_id=?2 AND {filters}{condition}
         ORDER BY {} LIMIT ?{limit} OFFSET ?{offset}",
        plan.order_sql(before),
    );
    args.push(D1Type::Real(plan.limit as f64));
    args.push(D1Type::Real(plan.offset as f64));
    let rows = db.prepare(sql).bind_refs(args.iter())?.all().await?;
    page(&rows, total, before)
}

fn page(rows: &D1Result, total: u32, reverse: bool) -> Result<Response> {
    let mut documents: Vec<Map<String, Value>> =
        rows.results::<Row>()?.iter().map(Row::model).collect::<Result<Vec<_>>>()?;
    if reverse {
        documents.reverse();
    }
    http::json_response(&json!({"total": total, "notifications": documents}))
}

async fn get(request: &mut Request, env: &Env, id: &str) -> Result<Response> {
    let user = match console_user(request, env).await? {
        Ok(user) => user,
        Err(denial) => return denial.response(),
    };
    let db = env.d1("PLATFORM")?;
    let Some(stored) = db
        .prepare(format!("SELECT {COLUMNS},permissions FROM platform_notifications WHERE project_id=?1 AND id=?2"))
        .bind_refs([D1Type::Text("console"), D1Type::Text(id)].iter())?
        .first::<Stored>(None)
        .await?
    else {
        return notification_missing(id);
    };
    let own = stored.row.resource_type == "users" && stored.row.resource_id == user.user_id;
    if !own && !permits(&stored.permissions, Some(&user), "read")? {
        return notification_missing(id);
    }
    http::json_response(&stored.row.model()?)
}

async fn update(request: &mut Request, env: &Env, id: &str) -> Result<Response> {
    let user = match console_user(request, env).await? {
        Ok(user) => user,
        Err(denial) => return denial.response(),
    };
    let body = match input_named_fields(request, &["read"], 16_384).await? {
        Ok(fields) => fields,
        Err(response) => return Ok(response),
    };
    let Some(read) = body.get("read").and_then(Value::as_bool) else {
        return invalid_parameter("read", "Value must be a valid boolean");
    };
    let roles = permissions::caller_roles(Some(&user))?;
    let read_grants = roles.iter().map(|role| permissions::format("read", role)).collect::<Vec<_>>();
    let update_grants = roles.iter().map(|role| permissions::format("update", role)).collect::<Vec<_>>();
    let read_grants = serde_json::to_string(&read_grants)?;
    let update_grants = serde_json::to_string(&update_grants)?;
    let now = iso(Date::now().as_millis() as i64)?;
    // The permission predicate is part of the UPDATE so a stored permission
    // change between a read and the write cannot authorize a stale decision.
    let db = env.d1("PLATFORM")?;
    let updated = db
        .prepare(format!(
            "UPDATE platform_notifications SET read=?1, updated_at=?2
             WHERE project_id='console' AND id=?3
               AND (
                 (resource_type='users' AND resource_id=?4)
                 OR (
                   EXISTS (SELECT 1 FROM json_each(permissions) p
                           WHERE p.value IN (SELECT value FROM json_each(?5)))
                   AND EXISTS (SELECT 1 FROM json_each(permissions) p
                               WHERE p.value IN (SELECT value FROM json_each(?6)))
                 )
               )
             RETURNING {COLUMNS}"
        ))
        .bind_refs(
            [
                D1Type::Integer(i32::from(read)),
                D1Type::Text(&now),
                D1Type::Text(id),
                D1Type::Text(&user.user_id),
                D1Type::Text(&read_grants),
                D1Type::Text(&update_grants),
            ]
            .iter(),
        )?
        .first::<Row>(None)
        .await?;
    if let Some(row) = updated {
        return http::json_response(&row.model()?);
    }
    let exists = db
        .prepare("SELECT 1 AS present FROM platform_notifications WHERE project_id='console' AND id=?1")
        .bind_refs([D1Type::Text(id)].iter())?
        .first::<u8>(Some("present"))
        .await?
        .is_some();
    if exists { Denial::Unauthorized.response() } else { notification_missing(id) }
}

fn notification_missing(id: &str) -> Result<Response> {
    http::error(404, "document_not_found", &format!("Document with the requested ID '{id}' could not be found."))
}

fn permits(permissions: &str, user: Option<&SessionUser>, action: &str) -> Result<bool> {
    let grants: Vec<String> = serde_json::from_str(permissions)?;
    let roles = permissions::caller_roles(user)?;
    Ok(grants
        .iter()
        .filter_map(|value| permissions::parse(value, false))
        .any(|(grant, role)| grant == action && roles.iter().any(|candidate| candidate == role)))
}

/// A stored row joined with its reference permissions.
#[derive(Deserialize)]
struct Stored {
    #[serde(flatten)]
    row: Row,
    permissions: String,
}

#[derive(Deserialize)]
struct Row {
    id: String,
    created_at: String,
    updated_at: String,
    message_id: String,
    #[serde(rename = "type")]
    kind: String,
    channel: String,
    resource_type: String,
    resource_id: String,
    parent_resource_type: String,
    parent_resource_id: String,
    target_project_id: String,
    title: String,
    body: String,
    read: u8,
    first_seen: Option<String>,
    last_seen: Option<String>,
}

impl Row {
    fn model(&self) -> Result<Map<String, Value>> {
        Ok(serde_json::from_value(json!({
            "$id": self.id,
            "$createdAt": self.created_at,
            "$updatedAt": self.updated_at,
            "messageId": self.message_id,
            "type": self.kind,
            "channel": self.channel,
            "resourceType": self.resource_type,
            "resourceId": self.resource_id,
            "parentResourceType": self.parent_resource_type,
            "parentResourceId": self.parent_resource_id,
            "projectId": self.target_project_id,
            "title": self.title,
            "body": self.body,
            "read": self.read != 0,
            "firstSeen": self.first_seen,
            "lastSeen": self.last_seen,
        }))?)
    }
}

struct Order {
    name: &'static str,
    column: &'static str,
    descending: bool,
}

struct Cursor {
    id: String,
    before: bool,
}

struct Plan {
    filters: Vec<String>,
    values: Vec<String>,
    orders: Vec<Order>,
    cursor: Option<Cursor>,
    limit: i64,
    offset: i64,
    include_total: bool,
}

#[derive(Deserialize)]
struct Wire {
    method: String,
    #[serde(default)]
    attribute: String,
    #[serde(default)]
    values: Vec<Value>,
}

impl Plan {
    fn parse(request: &Request) -> Result<std::result::Result<Self, Response>> {
        let url = request.url()?;
        let mut plan = Self {
            filters: Vec::new(),
            values: Vec::new(),
            orders: Vec::new(),
            cursor: None,
            limit: DEFAULT_LIMIT,
            offset: 0,
            include_total: true,
        };
        let mut count = 0;
        let mut limit_set = false;
        let mut offset_set = false;
        for (key, value) in url.query_pairs() {
            let value = value.as_ref();
            match key.as_ref() {
                "total" => match value {
                    "true" | "1" => plan.include_total = true,
                    "false" | "0" => plan.include_total = false,
                    _ => return Ok(Err(invalid_total()?)),
                },
                name if name == "queries" || (name.starts_with("queries[") && name.ends_with(']')) => {
                    count += 1;
                    if count > MAX_QUERIES || value.len() > MAX_QUERY_LENGTH {
                        return Ok(Err(invalid_query()?));
                    }
                    let Ok(wire) = serde_json::from_str::<Wire>(value) else {
                        return Ok(Err(invalid_query()?));
                    };
                    if let Err(detail) = plan.apply(wire, &mut limit_set, &mut offset_set) {
                        return Ok(Err(invalid_query_detail(detail)?));
                    }
                }
                _ => (),
            }
        }
        if plan.orders.len() > 16 {
            return Ok(Err(invalid_query()?));
        }
        // The reference appends `$sequence` as the tie-break, following the
        // leading `$createdAt`/`$updatedAt` direction and ascending otherwise.
        // `$id` follows it in the same direction, so the keyset is stable even
        // when several rows share the requested order value.
        let unique = plan.orders.iter().any(|order| matches!(order.column, "id" | "sequence"));
        let sequence_descending = plan
            .orders
            .first()
            .is_some_and(|order| order.descending && matches!(order.column, "created_at" | "updated_at"));
        if !unique {
            plan.orders.push(order("$sequence", sequence_descending));
        }
        let sequence_descending =
            plan.orders.iter().find(|order| order.column == "sequence").is_some_and(|order| order.descending);
        if !plan.orders.iter().any(|order| order.column == "id") {
            plan.orders.push(order("$id", sequence_descending));
        }
        if plan.cursor.is_some() && plan.offset != 0 {
            return Ok(Err(invalid_query()?));
        }
        Ok(Ok(plan))
    }

    fn apply(
        &mut self,
        wire: Wire,
        limit_set: &mut bool,
        offset_set: &mut bool,
    ) -> std::result::Result<(), &'static str> {
        const INVALID: &str = "Invalid query";
        match wire.method.as_str() {
            "limit" => {
                let [value] = wire.values.as_slice() else { return Err(INVALID) };
                let Some(limit) = value.as_i64() else { return Err(INVALID) };
                if !(1..=MAX_LIMIT).contains(&limit) {
                    return Err(INVALID);
                }
                if !*limit_set {
                    self.limit = limit;
                    *limit_set = true;
                }
            }
            "offset" => {
                let [value] = wire.values.as_slice() else { return Err(INVALID) };
                let Some(offset) = value.as_i64() else { return Err(INVALID) };
                if !(0..=MAX_OFFSET).contains(&offset) {
                    return Err(INVALID);
                }
                if !*offset_set {
                    self.offset = offset;
                    *offset_set = true;
                }
            }
            "orderAsc" | "orderDesc" => {
                let attribute = if wire.attribute.is_empty() { "$sequence" } else { wire.attribute.as_str() };
                if !ORDER_FIELDS.contains(&attribute) {
                    return Err(INVALID);
                }
                self.orders.push(order(attribute_static(attribute).ok_or(INVALID)?, wire.method == "orderDesc"));
            }
            "cursorAfter" | "cursorBefore" => {
                let [Value::String(id)] = wire.values.as_slice() else { return Err(INVALID) };
                if !valid_id(id) {
                    return Err(INVALID);
                }
                if !matches!(wire.attribute.as_str(), "" | "$id") {
                    return Err(INVALID);
                }
                if self.cursor.is_none() {
                    self.cursor = Some(Cursor { id: id.clone(), before: wire.method == "cursorBefore" });
                }
            }
            "select" => return Err(INVALID),
            "equal" | "notEqual" | "lessThan" | "lessThanEqual" | "greaterThan" | "greaterThanEqual" | "between"
            | "notBetween" | "contains" | "notContains" | "startsWith" | "notStartsWith" | "endsWith"
            | "notEndsWith" | "isNull" | "isNotNull" => {
                if !FILTER_FIELDS.contains(&wire.attribute.as_str()) {
                    return Err("Filtering on this attribute is not supported.");
                }
                if wire.values.len() > MAX_VALUES {
                    return Err(INVALID);
                }
                self.filter(wire)?;
            }
            _ => return Err(INVALID),
        }
        Ok(())
    }

    fn filter(&mut self, wire: Wire) -> std::result::Result<(), &'static str> {
        const INVALID: &str = "Invalid query";
        let column = field(&wire.attribute).ok_or(INVALID)?;
        if column == "read" {
            match wire.method.as_str() {
                "equal" | "notEqual" if !wire.values.is_empty() => {
                    if !wire.values.iter().all(Value::is_boolean) {
                        return Err(INVALID);
                    }
                }
                "isNull" | "isNotNull" if wire.values.is_empty() => (),
                _ => return Err(INVALID),
            }
        } else if column == "sequence" {
            if !wire.values.iter().all(|value| value.as_i64().is_some()) {
                return Err(INVALID);
            }
        } else if !wire.values.iter().all(Value::is_string) {
            return Err(INVALID);
        }
        let parameter = self.values.len() + 3;
        let predicate = match wire.method.as_str() {
            "equal" | "notEqual" => {
                if wire.values.is_empty() {
                    return Err(INVALID);
                }
                let operator = if wire.method == "equal" { "IN" } else { "NOT IN" };
                self.values.push(serde_json::to_string(&wire.values).map_err(|_| INVALID)?);
                format!("{column} {operator} (SELECT value FROM json_each(?{parameter}))")
            }
            "contains" | "notContains" | "startsWith" | "notStartsWith" | "endsWith" | "notEndsWith" => {
                if column == "read" || column == "sequence" || wire.values.is_empty() {
                    return Err(INVALID);
                }
                let needle = match wire.method.as_str() {
                    "startsWith" | "notStartsWith" => {
                        format!("substr(?{parameter},1,length(needle.value))=needle.value")
                    }
                    "endsWith" | "notEndsWith" => format!(
                        "length(?{parameter})>=length(needle.value) AND substr(?{parameter},length(?{parameter})-length(needle.value)+1)=needle.value"
                    ),
                    _ => format!("instr(?{parameter},needle.value)>0"),
                };
                self.values.push(serde_json::to_string(&wire.values).map_err(|_| INVALID)?);
                let negation = if wire.method.starts_with("not") { "NOT " } else { "" };
                format!(
                    "{column} IS NOT NULL AND {negation}EXISTS (SELECT 1 FROM json_each(?{parameter}) AS needle WHERE {needle})"
                )
            }
            "isNull" | "isNotNull" => {
                if !wire.values.is_empty() {
                    return Err(INVALID);
                }
                format!("{column} IS {}NULL", if wire.method == "isNull" { "" } else { "NOT " })
            }
            "lessThan" | "lessThanEqual" | "greaterThan" | "greaterThanEqual" => {
                let [value] = wire.values.as_slice() else { return Err(INVALID) };
                if column == "read" {
                    return Err(INVALID);
                }
                let operator = match wire.method.as_str() {
                    "lessThan" => "<",
                    "lessThanEqual" => "<=",
                    "greaterThan" => ">",
                    _ => ">=",
                };
                self.values.push(serde_json::to_string(&[value]).map_err(|_| INVALID)?);
                format!("{column} {operator} json_extract(?{parameter},'$[0]')")
            }
            "between" | "notBetween" => {
                if wire.values.len() != 2 || column == "read" {
                    return Err(INVALID);
                }
                let operator = if wire.method == "between" { "BETWEEN" } else { "NOT BETWEEN" };
                self.values.push(serde_json::to_string(&wire.values).map_err(|_| INVALID)?);
                format!("{column} {operator} json_extract(?{parameter},'$[0]') AND json_extract(?{parameter},'$[1]')")
            }
            _ => return Err(INVALID),
        };
        self.filters.push(predicate);
        Ok(())
    }

    fn conditions(&self) -> String {
        if self.filters.is_empty() { "1".to_owned() } else { self.filters.join(" AND ") }
    }

    fn order_columns(&self) -> String {
        self.orders.iter().map(|order| order.column).collect::<Vec<_>>().join(",")
    }

    fn attribute(&self, index: usize) -> &'static str {
        self.orders.get(index).map_or("$sequence", |order| order.name)
    }

    fn order_sql(&self, before: bool) -> String {
        self.orders
            .iter()
            .map(|order| {
                let descending = if before { !order.descending } else { order.descending };
                format!("{} {}", order.column, if descending { "DESC" } else { "ASC" })
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn keyset(&self, parameter: usize, before: bool) -> String {
        fn build(orders: &[Order], parameter: usize, index: usize, before: bool) -> String {
            let order = &orders[index];
            let descending = if before { !order.descending } else { order.descending };
            let operator = if descending { "<" } else { ">" };
            let value = format!("json_extract(?{parameter},'$[{index}]')");
            if index + 1 == orders.len() {
                return format!("{} {operator} {value}", order.column);
            }
            format!(
                "({} {operator} {value} OR ({} = {value} AND {}))",
                order.column,
                order.column,
                build(orders, parameter, index + 1, before)
            )
        }
        build(&self.orders, parameter, 0, before)
    }
}

fn order(attribute: &str, descending: bool) -> Order {
    Order {
        name: attribute_static(attribute).unwrap_or("$sequence"),
        column: field(attribute).unwrap_or("sequence"),
        descending,
    }
}

fn attribute_static(attribute: &str) -> Option<&'static str> {
    FILTER_FIELDS.iter().copied().find(|field| *field == attribute)
}

fn field(attribute: &str) -> Option<&'static str> {
    Some(match attribute {
        "$id" => "id",
        "$sequence" => "sequence",
        "$createdAt" => "created_at",
        "$updatedAt" => "updated_at",
        "messageId" => "message_id",
        "type" => "type",
        "channel" => "channel",
        "resourceType" => "resource_type",
        "resourceId" => "resource_id",
        "parentResourceType" => "parent_resource_type",
        "parentResourceId" => "parent_resource_id",
        "projectId" => "target_project_id",
        "read" => "read",
        "firstSeen" => "first_seen",
        "lastSeen" => "last_seen",
        _ => return None,
    })
}

fn invalid_total() -> Result<Response> {
    http::error(400, "general_argument_invalid", "Invalid `total` param: Value must be a valid boolean")
}

fn invalid_query() -> Result<Response> {
    http::error(400, "general_query_invalid", "The query's syntax is invalid. Please check the query and try again.")
}

fn invalid_query_detail(detail: &str) -> Result<Response> {
    if detail == "Invalid query" { invalid_query() } else { http::error(400, "general_query_invalid", detail) }
}

/// Tracking claims minted by the notifications worker for the logo pixel.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Tracking {
    message_id: Option<String>,
    recipient_hash: Option<String>,
    channel: Option<String>,
    project_id: Option<String>,
    project_internal_id: Option<Value>,
    purpose: Option<String>,
    exp: Option<i64>,
    nbf: Option<i64>,
}

#[derive(Deserialize)]
struct Header {
    alg: String,
}

async fn logo(request: &Request, env: &Env) -> Result<Response> {
    let url = request.url()?;
    let mut theme = "system".to_owned();
    let mut token = None;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "theme" => {
                let value = value.into_owned();
                if !matches!(value.as_str(), "system" | "light" | "dark") {
                    return invalid_parameter("theme", "Value must be one of (system, light, dark)");
                }
                theme = value;
            }
            "jwt" => {
                let value = value.into_owned();
                if value.len() > MAX_TOKEN_LENGTH {
                    return invalid_parameter("jwt", "Value must be a valid string and no longer than 2048 chars");
                }
                token = (!value.is_empty()).then_some(value);
            }
            _ => (),
        }
    }
    if let Some(token) = &token
        && let Some(claims) = tracking(env, token)
    {
        track(&env.d1("PLATFORM")?, &claims).await?;
    }
    let mut response = Response::from_bytes(render_logo(&theme).into_bytes())?;
    response.headers_mut().set("Content-Type", "image/svg+xml")?;
    response.headers_mut().set("Cache-Control", "no-store")?;
    Ok(response)
}

fn tracking(env: &Env, token: &str) -> Option<Tracking> {
    let secret = env.var("_APP_NOTIFICATIONS_TRACKING_SECRET").ok()?.to_string();
    if secret.is_empty() {
        return None;
    }
    let (message, tag) = token.rsplit_once('.')?;
    let (header, payload) = message.split_once('.')?;
    let header: Header = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(header).ok()?).ok()?;
    if header.alg != "HS256" {
        return None;
    }
    let tag = URL_SAFE_NO_PAD.decode(tag).ok()?;
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).ok()?;
    mac.update(message.as_bytes());
    mac.verify_slice(&tag).ok()?;
    let claims: Tracking = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()?;
    let now = Date::now().as_millis() as i64 / 1000;
    if claims.exp.is_some_and(|expiry| expiry < now) || claims.nbf.is_some_and(|start| now < start) {
        return None;
    }
    Some(claims)
}

async fn track(db: &D1Database, claims: &Tracking) -> Result<()> {
    if claims.purpose.as_deref() != Some("notification_track") {
        return Ok(());
    }
    let (Some(message_id), Some(recipient_hash), Some(channel), Some(project_id)) = (
        claims.message_id.as_deref(),
        claims.recipient_hash.as_deref(),
        claims.channel.as_deref(),
        claims.project_id.as_deref(),
    ) else {
        return Ok(());
    };
    let Some(row) = db
        .prepare(
            "SELECT project_id,id,target_project_sequence FROM platform_notifications
             WHERE message_id=?1 AND channel=?2 AND recipient_hash=?3 AND target_project_id=?4
             ORDER BY sequence DESC LIMIT 1",
        )
        .bind_refs(
            [D1Type::Text(message_id), D1Type::Text(channel), D1Type::Text(recipient_hash), D1Type::Text(project_id)]
                .iter(),
        )?
        .first::<Tracked>(None)
        .await?
    else {
        return Ok(());
    };
    if let Some(internal) = &claims.project_internal_id {
        let expected = match internal {
            Value::String(value) => value.clone(),
            Value::Number(value) => value.to_string(),
            _ => return Ok(()),
        };
        if row.target_project_sequence != expected {
            return Ok(());
        }
    }
    let now = iso(Date::now().as_millis() as i64)?;
    db.prepare(
        "UPDATE platform_notifications
         SET read=1, first_seen=coalesce(nullif(first_seen,''),?3), last_seen=?3, updated_at=?3
         WHERE project_id=?1 AND id=?2",
    )
    .bind_refs([D1Type::Text(&row.project_id), D1Type::Text(&row.id), D1Type::Text(&now)].iter())?
    .run()
    .await?;
    Ok(())
}

#[derive(Deserialize)]
struct Tracked {
    project_id: String,
    id: String,
    target_project_sequence: String,
}

fn render_logo(theme: &str) -> String {
    let style = match theme {
        "light" => ".wordmark { fill: #19191C; }",
        "dark" => ".wordmark { fill: #F5F5F7; }",
        _ => ".wordmark { fill: #19191C; } @media (prefers-color-scheme: dark) { .wordmark { fill: #F5F5F7; } }",
    };
    format!(
        r##"<svg width="120" height="28" viewBox="0 0 120 28" fill="none" xmlns="http://www.w3.org/2000/svg" role="img" aria-label="Appwrite">
  <style>{style}</style>
  <path d="M24.4429 17.4322V22.9096H10.7519C6.76318 22.9096 3.28044 20.7067 1.4171 17.4322C1.14622 16.9561 0.909137 16.4567 0.710264 15.9383C0.319864 14.9225 0.0744552 13.8325 0 12.6952V11.2143C0.0161646 10.9609 0.0416361 10.7094 0.0749451 10.4609C0.143032 9.95105 0.245898 9.45211 0.381093 8.96711C1.66006 4.36909 5.81877 1 10.7519 1C15.6851 1 19.8433 4.36909 21.1223 8.96711H15.2682C14.3072 7.4683 12.6437 6.4774 10.7519 6.4774C8.86017 6.4774 7.19668 7.4683 6.23562 8.96711C5.9427 9.42274 5.71542 9.92516 5.56651 10.4609C5.43425 10.936 5.36371 11.4369 5.36371 11.9548C5.36371 13.5248 6.01324 14.94 7.05463 15.9383C8.01961 16.865 9.32061 17.4322 10.7519 17.4322H24.4429Z" fill="#FD366E"/>
  <path d="M24.4429 10.4609V15.9383H14.4492C15.4906 14.94 16.1401 13.5248 16.1401 11.9548C16.1401 11.4369 16.0696 10.936 15.9373 10.4609H24.4429Z" fill="#FD366E"/>
  <text class="wordmark" x="34" y="19" font-family="Arial, Helvetica, sans-serif" font-size="16" font-weight="700">Appwrite</text>
</svg>
"##
    )
}
