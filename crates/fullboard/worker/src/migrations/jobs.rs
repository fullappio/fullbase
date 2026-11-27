use chrono::DateTime;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Date, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{Grant, PROVIDER_UNAVAILABLE, migration_missing, now, query_bool, query_invalid, query_lists};
use crate::{http, identifiers};

const ARRAYS: &[&str] = &["resources", "errors"];
const MODEL_FIELDS: &[&str] = &[
    "$id",
    "$createdAt",
    "$updatedAt",
    "status",
    "stage",
    "source",
    "destination",
    "resources",
    "resourceId",
    "resourceInternalId",
    "resourceType",
    "parentResourceId",
    "parentResourceInternalId",
    "parentResourceType",
    "destinationResourceId",
    "destinationResourceInternalId",
    "destinationResourceType",
    "statusCounters",
    "resourceData",
    "errors",
    "options",
];
const MAX_LIMIT: i32 = 5000;

pub(super) struct Draft {
    pub source: String,
    pub destination: String,
    pub resources: Vec<String>,
    pub status: &'static str,
    pub stage: &'static str,
    pub resource_id: String,
    pub resource_internal_id: String,
    pub resource_type: String,
    pub parent_resource_id: String,
    pub parent_resource_internal_id: String,
    pub parent_resource_type: String,
    pub destination_resource_id: String,
    pub destination_resource_internal_id: String,
    pub destination_resource_type: String,
    pub status_counters: Value,
    pub resource_data: Value,
    pub errors: Vec<String>,
    pub options: Value,
}

impl Draft {
    pub(super) fn new(source: impl Into<String>, destination: impl Into<String>) -> Self {
        Self {
            source: source.into(),
            destination: destination.into(),
            resources: Vec::new(),
            status: "pending",
            stage: "init",
            resource_id: String::new(),
            resource_internal_id: String::new(),
            resource_type: String::new(),
            parent_resource_id: String::new(),
            parent_resource_internal_id: String::new(),
            parent_resource_type: String::new(),
            destination_resource_id: String::new(),
            destination_resource_internal_id: String::new(),
            destination_resource_type: String::new(),
            status_counters: json!({}),
            resource_data: json!({}),
            errors: Vec::new(),
            options: json!({}),
        }
    }
}

fn object(value: Value) -> Value {
    match value {
        Value::Object(_) => value,
        _ => json!({}),
    }
}

fn model(id: &str, timestamp: &str, draft: &Draft) -> Value {
    json!({
        "$id": id,
        "$createdAt": timestamp,
        "$updatedAt": timestamp,
        "status": draft.status,
        "stage": draft.stage,
        "source": draft.source,
        "destination": draft.destination,
        "resources": draft.resources,
        "resourceId": draft.resource_id,
        "resourceInternalId": draft.resource_internal_id,
        "resourceType": draft.resource_type,
        "parentResourceId": draft.parent_resource_id,
        "parentResourceInternalId": draft.parent_resource_internal_id,
        "parentResourceType": draft.parent_resource_type,
        "destinationResourceId": draft.destination_resource_id,
        "destinationResourceInternalId": draft.destination_resource_internal_id,
        "destinationResourceType": draft.destination_resource_type,
        "statusCounters": object(draft.status_counters.clone()),
        "resourceData": object(draft.resource_data.clone()),
        "errors": draft.errors,
        "options": object(draft.options.clone()),
    })
}

pub(super) async fn create(db: &D1Database, project: &str, draft: Draft) -> Result<Value> {
    let id = identifiers::unique()?;
    let timestamp = now()?;
    let payload = serde_json::to_string(&model(&id, &timestamp, &draft))?;
    db.prepare(
        "INSERT INTO platform_migrations
           (project_id, id, sequence, status, stage, source, destination, resource_id, parent_resource_id,
            created_at, updated_at, idempotency_key, response)
         SELECT ?1, ?2, coalesce(max(sequence), 0) + 1, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?2, ?10
           FROM platform_migrations WHERE project_id = ?1
         RETURNING response",
    )
    .bind_refs(
        [
            D1Type::Text(project),
            D1Type::Text(&id),
            D1Type::Text(draft.status),
            D1Type::Text(draft.stage),
            D1Type::Text(&draft.source),
            D1Type::Text(&draft.destination),
            D1Type::Text(&draft.resource_id),
            D1Type::Text(&draft.parent_resource_id),
            D1Type::Text(&timestamp),
            D1Type::Text(&payload),
        ]
        .iter(),
    )?
    .first::<String>(Some("response"))
    .await?
    .map(|response| serde_json::from_str(&response))
    .transpose()?
    .ok_or_else(|| worker::Error::RustError("migration insert returned no row".to_owned()))
}

