use chrono::DateTime;
use hmac::{Hmac, KeyInit, Mac};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use sha2_11::Sha256 as HmacSha256;
use worker::{
    Date, Env, Request, Response, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use crate::{account::iso, http, origin};

const MAX_EVENT_BYTES: usize = 1_048_576;
const PLACEHOLDER: &str = "your-secret-key";
const LOG_LIMIT: i32 = 1_000_000;
const DEFAULT_BUILD_SIZE_LIMIT: u64 = 2_000_000_000;
const INTERNAL_ERROR: &str = "Internal server error. Please try again.";

#[derive(Deserialize)]
struct Deployment {
    id: String,
    resource_kind: String,
    resource_id: String,
    resource_sequence: String,
    source_sequence: String,
    provider_branch: String,
    status: String,
    document: String,
    created_at_ms: i64,
    build_started_at_ms: Option<i64>,
    build_ended_at_ms: Option<i64>,
    adapter: String,
    fallback_file: String,
    installation_id: String,
}

#[derive(Default)]
struct Output {
    size: u64,
    archive: bool,
    bundle: bool,
    publication: bool,
}

/// `POST /v1/jobs/event` ingests an open-runtimes jobs-service CloudEvent.
///
/// The reference verifies the HMAC of the raw payload and hands the event to
/// its jobs worker, which owns the deployment state machine. This consumer
/// applies the same event classes directly: log batches append to `buildLogs`
/// and start the build, artifact callbacks record the build size, the site
/// rendering mode and the output archive, exit records the duration and
/// failure, and complete joins the terminal callbacks into `ready` or
/// `failed`. Events are applied idempotently: a log batch is claimed in the
/// deployment's upload options by CloudEvent id, artifacts upsert, and every
/// terminal transition is guarded by the current status.
///
/// Acknowledged without a deployment effect:
/// - `orchestrator.job.start` (the first log line starts the build, like the
///   reference);
/// - `orchestrator.deployment.response` (a deployment request callback, not a
///   build job);
/// - any unknown type.
///
/// An external executor must place an output artifact in the `FILES` bucket at
/// the key it reports in `content.key`; the callback then publishes it as the
/// deployment's `output` archive so `GET .../download?type=output` serves it.
pub(super) async fn respond(request: &mut Request, env: &Env) -> Result<Response> {
    let secret = origin::variable(env, "_APP_JOBS_SECRET").unwrap_or_default();
    let signature = request.headers().get("x-signature-256")?.unwrap_or_default();
    if secret.is_empty() || secret == PLACEHOLDER || signature.is_empty() {
        return unauthorized();
    }
    let body = request.clone_mut()?.bytes().await?;
    if body.len() > MAX_EVENT_BYTES {
        return http::error(400, "general_argument_invalid", "The job event is too large.");
    }
    let Some(expected) = signature.strip_prefix("sha256=") else { return unauthorized() };
    let mut mac = Hmac::<HmacSha256>::new_from_slice(secret.as_bytes())
        .map_err(|_| worker::Error::RustError("invalid jobs secret".into()))?;
    mac.update(&body);
    let actual = mac.finalize().into_bytes().iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    if !constant_time_eq(expected.as_bytes(), actual.as_bytes()) {
        return unauthorized();
    }
    let Ok(event) = serde_json::from_slice::<Value>(&body) else {
        // The reference decodes to an empty event and still acknowledges.
        return Ok(Response::empty()?.with_status(204));
    };
    let event_type = event["type"].as_str().unwrap_or_default();
    if event_type.is_empty() {
        return Ok(Response::empty()?.with_status(204));
    }
    let data = &event["data"];
    let project = match data["meta"]["projectId"].as_str().filter(|value| !value.is_empty()) {
        Some(project) => project.to_owned(),
        None => request
            .url()?
            .query_pairs()
            .filter(|(name, _)| name == "project")
            .last()
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default(),
    };
    let deployment_id = data["meta"]["deploymentId"].as_str().unwrap_or_default();
    if project.is_empty() || deployment_id.is_empty() {
        return Ok(Response::empty()?.with_status(204));
    }
    let event_id = event["id"].as_str().unwrap_or_default();
    let db = env.d1("PLATFORM")?;
    let Some(deployment) = load(&db, &project, deployment_id).await? else {
        return Ok(Response::empty()?.with_status(204));
    };
    match event_type {
        "orchestrator.job.log" => log(&db, &project, &deployment, event_id, data).await?,
        "orchestrator.job.artifact" => artifact(env, &db, &project, &deployment, data).await?,
        "orchestrator.job.exit" => exit(&db, &project, &deployment, data).await?,
        "orchestrator.job.complete" => complete(&db, &project, &deployment).await?,
        // `orchestrator.job.start`, `orchestrator.deployment.response` and
        // future event types have no build-state effect here.
        _ => (),
    }
    Ok(Response::empty()?.with_status(204))
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter().zip(right).fold(0_u8, |difference, (left, right)| difference | (left ^ right)) == 0
}

fn unauthorized() -> Result<Response> {
    http::error(401, "user_unauthorized", "Invalid jobs signature.")
}

async fn load(db: &D1Database, project: &str, deployment: &str) -> Result<Option<Deployment>> {
    db.prepare(
        "SELECT id,resource_kind,resource_id,resource_sequence,source_sequence,provider_branch,status,document,
                created_at_ms,build_started_at_ms,build_ended_at_ms,adapter,fallback_file,installation_id
         FROM platform_compute_deployments WHERE project_id=?1 AND id=?2",
    )
    .bind_refs([project, deployment].map(D1Type::Text).iter())?
    .first(None)
    .await
}

fn terminal(status: &str) -> bool {
    matches!(status, "ready" | "failed" | "canceled")
}

/// Claims a CloudEvent id for the deployment's log stream. Returns true when
/// the id is new (or when the deployment has no upload row to remember it on).
async fn claim_log(db: &D1Database, project: &str, deployment: &Deployment, event: &str) -> Result<bool> {
    if event.is_empty() {
        return Ok(true);
    }
    let claimed = db
        .prepare(
            "UPDATE platform_compute_uploads SET options=json_set(options,'$.events',
               CASE WHEN json_array_length(coalesce(json_extract(options,'$.events'),'[]'))>=200
                 THEN json_remove(json_insert(coalesce(json_extract(options,'$.events'),'[]'),'$[#]',?3),'$[0]')
                 ELSE json_insert(coalesce(json_extract(options,'$.events'),'[]'),'$[#]',?3) END)
             WHERE (project_id,deployment_id)=(?1,?2)
               AND EXISTS (SELECT 1 FROM platform_compute_deployments
                 WHERE (project_id,id)=(?1,?2) AND status NOT IN ('ready','failed','canceled'))
               AND NOT EXISTS (
                 SELECT 1 FROM json_each(coalesce(json_extract(options,'$.events'),'[]')) WHERE value=?3
               )
             RETURNING deployment_id",
        )
        .bind_refs([project, deployment.id.as_str(), event].map(D1Type::Text).iter())?
        .first::<String>(Some("deployment_id"))
        .await?;
    if claimed.is_some() {
        return Ok(true);
    }
    let present = db
        .prepare("SELECT 1 AS present FROM platform_compute_uploads WHERE (project_id,deployment_id)=(?1,?2)")
        .bind_refs([project, deployment.id.as_str()].map(D1Type::Text).iter())?
        .first::<u8>(Some("present"))
        .await?;
    Ok(present.is_none())
}

