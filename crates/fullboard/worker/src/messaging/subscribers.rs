use serde_json::Value;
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
    databases::valid_id,
    http, permissions, session,
};

use super::{Grant, Route, Stored, create_id, json_response, page, topic_missing};

// This is evaluated in the same D1 transaction as the membership creation.
const TOPIC_ROLES: &str = r#"(?7='' OR EXISTS (
    SELECT 1 FROM platform_users caller, json_each(topic.subscribe) role
    WHERE (caller.project_id,caller.id)=(?1,?7) AND (
      role.value IN ('any','users','user:'||caller.id,
        'users/' || CASE
             WHEN json_extract(caller.account_profile,'$.emailVerification')=1
               OR json_extract(caller.account_profile,'$.phoneVerification')=1 THEN 'verified' ELSE 'unverified' END,
        'user:' || caller.id || '/' || CASE
             WHEN json_extract(caller.account_profile,'$.emailVerification')=1
               OR json_extract(caller.account_profile,'$.phoneVerification')=1 THEN 'verified' ELSE 'unverified' END
      )
      OR EXISTS (SELECT 1 FROM json_each(caller.account_profile,'$.labels') label
                   WHERE role.value='label:' || label.value)
      OR EXISTS (SELECT 1 FROM platform_team_role_grants g
                   WHERE (g.project_id,g.user_id,g.role)=(?1,?7,role.value))
    )
))"#;

const TARGETS: &str = "FROM platform_messaging_targets target
       WHERE target.project_id=?1 AND target.id=?6 AND (?7='' OR target.user_id=?7)";
const AUDIT_MODEL: &str = "SELECT json_remove(response,'$.target.identifier') FROM platform_messaging_subscriber_models
                          WHERE project_id=?1 AND id=?6";

pub(super) async fn respond(
    route: Route<'_>,
    request: &mut Request,
    db: &D1Database,
    grant: &Grant,
) -> Result<Response> {
    let raw_topic = match route {
        Route::Subscribers(topic)
        | Route::Subscriber(topic, _)
        | Route::CreateSubscriber(topic)
        | Route::DeleteSubscriber(topic, _) => topic,
        _ => unreachable!("only subscriber routes reach the subscriber handler"),
    };
    let Some(topic) = decode_id(raw_topic) else { return invalid_parameter("topicId", "Value must be a valid UID") };
    let gate = grant.gate();
    if !topic_exists(db, grant, &topic).await? {
        return if grant.current(db).await? { topic_missing() } else { Denial::Unauthorized.response() };
    }
    let user = grant.ownership();
    let source = format!(
        "SELECT id AS cursor_key,subscriber_rowid,sequence,topic_id,target_id,user_id,provider_type,response,1 AS eligible
         FROM platform_messaging_subscriber_models WHERE project_id=?1 AND topic_id=?4 AND (?5='' OR user_id=?5)
           AND ?3 IS NOT NULL AND ({gate})"
    );
    let args = [D1Type::Text(&topic), D1Type::Text(user)];
    let bindings = grant.bindings();
    if matches!(route, Route::Subscribers(_)) {
        let page_args: Vec<_> = bindings.into_iter().chain(args).collect();
        return page(
            catalog_page::read_bound(request, db, Catalog::Subscribers, &source, &page_args, "Subscriber").await?,
            "subscribers",
        );
    }
    if matches!(route, Route::CreateSubscriber(_)) {
        return create(request, db, grant, &topic).await;
    }
    let raw_id = match route {
        Route::Subscriber(_, id) | Route::DeleteSubscriber(_, id) => id,
        _ => unreachable!("already handled list and create"),
    };
    let Some(id) = decode_id(raw_id) else { return invalid_parameter("subscriberId", "Value must be a valid UID") };
    let subscriber_id = D1Type::Text(&id);
    let bind = || bindings.iter().chain(args.iter()).chain([&subscriber_id]);
    if matches!(route, Route::Subscriber(..)) {
        let Some(document) = db
            .prepare(format!("SELECT response FROM ({source}) WHERE cursor_key=?6"))
            .bind_refs(bind())?
            .first::<String>(Some("response"))
            .await?
        else {
            return subscriber_missing();
        };
        return json_response(&serde_json::from_str(&document)?, 200);
    }
    let stamp = iso(Date::now().as_millis() as i64)?;
    let change = db
        .prepare(format!(
            "DELETE FROM platform_messaging_subscribers WHERE project_id=?1 AND topic_id=?4 AND (?5='' OR user_id=?5)
            AND id=?6 AND ?3 IS NOT NULL AND ({gate}) RETURNING id"
        ))
        .bind_refs(bind())?;
    let audit = grant.audit(
        db,
        &format!("topics.{topic}.subscribers.{id}.delete"),
        "subscriber.delete",
        &format!("subscriber/{id}"),
        "json_object('$id',?6)",
        &id,
        &stamp,
    )?;
    let rows = db.batch(vec![change, audit]).await?;
    if rows[0].results::<Value>()?.is_empty() {
        return if grant.current(db).await? { subscriber_missing() } else { Denial::Unauthorized.response() };
    }
    Ok(Response::empty()?.with_status(204))
}