pub(super) async fn load(db: &D1Database, project: &str, id: &str) -> Result<Option<Value>> {
    db.prepare("SELECT response FROM platform_migrations WHERE project_id = ?1 AND id = ?2")
        .bind_refs([project, id].map(D1Type::Text).iter())?
        .first::<String>(Some("response"))
        .await?
        .map(|response| serde_json::from_str::<Value>(&response).map_err(worker::Error::from))
        .transpose()
}

pub(super) async fn update(db: &D1Database, project: &str, model: &Value) -> Result<()> {
    let id = model.get("$id").and_then(Value::as_str).unwrap_or_default();
    let status = model.get("status").and_then(Value::as_str).unwrap_or_default();
    let stage = model.get("stage").and_then(Value::as_str).unwrap_or_default();
    let source = model.get("source").and_then(Value::as_str).unwrap_or_default();
    let destination = model.get("destination").and_then(Value::as_str).unwrap_or_default();
    let resource = model.get("resourceId").and_then(Value::as_str).unwrap_or_default();
    let parent = model.get("parentResourceId").and_then(Value::as_str).unwrap_or_default();
    let updated = model.get("$updatedAt").and_then(Value::as_str).unwrap_or_default();
    let payload = serde_json::to_string(model)?;
    db.prepare(
        "UPDATE platform_migrations
            SET status = ?3, stage = ?4, source = ?5, destination = ?6, resource_id = ?7,
                parent_resource_id = ?8, updated_at = ?9, response = ?10
          WHERE project_id = ?1 AND id = ?2",
    )
    .bind_refs(
        [
            D1Type::Text(project),
            D1Type::Text(id),
            D1Type::Text(status),
            D1Type::Text(stage),
            D1Type::Text(source),
            D1Type::Text(destination),
            D1Type::Text(resource),
            D1Type::Text(parent),
            D1Type::Text(updated),
            D1Type::Text(&payload),
        ]
        .iter(),
    )?
    .run()
    .await?;
    Ok(())
}

pub(super) fn set(model: &mut Value, field: &str, value: Value) {
    if let Some(object) = model.as_object_mut() {
        object.insert(field.to_owned(), value);
    }
}

pub(super) async fn finish(
    db: &D1Database,
    project: &str,
    model: &mut Value,
    status: &str,
    counters: Value,
    data: Value,
    errors: Vec<String>,
) -> Result<()> {
    set(model, "status", json!(status));
    set(model, "stage", json!("finished"));
    set(model, "statusCounters", object(counters));
    set(model, "resourceData", object(data));
    set(model, "errors", json!(errors));
    set(model, "$updatedAt", json!(now()?));
    update(db, project, model).await
}

pub(super) async fn get(db: &D1Database, grant: &Grant, id: &str) -> Result<Response> {
    let Some(mut model) = load(db, &grant.project, id).await? else {
        return migration_missing();
    };
    grant.redact(&mut model);
    http::json_response(&model)
}

pub(super) async fn delete(db: &D1Database, grant: &Grant, id: &str) -> Result<Response> {
    let deleted = db
        .prepare("DELETE FROM platform_migrations WHERE project_id = ?1 AND id = ?2 RETURNING id")
        .bind_refs([grant.project.as_str(), id].map(D1Type::Text).iter())?
        .first::<String>(Some("id"))
        .await?;
    if deleted.is_none() {
        return migration_missing();
    }
    Ok(Response::empty()?.with_status(204))
}

