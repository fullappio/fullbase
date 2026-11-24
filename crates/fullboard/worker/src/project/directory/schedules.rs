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
    project::list_query::{Field, Plan, bind_values, field},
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

const MODEL: &str = "json_object('$id',id,'$createdAt',created_at,'$updatedAt',updated_at,
    'resourceType',resource_type,'resourceId',resource_id,'resourceUpdatedAt',resource_updated_at,
    'projectId',project_id,'schedule',schedule,'interval',interval_minutes,
    'data',coalesce(json(data),json('{}')),'active',json(iif(active=1,'true','false')),'region',region)";

const FIELDS: &[Field] = &[
    field("resourceType", "resource_type", false),
    field("resourceId", "resource_id", false),
    field("projectId", "project_id", false),
    field("schedule", "schedule", false),
    field("active", "active", true),
    field("region", "region", false),
    field("$id", "id", false),
    field("$createdAt", "created_at", false),
    field("$updatedAt", "updated_at", false),
    field("$sequence", "rowid", true),
];

async fn list(request: &Request, db: &D1Database, project: &str) -> Result<Response> {
    let plan = match Plan::parse(request, FIELDS, 25) {
        Ok(plan) => plan,
        Err(_) => return http::error(400, "general_query_invalid", "Invalid query"),
    };
    let (filter, mut values) = plan.filter_sql();
    let count_args: Vec<D1Type> = std::iter::once(D1Type::Text(project)).chain(bind_values(&values)).collect();
    let count = db
        .prepare(format!(
            "SELECT count(*) AS total FROM (
               SELECT 1 FROM platform_schedules WHERE project_id=?1 {filter} LIMIT 5000
             )"
        ))
        .bind_refs(count_args.iter())?
        .first::<u32>(Some("total"))
        .await?
        .unwrap_or(0);
    let total = if plan.include_total { count.min(5000) } else { 0 };
    let order = plan.order_sql(&[("rowid", true)], "rowid");
    let (cursor_sql, cursor_field, cursor_integer) = match plan.cursor() {
        Some((id, after)) => {
            let (field, integer) = plan.order.first().map_or(("rowid", true), |(field, _)| {
                (*field, *field == "rowid" || *field == "height" || *field == "active")
            });
            let row = db
                .prepare(format!(
                    "SELECT rowid AS seq, {field} AS value FROM platform_schedules
                     WHERE project_id=?1 AND id=?2"
                ))
                .bind_refs([D1Type::Text(project), D1Type::Text(id)].iter())?
                .first::<CursorRow>(None)
                .await?;
            let Some(row) = row else {
                return http::error(
                    400,
                    "general_cursor_not_found",
                    &format!("Schedule '{id}' for the 'cursor' value not found."),
                );
            };
            if row.value.is_null() {
                return http::error(
                    400,
                    "database_query_order_null",
                    "Cursor pagination requires non-null order values.",
                );
            }
            let (sql, cursor_values) =
                plan.cursor_condition(field, integer, row.seq, &row.value, after, "rowid").expect("cursor condition");
            values.extend(cursor_values);
            (format!(" AND {sql}"), field, integer)
        }
        None => (String::new(), "rowid", true),
    };
    let _ = (cursor_field, cursor_integer);
    let mut args: Vec<D1Type> = [D1Type::Text(project)].into_iter().collect();
    args.extend(bind_values(&values));
    args.push(D1Type::Integer(plan.limit as i32));
    args.push(D1Type::Integer(plan.offset as i32));
    let rows = db
        .prepare(format!(
            "SELECT {MODEL} AS response FROM platform_schedules
             WHERE project_id=?1 {filter} {cursor_sql}
             ORDER BY {order} LIMIT ?{} OFFSET ?{}",
            args.len() - 1,
            args.len()
        ))
        .bind_refs(args.iter())?
        .all()
        .await?
        .results::<Stored>()?;
    let documents = rows.into_iter().map(|row| view(&row.response)).collect::<Result<Vec<_>>>()?;
    private_json(&json!({"total": total, "schedules": documents}))
}

#[derive(Deserialize)]
struct CursorRow {
    seq: i64,
    value: Value,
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