async fn log(db: &D1Database, project: &str, deployment: &Deployment, event: &str, data: &Value) -> Result<()> {
    if terminal(&deployment.status) || !claim_log(db, project, deployment, event).await? {
        return Ok(());
    }
    let lines = data["lines"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>();
    if lines.is_empty() {
        return Ok(());
    }
    let chunk = format!("{}\n", lines.join("\n"));
    let now = Date::now().as_millis() as i64;
    let stamp = iso(now)?;
    db.prepare(
        "UPDATE platform_compute_deployments
         SET status=CASE WHEN status IN ('waiting','processing') THEN 'building' ELSE status END,
             build_started_at_ms=coalesce(build_started_at_ms,?3),
             document=json_set(document,'$.buildLogs',
               substr(coalesce(json_extract(document,'$.buildLogs'),'')||?4,?5),'$.$updatedAt',?6)
         WHERE (project_id,id)=(?1,?2) AND status NOT IN ('ready','failed','canceled')",
    )
    .bind_refs(
        [
            D1Type::Text(project),
            D1Type::Text(&deployment.id),
            D1Type::Real(now as f64),
            D1Type::Text(&chunk),
            D1Type::Integer(-LOG_LIMIT),
            D1Type::Text(&stamp),
        ]
        .iter(),
    )?
    .run()
    .await?;
    Ok(())
}

async fn exit(db: &D1Database, project: &str, deployment: &Deployment, data: &Value) -> Result<()> {
    if deployment.status == "ready" || deployment.status == "canceled" {
        return Ok(());
    }
    let exit_code = data["exitCode"].as_i64().unwrap_or(-1);
    let error = data.get("error").filter(|value| !value.is_null());
    let message = error.map(|error| {
        if error["code"].as_str() == Some("job_exit_nonzero") {
            format!("Build failed with exit code {exit_code}.")
        } else {
            error["message"].as_str().unwrap_or(INTERNAL_ERROR).to_owned()
        }
    });
    let duration = data["durationSeconds"]
        .as_f64()
        .filter(|value| value.is_finite() && *value >= 0.0)
        .map(|value| value.ceil() as i64)
        .unwrap_or_else(|| elapsed(deployment, Date::now().as_millis() as i64));
    let now = Date::now().as_millis() as i64;
    db.prepare(
        "UPDATE platform_compute_deployments SET build_started_at_ms=coalesce(build_started_at_ms,?3)
         WHERE (project_id,id)=(?1,?2) AND status NOT IN ('ready','canceled')",
    )
    .bind_refs([D1Type::Text(project), D1Type::Text(&deployment.id), D1Type::Real(now as f64)].iter())?
    .run()
    .await?;
    record_duration(db, project, &deployment.id, duration).await?;
    if let Some(message) = message {
        fail(db, project, deployment, &message).await?;
    } else {
        ready(db, project, deployment).await?;
    }
    Ok(())
}

async fn complete(db: &D1Database, project: &str, deployment: &Deployment) -> Result<()> {
    if terminal(&deployment.status) {
        return Ok(());
    }
    let now = Date::now().as_millis() as i64;
    db.prepare(
        "UPDATE platform_compute_deployments SET build_ended_at_ms=coalesce(build_ended_at_ms,?3)
         WHERE (project_id,id)=(?1,?2) AND status NOT IN ('ready','failed','canceled')",
    )
    .bind_refs([D1Type::Text(project), D1Type::Text(&deployment.id), D1Type::Real(now as f64)].iter())?
    .run()
    .await?;
    ready(db, project, deployment).await
}

async fn artifact(
    env: &Env,
    db: &D1Database,
    project: &str,
    deployment: &Deployment,
    data: &Value,
) -> Result<()> {
    if terminal(&deployment.status) {
        return Ok(());
    }
    let artifact = data["artifactId"].as_str().unwrap_or_default();
    let failed = data["status"].as_str() == Some("failed");
    let content = &data["content"];
    match artifact {
        "manifest" => {
            if !failed {
                manifest(db, project, deployment, content).await?;
            }
        }
        "output" => {
            if failed {
                return fail(db, project, deployment, &artifact_message(deployment, data)).await;
            }
            let output = publish_output(env, db, project, deployment, content).await?;
            let now = Date::now().as_millis() as i64;
            let stamp = iso(now)?;
            db.prepare(
                "UPDATE platform_compute_deployments
                 SET document=json_set(document,'$.buildSize',?3,'$.$updatedAt',?4)
                 WHERE (project_id,id)=(?1,?2) AND status NOT IN ('ready','failed','canceled')",
            )
            .bind_refs(
                [
                    D1Type::Text(project),
                    D1Type::Text(&deployment.id),
                    D1Type::Real(output.size as f64),
                    D1Type::Text(&stamp),
                ]
                .iter(),
            )?
            .run()
            .await?;
        }
        "sourceSize" => {
            if let Some(size) = content.as_u64().or_else(|| content.as_str().and_then(|value| value.parse().ok())) {
                let now = Date::now().as_millis() as i64;
                let stamp = iso(now)?;
                db.prepare(
                    "UPDATE platform_compute_deployments
                     SET document=json_set(document,'$.sourceSize',?3,
                       '$.totalSize',?3+coalesce(json_extract(document,'$.buildSize'),0),'$.$updatedAt',?4)
                     WHERE (project_id,id)=(?1,?2) AND status NOT IN ('ready','failed','canceled')",
                )
                .bind_refs(
                    [
                        D1Type::Text(project),
                        D1Type::Text(&deployment.id),
                        D1Type::Real(size as f64),
                        D1Type::Text(&stamp),
                    ]
                    .iter(),
                )?
                .run()
                .await?;
            }
        }
        // `sourceUpload` confirms a remote source landed; the native pipeline
        // never asks for one. `cache` is best-effort. Other artifacts only
        // matter when they fail.
        "sourceUpload" | "cache" => (),
        _ if failed => return fail(db, project, deployment, &artifact_message(deployment, data)).await,
        _ => (),
    }
    ready(db, project, deployment).await
}

fn artifact_message(deployment: &Deployment, data: &Value) -> String {
    match data["error"]["code"].as_str().unwrap_or_default() {
        "archive_empty" => "The source archive is empty.".to_owned(),
        "archive_unknown_format" => "The source archive format is not recognized.".to_owned(),
        "archive_corrupt" => "The source archive is corrupt or incomplete. Re-create it and try again.".to_owned(),
        "archive_path_invalid" => {
            "The source archive contains a path or link that points outside the archive.".to_owned()
        }
        "archive_layout_mismatch" => {
            "No files found in the source archive at the configured root directory.".to_owned()
        }
        "clone_failed" => {
            "Failed to clone the repository. Check that the repository and branch exist and are accessible.".to_owned()
        }
        "download_http_error" if !deployment.installation_id.is_empty() => {
            match data["error"]["message"].as_str().unwrap_or_default() {
                "Download failed with status 401" | "Download failed with status 403" => {
                    "Access to the repository was denied. Check that it is still accessible to your Git installation."
                        .to_owned()
                }
                "Download failed with status 404" => {
                    "The repository, branch or commit could not be found. Check that it still exists.".to_owned()
                }
                _ => INTERNAL_ERROR.to_owned(),
            }
        }
        _ => INTERNAL_ERROR.to_owned(),
    }
}

/// Applies a site build manifest. The orchestrator reports the output listing;
/// this target keeps the reference's rendering-mode rule: an unset adapter
/// takes the detected mode, and a site pinned to `ssr` that produced static
/// files fails the build instead of serving the wrong layout.
async fn manifest(db: &D1Database, project: &str, deployment: &Deployment, content: &Value) -> Result<()> {
    if deployment.resource_kind != "site" {
        return Ok(());
    }
    let configured = deployment.adapter.as_str();
    let detected = content["adapter"]
        .as_str()
        .filter(|value| !value.is_empty())
        .unwrap_or(if configured.is_empty() { "static" } else { configured });
    if configured == "ssr" && detected == "static" {
        return fail(
            db,
            project,
            deployment,
            "Adapter mismatch. Detected: static does not match with the set adapter: ssr",
        )
        .await;
    }
    let fallback = content["fallbackFile"].as_str().unwrap_or(&deployment.fallback_file);
    let now = Date::now().as_millis() as i64;
    let stamp = iso(now)?;
    db.prepare(
        "UPDATE platform_compute_deployments SET adapter=?3,fallback_file=?4
         WHERE (project_id,id)=(?1,?2) AND status NOT IN ('ready','failed','canceled')",
    )
    .bind_refs(
        [
            D1Type::Text(project),
            D1Type::Text(&deployment.id),
            D1Type::Text(detected),
            D1Type::Text(fallback),
        ]
        .iter(),
    )?
    .run()
    .await?;
    // A successful manifest pins an unset site to the detected rendering mode.
    db.prepare(
        "UPDATE platform_compute_resources
         SET document=json_set(document,'$.adapter',?3,'$.fallbackFile',?4,'$.$updatedAt',?5)
         WHERE (project_id,kind,id,source_sequence)=(?1,'site',?2,?6)
           AND coalesce(json_extract(document,'$.adapter'),'')=''",
    )
    .bind_refs(
        [
            D1Type::Text(project),
            D1Type::Text(&deployment.resource_id),
            D1Type::Text(detected),
            D1Type::Text(fallback),
            D1Type::Text(&stamp),
            D1Type::Text(&deployment.resource_sequence),
        ]
        .iter(),
    )?
    .run()
    .await?;
    Ok(())
}

/// Publishes the output artifact the executor reports. The callback carries
/// the object key in `content.key` (or as a plain string) and its size in
/// `content.size`. The bytes are read back from `FILES`, verified against the
/// reported digest when one is supplied, and registered as the deployment's
/// output archive.
async fn publish_output(
    env: &Env,
    db: &D1Database,
    project: &str,
    deployment: &Deployment,
    content: &Value,
) -> Result<Output> {
    let key = content["key"].as_str().or_else(|| content.as_str()).unwrap_or_default();
    let size = content["size"].as_u64().or_else(|| content.as_u64()).unwrap_or(0);
    if key.is_empty() || size == 0 {
        return Ok(Output { size, ..Default::default() });
    }
    let Some(object) = env.bucket("FILES")?.get(key).execute().await?.filter(|object| object.size() == size) else {
        return Err("The build output artifact is unavailable.".into());
    };
    let Some(body) = object.body() else { return Err("The build output artifact has no body.".into()) };
    let bytes = body.bytes().await?;
    if bytes.len() as u64 != size {
        return Err("The build output artifact has an unexpected size.".into());
    }
    let sha256 = format!("{:x}", Sha256::digest(&bytes));
    if let Some(expected) = content["sha256"].as_str().filter(|value| !value.is_empty())
        && expected != sha256
    {
        return Err("The build output artifact failed digest verification.".into());
    }
    let inserted = db
        .prepare(
            "INSERT INTO platform_compute_archives(
                 project_id,deployment_id,deployment_sequence,kind,filename,size,part_count,sha256
             )
             SELECT ?1,?2,source_sequence,'output','code.tar.gz',?3,1,?4 FROM platform_compute_deployments
             WHERE (project_id,id)=(?1,?2) AND status NOT IN ('ready','failed','canceled')
             ON CONFLICT(project_id,deployment_id,kind) DO NOTHING",
        )
        .bind_refs(
            [
                D1Type::Text(project),
                D1Type::Text(&deployment.id),
                D1Type::Real(size as f64),
                D1Type::Text(&sha256),
            ]
            .iter(),
        )?
        .run()
        .await?;
    if inserted.meta()?.and_then(|meta| meta.changes).unwrap_or(0) > 0 {
        db.prepare(
            "INSERT INTO platform_compute_archive_parts(
                 project_id,deployment_id,kind,number,object_key,sha256,size
             ) VALUES (?1,?2,'output',1,?3,?4,?5)",
        )
        .bind_refs(
            [
                D1Type::Text(project),
                D1Type::Text(&deployment.id),
                D1Type::Text(key),
                D1Type::Text(&sha256),
                D1Type::Real(size as f64),
            ]
            .iter(),
        )?
        .run()
        .await?;
    }
    Ok(Output { size, archive: true, ..Default::default() })
}