pub(super) async fn retry(db: &D1Database, grant: &Grant, id: &str) -> Result<Response> {
    let Some(model) = load(db, &grant.project, id).await? else {
        return migration_missing();
    };
    let status = model.get("status").and_then(Value::as_str).unwrap_or_default().to_owned();
    let stalled = status == "processing"
        && model
            .get("$updatedAt")
            .and_then(Value::as_str)
            .and_then(updated_seconds)
            .is_some_and(|seconds| seconds > 3600);
    if status != "failed" && !stalled {
        return http::error(409, "migration_in_progress", "Migration not failed yet");
    }
    let source = model.get("source").and_then(Value::as_str).unwrap_or_default().to_owned();
    let destination = model.get("destination").and_then(Value::as_str).unwrap_or_default().to_owned();
    let parent = model.get("parentResourceType").and_then(Value::as_str).unwrap_or_default().to_owned();
    // Action::retryRequirements(): a file transfer needs the data scope of its
    // family; any other import needs the creation gate of every resource.
    let required = if destination == "JSON" || destination == "CSV" {
        vec![grant.data_read(parent.as_str())]
    } else if source == "JSON" || source == "CSV" {
        vec![grant.data_write(parent.as_str())]
    } else {
        let resources = model.get("resources").and_then(Value::as_array).cloned().unwrap_or_default();
        resource_scopes(&resources.iter().filter_map(Value::as_str).collect::<Vec<_>>())
    };
    if let Some(missing) = required.into_iter().find(|names| !grant.has_any(names)) {
        return http::error(
            401,
            "general_unauthorized_scope",
            &format!("API key missing scopes ({})", serde_json::to_string(missing)?),
        );
    }
    // The reference only enqueues: `Update.php` sets `status` on the document
    // it publishes and never writes it back, so a read keeps the failed state
    // until the worker picks the job up. The queue marker is therefore not the
    // visible status: `claim_until_ms = -1` asks `claim_next` to take the row,
    // which resets the run the way the reference worker starts it. `updated_at`
    // (the column, not the model's `$updatedAt`) keeps retention off the row.
    db.prepare(
        "UPDATE platform_migrations
            SET claim_token = NULL, claim_until_ms = -1, updated_at = ?3
          WHERE project_id = ?1 AND id = ?2",
    )
    .bind_refs([D1Type::Text(&grant.project), D1Type::Text(id), D1Type::Text(&now()?)].iter())?
    .run()
    .await?;
    Ok(Response::empty()?.with_status(204))
}

pub(super) struct Claim {
    pub project: String,
    pub id: String,
    pub token: String,
    pub model: Value,
    pub processed: u32,
    pub total: u32,
    pub attempts: u32,
}

impl Claim {
    pub(super) fn grant(&self) -> Grant {
        let options = self.model.get("options").cloned().unwrap_or_else(|| json!({}));
        let scopes = options
            .get("scopes")
            .and_then(Value::as_array)
            .map(|values| values.iter().filter_map(Value::as_str).map(str::to_owned).collect::<Vec<_>>());
        Grant {
            project: self.project.clone(),
            actor: options.get("actor").and_then(Value::as_str).unwrap_or_default().to_owned(),
            key: scopes.as_ref().map(|_| "worker".to_owned()),
            scopes: scopes.unwrap_or_default(),
        }
    }
}

pub(super) async fn claim_next(db: &D1Database) -> Result<Option<Claim>> {
    #[derive(Deserialize)]
    struct Row {
        project_id: String,
        id: String,
        claim_token: String,
        response: String,
        processed: u32,
        total: u32,
        attempts: u32,
    }
    let now_ms = Date::now().as_millis() as i64;
    let token = identifiers::mutation_token()?;
    let timestamp = now()?;
    let row = db
        .prepare(
            // A retried job (`claim_until_ms = -1`, see `retry`) starts over:
            // counters, resource data and errors are cleared as it is claimed.
            // SET expressions read the row before the update.
            "UPDATE platform_migrations
                SET claim_token = ?1, claim_until_ms = ?2, attempts = attempts + 1,
                    status = 'processing',
                    stage = CASE WHEN stage = 'init' OR claim_until_ms < 0 THEN 'processing' ELSE stage END,
                    processed = iif(claim_until_ms < 0, 0, processed),
                    total = iif(claim_until_ms < 0, 0, total),
                    response = iif(claim_until_ms < 0,
                        json_set(response, '$.status', 'pending', '$.stage', 'init',
                                 '$.statusCounters', json('{}'), '$.resourceData', json('{}'),
                                 '$.errors', json('[]'), '$.\"$updatedAt\"', ?3),
                        response),
                    updated_at = ?3
              WHERE rowid = (
                SELECT rowid FROM platform_migrations
                 WHERE status = 'pending' OR (status IN ('processing', 'failed') AND claim_until_ms < 0)
                    OR (status = 'processing' AND claim_until_ms <= ?4)
                 ORDER BY sequence LIMIT 1
              )
                AND (status = 'pending' OR (status IN ('processing', 'failed') AND claim_until_ms < 0)
                     OR (status = 'processing' AND claim_until_ms <= ?4))
              RETURNING project_id, id, claim_token, response, processed, total, attempts",
        )
        .bind_refs(
            [
                D1Type::Text(&token),
                D1Type::Real((now_ms + 120_000) as f64),
                D1Type::Text(&timestamp),
                D1Type::Real(now_ms as f64),
            ]
            .iter(),
        )?
        .first::<Row>(None)
        .await?;
    let Some(row) = row else { return Ok(None) };
    Ok(Some(Claim {
        project: row.project_id,
        id: row.id,
        token: row.claim_token,
        model: serde_json::from_str(&row.response)?,
        processed: row.processed,
        total: row.total,
        attempts: row.attempts,
    }))
}
pub(super) async fn save(
    db: &D1Database,
    project: &str,
    id: &str,
    token: &str,
    model: &mut Value,
    processed: u32,
    total: u32,
    status: &str,
    stage: &str,
) -> Result<bool> {
    set(model, "status", json!(status));
    set(model, "stage", json!(stage));
    set(model, "$updatedAt", json!(now()?));
    let payload = serde_json::to_string(model)?;
    let updated = db
        .prepare(
            "UPDATE platform_migrations
                SET status = ?4, stage = ?5, updated_at = ?6, response = ?7,
                    processed = ?8, total = ?9, claim_token = NULL, claim_until_ms = 0
              WHERE project_id = ?1 AND id = ?2 AND claim_token = ?3
              RETURNING id",
        )
        .bind_refs(
            [
                D1Type::Text(project),
                D1Type::Text(id),
                D1Type::Text(token),
                D1Type::Text(status),
                D1Type::Text(stage),
                D1Type::Text(model.get("$updatedAt").and_then(Value::as_str).unwrap_or_default()),
                D1Type::Text(&payload),
                D1Type::Real(processed as f64),
                D1Type::Real(total as f64),
            ]
            .iter(),
        )?
        .first::<String>(Some("id"))
        .await?;
    Ok(updated.is_some())
}

