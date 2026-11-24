use serde_json::{Map, Value};
use worker::{
    Date, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{
    access::Denial,
    account::{input_named_fields, invalid_parameter, iso},
    catalog_page,
    collections::decode_id,
    database_queries::Catalog,
    http, permissions,
};

use super::{Grant, Route, create_id, json_response, page, topic_missing};

const FIELDS: &[&str] = &["topicId", "name", "description", "subscribe[]", "qos", "expiry"];
const MODEL: &str = "SELECT response FROM platform_messaging_topic_models WHERE project_id=?1 AND id=?6";

pub(super) async fn respond(
    route: Route<'_>,
    request: &mut Request,
    db: &D1Database,
    grant: &Grant,
) -> Result<Response> {
    let gate = grant.gate();
    if matches!(route, Route::Topics) {
        let source = format!(
            "SELECT id AS cursor_key,topic_rowid,sequence,response,1 AS eligible
            FROM platform_messaging_topic_models WHERE project_id=?1 AND ({gate})"
        );
        return page(
            catalog_page::read_bound(request, db, Catalog::Topics, &source, &grant.bindings(), "Topic").await?,
            "topics",
        );
    }
    let insert = matches!(route, Route::CreateTopic);
    let input = if matches!(route, Route::CreateTopic | Route::UpdateTopic(_)) {
        match input_named_fields(request, FIELDS, 16_384).await? {
            Ok(fields) => fields,
            Err(response) => return Ok(response),
        }
    } else {
        Map::new()
    };
    let id = if insert {
        let Some(id) = create_id(&input, "topicId")? else {
            return invalid_parameter("topicId", "Value must be a valid UID");
        };
        id
    } else {
        let raw = match route {
            Route::Topic(id) | Route::UpdateTopic(id) | Route::DeleteTopic(id) => id,
            _ => unreachable!("only topic routes reach the topic handler"),
        };
        let Some(id) = decode_id(raw) else { return invalid_parameter("topicId", "Value must be a valid UID") };
        id.into_owned()
    };
    if matches!(route, Route::Topic(_)) {
        let Some(model) = db
            .prepare(format!(
                "SELECT response FROM platform_messaging_topic_models WHERE project_id=?1 AND id=?4 AND ({gate})"
            ))
            .bind_refs(grant.bindings().iter().chain([&D1Type::Text(&id)]))?
            .first::<String>(Some("response"))
            .await?
        else {
            return topic_missing();
        };
        return json_response(&serde_json::from_str(&model)?, 200);
    }
    let stamp = iso(Date::now().as_millis() as i64)?;
    let resource = format!("topic/{id}");
    if matches!(route, Route::DeleteTopic(_)) {
        let change = db
            .prepare(format!(
                "DELETE FROM platform_messaging_topics WHERE project_id=?1 AND id=?4 AND ({gate}) RETURNING id"
            ))
            .bind_refs(grant.bindings().iter().chain([&D1Type::Text(&id)]))?;
        let audit = grant.audit(
            db,
            &format!("topics.{id}.delete"),
            "topic.delete",
            &resource,
            "json_object('$id',?6)",
            &id,
            &stamp,
        )?;
        let result = db.batch(vec![change, audit]).await?;
        if result[0].results::<Value>()?.is_empty() {
            return if grant.current(db).await? { topic_missing() } else { Denial::Unauthorized.response() };
        }
        return Ok(Response::empty()?.with_status(204));
    }

    let fields = match validate(&input, insert) {
        Ok(fields) => Value::Object(fields).to_string(),
        Err((field, message)) => return invalid_parameter(field, message),
    };
    let change = if insert {
        format!(
            "INSERT INTO platform_messaging_topics(project_id,id,name,description,subscribe,qos,expiry,created_at,updated_at)
             SELECT ?1,?4,json_extract(?5,'$.name'),coalesce(json_extract(?5,'$.description'),''),
                    coalesce(json_extract(?5,'$.subscribe'),'[\"users\"]'),json_extract(?5,'$.qos'),json_extract(?5,'$.expiry'),?6,?6
             WHERE ({gate}) ON CONFLICT(project_id,id) DO NOTHING RETURNING id"
        )
    } else {
        format!(
            "UPDATE platform_messaging_topics SET
             name=coalesce(json_extract(?5,'$.name'),name),
             description=coalesce(json_extract(?5,'$.description'),description),
             subscribe=coalesce(json_extract(?5,'$.subscribe'),subscribe),
             qos=CASE WHEN json_type(?5,'$.qos') IS NOT NULL THEN json_extract(?5,'$.qos') ELSE qos END,
             expiry=CASE WHEN json_type(?5,'$.expiry') IS NOT NULL THEN json_extract(?5,'$.expiry') ELSE expiry END,
             updated_at=?6
             WHERE project_id=?1 AND id=?4 AND ({gate}) RETURNING id"
        )
    };
    let change = db
        .prepare(change)
        .bind_refs(grant.bindings().iter().chain([&id, &fields, &stamp].map(|value| D1Type::Text(value)).iter()))?;
    let action = if insert { "create" } else { "update" };
    let audit =
        grant.audit(db, &format!("topics.{id}.{action}"), &format!("topic.{action}"), &resource, MODEL, &id, &stamp)?;
    let read = db
        .prepare("SELECT response FROM platform_messaging_topic_models WHERE project_id=?1 AND id=?2")
        .bind_refs([D1Type::Text(&grant.project), D1Type::Text(&id)].iter())?;
    let rows = db.batch(vec![change, audit, read]).await?;
    if rows[0].results::<Value>()?.is_empty() {
        if !grant.current(db).await? {
            return Denial::Unauthorized.response();
        }
        return if insert {
            http::error(409, "topic_already_exists", "Topic with the request ID already exists.")
        } else {
            topic_missing()
        };
    }
    let stored = rows[2]
        .results::<super::Stored>()?
        .into_iter()
        .next()
        .ok_or_else(|| worker::Error::RustError("missing topic after write".into()))?;
    json_response(&serde_json::from_str(&stored.response)?, if insert { 201 } else { 200 })
}

/// Topic subscribe roles use the database role grammar, except that a label is
/// validated with `Label` (up to 63 alphanumeric characters) rather than `Key`.
fn valid_role(role: &str) -> bool {
    match role.strip_prefix("label:") {
        Some(label) => {
            !label.contains('/')
                && !label.is_empty()
                && label.len() <= 63
                && label.bytes().all(|byte| byte.is_ascii_alphanumeric())
        }
        None => permissions::valid_role(role),
    }
}

fn validate(
    values: &Map<String, Value>,
    create: bool,
) -> std::result::Result<Map<String, Value>, (&'static str, &'static str)> {
    let mut fields = Map::new();
    for (name, min, max, message) in [
        ("name", 1, 128, "Value must be a string between 1 and 128 chars"),
        ("description", 0, 1024, "Value must be a string no longer than 1024 chars"),
    ] {
        match values.get(name) {
            Some(value) if !value.is_null() => {
                if !value.as_str().is_some_and(|text| (min..=max).contains(&text.chars().count())) {
                    return Err((name, message));
                }
                fields.insert(name.into(), value.clone());
            }
            // `name` is required on create, and `description` is only nullable on
            // update; an explicit null is not an omitted optional field.
            Some(_) if create => return Err((name, message)),
            None if create && name == "name" => return Err((name, message)),
            _ => (),
        }
    }
    match values.get("subscribe") {
        None => (),
        Some(Value::Null) if create => return Err(("subscribe", "Value must be a valid array of roles")),
        Some(roles) if !roles.is_null() => {
            if !roles.as_array().is_some_and(|roles| {
                roles.len() <= 100 && roles.iter().all(|role| role.as_str().is_some_and(valid_role))
            }) {
                return Err(("subscribe", "Value must be a valid array of roles"));
            }
            fields.insert("subscribe".into(), roles.clone());
        }
        Some(_) => (),
    }
    for (name, max, message) in [
        ("qos", 1, "Value must be an integer between 0 and 1"),
        ("expiry", 604800, "Value must be an integer between 0 and 604800"),
    ] {
        if let Some(value) = values.get(name) {
            if value.is_null() {
                fields.insert(name.into(), Value::Null);
            } else {
                let number = value.as_i64().or_else(|| value.as_str()?.parse().ok());
                let Some(number) = number.filter(|value| (0..=max).contains(value)) else {
                    return Err((name, message));
                };
                fields.insert(name.into(), number.into());
            }
        }
    }
    Ok(fields)
}
