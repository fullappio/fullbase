use serde::Deserialize;
use serde_json::{Value, json};
use worker::{
    Date, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{owned, require_writer};
use crate::{
    account::{input_named_fields, iso},
    collections::decode_id,
    http, identifiers,
    project::{compute::cron::Cron, private_json},
    session::SessionUser,
};

#[derive(Clone, Copy)]
pub(crate) enum Route<'a> {
    List,
    Create,
    Get(&'a str),
}

const RESOURCE_TYPES: &[&str] = &["function", "execution", "message"];

pub(super) async fn respond(
    request: &mut Request,
    db: &D1Database,
    user: &SessionUser,
    raw: &str,
    action: Route<'_>,
) -> Result<Response> {
    let project = match owned(db, raw).await? {
        Ok(project) => project,
        Err(response) => return Ok(response),
    };
    if let Err(response) = require_writer(db, user, &project.team).await? {
        return Ok(response);
    }
    match action {
        Route::List => list(request, db, &project.project.id).await,
        Route::Create => create(request, db, &project.project, &user.user_id).await,
        Route::Get(raw) => get(db, &project.project.id, raw).await,
    }
}

async fn list(request: &Request, db: &D1Database, project: &str) -> Result<Response> {
    let page = match Page::parse(request) {
        Ok(page) => page,
        Err(_) => return http::error(400, "general_query_invalid", "Invalid query"),
    };
    let source = "FROM platform_schedules WHERE project_id=?1";
    let total: u32 = if page.include_total {
        db.prepare(format!("SELECT count(*) AS total {source}"))
            .bind_refs([&D1Type::Text(project)])?
            .first::<u32>(Some("total"))
            .await?
            .unwrap_or(0)
    } else {
        0
    };
    let rows = db
        .prepare(format!(
            "SELECT response FROM (
               SELECT json_object('$id',id,'$createdAt',created_at,'$updatedAt',updated_at,
                 'resourceType',resource_type,'resourceId',resource_id,'resourceUpdatedAt',resource_updated_at,
                 'projectId',project_id,'schedule',schedule,'interval',interval_minutes,
                 'data',coalesce(json(data),json('{{}}')),'active',json(iif(active=1,'true','false')),'region',region
               ) AS response,created_at,rowid FROM platform_schedules WHERE project_id=?1
             ) ORDER BY created_at {},rowid {} LIMIT ?2 OFFSET ?3",
            if page.ascending { "ASC" } else { "DESC" },
            if page.ascending { "ASC" } else { "DESC" }
        ))
        .bind_refs([&D1Type::Text(project), &D1Type::Integer(page.limit as i32), &D1Type::Integer(page.offset as i32)])?
        .all()
        .await?
        .results::<Stored>()?;
    let documents = rows.into_iter().map(|row| view(&row.response)).collect::<Result<Vec<_>>>()?;
    private_json(&json!({"total": total, "schedules": documents}))
}

async fn get(db: &D1Database, project: &str, raw: &str) -> Result<Response> {
    let Some(id) = decode_id(raw) else {
        return http::error(404, "schedule_not_found", "Schedule with the requested ID could not be found.");
    };
    let row = db
        .prepare(
            "SELECT json_object('$id',id,'$createdAt',created_at,'$updatedAt',updated_at,
               'resourceType',resource_type,'resourceId',resource_id,'resourceUpdatedAt',resource_updated_at,
               'projectId',project_id,'schedule',schedule,'interval',interval_minutes,
               'data',coalesce(json(data),json('{}')),'active',json(iif(active=1,'true','false')),'region',region
             ) AS response FROM platform_schedules
             WHERE id=?1 AND project_id=?2
               AND (project_sequence='' OR project_sequence=(SELECT CAST(json_extract(project_metadata,'$.sourceSequence') AS TEXT)
                    FROM platform_projects WHERE id=?2))",
        )
        .bind_refs([&D1Type::Text(id.as_ref()), &D1Type::Text(project)])?
        .first::<String>(Some("response"))
        .await?;
    match row {
        Some(row) => private_json(&view(&row)?),
        None => http::error(404, "schedule_not_found", "Schedule with the requested ID could not be found."),
    }
}