fn updated_seconds(value: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|date| (Date::now().as_millis() as i64 - date.timestamp_millis()) / 1000)
}

#[derive(Deserialize)]
struct Wire {
    method: String,
    #[serde(default)]
    attribute: String,
    #[serde(default)]
    values: Vec<Value>,
}

struct Plan {
    predicates: Vec<String>,
    values: Vec<String>,
    order: Vec<(String, bool)>,
    cursor: Option<(String, bool)>,
    limit: i32,
    offset: i32,
    include_total: bool,
    select: Vec<String>,
}

fn field(name: &str) -> Option<&'static str> {
    Some(match name {
        "$id" => "id",
        "$sequence" => "sequence",
        "$createdAt" => "created_at",
        "$updatedAt" => "updated_at",
        "status" => "json_extract(response, '$.status')",
        "stage" => "json_extract(response, '$.stage')",
        "source" => "json_extract(response, '$.source')",
        "destination" => "json_extract(response, '$.destination')",
        "resources" => "json_extract(response, '$.resources')",
        "resourceId" => "json_extract(response, '$.resourceId')",
        "resourceInternalId" => "json_extract(response, '$.resourceInternalId')",
        "resourceType" => "json_extract(response, '$.resourceType')",
        "parentResourceId" => "json_extract(response, '$.parentResourceId')",
        "parentResourceInternalId" => "json_extract(response, '$.parentResourceInternalId')",
        "parentResourceType" => "json_extract(response, '$.parentResourceType')",
        "destinationResourceId" => "json_extract(response, '$.destinationResourceId')",
        "destinationResourceInternalId" => "json_extract(response, '$.destinationResourceInternalId')",
        "destinationResourceType" => "json_extract(response, '$.destinationResourceType')",
        "statusCounters" => "json_extract(response, '$.statusCounters')",
        "resourceData" => "json_extract(response, '$.resourceData')",
        "errors" => "json_extract(response, '$.errors')",
        _ => return None,
    })
}

fn is_array(name: &str) -> bool {
    ARRAYS.contains(&name)
}

impl Plan {
    fn empty() -> Self {
        Self {
            predicates: Vec::new(),
            values: Vec::new(),
            order: Vec::new(),
            cursor: None,
            limit: 25,
            offset: 0,
            include_total: true,
            select: Vec::new(),
        }
    }

    fn bind_values(&mut self, values: &[Value]) -> std::result::Result<usize, ()> {
        if values.is_empty() || values.len() > 100 || self.values.len() + 2 >= 97 {
            return Err(());
        }
        let encoded = serde_json::to_string(values).map_err(|_| ())?;
        self.values.push(encoded);
        Ok(self.values.len() + 1)
    }

