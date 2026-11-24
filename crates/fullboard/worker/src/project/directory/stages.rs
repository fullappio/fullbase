use serde_json::{Value, json};
use worker::{
    Date, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{owned, require_writer};
use crate::{
    access,
    account::{input_named_fields, iso},
    http,
    project::private_json,
    session::SessionUser,
};
use worker::Request;

pub(super) const ONBOARDING: &[&str] = &[
    "project.createWebPlatform",
    "project.createAndroidPlatform",
    "project.createApplePlatform",
    "project.createWindowsPlatform",
    "project.createLinuxPlatform",
    "project.createKey",
    "organization.createProjectKey",
    "cli.install",
    "mcp.install",
    "users.create",
    "account.create",
    "account.createAnonymousSession",
    "teams.create",
    "tablesDB.create",
    "tablesDB.createTable",
    "tablesDB.createRow",
    "documentsDB.create",
    "documentsDB.createCollection",
    "documentsDB.createDocument",
    "vectorsDB.create",
    "vectorsDB.createCollection",
    "vectorsDB.createDocument",
    "databases.create",
    "databases.createCollection",
    "databases.createDocument",
    "mysql.create",
    "postgresql.create",
    "mongo.create",
    "storage.createBucket",
    "storage.createFile",
    "functions.create",
    "functions.createDeployment",
    "functions.createTemplateDeployment",
    "functions.createVcsDeployment",
    "functions.updateFunctionDeployment",
    "messaging.createTopic",
    "messaging.createMailgunProvider",
    "messaging.createSendgridProvider",
    "messaging.createSesProvider",
    "messaging.createResendProvider",
    "messaging.createSmtpProvider",
    "messaging.createSMTPProvider",
    "messaging.createBirdEmailProvider",
    "messaging.createMsg91Provider",
    "messaging.createTelesignProvider",
    "messaging.createTextmagicProvider",
    "messaging.createTwilioProvider",
    "messaging.createVonageProvider",
    "messaging.createBirdSMSProvider",
    "messaging.createFcmProvider",
    "messaging.createFCMProvider",
    "messaging.createApnsProvider",
    "messaging.createAPNSProvider",
    "sites.create",
    "sites.createDeployment",
    "sites.createTemplateDeployment",
    "sites.createVcsDeployment",
    "sites.updateSiteDeployment",
    "videos.create",
    "project.createVideoProfile",
    "videos.createRendition",
    "videos.createCaption",
    "videos.getTimelines",
    "videos.getHlsManifest",
    "videos.getDashManifest",
    "videos.getCmafHlsManifest",
    "videos.getCmafDashManifest",
];

pub(super) async fn list(db: &D1Database, user: &SessionUser, raw: &str) -> Result<Response> {
    let project = match owned(db, raw).await? {
        Ok(project) => project,
        Err(response) => return Ok(response),
    };
    if let Err(response) = require_writer(db, user, &project.team).await? {
        return Ok(response);
    }
    let metadata: Value = serde_json::from_str(&project.project.project_metadata)?;
    let stages = ONBOARDING.iter().map(|method| model(method, &metadata["onboarding"][*method])).collect::<Vec<_>>();
    private_json(&json!({"stages": stages}))
}

pub(super) async fn update(
    request: &mut Request,
    db: &D1Database,
    user: &SessionUser,
    raw: &str,
    stage: &str,
) -> Result<Response> {
    if !ONBOARDING.contains(&stage) {
        return http::error(400, "general_argument_invalid", &format!("Unknown SDK method: {stage}"));
    }
    let input = match input_named_fields(request, &["skip"], 16_384).await? {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    let skip = match input.get("skip") {
        None => true,
        Some(Value::Bool(skip)) => *skip,
        Some(_) => {
            return http::error(400, "general_argument_invalid", "Param \"skip\" must be a boolean.");
        }
    };
    let project = match owned(db, raw).await? {
        Ok(project) => project,
        Err(response) => return Ok(response),
    };
    if let Err(response) = require_writer(db, user, &project.team).await? {
        return Ok(response);
    }
    let mut metadata: Value = serde_json::from_str(&project.project.project_metadata)?;
    let current = metadata["onboarding"][stage].clone();
    if !skip || current["status"].as_str() == Some("completed") {
        return private_json(&model(stage, &current));
    }
    let stamp = iso(Date::now().as_millis() as i64)?;
    let actor = if access::admin_mode(request, "console")? { "admin" } else { "user" };
    let row = json!({"status": "skipped", "at": stamp, "actorType": actor});
    if metadata["onboarding"].is_null() {
        metadata["onboarding"] = json!({});
    }
    metadata["onboarding"][stage] = row.clone();
    let encoded = metadata.to_string();
    let update = db
        .prepare(
            "UPDATE platform_projects SET project_metadata=?3
             WHERE id=?1 AND project_metadata=?2
             RETURNING id",
        )
        .bind_refs(
            [
                D1Type::Text(&project.project.id),
                D1Type::Text(&project.project.project_metadata),
                D1Type::Text(&encoded),
            ]
            .iter(),
        )?;
    let payload = model(stage, &row).to_string();
    let resource = format!("project/{}", project.project.id);
    let outbox = db
        .prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT ?1,?2,'stages.update','stages.update',?3,?4,?5 WHERE changes()=1",
        )
        .bind_refs(
            [project.project.id.as_str(), user.user_id.as_str(), &resource, &payload, &stamp].map(D1Type::Text).iter(),
        )?;
    let results = db.batch(vec![update, outbox]).await?;
    if results[0].results::<Value>()?.is_empty() {
        return http::error(409, "general_conflict", "The project settings changed concurrently. Retry the request.");
    }
    private_json(&model(stage, &row))
}

fn model(stage: &str, row: &Value) -> Value {
    json!({
        "id": stage,
        "sdk": stage,
        "status": row["status"].as_str().unwrap_or("pending"),
        "at": row["at"].as_str().unwrap_or_default(),
        "actorType": row["actorType"].as_str().unwrap_or_default(),
    })
}