async fn create(
    request: &mut Request,
    db: &D1Database,
    project: &crate::project::Project,
    actor: &str,
) -> Result<Response> {
    let input = match input_named_fields(
        request,
        &["resourceType", "resourceId", "schedule", "active", "data", "interval"],
        10 * 1024 * 1024,
    )
    .await?
    {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    let resource_type = input.get("resourceType").and_then(Value::as_str).unwrap_or_default();
    if !RESOURCE_TYPES.contains(&resource_type) {
        return http::error(
            400,
            "general_argument_invalid",
            &format!("Value must be one of ({})", RESOURCE_TYPES.join(", ")),
        );
    }
    let Some(resource_id) = input.get("resourceId").and_then(Value::as_str).filter(|id| !id.is_empty()) else {
        return http::error(400, "general_argument_invalid", "Param \"resourceId\" is not optional.");
    };
    let schedule = input.get("schedule").and_then(Value::as_str).unwrap_or_default();
    let interval = match input.get("interval") {
        None => 0,
        Some(value) => match value.as_i64().or_else(|| value.as_str().and_then(|value| value.parse().ok())) {
            Some(interval) if (0..=i64::from(i32::MAX)).contains(&interval) => interval,
            _ => {
                return http::error(
                    400,
                    "general_argument_invalid",
                    "Value must be a valid range between 0 and 2,147,483,647",
                );
            }
        },
    };
    let active = match input.get("active") {
        None => false,
        Some(Value::Bool(active)) => *active,
        Some(_) => return http::error(400, "general_argument_invalid", "Value must be a valid boolean"),
    };
    if interval != 0 && resource_type != "function" {
        return http::error(400, "general_argument_invalid", "Only function schedules support \"interval\".");
    }
    if schedule.is_empty() == (interval == 0) {
        return http::error(400, "general_argument_invalid", "Set either \"schedule\" or \"interval\".");
    }
    if !schedule.is_empty() && Cron::parse(schedule).is_none() {
        return http::error(400, "general_argument_invalid", "Value must be a valid cron expression");
    }
    let data = match input.get("data") {
        None | Some(Value::Null) => None,
        Some(Value::String(encoded)) => match serde_json::from_str::<Value>(encoded) {
            Ok(value) => Some(value.to_string()),
            Err(_) => return http::error(400, "general_argument_invalid", "Value must be a valid JSON object"),
        },
        Some(value @ (Value::Object(_) | Value::Array(_))) => Some(value.to_string()),
        Some(_) => {
            return http::error(400, "general_argument_invalid", "Value must be a valid JSON object");
        }
    };
    let resource_sequence = match find_resource(db, &project.id, resource_type, resource_id).await? {
        Some(sequence) => sequence,
        None => {
            let (kind, message) = match resource_type {
                "execution" => ("execution_not_found", "Resource not found"),
                "message" => ("message_not_found", "Resource not found"),
                _ => ("function_not_found", "Resource not found"),
            };
            return http::error(404, kind, message);
        }
    };
    let id = identifiers::unique()?;
    let stamp = iso(Date::now().as_millis() as i64)?;
    let region =
        serde_json::from_str::<Value>(&project.project_metadata)?["region"].as_str().unwrap_or("default").to_owned();
    let sequence = serde_json::from_str::<Value>(&project.project_metadata)?["sourceSequence"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let insert = db
        .prepare(
            "INSERT INTO platform_schedules(id,project_id,project_sequence,resource_type,resource_id,
               resource_sequence,resource_updated_at,schedule,interval_minutes,active,data,region,created_at,updated_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?7,?7)
             RETURNING json_object('$id',id,'$createdAt',created_at,'$updatedAt',updated_at,
               'resourceType',resource_type,'resourceId',resource_id,'resourceUpdatedAt',resource_updated_at,
               'projectId',project_id,'schedule',schedule,'interval',interval_minutes,
               'data',coalesce(json(data),json('{}')),'active',json(iif(active=1,'true','false')),'region',region) AS response",
        )
        .bind_refs(
            [
                D1Type::Text(&id),
                D1Type::Text(&project.id),
                D1Type::Text(&sequence),
                D1Type::Text(resource_type),
                D1Type::Text(resource_id),
                D1Type::Text(&resource_sequence),
                D1Type::Text(&stamp),
                D1Type::Text(schedule),
                D1Type::Integer(interval as i32),
                D1Type::Integer(i32::from(active)),
                data.as_deref().map_or(D1Type::Null, D1Type::Text),
                D1Type::Text(&region),
            ]
            .iter(),
        )?;
    let payload = json!({"$id": id, "resourceType": resource_type, "resourceId": resource_id}).to_string();
    let event = format!("schedules.{id}.create");
    let resource = format!("schedule/{id}");
    let outbox = db
        .prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT ?1,?2,?3,'schedule.create',?4,?5,?6 WHERE changes()=1",
        )
        .bind_refs([project.id.as_str(), actor, &event, &resource, &payload, &stamp].map(D1Type::Text).iter())?;
    let results = db.batch(vec![insert, outbox]).await?;
    let row = results[0].results::<Stored>()?.into_iter().next();
    match row {
        Some(row) => Ok(private_json(&view(&row.response)?)?.with_status(201)),
        None => http::error(409, "document_already_exists", "Document with the requested ID already exists."),
    }
}