async fn record_duration(db: &D1Database, project: &str, deployment: &str, duration: i64) -> Result<()> {
    let now = Date::now().as_millis() as i64;
    let stamp = iso(now)?;
    db.prepare(
        "UPDATE platform_compute_deployments
         SET document=json_set(document,'$.buildDuration',
           CASE WHEN coalesce(json_extract(document,'$.buildDuration'),0)>0
             THEN json_extract(document,'$.buildDuration') ELSE ?3 END,'$.$updatedAt',?4)
         WHERE (project_id,id)=(?1,?2) AND status NOT IN ('canceled','ready')",
    )
    .bind_refs(
        [
            D1Type::Text(project),
            D1Type::Text(deployment),
            D1Type::Real(duration.max(0) as f64),
            D1Type::Text(&stamp),
        ]
        .iter(),
    )?
    .run()
    .await?;
    Ok(())
}

fn elapsed(deployment: &Deployment, now: i64) -> i64 {
    let start = deployment.build_started_at_ms.unwrap_or(deployment.created_at_ms);
    now.saturating_sub(start).div_euclid(1000).max(0)
}

async fn stored_output(db: &D1Database, project: &str, deployment: &str) -> Result<Output> {
    #[derive(Deserialize)]
    struct Row {
        archive_size: Option<u64>,
        bundle_size: Option<u64>,
        archive: i64,
        bundle: i64,
        publication: i64,
    }
    let Some(row) = db
        .prepare(
            "SELECT (SELECT size FROM platform_compute_archives
                       WHERE (project_id,deployment_id,kind)=(?1,?2,'output')) AS archive_size,
                    (SELECT byte_length FROM platform_compute_worker_bundles
                       WHERE (project_id,deployment_id)=(?1,?2)) AS bundle_size,
                    EXISTS(SELECT 1 FROM platform_compute_archives
                       WHERE (project_id,deployment_id,kind)=(?1,?2,'output')) AS archive,
                    EXISTS(SELECT 1 FROM platform_compute_worker_bundles
                       WHERE (project_id,deployment_id)=(?1,?2)) AS bundle,
                    EXISTS(SELECT 1 FROM platform_site_publications
                       WHERE (project_id,deployment_id)=(?1,?2)) AS publication",
        )
        .bind_refs([project, deployment].map(D1Type::Text).iter())?
        .first::<Row>(None)
        .await?
    else {
        return Ok(Output::default());
    };
    Ok(Output {
        size: row.archive_size.or(row.bundle_size).unwrap_or(0),
        archive: row.archive != 0,
        bundle: row.bundle != 0,
        publication: row.publication != 0,
    })
}