async fn topic_exists(db: &D1Database, grant: &Grant, topic: &str) -> Result<bool> {
    let gate = grant.gate();
    Ok(db.prepare(format!(
        "SELECT 1 AS present FROM platform_messaging_topics WHERE project_id=?1 AND id=?4 AND ?3 IS NOT NULL AND ({gate})"
    )).bind_refs(grant.bindings().iter().chain([&D1Type::Text(topic)]))?.first::<i32>(Some("present")).await?.is_some())
}

async fn create(request: &mut Request, db: &D1Database, grant: &Grant, topic: &str) -> Result<Response> {
    let input = match input_named_fields(request, &["subscriberId", "targetId"], 16_384).await? {
        Ok(fields) => fields,
        Err(response) => return Ok(response),
    };
    let Some(id) = create_id(&input, "subscriberId")? else {
        return invalid_parameter("subscriberId", "Value must be a valid UID");
    };
    let Some(target) = input.get("targetId").and_then(Value::as_str).filter(|id| valid_id(id)) else {
        return invalid_parameter("targetId", "Value must be a valid UID");
    };
    let stamp = iso(Date::now().as_millis() as i64)?;
    let gate = grant.gate();
    let topic_granted = format!(
        "EXISTS (SELECT 1 FROM platform_messaging_topics topic WHERE (topic.project_id,topic.id)=(?1,?4) AND {TOPIC_ROLES})"
    );
    let bindings = grant.bindings();
    let args = [topic, &id, target, grant.ownership(), &stamp].map(D1Type::Text);
    let change = db.prepare(format!(
        "INSERT INTO platform_messaging_subscribers(project_id,id,topic_id,target_id,user_id,provider_type,created_at,updated_at)
         SELECT ?1,?5,?4,?6,target.user_id,target.provider_type,?8,?8 {TARGETS}
         AND target.provider_type IN ('email','sms','push') AND ?3 IS NOT NULL AND ({gate}) AND {topic_granted}
         AND (SELECT count(*) {TARGETS})=1
         ON CONFLICT DO NOTHING RETURNING id"
    )).bind_refs(bindings.iter().chain(args.iter()))?;
    let audit = grant.audit(
        db,
        &format!("topics.{topic}.subscribers.{id}.create"),
        "subscriber.create",
        &format!("subscriber/{id}"),
        AUDIT_MODEL,
        &id,
        &stamp,
    )?;
    let read = db
        .prepare("SELECT response FROM platform_messaging_subscriber_models WHERE project_id=?1 AND id=?2")
        .bind_refs([D1Type::Text(&grant.project), D1Type::Text(&id)].iter())?;
    let failure = db
        .prepare(format!(
            "SELECT CASE
          WHEN NOT ({gate}) THEN 'denied'
          WHEN NOT EXISTS (SELECT 1 FROM platform_messaging_topics WHERE project_id=?1 AND id=?4) THEN 'topic'
          WHEN NOT {topic_granted} THEN 'subscribe'
          WHEN (SELECT count(*) {TARGETS})<>1 THEN 'target'
          WHEN NOT EXISTS (SELECT 1 {TARGETS} AND target.provider_type IN ('email','sms','push')) THEN 'type'
          ELSE 'duplicate' END AS reason WHERE ?3 IS NOT NULL"
        ))
        .bind_refs(bindings.iter().chain(args[..4].iter()))?;
    let rows = db.batch(vec![change, audit, read, failure]).await?;
    if rows[0].results::<Value>()?.is_empty() {
        let reason = rows[3].results::<Failure>()?.into_iter().next().map(|result| result.reason);
        return match reason.as_deref() {
            Some("denied") => Denial::Unauthorized.response(),
            Some("subscribe") => subscribe_denied(request, db, &grant.project, topic).await,
            Some("topic") => topic_missing(),
            Some("target") => http::error(404, "user_target_not_found", "The target could not be found."),
            Some("type") => http::error(400, "target_provider_invalid_type", "Target has an invalid provider type."),
            _ => http::error(409, "subscriber_already_exists", "Subscriber with the request ID already exists."),
        };
    }
    let document = rows[2]
        .results::<Stored>()?
        .into_iter()
        .next()
        .ok_or_else(|| worker::Error::RustError("missing subscriber after write".into()))?;
    json_response(&serde_json::from_str(&document.response)?, 201)
}

#[derive(serde::Deserialize)]
struct Failure {
    reason: String,
}

/// The reference checks `Input('subscribe', $topic->subscribe)` and answers
/// with the Authorization description (Topics/Subscribers/Create.php:80).
async fn subscribe_denied(request: &Request, db: &D1Database, project: &str, topic: &str) -> Result<Response> {
    let subscribe = db
        .prepare("SELECT subscribe FROM platform_messaging_topics WHERE project_id=?1 AND id=?2")
        .bind_refs([D1Type::Text(project), D1Type::Text(topic)].iter())?
        .first::<String>(Some("subscribe"))
        .await?
        .and_then(|roles| serde_json::from_str::<Vec<String>>(&roles).ok())
        .unwrap_or_default();
    let session = session::resolve(request, db, project).await?;
    let roles = permissions::caller_roles(session.as_ref())?;
    http::error(401, "user_unauthorized", &permissions::authorization_message("subscribe", &roles, &subscribe))
}

fn subscriber_missing() -> Result<Response> {
    http::error(404, "subscriber_not_found", "Subscriber with the request ID could not be found.")
}