    fn compile(&mut self, query: Wire, depth: usize) -> std::result::Result<String, ()> {
        if depth > 12 {
            return Err(());
        }
        match query.method.as_str() {
            "and" | "or" => {
                if query.values.len() < 2 {
                    return Err(());
                }
                let connector = if query.method == "and" { " AND " } else { " OR " };
                let mut children = Vec::with_capacity(query.values.len());
                for value in query.values {
                    let nested: Wire = match value {
                        Value::String(encoded) => serde_json::from_str(&encoded).map_err(|_| ())?,
                        value => serde_json::from_value(value).map_err(|_| ())?,
                    };
                    children.push(self.compile(nested, depth + 1)?);
                }
                return Ok(format!("({})", children.join(connector)));
            }
            "search" | "notSearch" => {
                if query.attribute != "search" || query.values.len() != 1 {
                    return Err(());
                }
                let terms = query.values[0].as_str().ok_or(())?;
                if terms.chars().count() > 256 {
                    return Err(());
                }
                let index = self.bind_values(&[json!(terms)])?;
                let predicate = format!("instr(lower(response), lower(json_extract(?{index}, '$[0]'))) > 0");
                return Ok(if query.method == "notSearch" { format!("NOT ({predicate})") } else { predicate });
            }
            "limit" => {
                let [value] = query.values.as_slice() else { return Err(()) };
                let limit = value.as_i64().filter(|value| (1..=i64::from(MAX_LIMIT)).contains(value)).ok_or(())?;
                self.limit = i32::try_from(limit).map_err(|_| ())?;
                return Ok("1".to_owned());
            }
            "offset" => {
                let [value] = query.values.as_slice() else { return Err(()) };
                let offset = value.as_i64().filter(|value| *value >= 0).ok_or(())?;
                self.offset = i32::try_from(offset).map_err(|_| ())?;
                return Ok("1".to_owned());
            }
            "orderAsc" | "orderDesc" => {
                let name = if query.attribute.is_empty() { "$sequence" } else { query.attribute.as_str() };
                let column = field(name).ok_or(())?;
                if is_array(name) {
                    return Err(());
                }
                self.order.push((column.to_owned(), query.method == "orderDesc"));
                return Ok("1".to_owned());
            }
            "cursorAfter" | "cursorBefore" => {
                let [value] = query.values.as_slice() else { return Err(()) };
                let id = value.as_str().or_else(|| value.get("$id").and_then(Value::as_str)).ok_or(())?;
                if !crate::databases::valid_id(id) {
                    return Err(());
                }
                if self.cursor.is_none() {
                    self.cursor = Some((id.to_owned(), query.method == "cursorBefore"));
                }
                return Ok("1".to_owned());
            }
            "select" => {
                if query.values.is_empty() {
                    return Err(());
                }
                for value in &query.values {
                    let name = value.as_str().ok_or(())?;
                    if name == "*" {
                        self.select = vec!["*".to_owned()];
                        continue;
                    }
                    if !MODEL_FIELDS.contains(&name) {
                        return Err(());
                    }
                    self.select.push(name.to_owned());
                }
                return Ok("1".to_owned());
            }
            _ => (),
        }
        let column = field(&query.attribute).ok_or(())?;
        let array = is_array(&query.attribute);
        if array {
            if query.values.is_empty() {
                return Err(());
            }
            let index = self.bind_values(&query.values)?;
            let matched = format!(
                "SELECT 1 FROM json_each({column}) member JOIN json_each(?{index}) wanted
                   ON member.value = wanted.value"
            );
            return match query.method.as_str() {
                "contains" | "containsAny" => Ok(format!("EXISTS ({matched})")),
                "notContains" => Ok(format!("NOT EXISTS ({matched})")),
                "containsAll" => Ok(format!(
                    "NOT EXISTS (SELECT 1 FROM json_each(?{index}) wanted WHERE NOT EXISTS (
                        SELECT 1 FROM json_each({column}) member WHERE member.value = wanted.value))"
                )),
                _ => Err(()),
            };
        }
        let text_predicate = match query.method.as_str() {
            "startsWith" | "notStartsWith" => Some(format!("substr({column}, 1, length(needle.value)) = needle.value")),
            "endsWith" | "notEndsWith" => Some(format!(
                "length({column}) >= length(needle.value) AND substr({column}, length({column}) - length(needle.value) + 1) = needle.value"
            )),
            "contains" | "notContains" => Some(format!("instr({column}, needle.value) > 0")),
            _ => None,
        };
        if let Some(predicate) = text_predicate {
            if query.values.is_empty() || !query.values.iter().all(Value::is_string) {
                return Err(());
            }
            let index = self.bind_values(&query.values)?;
            let negation = if query.method.starts_with("not") { "NOT " } else { "" };
            return Ok(format!(
                "({column} IS NOT NULL AND {negation}EXISTS (
                    SELECT 1 FROM json_each(?{index}) AS needle WHERE {predicate}))"
            ));
        }
        let operator = match query.method.as_str() {
            "isNull" if query.values.is_empty() => return Ok(format!("{column} IS NULL")),
            "isNotNull" if query.values.is_empty() => return Ok(format!("{column} IS NOT NULL")),
            "equal" if !query.values.is_empty() => "IN",
            "notEqual" if !query.values.is_empty() => "NOT IN",
            "lessThan" if query.values.len() == 1 => "<",
            "lessThanEqual" if query.values.len() == 1 => "<=",
            "greaterThan" if query.values.len() == 1 => ">",
            "greaterThanEqual" if query.values.len() == 1 => ">=",
            "between" if query.values.len() == 2 => "BETWEEN",
            "notBetween" if query.values.len() == 2 => "NOT BETWEEN",
            _ => return Err(()),
        };
        let index = self.bind_values(&query.values)?;
        Ok(match operator {
            "IN" | "NOT IN" => format!("{column} {operator} (SELECT value FROM json_each(?{index}))"),
            "BETWEEN" | "NOT BETWEEN" => {
                format!("{column} {operator} json_extract(?{index}, '$[0]') AND json_extract(?{index}, '$[1]')")
            }
            _ => format!("{column} {operator} json_extract(?{index}, '$[0]')"),
        })
    }

    fn parse(request: &Request) -> Result<std::result::Result<Self, Response>> {
        let mut plan = Self::empty();
        let Ok(include_total) = query_bool(request, "total", true) else {
            return Ok(Err(query_invalid("Invalid `total` param.")?));
        };
        let Some(include_total) = include_total else {
            return Ok(Err(query_invalid("Invalid `total` param.")?));
        };
        plan.include_total = include_total;
        let queries = query_lists(request, "queries")?;
        if queries.len() > 100 {
            return Ok(Err(query_invalid("Maximum of 100 queries are allowed.")?));
        }
        for encoded in queries {
            if encoded.len() > 4096 {
                return Ok(Err(query_invalid("Query exceeds the maximum length.")?));
            }
            let wire = match serde_json::from_str::<Wire>(&encoded) {
                Ok(wire) => wire,
                Err(_) => return Ok(Err(query_invalid("Invalid query")?)),
            };
            let predicate = match plan.compile(wire, 0) {
                Ok(predicate) => predicate,
                Err(()) => return Ok(Err(query_invalid("Invalid query")?)),
            };
            if predicate != "1" {
                plan.predicates.push(predicate);
            }
        }
        let url = request.url()?;
        let search = url
            .query_pairs()
            .filter(|(key, _)| key == "search")
            .last()
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default();
        if !search.is_empty() {
            if search.chars().count() > 256 {
                return Ok(Err(query_invalid("Invalid `search` param.")?));
            }
            let index = match plan.bind_values(&[json!(search)]) {
                Ok(index) => index,
                Err(()) => return Ok(Err(query_invalid("Invalid `search` param.")?)),
            };
            plan.predicates.push(format!("instr(lower(response), lower(json_extract(?{index}, '$[0]'))) > 0"));
        }
        if plan.limit < 1 {
            plan.limit = 25;
        }
        if plan.order.is_empty() {
            plan.order.push(("sequence".to_owned(), false));
        }
        if !plan.order.iter().any(|(column, _)| column == "id") {
            let descending = plan.order.first().is_some_and(|(_, descending)| *descending);
            plan.order.push(("id".to_owned(), descending));
        }
        Ok(Ok(plan))
    }
}