/// Attempts the success join: an exit (started timestamp), a complete (ended
/// timestamp) and a stored output are all required. Whichever callback lands
/// last drives the deployment to `ready`.
async fn ready(db: &D1Database, project: &str, deployment: &Deployment) -> Result<()> {
    let Some(current) = load(db, project, &deployment.id).await? else { return Ok(()) };
    if terminal(&current.status) {
        return Ok(());
    }
    let document: Value = serde_json::from_str(&current.document)?;
    if current.build_started_at_ms.is_none() || current.build_ended_at_ms.is_none() {
        return Ok(());
    }
    let output = stored_output(db, project, &current.id).await?;
    if !(output.archive || output.bundle || output.publication) {
        return fail(db, project, &current, "Build produced no output artifact.").await;
    }
    let limit = origin::variable(env, "_APP_COMPUTE_BUILD_SIZE_LIMIT")
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(DEFAULT_BUILD_SIZE_LIMIT);
    if limit != 0 && output.size > limit {
        return fail(
            db,
            project,
            &current,
            &format!("Build size should be less than {:.2} MBs.", limit as f64 / 1_000_000.0),
        )
        .await;
    }
    let now = Date::now().as_millis() as i64;
    let stamp = iso(now)?;
    let clock = DateTime::from_timestamp_millis(now)
        .map(|time| time.format("%H:%M:%S").to_string())
        .unwrap_or_default();
    let trailer = format!(
        "\u{001b}[90m[{clock}] \u{001b}[90m[\u{001b}[0mappwrite\u{001b}[90m]\u{001b}[32m Deployment finished. \u{001b}[0m\n"
    );
    let _ = document;
    let Some(payload) = db
        .prepare(
            "UPDATE platform_compute_deployments
             SET status='ready',
                 document=json_set(document,'$.status','ready','$.buildSize',?3,
                   '$.totalSize',?3+coalesce(json_extract(document,'$.sourceSize'),0),
                   '$.buildLogs',substr(coalesce(json_extract(document,'$.buildLogs'),'')||?4,?5),
                   '$.$updatedAt',?6)
             WHERE (project_id,id)=(?1,?2) AND status NOT IN ('ready','failed','canceled')
             RETURNING document",
        )
        .bind_refs(
            [
                D1Type::Text(project),
                D1Type::Text(&current.id),
                D1Type::Real(output.size as f64),
                D1Type::Text(&trailer),
                D1Type::Integer(-LOG_LIMIT),
                D1Type::Text(&stamp),
            ]
            .iter(),
        )
        .first::<String>(Some("document"))
        .await?
    else {
        return Ok(());
    };
    publish(db, project, &current, &payload, &stamp, true).await
}