async fn find_resource(db: &D1Database, project: &str, kind: &str, id: &str) -> Result<Option<String>> {
    match kind {
        "function" => db
            .prepare(
                "SELECT CAST(source_sequence AS TEXT) AS sequence FROM platform_compute_resources
                 WHERE (project_id,kind,id)=(?1,'function',?2)",
            )
            .bind_refs([&D1Type::Text(project), &D1Type::Text(id)])?
            .first::<String>(Some("sequence"))
            .await,
        "execution" => db
            .prepare("SELECT CAST(sequence AS TEXT) AS sequence FROM platform_function_executions WHERE (project_id,id)=(?1,?2)")
            .bind_refs([&D1Type::Text(project), &D1Type::Text(id)])?
            .first::<String>(Some("sequence"))
            .await,
        "message" => db
            .prepare(
                "SELECT CAST(coalesce(sequence,0) AS TEXT) AS sequence FROM platform_messaging_messages WHERE (project_id,id)=(?1,?2)",
            )
            .bind_refs([&D1Type::Text(project), &D1Type::Text(id)])?
            .first::<String>(Some("sequence"))
            .await,
        _ => Ok(None),
    }
}

fn view(response: &str) -> Result<Value> {
    let mut value: Value = serde_json::from_str(response)?;
    if value["data"].is_null() {
        value["data"] = json!({});
    }
    Ok(value)
}

#[derive(Deserialize)]
struct Stored {
    response: String,
}

struct Page {
    limit: usize,
    offset: usize,
    include_total: bool,
    ascending: bool,
}

impl Page {
    fn parse(request: &Request) -> std::result::Result<Self, ()> {
        let url = request.url().map_err(|_| ())?;
        let mut page = Self { limit: 25, offset: 0, include_total: true, ascending: false };
        let mut queries = 0;
        for (key, value) in url.query_pairs() {
            match key.as_ref() {
                "total" => {
                    page.include_total = match value.as_ref() {
                        "true" | "1" => true,
                        "false" | "0" => false,
                        _ => return Err(()),
                    };
                }
                name if name == "queries" || (name.starts_with("queries[") && name.ends_with(']')) => {
                    queries += 1;
                    if queries > 100 || value.len() > 4096 {
                        return Err(());
                    }
                    let query: Wire = serde_json::from_str(&value).map_err(|_| ())?;
                    match query.method.as_str() {
                        "limit" => page.limit = query.integer(1)?,
                        "offset" => page.offset = query.integer(0)?,
                        "orderAsc" if query.attribute.as_deref() == Some("$createdAt") => page.ascending = true,
                        "orderDesc" if query.attribute.as_deref() == Some("$createdAt") => page.ascending = false,
                        _ => return Err(()),
                    }
                }
                _ => (),
            }
        }
        Ok(page)
    }
}

#[derive(Deserialize)]
struct Wire {
    method: String,
    #[serde(default)]
    values: Vec<Value>,
    #[serde(default)]
    attribute: Option<String>,
}

impl Wire {
    fn integer(&self, default: i64) -> std::result::Result<usize, ()> {
        match self.values.first() {
            None => usize::try_from(default).map_err(|_| ()),
            Some(value) => {
                let value = value.as_i64().or_else(|| value.as_str().and_then(|value| value.parse().ok())).ok_or(())?;
                usize::try_from(value).map_err(|_| ())
            }
        }
    }
}