pub(super) async fn list(request: &Request, db: &D1Database, grant: &Grant) -> Result<Response> {
    let plan = match Plan::parse(request)? {
        Ok(plan) => plan,
        Err(response) => return Ok(response),
    };
    let project = grant.project.as_str();
    let filters = plan.predicates.join(" AND ");
    let base_where = if filters.is_empty() { "1".to_owned() } else { filters.clone() };
    let mut where_clause = base_where.clone();
    let before = plan.cursor.as_ref().is_some_and(|(_, before)| *before);
    let mut cursor_sort = None;
    if let Some((id, _)) = &plan.cursor {
        let attributes = plan.order.iter().map(|(column, _)| column.as_str()).collect::<Vec<_>>().join(", ");
        let sort = db
            .prepare(format!(
                "SELECT json_array({attributes}) AS sort FROM platform_migrations WHERE project_id = ?1 AND id = ?2"
            ))
            .bind_refs([project, id].map(D1Type::Text).iter())?
            .first::<String>(Some("sort"))
            .await?;
        let Some(sort) = sort else {
            return http::error(
                400,
                "general_cursor_not_found",
                &format!("Migration '{id}' for the 'cursor' value not found."),
            );
        };
        let parsed: Vec<Value> = serde_json::from_str(&sort)?;
        if parsed.iter().any(Value::is_null) {
            return http::error(400, "database_query_order_null", "Cursor pagination requires non-null order values.");
        }
        let parameter = plan.values.len() + 2;
        let mut equal = Vec::new();
        let mut clauses = Vec::new();
        for (index, (column, descending)) in plan.order.iter().enumerate() {
            let anchor = format!("json_extract(?{parameter}, '$[{index}]')");
            let comparison = if *descending != before { "<" } else { ">" };
            let mut parts = equal.clone();
            parts.push(format!("{column} {comparison} {anchor}"));
            clauses.push(format!("({})", parts.join(" AND ")));
            equal.push(format!("{column} = {anchor}"));
        }
        where_clause.push_str(&format!(" AND ({})", clauses.join(" OR ")));
        cursor_sort = Some(sort);
    }
    let limit_parameter = plan.values.len() + if cursor_sort.is_some() { 3 } else { 2 };
    let offset_parameter = limit_parameter + 1;
    let mut page_values: Vec<D1Type> = vec![D1Type::Text(project)];
    for value in &plan.values {
        page_values.push(D1Type::Text(value));
    }
    if let Some(sort) = &cursor_sort {
        page_values.push(D1Type::Text(sort));
    }
    let limit = D1Type::Integer(plan.limit);
    let offset = D1Type::Integer(plan.offset);
    page_values.push(limit);
    page_values.push(offset);
    let order = plan
        .order
        .iter()
        .map(|(column, descending)| format!("{column} {}", if *descending { "DESC" } else { "ASC" }))
        .collect::<Vec<_>>()
        .join(", ");
    let page = db
        .prepare(format!(
            "SELECT response, sequence FROM platform_migrations
             WHERE project_id = ?1 AND {where_clause}
             ORDER BY {order} LIMIT ?{limit_parameter} OFFSET ?{offset_parameter}"
        ))
        .bind_refs(page_values.iter())?
        .all()
        .await?
        .results::<Stored>()?;
    let total = if plan.include_total {
        let mut count_values: Vec<D1Type> = vec![D1Type::Text(project)];
        for value in &plan.values {
            count_values.push(D1Type::Text(value));
        }
        db.prepare(format!(
            "SELECT count(*) AS total FROM (
               SELECT 1 FROM platform_migrations WHERE project_id = ?1 AND {base_where} LIMIT 5000
             )"
        ))
        .bind_refs(count_values.iter())?
        .first::<u32>(Some("total"))
        .await?
        .unwrap_or(0)
    } else {
        0
    };
    let mut documents = page
        .into_iter()
        .map(|row| {
            let mut model: Map<String, Value> = serde_json::from_str(&row.response)?;
            if !(plan.select.iter().any(|name| name == "*") || plan.select.is_empty()) {
                let sequence = row.sequence.to_string();
                let select = &plan.select;
                model.retain(|name, _| {
                    matches!(name.as_str(), "$id" | "$createdAt" | "$updatedAt")
                        || select.iter().any(|selected| selected == name)
                });
                if select.iter().any(|name| name == "$sequence") {
                    model.insert("$sequence".to_owned(), json!(sequence));
                }
            }
            Ok(Value::Object(model))
        })
        .collect::<Result<Vec<_>>>()?;
    if before {
        documents.reverse();
    }
    for document in &mut documents {
        grant.redact(document);
    }
    http::json_response(&json!({"total": total, "migrations": documents}))
}