async fn fail(db: &D1Database, project: &str, deployment: &Deployment, message: &str) -> Result<()> {
    if terminal(&deployment.status) && deployment.status != "failed" {
        return Ok(());
    }
    let duration = elapsed(deployment, Date::now().as_millis() as i64);
    record_duration(db, project, &deployment.id, duration).await?;
    let now = Date::now().as_millis() as i64;
    let stamp = iso(now)?;
    let trailer = format!("\n{message}\n");
    let Some(payload) = db
        .prepare(
            "UPDATE platform_compute_deployments
             SET status='failed',build_ended_at_ms=coalesce(build_ended_at_ms,?3),
                 document=json_set(document,'$.status','failed',
                   '$.buildLogs',substr(coalesce(json_extract(document,'$.buildLogs'),'')||?4,?5),
                   '$.$updatedAt',?6)
             WHERE (project_id,id)=(?1,?2) AND status NOT IN ('ready','failed','canceled')
             RETURNING document",
        )
        .bind_refs(
            [
                D1Type::Text(project),
                D1Type::Text(&deployment.id),
                D1Type::Real(now as f64),
                D1Type::Text(&trailer),
                D1Type::Integer(-LOG_LIMIT),
                D1Type::Text(&stamp),
            ]
            .iter(),
        )
        .first::<String>(Some("document"))
        .await?
    else {
        return Ok(());
    };
    publish(db, project, deployment, &payload, &stamp, false).await
}

