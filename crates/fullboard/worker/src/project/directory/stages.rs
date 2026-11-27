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

/// The reference's API shutdown hook (app/controllers/shared/api.php, the
/// `onboarding` shutdown): a successful answer to a route whose SDK method is
/// an onboarding stage marks that stage `completed` on the project, unless it
/// already is; a skipped stage is upgraded. As there, the stage write never
/// changes the answer: a failure is only logged.
pub(crate) async fn complete(request: &Request, db: &D1Database, project: &str, stage: &str) {
    if let Err(error) = record_completed(request, db, project, stage).await {
        worker::console_error!("onboarding stage {stage} not recorded: {error}");
    }
}

async fn record_completed(request: &Request, db: &D1Database, project: &str, stage: &str) -> Result<()> {
    // The path is built from the closed stage list only, never from input.
    let Some(stage) = ONBOARDING.iter().find(|known| **known == stage) else {
        return Ok(());
    };
    let now = Date::now().as_millis() as i64;
    let at = chrono::DateTime::from_timestamp_millis(now)
        .map(|date| date.format("%Y-%m-%d %H:%M:%S%.3f").to_string())
        .ok_or_else(|| worker::Error::RustError("invalid onboarding timestamp".into()))?;
    let row = json!({"status": "completed", "at": at, "actorType": actor_type(request)?}).to_string();
    let path = format!("$.onboarding.\"{stage}\"");
    db.prepare(format!(
        "UPDATE platform_projects
         SET project_metadata=json_set(
               CASE WHEN json_type(project_metadata,'$.onboarding')='object' THEN project_metadata
                    ELSE json_set(project_metadata,'$.onboarding',json('{{}}')) END,
               '{path}', json(?2), '$.\"$updatedAt\"', ?3)
         WHERE id=?1 AND coalesce(json_extract(project_metadata,'{path}.status'),'')<>'completed'"
    ))
    .bind_refs([D1Type::Text(project), D1Type::Text(&row), D1Type::Text(&iso(now)?)].iter())?
    .run()
    .await?;
    Ok(())
}

/// `actorType` as the reference hook derives it: the key kind for an API
/// key, `admin` for a console member acting in admin mode, `user` for any
/// other session, `guest` without one.
fn actor_type(request: &Request) -> Result<&'static str> {
    if let Some(key) = request.headers().get("x-appwrite-key")?.filter(|key| !key.is_empty()) {
        return Ok(match key.split_once('_').map(|(kind, _)| kind) {
            Some("organization") => "keyOrganization",
            Some("account") => "keyAccount",
            _ => "keyProject",
        });
    }
    let session = request.headers().get("x-appwrite-session")?.is_some_and(|value| !value.is_empty())
        || request.headers().get("x-appwrite-jwt")?.is_some_and(|value| !value.is_empty())
        || request.headers().get("cookie")?.is_some_and(|cookie| cookie.contains("a_session_"));
    // The reference `mode` resource: the `mode` query parameter, else the header.
    let url = request.url()?;
    let mode = match url.query_pairs().filter(|(name, _)| name == "mode").last() {
        Some((_, mode)) => Some(mode.into_owned()),
        None => request.headers().get("x-appwrite-mode")?,
    };
    Ok(match (session, mode.as_deref() == Some("admin")) {
        (false, _) => "guest",
        (true, true) => "admin",
        (true, false) => "user",
    })
}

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