#[derive(Deserialize)]
struct Stored {
    response: String,
    sequence: i64,
}

pub(super) fn provider_error(model: &mut Value) -> Vec<String> {
    let error = json!({
        "code": 400,
        "message": PROVIDER_UNAVAILABLE,
        "resourceName": "",
        "resourceGroup": "",
        "resourceId": null
    });
    set(model, "errors", json!([error.to_string()]));
    set(model, "statusCounters", json!({}));
    set(model, "resourceData", json!({}));
    vec![error.to_string()]
}

pub(super) fn resource_missing(kind: &str, id: &str) -> Result<Response> {
    match kind {
        "database" => http::error(
            404,
            "database_not_found",
            &format!("Database with the requested ID '{id}' could not be found."),
        ),
        "collection" => http::error(
            404,
            "collection_not_found",
            &format!("Collection with the requested ID '{id}' could not be found."),
        ),
        "bucket" => {
            http::error(404, "storage_bucket_not_found", "Storage bucket with the requested ID could not be found.")
        }
        _ => http::error(404, "storage_file_not_found", "The requested file could not be found."),
    }
}

/// `Action::SCOPES` of the reference migrations module.
const RESOURCE_SCOPES: &[(&str, &[&str])] = &[
    ("user", &["users.write"]),
    ("hash", &["users.write"]),
    ("team", &["teams.write"]),
    ("membership", &["teams.write"]),
    ("policies", &["policies.write", "project.policies.write"]),
    ("oauth2-provider", &["project.oauth2.write"]),
    ("platform", &["platforms.write"]),
    ("api-key", &["keys.write"]),
    ("webhook", &["webhooks.write"]),
    ("project-email-template", &["templates.write"]),
    ("bucket", &["buckets.write"]),
    ("file", &["files.write"]),
    ("function", &["functions.write"]),
    ("environment-variable", &["functions.write"]),
    ("deployment", &["functions.write"]),
    ("site", &["sites.write"]),
    ("site-variable", &["sites.write"]),
    ("site-deployment", &["sites.write"]),
    ("rule", &["rules.write"]),
    ("provider", &["providers.write"]),
    ("topic", &["topics.write"]),
    ("subscriber", &["subscribers.write"]),
    ("message", &["messages.write"]),
];