/// Publishes a terminal deployment: the resource's latest-deployment pointer,
/// the active deployment (only on success), manual proxy rules pinned to the
/// branch, and the outbox deployment event.
async fn publish(
    db: &D1Database,
    project: &str,
    deployment: &Deployment,
    payload: &str,
    stamp: &str,
    success: bool,
) -> Result<()> {
    let status = if success { "ready" } else { "failed" };
    let document: Value = serde_json::from_str(payload)?;
    let activate = success && document["activate"].as_bool() == Some(true);
    let event = format!(
        "{}s.{}.deployments.{}.update",
        deployment.resource_kind, deployment.resource_id, deployment.id
    );
    let audit_resource = format!("{}/{}", deployment.resource_kind, deployment.resource_id);
    let mut statements: Vec<D1PreparedStatement> = Vec::new();
    if activate {
        statements.push(
            db.prepare(
                "UPDATE platform_compute_resources
                 SET active_deployment_id=?6,
                     document=json_set(document,'$.deploymentId',?6,
                       '$.deploymentCreatedAt',json_extract(?7,'$.\"$createdAt\"'),'$.$updatedAt',?8)
                 WHERE (project_id,kind,id,source_sequence)=(?1,?2,?3,?4)
                   AND EXISTS (SELECT 1 FROM platform_compute_deployments
                     WHERE (project_id,id)=(?1,?6) AND status='ready')",
            )
            .bind_refs(
                [
                    D1Type::Text(project),
                    D1Type::Text(&deployment.resource_kind),
                    D1Type::Text(&deployment.resource_id),
                    D1Type::Text(&deployment.resource_sequence),
                    D1Type::Text(""),
                    D1Type::Text(&deployment.id),
                    D1Type::Text(payload),
                    D1Type::Text(stamp),
                ]
                .iter(),
            )?,
        );
        statements.push(
            db.prepare(
                "UPDATE platform_proxy_rules
                 SET document=json_set(document,'$.deploymentId',?6,'$.\"$updatedAt\"',?8),
                     metadata=json_set(metadata,'$.deploymentInternalId',?7)
                 WHERE project_id=?1 AND changes()=1 AND json_extract(document,'$.type')='deployment'
                   AND json_extract(document,'$.trigger')='manual'
                   AND json_extract(document,'$.deploymentResourceType')=?2
                   AND json_extract(document,'$.deploymentResourceId')=?3
                   AND CAST(json_extract(metadata,'$.deploymentResourceInternalId') AS TEXT)=?4
                   AND coalesce(json_extract(document,'$.deploymentVcsProviderBranch'),'') IN ('',?5)",
            )
            .bind_refs(
                [
                    D1Type::Text(project),
                    D1Type::Text(&deployment.resource_kind),
                    D1Type::Text(&deployment.resource_id),
                    D1Type::Text(&deployment.resource_sequence),
                    D1Type::Text(&deployment.provider_branch),
                    D1Type::Text(&deployment.id),
                    D1Type::Text(&deployment.source_sequence),
                    D1Type::Text(stamp),
                ]
                .iter(),
            )?,
        );
    }
    statements.push(
        db.prepare(
            "UPDATE platform_compute_resources
             SET document=json_set(document,'$.latestDeploymentStatus',?5)
             WHERE (project_id,kind,id,source_sequence)=(?1,?2,?3,?4)",
        )
        .bind_refs(
            [
                D1Type::Text(project),
                D1Type::Text(&deployment.resource_kind),
                D1Type::Text(&deployment.resource_id),
                D1Type::Text(&deployment.resource_sequence),
                D1Type::Text(status),
            ]
            .iter(),
        )?,
    );
    statements.push(
        db.prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             VALUES (?1,'',?2,'deployment.update',?3,?4,?5)",
        )
        .bind_refs(
            [
                D1Type::Text(project),
                D1Type::Text(&event),
                D1Type::Text(&audit_resource),
                D1Type::Text(payload),
                D1Type::Text(stamp),
            ]
            .iter(),
        )?,
    );
    db.batch(statements).await?;
    Ok(())
}