const TABLE_WRITE: &[&str] = &["tables.write", "collections.write"];
const COLUMN_WRITE: &[&str] = &["tables.write", "collections.write", "columns.write", "attributes.write"];
const INDEX_WRITE: &[&str] = &["tables.write", "collections.write", "indexes.write"];
const ROW_WRITE: &[&str] = &["rows.write", "documents.write"];

/// `Action::DATABASE_SCOPES`, one write gate per resource and database family.
const DATABASE_SCOPES: &[(&str, &[(&str, &[&str])])] = &[
    (
        "database",
        &[
            ("database", &["databases.write"]),
            ("legacy", &["databases.write"]),
            ("tablesdb", &["databases.write"]),
            ("table", TABLE_WRITE),
            ("collection", TABLE_WRITE),
            ("column", COLUMN_WRITE),
            ("attribute", COLUMN_WRITE),
            ("index", INDEX_WRITE),
            ("row", ROW_WRITE),
            ("document", ROW_WRITE),
        ],
    ),
    (
        "documentsdb",
        &[
            ("documentsdb", &["documentsdb.write"]),
            ("collection", &["documentsdb.collections.write"]),
            ("attribute", &["documentsdb.collections.write"]),
            ("index", &["documentsdb.indexes.write"]),
            ("document", &["documentsdb.documents.write"]),
        ],
    ),
    (
        "vectorsdb",
        &[
            ("vectorsdb", &["vectorsdb.write"]),
            ("collection", &["vectorsdb.collections.write"]),
            ("attribute", &["vectorsdb.collections.write"]),
            ("index", &["vectorsdb.indexes.write"]),
            ("document", &["vectorsdb.documents.write"]),
        ],
    ),
];

/// `Action::authorize()`'s required scope groups for imported resources: a
/// shared database resource name needs the gate of every family imported, or
/// of every family when the import names none; an unknown name needs
/// `project.write`.
fn resource_scopes(resources: &[&str]) -> Vec<&'static [&'static str]> {
    let imported: Vec<_> = DATABASE_SCOPES.iter().filter(|(family, _)| resources.contains(family)).collect();
    let families = if imported.is_empty() { DATABASE_SCOPES.iter().collect() } else { imported };
    let column = |families: &[&(&str, &'static [(&str, &'static [&'static str])])], resource: &str| {
        families
            .iter()
            .filter_map(|(_, gates)| gates.iter().find(|(name, _)| *name == resource).map(|(_, scopes)| *scopes))
            .collect::<Vec<_>>()
    };
    let mut required = Vec::new();
    for resource in resources {
        if let Some((_, scopes)) = RESOURCE_SCOPES.iter().find(|(name, _)| name == resource) {
            required.push(*scopes);
            continue;
        }
        let mut database = column(&families, resource);
        if database.is_empty() {
            database = column(&DATABASE_SCOPES.iter().collect::<Vec<_>>(), resource);
        }
        if database.is_empty() {
            required.push(&["project.write"][..]);
        } else {
            required.extend(database);
        }
    }
    required
}

#[cfg(test)]
mod retry_scope_tests {
    use super::resource_scopes;

    #[test]
    fn a_database_import_needs_the_database_gate() {
        assert_eq!(resource_scopes(&["database"]), [&["databases.write"][..]]);
    }

    #[test]
    fn a_shared_name_needs_every_imported_family() {
        assert_eq!(
            resource_scopes(&["documentsdb", "collection"]),
            [&["documentsdb.write"][..], &["documentsdb.collections.write"][..]]
        );
        assert_eq!(
            resource_scopes(&["collection"]),
            [
                &["tables.write", "collections.write"][..],
                &["documentsdb.collections.write"][..],
                &["vectorsdb.collections.write"][..]
            ]
        );
    }

    #[test]
    fn known_and_unknown_resources() {
        assert_eq!(resource_scopes(&["user", "smtp"]), [&["users.write"][..], &["project.write"][..]]);
    }
}
