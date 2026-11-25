//! Jobs-service callbacks: a durable, idempotent inbox and its consumer.
//!
//! The open-runtimes jobs service signs a CloudEvent per build callback with
//! `x-signature-256` (HMAC-SHA256 of the raw body, hex, `sha256=` prefix) and
//! `POST /v1/jobs/event?project=<id>` delivers it. The reference endpoint only
//! enqueued the event; here the event is first written to a durable D1 inbox
//! because the jobs-service retries on a non-2xx and its callbacks are
//! at-least-once, then applied to the deployment or execution it names.
//!
//! # Event matrix
//!
//! | `type` | target | applied |
//! |---|---|---|
//! | `orchestrator.job.start` | `data.meta.deploymentId` | deployment `waiting`/`processing` -> `building`, first `buildStartedAt` |
//! | `orchestrator.job.log` | `data.meta.deploymentId` | append `data.lines` (or `data.chunk`) to `buildLogs`, first log starts the build |
//! | `orchestrator.job.log` | `data.meta.executionId` | append `data.lines` to the execution's `logs` |
//! | `orchestrator.job.artifact` | `data.meta.deploymentId` | `manifest` -> site `adapter`, `sourceSize`/`output` -> sizes, a failed artifact fails (or, for `artifact_canceled`, cancels) the build |
//! | `orchestrator.job.exit` | `data.meta.deploymentId` | `buildDuration`; a non-zero exit or an `error` fails the build |
//! | `orchestrator.job.complete` | `data.meta.deploymentId` | `buildEndedAt`, then the ready join |
//! | `orchestrator.deployment.response` | `data.invocationId` | execution `status`, `responseStatusCode`, `responseHeaders`, `responseBody`, `logs`, `errors`, `duration` |
//! | anything else | none | stored `ignored` with reason `unknown_type` |
//!
//! A build becomes `ready` only through the same join as the reference: exit
//! code 0, a delivered `output` artifact, a recorded duration and end time,
//! plus a site manifest (or a configured adapter) for sites. The evidence is
//! read back from the inbox, so a callback can arrive in any order.
//!
//! Every acknowledgement is bounded: the request applies its own event, then a
//! bounded [`maintain`] pass replays at most [`REPLAY_LIMIT`] pending events
//! and prunes at most [`PRUNE_LIMIT`] terminal events older than
//! [`RETENTION_MS`]. The scheduler can call the same function, so a backlog
//! recovers without an unbounded request or Cron pass.
//!
//! # Terminal states
//!
//! A `canceled` build is sealed: late callbacks are acknowledged and stored as
//! `ignored` (`build_canceled`) and never reopen it. `ready`/`failed` builds
//! accept only late logs and a late `sourceSize`; their outcome never changes.
//!
//! # Wiring
//!
//! - `lib.rs`: `mod jobs;` (between `mod identifiers;` and `mod jwt;`).
//! - `project/compute/jobs.rs`: delegate to [`respond`] so the signed endpoint
//!   uses this inbox instead of acknowledging and dropping the event.
//! - `events.rs` (`schedule`): `crate::jobs::maintain(&env)` in its own
//!   `if let Err(error)` block, so a failing backlog does not stop the other
//!   Cron tasks.
//!
//! Unknown event types are not an error: the inbox records them as `ignored`
//! with `unknown_type`, which keeps a future jobs-service event visible without
//! failing its delivery loop.

use hmac::{Hmac, KeyInit, Mac};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2_11::Sha256;
use worker::{
    Date, Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{account::iso, compute_models, http, origin};

const MAX_EVENT_BYTES: usize = 1_048_576;
const PLACEHOLDER: &str = "your-secret-key";
const LOG_LIMIT: usize = 1_000_000;
const EXECUTION_LOG_LIMIT: usize = 4_000;
const ID_LIMIT: usize = 128;
const REPLAY_LIMIT: usize = 16;
const PRUNE_LIMIT: usize = 32;
const MAX_ATTEMPTS: i64 = 5;
const RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const DEFAULT_BUILD_TIMEOUT_SECONDS: i64 = 900;
const INTERNAL_ERROR_MESSAGE: &str = "Internal server error. Please try again.";

const JOB_START: &str = "orchestrator.job.start";
const JOB_LOG: &str = "orchestrator.job.log";
const JOB_ARTIFACT: &str = "orchestrator.job.artifact";
const JOB_EXIT: &str = "orchestrator.job.exit";
const JOB_COMPLETE: &str = "orchestrator.job.complete";
const DEPLOYMENT_RESPONSE: &str = "orchestrator.deployment.response";

/// A schema failure is the caller's fault (400); a `worker::Error` is ours.
type Schema<T> = std::result::Result<T, &'static str>;

/// One verified CloudEvent, reduced to the fields the consumer needs.
struct Event {
    id: String,
    kind: String,
    data: Map<String, Value>,
    meta: Map<String, Value>,
}

impl Event {
    fn parse(body: &str) -> Result<Schema<Self>> {
        let value: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return Ok(Err("The job event is not valid JSON.")),
        };
        let Some(object) = value.as_object() else {
            return Ok(Err("The job event must be a JSON object."));
        };
        let Some(id) = object.get("id").and_then(Value::as_str).filter(|id| identifier(id)) else {
            return Ok(Err("The job event id is missing or invalid."));
        };
        let Some(kind) = object.get("type").and_then(Value::as_str).filter(|kind| identifier(kind)) else {
            return Ok(Err("The job event type is missing or invalid."));
        };
        let data = match object.get("data") {
            None => Map::new(),
            Some(Value::Object(data)) => data.clone(),
            Some(_) => return Ok(Err("The job event data must be an object.")),
        };
        let meta = match data.get("meta") {
            None => Map::new(),
            Some(Value::Object(meta)) => meta.clone(),
            Some(_) => return Ok(Err("The job event meta must be an object.")),
        };
        if let Some(project) = meta.get("projectId")
            && !project.as_str().is_some_and(identifier)
        {
            return Ok(Err("The job event project is invalid."));
        }
        Ok(Ok(Self { id: id.to_owned(), kind: kind.to_owned(), data, meta }))
    }

    fn data_text(&self, key: &str) -> Option<&str> {
        self.data.get(key).and_then(Value::as_str).filter(|value| !value.is_empty())
    }

    fn meta_text(&self, key: &str) -> Option<&str> {
        self.meta.get(key).and_then(Value::as_str).filter(|value| !value.is_empty())
    }

    fn project(&self) -> Option<&str> {
        self.meta_text("projectId")
    }

    /// The row this event addresses, with the ids the type requires.
    fn target(&self) -> Schema<Target> {
        if matches!(self.kind.as_str(), JOB_START | JOB_LOG | JOB_ARTIFACT | JOB_EXIT | JOB_COMPLETE)
            && self.data_text("jobId").filter(|job| identifier(job)).is_none()
        {
            return Err("The job event does not name a job.");
        }
        match self.kind.as_str() {
            JOB_START | JOB_ARTIFACT | JOB_EXIT | JOB_COMPLETE => {
                let Some(deployment) = self.meta_text("deploymentId").filter(|id| identifier(id)) else {
                    return Err("The job event does not name a deployment.");
                };
                Ok(Target::Deployment(deployment.to_owned()))
            }
            JOB_LOG => {
                if let Some(deployment) = self.meta_text("deploymentId").filter(|id| identifier(id)) {
                    return Ok(Target::Deployment(deployment.to_owned()));
                }
                let Some(execution) = self.meta_text("executionId").filter(|id| identifier(id)) else {
                    return Err("The job event does not name a deployment or execution.");
                };
                Ok(Target::Execution(execution.to_owned()))
            }
            DEPLOYMENT_RESPONSE => {
                let Some(execution) = self.data_text("invocationId").filter(|id| identifier(id)) else {
                    return Err("The deployment response does not name an invocation.");
                };
                Ok(Target::Execution(execution.to_owned()))
            }
            _ => Ok(Target::Unknown),
        }
    }
}

enum Target {
    Deployment(String),
    Execution(String),
    Unknown,
}

impl Target {
    fn kind(&self) -> &'static str {
        match self {
            Self::Deployment(_) => "deployment",
            Self::Execution(_) => "execution",
            Self::Unknown => "unknown",
        }
    }

    fn id(&self) -> &str {
        match self {
            Self::Deployment(id) | Self::Execution(id) => id,
            Self::Unknown => "",
        }
    }
}

/// What applying one event did. Only terminal inbox states exist: an event
/// that cannot change its target is `ignored` with a stable reason rather than
/// a failure, because the jobs-service would retry it forever.
enum Outcome {
    Applied,
    Ignored(&'static str),
}

impl Outcome {
    fn status(&self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::Ignored(_) => "ignored",
        }
    }

    fn reason(&self) -> &'static str {
        match self {
            Self::Applied => "",
            Self::Ignored(reason) => reason,
        }
    }
}

/// Counts for one bounded recovery pass.
#[derive(Default)]
pub(crate) struct Maintenance {
    pub replayed: usize,
    pub applied: usize,
    pub ignored: usize,
    pub pruned: usize,
}

#[derive(Deserialize)]
struct Pending {
    project_id: String,
    id: String,
    payload: String,
    attempts: i64,
}

#[derive(Deserialize)]
struct DeploymentRow {
    status: String,
    document: String,
    resource_kind: String,
    resource_id: String,
    resource_sequence: String,
    source_sequence: String,
    created_at_ms: i64,
    build_started_at_ms: Option<i64>,
}

#[derive(Deserialize)]
struct Evidence {
    exited: i64,
    output: i64,
    manifest: i64,
}

/// `POST /v1/jobs/event`: verify, store, apply, acknowledge.
pub(crate) async fn respond(request: &mut Request, env: &Env) -> Result<Response> {
    let secret = origin::variable(env, "_APP_JOBS_SECRET").unwrap_or_default();
    let signature = request.headers().get("x-signature-256")?.unwrap_or_default();
    if secret.is_empty() || secret == PLACEHOLDER || signature.is_empty() {
        return unauthorized();
    }
    // The body is only read here; cloning a Request in workerd can mark the
    // source body as used.
    let body = request.text().await?.into_bytes();
    if body.len() > MAX_EVENT_BYTES {
        return http::error(400, "general_argument_invalid", "The job event is too large.");
    }
    let Some(expected) = signature.strip_prefix("sha256=") else { return unauthorized() };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.as_bytes()) else {
        return Err(worker::Error::RustError("invalid jobs secret".into()));
    };
    mac.update(&body);
    let actual: String = mac.finalize().into_bytes().iter().map(|byte| format!("{byte:02x}")).collect();
    if !constant_time_eq(expected.as_bytes(), actual.as_bytes()) {
        return unauthorized();
    }

    let Ok(text) = std::str::from_utf8(&body) else {
        return http::error(400, "general_argument_invalid", "The job event is not valid UTF-8.");
    };
    let event = match Event::parse(text)? {
        Ok(event) => event,
        Err(message) => return http::error(400, "general_argument_invalid", message),
    };
    let named = named_project(request)?;
    let project = match (named, event.project()) {
        (Some(named), Some(claimed)) if named != claimed => return forbidden(),
        (Some(named), _) => named,
        (None, Some(claimed)) => claimed.to_owned(),
        (None, None) => {
            return http::error(400, "general_argument_invalid", "The job event does not name a project.");
        }
    };
    let db = env.d1("PLATFORM")?;
    if !project_exists(&db, &project).await? {
        return forbidden();
    }
    let target = match event.target() {
        Ok(target) => target,
        Err(message) => return http::error(400, "general_argument_invalid", message),
    };
    if foreign(&db, &project, &target).await? {
        return forbidden();
    }

    let now = Date::now().as_millis() as i64;
    let outcome = ingest(env, &db, &project, text, &event, &target, now).await?;
    // The event is durable before this runs, so a maintenance failure must not
    // turn a delivered callback into a redelivery loop.
    if let Err(error) = maintain_in(env, &db, now).await {
        worker::console_error!("Failed to replay or prune jobs events: {error}");
    }
    match outcome {
        Ok(()) => Ok(Response::empty()?.with_status(204)),
        Err(error) => Err(error),
    }
}

/// Bounded recovery for the scheduler: replay a few pending events, prune a
/// few expired terminal ones. Both limits keep one Cron tick predictable.
pub(crate) async fn maintain(env: &Env) -> Result<Maintenance> {
    let db = env.d1("PLATFORM")?;
    maintain_in(env, &db, Date::now().as_millis() as i64).await
}

async fn maintain_in(env: &Env, db: &D1Database, now: i64) -> Result<Maintenance> {
    let pending = db
        .prepare(
            "SELECT project_id,id,payload,attempts FROM platform_jobs_events
             WHERE status='pending' OR (status='failed' AND attempts<?1)
             ORDER BY received_at_ms,rowid LIMIT ?2",
        )
        .bind_refs([D1Type::Integer(MAX_ATTEMPTS as i32), D1Type::Integer(REPLAY_LIMIT as i32)].iter())?
        .all()
        .await?
        .results::<Pending>()?;
    let mut stats = Maintenance::default();
    for row in pending {
        stats.replayed += 1;
        let result = match Event::parse(&row.payload) {
            Ok(Ok(event)) => match event.target() {
                Ok(target) => match apply(env, db, &row.project_id, &event, &target, now).await {
                    Ok(outcome) => Ok(outcome),
                    Err(_) => Err(()),
                },
                Err(_) => Ok(Outcome::Ignored("invalid_payload")),
            },
            Ok(Err(_)) => Ok(Outcome::Ignored("invalid_payload")),
            Err(_) => Err(()),
        };
        match result {
            Ok(outcome) => {
                match outcome {
                    Outcome::Applied => stats.applied += 1,
                    Outcome::Ignored(_) => stats.ignored += 1,
                }
                record(db, &row, &outcome, now).await?;
            }
            Err(()) => {
                let attempts = row.attempts.saturating_add(1);
                let status = if attempts >= MAX_ATTEMPTS { "failed" } else { "pending" };
                db.prepare(
                    "UPDATE platform_jobs_events SET status=?3,reason='application_failed',attempts=attempts+1
                     WHERE project_id=?1 AND id=?2 AND status IN ('pending','failed')",
                )
                .bind_refs([
                    D1Type::Text(&row.project_id),
                    D1Type::Text(&row.id),
                    D1Type::Text(status),
                ]
                .iter())?
                .run()
                .await?;
            }
        }
    }
    let cutoff = now.saturating_sub(RETENTION_MS);
    let pruned = db
        .prepare(
            "DELETE FROM platform_jobs_events WHERE rowid IN (
               SELECT rowid FROM platform_jobs_events
               WHERE (status IN ('applied','ignored') OR (status='failed' AND attempts>=?1))
                 AND received_at_ms<?2
               ORDER BY received_at_ms,rowid LIMIT ?3
             )",
        )
        .bind_refs([
            D1Type::Integer(MAX_ATTEMPTS as i32),
            D1Type::Real(cutoff as f64),
            D1Type::Integer(PRUNE_LIMIT as i32),
        ]
        .iter())?
        .run()
        .await?;
    stats.pruned = pruned.meta()?.and_then(|meta| meta.changes).unwrap_or(0) as usize;
    Ok(stats)
}

/// Store the event once, then apply only the delivery that inserted it.
async fn ingest(
    env: &Env,
    db: &D1Database,
    project: &str,
    body: &str,
    event: &Event,
    target: &Target,
    now: i64,
) -> Result<std::result::Result<(), worker::Error>> {
    let inserted = db
        .prepare(
            "INSERT INTO platform_jobs_events(project_id,id,type,target_kind,target_id,status,payload,received_at_ms)
             VALUES(?1,?2,?3,?4,?5,'pending',?6,?7)
             ON CONFLICT(project_id,id) DO NOTHING RETURNING id",
        )
        .bind_refs([
            D1Type::Text(project),
            D1Type::Text(&event.id),
            D1Type::Text(&event.kind),
            D1Type::Text(target.kind()),
            D1Type::Text(target.id()),
            D1Type::Text(body),
            D1Type::Real(now as f64),
        ]
        .iter())?
        .first::<String>(Some("id"))
        .await?;
    if inserted.is_none() {
        // At-least-once delivery: the first copy owns application.
        return Ok(Ok(()));
    }
    let outcome = match apply(env, db, project, event, target, now).await {
        Ok(outcome) => outcome,
        Err(error) => return Ok(Err(error)),
    };
    let row = Pending { project_id: project.to_owned(), id: event.id.clone(), payload: String::new(), attempts: 0 };
    record(db, &row, &outcome, now).await?;
    Ok(Ok(()))
}

async fn record(db: &D1Database, row: &Pending, outcome: &Outcome, now: i64) -> Result<()> {
    db.prepare(
        "UPDATE platform_jobs_events SET status=?3,reason=?4,attempts=attempts+1,applied_at_ms=?5
         WHERE project_id=?1 AND id=?2 AND status IN ('pending','failed')",
    )
    .bind_refs([
        D1Type::Text(&row.project_id),
        D1Type::Text(&row.id),
        D1Type::Text(outcome.status()),
        D1Type::Text(outcome.reason()),
        D1Type::Real(now as f64),
    ]
    .iter())?
    .run()
    .await?;
    Ok(())
}

async fn apply(
    env: &Env,
    db: &D1Database,
    project: &str,
    event: &Event,
    target: &Target,
    now: i64,
) -> Result<Outcome> {
    match (event.kind.as_str(), target) {
        (JOB_START, Target::Deployment(id)) => start(db, project, id, now).await,
        (JOB_LOG, Target::Deployment(id)) => log(db, project, id, event, now).await,
        (JOB_LOG, Target::Execution(id)) => execution_log(db, project, id, event, now).await,
        (JOB_ARTIFACT, Target::Deployment(id)) => artifact(db, project, id, event, now).await,
        (JOB_EXIT, Target::Deployment(id)) => exit(env, db, project, id, event, now).await,
        (JOB_COMPLETE, Target::Deployment(id)) => complete(db, project, id, event, now).await,
        (DEPLOYMENT_RESPONSE, Target::Execution(id)) => execution_response(db, project, id, event, now).await,
        _ => Ok(Outcome::Ignored("unknown_type")),
    }
}

async fn start(db: &D1Database, project: &str, id: &str, now: i64) -> Result<Outcome> {
    let Some(row) = load(db, project, id).await? else {
        return Ok(Outcome::Ignored("unknown_deployment"));
    };
    match row.status.as_str() {
        "canceled" => return Ok(Outcome::Ignored("build_canceled")),
        "ready" | "failed" => return Ok(Outcome::Ignored("build_finished")),
        _ => (),
    }
    let stamp = iso(now)?;
    let changed = db
        .prepare(
            "UPDATE platform_compute_deployments
             SET status='building',build_started_at_ms=coalesce(build_started_at_ms,?3),
                 document=json_set(document,'$.status','building',
                     '$.buildStartedAt',coalesce(json_extract(document,'$.buildStartedAt'),?4),
                     '$.\"$updatedAt\"',?4)
             WHERE project_id=?1 AND id=?2 AND status NOT IN ('ready','failed','canceled')
             RETURNING id",
        )
        .bind_refs([
            D1Type::Text(project),
            D1Type::Text(id),
            D1Type::Real(now as f64),
            D1Type::Text(&stamp),
        ]
        .iter())?
        .first::<String>(Some("id"))
        .await?;
    if changed.is_none() {
        return Ok(Outcome::Ignored("build_finished"));
    }
    publish(db, project, id, &row, &stamp).await?;
    Ok(Outcome::Applied)
}

async fn log(db: &D1Database, project: &str, id: &str, event: &Event, now: i64) -> Result<Outcome> {
    let Some(chunk) = log_chunk(&event.data) else {
        return Ok(Outcome::Ignored("empty_log"));
    };
    let Some(row) = load(db, project, id).await? else {
        return Ok(Outcome::Ignored("unknown_deployment"));
    };
    if row.status == "canceled" {
        return Ok(Outcome::Ignored("build_canceled"));
    }
    let stamp = iso(now)?;
    let changed = db
        .prepare(
            "UPDATE platform_compute_deployments
             SET document=json_set(document,
                     '$.buildLogs',substr(coalesce(json_extract(document,'$.buildLogs'),'')||?3,-?4),
                     '$.status',CASE WHEN json_extract(document,'$.status') IN ('waiting','processing')
                                     THEN 'building' ELSE json_extract(document,'$.status') END,
                     '$.buildStartedAt',coalesce(json_extract(document,'$.buildStartedAt'),?5),
                     '$.\"$updatedAt\"',?5),
                 status=CASE WHEN status IN ('waiting','processing') THEN 'building' ELSE status END,
                 build_started_at_ms=coalesce(build_started_at_ms,?6)
             WHERE project_id=?1 AND id=?2 AND status<>'canceled'
             RETURNING id",
        )
        .bind_refs([
            D1Type::Text(project),
            D1Type::Text(id),
            D1Type::Text(&chunk),
            D1Type::Integer(LOG_LIMIT as i32),
            D1Type::Text(&stamp),
            D1Type::Real(now as f64),
        ]
        .iter())?
        .first::<String>(Some("id"))
        .await?;
    Ok(if changed.is_some() { Outcome::Applied } else { Outcome::Ignored("build_canceled") })
}

async fn artifact(db: &D1Database, project: &str, id: &str, event: &Event, now: i64) -> Result<Outcome> {
    let (Some(artifact), Some(status)) = (event.data_text("artifactId"), event.data_text("status")) else {
        return Ok(Outcome::Ignored("invalid_payload"));
    };
    let Some(row) = load(db, project, id).await? else {
        return Ok(Outcome::Ignored("unknown_deployment"));
    };
    if row.status == "canceled" {
        return Ok(Outcome::Ignored("build_canceled"));
    }
    if artifact == "cache" {
        // A lost build cache costs the next build time, never this one.
        return Ok(Outcome::Ignored("best_effort_artifact"));
    }
    let stamp = iso(now)?;
    if status == "failed" {
        if artifact == "manifest" {
            // A missing manifest degrades to the site's configured rendering
            // mode (static when none is pinned), never a failed build.
            if row.resource_kind == "site" && adapter(&row).is_empty() {
                set_adapter(db, project, id, "static", &stamp).await?;
            }
            if try_ready(db, project, id, now).await? {
                publish(db, project, id, &row, &stamp).await?;
                return Ok(Outcome::Applied);
            }
            return Ok(Outcome::Ignored("manifest_unavailable"));
        }
        let code = error_code(&event.data);
        if code == Some("artifact_canceled") {
            return cancel(db, project, id, &row, now).await;
        }
        let message = artifact_message(&model(&row), code, error_message(&event.data));
        if finalize_failed(db, project, id, now, &message).await? {
            publish(db, project, id, &row, &stamp).await?;
            return Ok(Outcome::Applied);
        }
        return Ok(Outcome::Ignored("build_finished"));
    }
    if status != "success" {
        return Ok(Outcome::Ignored("artifact_pending"));
    }
    match artifact {
        "manifest" => {
            if matches!(row.status.as_str(), "ready" | "failed") {
                return Ok(Outcome::Ignored("build_finished"));
            }
            apply_manifest(db, project, id, &row, event, &stamp).await?;
            if try_ready(db, project, id, now).await? {
                publish(db, project, id, &row, &stamp).await?;
            }
            Ok(Outcome::Applied)
        }
        "sourceSize" => {
            let Some(size) = content_size(&event.data) else {
                return Ok(Outcome::Ignored("artifact_without_size"));
            };
            set_source_size(db, project, id, size, &stamp).await?;
            // A stat callback can land after the build ended; it only fills
            // the size, never reopens the outcome.
            Ok(Outcome::Applied)
        }
        "output" => {
            if matches!(row.status.as_str(), "ready" | "failed") {
                return Ok(Outcome::Ignored("build_finished"));
            }
            if let Some(size) = content_size(&event.data) {
                set_build_size(db, project, id, size, &stamp).await?;
            }
            if try_ready(db, project, id, now).await? {
                publish(db, project, id, &row, &stamp).await?;
            }
            Ok(Outcome::Applied)
        }
        _ => Ok(Outcome::Ignored("artifact_unhandled")),
    }
}

async fn exit(
    env: &Env,
    db: &D1Database,
    project: &str,
    id: &str,
    event: &Event,
    now: i64,
) -> Result<Outcome> {
    let Some(row) = load(db, project, id).await? else {
        return Ok(Outcome::Ignored("unknown_deployment"));
    };
    if row.status == "canceled" {
        return Ok(Outcome::Ignored("build_canceled"));
    }
    let stamp = iso(now)?;
    let duration = match event.data.get("durationSeconds").and_then(Value::as_f64) {
        Some(seconds) if seconds.is_finite() && seconds >= 0.0 => seconds.ceil() as i64,
        _ => {
            let started = row.build_started_at_ms.unwrap_or(row.created_at_ms);
            let elapsed = now.saturating_sub(started).div_euclid(1000).max(0);
            let timeout = build_timeout(env);
            if timeout > 0 { elapsed.min(timeout.saturating_add(300)) } else { elapsed }
        }
    };
    // Only an exit records runtime, and only once: a redelivered exit must not
    // rewrite a duration a later callback already settled.
    db.prepare(
        "UPDATE platform_compute_deployments
         SET document=json_set(document,'$.buildDuration',coalesce(json_extract(document,'$.buildDuration'),CAST(?3 AS INTEGER)),
                 '$.\"$updatedAt\"',?4)
         WHERE project_id=?1 AND id=?2 AND status<>'canceled'
           AND json_extract(document,'$.buildDuration') IS NULL",
    )
    .bind_refs([
        D1Type::Text(project),
        D1Type::Text(id),
        D1Type::Real(duration as f64),
        D1Type::Text(&stamp),
    ]
    .iter())?
    .run()
    .await?;
    if let Some(message) = exit_failure(&event.data) {
        if finalize_failed(db, project, id, now, &message).await? {
            publish(db, project, id, &row, &stamp).await?;
            return Ok(Outcome::Applied);
        }
        return Ok(Outcome::Ignored("build_finished"));
    }
    if try_ready(db, project, id, now).await? {
        publish(db, project, id, &row, &stamp).await?;
    }
    Ok(Outcome::Applied)
}

async fn complete(
    db: &D1Database,
    project: &str,
    id: &str,
    _event: &Event,
    now: i64,
) -> Result<Outcome> {
    let Some(row) = load(db, project, id).await? else {
        return Ok(Outcome::Ignored("unknown_deployment"));
    };
    if row.status == "canceled" {
        return Ok(Outcome::Ignored("build_canceled"));
    }
    if matches!(row.status.as_str(), "ready" | "failed") {
        return Ok(Outcome::Ignored("build_finished"));
    }
    let stamp = iso(now)?;
    let changed = db
        .prepare(
            "UPDATE platform_compute_deployments
             SET build_ended_at_ms=coalesce(build_ended_at_ms,?3),
                 document=json_set(document,
                     '$.buildEndedAt',coalesce(json_extract(document,'$.buildEndedAt'),?4),
                     '$.\"$updatedAt\"',?4)
             WHERE project_id=?1 AND id=?2 AND status NOT IN ('ready','failed','canceled')
             RETURNING id",
        )
        .bind_refs([
            D1Type::Text(project),
            D1Type::Text(id),
            D1Type::Real(now as f64),
            D1Type::Text(&stamp),
        ]
        .iter())?
        .first::<String>(Some("id"))
        .await?;
    if changed.is_none() {
        return Ok(Outcome::Ignored("build_finished"));
    }
    if try_ready(db, project, id, now).await? {
        publish(db, project, id, &row, &stamp).await?;
    }
    Ok(Outcome::Applied)
}

/// The reference join: exit 0, a delivered output artifact, a duration and an
/// end time, and for a site either a pinned adapter or a manifest that pins
/// one. Evidence lives in the inbox, so callbacks may arrive in any order.
async fn try_ready(db: &D1Database, project: &str, id: &str, now: i64) -> Result<bool> {
    let Some(row) = load(db, project, id).await? else { return Ok(false) };
    if matches!(row.status.as_str(), "ready" | "failed" | "canceled") {
        return Ok(false);
    }
    let model = model(&row);
    if model.get("buildDuration").and_then(Value::as_i64).is_none()
        || model.get("buildEndedAt").and_then(Value::as_str).unwrap_or("").is_empty()
    {
        return Ok(false);
    }
    let site = row.resource_kind == "site";
    if site && adapter(&row).is_empty() {
        return Ok(false);
    }
    let evidence = db
        .prepare(
            "SELECT
               (SELECT count(*) FROM platform_jobs_events
                WHERE project_id=?1 AND target_kind='deployment' AND target_id=?2
                  AND type='orchestrator.job.exit' AND status='applied'
                  AND json_extract(payload,'$.data.exitCode')=0
                  AND json_extract(payload,'$.data.error') IS NULL) AS exited,
               (SELECT count(*) FROM platform_jobs_events
                WHERE project_id=?1 AND target_kind='deployment' AND target_id=?2
                  AND type='orchestrator.job.artifact' AND status='applied'
                  AND json_extract(payload,'$.data.artifactId')='output'
                  AND json_extract(payload,'$.data.status')='success') AS output,
               (SELECT count(*) FROM platform_jobs_events
                WHERE project_id=?1 AND target_kind='deployment' AND target_id=?2
                  AND type='orchestrator.job.artifact' AND status='applied'
                  AND json_extract(payload,'$.data.artifactId')='manifest'
                  AND json_extract(payload,'$.data.status')='success') AS manifest",
        )
        .bind_refs([D1Type::Text(project), D1Type::Text(id)].iter())?
        .first::<Evidence>(None)
        .await?;
    let Some(evidence) = evidence else { return Ok(false) };
    if evidence.exited == 0 || evidence.output == 0 {
        return Ok(false);
    }
    if site && adapter(&row).is_empty() && evidence.manifest == 0 {
        return Ok(false);
    }
    let size = model.get("buildSize").and_then(Value::as_u64).unwrap_or(0);
    if !finalize_ready(db, project, id, now, size).await? {
        return Ok(false);
    }
    let stamp = iso(now)?;
    if model.get("activate").and_then(Value::as_bool) == Some(true) {
        activate(db, project, &row, id, &stamp).await?;
    }
    Ok(true)
}

async fn finalize_failed(db: &D1Database, project: &str, id: &str, now: i64, message: &str) -> Result<bool> {
    let stamp = iso(now)?;
    let mut message = message.to_owned();
    truncate(&mut message, 2_000);
    let trailer = format!("\n{message}\n");
    let changed = db
        .prepare(
            "UPDATE platform_compute_deployments
             SET status='failed',build_ended_at_ms=coalesce(build_ended_at_ms,?3),
                 document=json_set(document,'$.status','failed',
                     '$.buildEndedAt',coalesce(json_extract(document,'$.buildEndedAt'),?4),
                     '$.buildLogs',substr(coalesce(json_extract(document,'$.buildLogs'),'')||?5,-?6),
                     '$.\"$updatedAt\"',?4)
             WHERE project_id=?1 AND id=?2 AND status NOT IN ('ready','failed','canceled')
             RETURNING id",
        )
        .bind_refs([
            D1Type::Text(project),
            D1Type::Text(id),
            D1Type::Real(now as f64),
            D1Type::Text(&stamp),
            D1Type::Text(&trailer),
            D1Type::Integer(LOG_LIMIT as i32),
        ]
        .iter())?
        .first::<String>(Some("id"))
        .await?;
    Ok(changed.is_some())
}

async fn finalize_ready(db: &D1Database, project: &str, id: &str, now: i64, size: u64) -> Result<bool> {
    let stamp = iso(now)?;
    let clock = chrono::DateTime::from_timestamp_millis(now)
        .map(|time| time.format("%H:%M:%S").to_string())
        .unwrap_or_default();
    let trailer = format!(
        "\u{001b}[90m[{clock}] \u{001b}[90m[\u{001b}[0mappwrite\u{001b}[90m]\u{001b}[32m Deployment finished. \u{001b}[0m\n"
    );
    let changed = db
        .prepare(
            "UPDATE platform_compute_deployments
             SET status='ready',build_ended_at_ms=coalesce(build_ended_at_ms,?3),
                 document=json_set(document,'$.status','ready',
                     '$.buildEndedAt',coalesce(json_extract(document,'$.buildEndedAt'),?4),
                     '$.buildLogs',substr(coalesce(json_extract(document,'$.buildLogs'),'')||?5,-?6),
                     '$.buildSize',coalesce(json_extract(document,'$.buildSize'),CAST(?7 AS INTEGER)),
                     '$.totalSize',coalesce(json_extract(document,'$.buildSize'),CAST(?7 AS INTEGER))
                         +coalesce(json_extract(document,'$.sourceSize'),0),
                     '$.\"$updatedAt\"',?4)
             WHERE project_id=?1 AND id=?2 AND status NOT IN ('ready','failed','canceled')
             RETURNING id",
        )
        .bind_refs([
            D1Type::Text(project),
            D1Type::Text(id),
            D1Type::Real(now as f64),
            D1Type::Text(&stamp),
            D1Type::Text(&trailer),
            D1Type::Integer(LOG_LIMIT as i32),
            D1Type::Real(size as f64),
        ]
        .iter())?
        .first::<String>(Some("id"))
        .await?;
    if changed.is_none() {
        return Ok(false);
    }
    Ok(true)
}

async fn cancel(db: &D1Database, project: &str, id: &str, row: &DeploymentRow, now: i64) -> Result<Outcome> {
    let stamp = iso(now)?;
    let clock = chrono::DateTime::from_timestamp_millis(now)
        .map(|time| time.format("%H:%M:%S").to_string())
        .unwrap_or_default();
    let trailer = format!(
        "\u{001b}[90m[{clock}] \u{001b}[90m[\u{001b}[0mappwrite\u{001b}[90m]\u{001b}[33m Build has been canceled. \u{001b}[0m\n"
    );
    let started = row.build_started_at_ms.unwrap_or(row.created_at_ms);
    let duration = now.saturating_sub(started).div_euclid(1000).max(0);
    let changed = db
        .prepare(
            "UPDATE platform_compute_deployments
             SET status='canceled',build_ended_at_ms=coalesce(build_ended_at_ms,?3),
                 document=json_set(document,'$.status','canceled',
                     '$.buildDuration',coalesce(json_extract(document,'$.buildDuration'),CAST(?4 AS INTEGER)),
                     '$.buildEndedAt',coalesce(json_extract(document,'$.buildEndedAt'),?5),
                     '$.buildLogs',substr(coalesce(json_extract(document,'$.buildLogs'),'')||?6,-?7),
                     '$.\"$updatedAt\"',?5)
             WHERE project_id=?1 AND id=?2 AND status NOT IN ('ready','failed','canceled')
             RETURNING id",
        )
        .bind_refs([
            D1Type::Text(project),
            D1Type::Text(id),
            D1Type::Real(now as f64),
            D1Type::Real(duration as f64),
            D1Type::Text(&stamp),
            D1Type::Text(&trailer),
            D1Type::Integer(LOG_LIMIT as i32),
        ]
        .iter())?
        .first::<String>(Some("id"))
        .await?;
    if changed.is_none() {
        return Ok(Outcome::Ignored("build_finished"));
    }
    publish(db, project, id, row, &stamp).await?;
    Ok(Outcome::Applied)
}

async fn apply_manifest(
    db: &D1Database,
    project: &str,
    id: &str,
    row: &DeploymentRow,
    event: &Event,
    stamp: &str,
) -> Result<()> {
    if row.resource_kind != "site" || !adapter(row).is_empty() {
        return Ok(());
    }
    let files = manifest_files(&event.data);
    let ssr = files.iter().any(|file| file == "worker.json" || file.ends_with("/worker.json"));
    set_adapter(db, project, id, if ssr { "ssr" } else { "static" }, stamp).await
}

async fn set_adapter(db: &D1Database, project: &str, id: &str, value: &str, stamp: &str) -> Result<()> {
    db.prepare(
        "UPDATE platform_compute_deployments
         SET adapter=?3,document=json_set(document,'$.adapter',?3,'$.\"$updatedAt\"',?4)
         WHERE project_id=?1 AND id=?2 AND status<>'canceled'",
    )
    .bind_refs([
        D1Type::Text(project),
        D1Type::Text(id),
        D1Type::Text(value),
        D1Type::Text(stamp),
    ]
    .iter())?
    .run()
    .await?;
    Ok(())
}

async fn set_source_size(db: &D1Database, project: &str, id: &str, size: u64, stamp: &str) -> Result<()> {
    db.prepare(
        "UPDATE platform_compute_deployments
         SET document=json_set(document,'$.sourceSize',CAST(?3 AS INTEGER),
                 '$.totalSize',CAST(?3 AS INTEGER)+coalesce(json_extract(document,'$.buildSize'),0),
                 '$.\"$updatedAt\"',?4)
         WHERE project_id=?1 AND id=?2 AND status<>'canceled'",
    )
    .bind_refs([
        D1Type::Text(project),
        D1Type::Text(id),
        D1Type::Real(size as f64),
        D1Type::Text(stamp),
    ]
    .iter())?
    .run()
    .await?;
    Ok(())
}

async fn set_build_size(db: &D1Database, project: &str, id: &str, size: u64, stamp: &str) -> Result<()> {
    db.prepare(
        "UPDATE platform_compute_deployments
         SET document=json_set(document,'$.buildSize',CAST(?3 AS INTEGER),
                 '$.totalSize',CAST(?3 AS INTEGER)+coalesce(json_extract(document,'$.sourceSize'),0),
                 '$.\"$updatedAt\"',?4)
         WHERE project_id=?1 AND id=?2 AND status<>'canceled'",
    )
    .bind_refs([
        D1Type::Text(project),
        D1Type::Text(id),
        D1Type::Real(size as f64),
        D1Type::Text(stamp),
    ]
    .iter())?
    .run()
    .await?;
    Ok(())
}

/// Mirror the native build's activation: the deployment becomes the resource's
/// active one and a manual deployment rule follows it.
async fn activate(db: &D1Database, project: &str, row: &DeploymentRow, id: &str, stamp: &str) -> Result<()> {
    db.prepare(
        "UPDATE platform_compute_resources AS r
         SET active_deployment_id=d.id,
             document=json_set(r.document,'$.deploymentId',d.id,
                 '$.deploymentCreatedAt',json_extract(d.document,'$.\"$createdAt\"'),
                 '$.\"$updatedAt\"',?7)
         FROM platform_compute_deployments d
         WHERE (r.project_id,r.kind,r.id,r.source_sequence)=(?1,?4,?5,?6)
           AND (d.project_id,d.id,d.source_sequence)=(?1,?2,?3) AND d.status='ready'
           AND json_extract(d.document,'$.activate')=1",
    )
    .bind_refs([
        D1Type::Text(project),
        D1Type::Text(id),
        D1Type::Text(&row.source_sequence),
        D1Type::Text(&row.resource_kind),
        D1Type::Text(&row.resource_id),
        D1Type::Text(&row.resource_sequence),
        D1Type::Text(stamp),
    ]
    .iter())?
    .run()
    .await?;
    db.prepare(
        "UPDATE platform_proxy_rules
         SET document=json_set(document,'$.deploymentId',?2,'$.\"$updatedAt\"',?7),
             metadata=json_set(metadata,'$.deploymentInternalId',?6)
         WHERE project_id=?1 AND json_extract(document,'$.type')='deployment'
           AND json_extract(document,'$.trigger')='manual'
           AND json_extract(document,'$.deploymentResourceType')=?3
           AND json_extract(document,'$.deploymentResourceId')=?4
           AND CAST(json_extract(metadata,'$.deploymentResourceInternalId') AS TEXT)=?5
           AND coalesce(json_extract(document,'$.deploymentVcsProviderBranch'),'')=''",
    )
    .bind_refs([
        D1Type::Text(project),
        D1Type::Text(id),
        D1Type::Text(&row.resource_kind),
        D1Type::Text(&row.resource_id),
        D1Type::Text(&row.resource_sequence),
        D1Type::Text(&row.source_sequence),
        D1Type::Text(stamp),
    ]
    .iter())?
    .run()
    .await?;
    Ok(())
}

/// Announce a deployment outcome exactly the way the native build does, so
/// webhooks, realtime and function triggers see it.
async fn publish(db: &D1Database, project: &str, id: &str, row: &DeploymentRow, stamp: &str) -> Result<()> {
    db.prepare(
        "UPDATE platform_compute_resources
         SET document=json_set(document,'$.latestDeploymentStatus',
             (SELECT status FROM platform_compute_deployments WHERE project_id=?1 AND id=?5))
         WHERE (project_id,kind,id,source_sequence)=(?1,?2,?3,?4)
           AND json_extract(document,'$.latestDeploymentId')=?5",
    )
    .bind_refs([
        D1Type::Text(project),
        D1Type::Text(&row.resource_kind),
        D1Type::Text(&row.resource_id),
        D1Type::Text(&row.resource_sequence),
        D1Type::Text(id),
    ]
    .iter())?
    .run()
    .await?;
    let event = format!("{}s.{}.deployments.{id}.update", row.resource_kind, row.resource_id);
    let resource = format!("{}/{}", row.resource_kind, row.resource_id);
    db.prepare(
        "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT ?1,'',?3,'deployment.update',?4,document,?5
         FROM platform_compute_deployments WHERE project_id=?1 AND id=?2",
    )
    .bind_refs([
        D1Type::Text(project),
        D1Type::Text(id),
        D1Type::Text(&event),
        D1Type::Text(&resource),
        D1Type::Text(stamp),
    ]
    .iter())?
    .run()
    .await?;
    Ok(())
}

async fn load(db: &D1Database, project: &str, id: &str) -> Result<Option<DeploymentRow>> {
    db.prepare(
        "SELECT status,document,resource_kind,resource_id,resource_sequence,source_sequence,
                created_at_ms,build_started_at_ms
         FROM platform_compute_deployments WHERE project_id=?1 AND id=?2",
    )
    .bind_refs([D1Type::Text(project), D1Type::Text(id)].iter())?
    .first::<DeploymentRow>(None)
    .await
}

fn model(row: &DeploymentRow) -> Map<String, Value> {
    let mut model = compute_models::defaults("deployment").clone();
    if let Ok(Value::Object(stored)) = serde_json::from_str(&row.document) {
        model.extend(stored);
    }
    model
}

fn adapter(row: &DeploymentRow) -> String {
    model(row).get("adapter").and_then(Value::as_str).unwrap_or("").to_owned()
}

fn log_chunk(data: &Map<String, Value>) -> Option<String> {
    if let Some(lines) = data.get("lines").and_then(Value::as_array) {
        let lines = lines.iter().filter_map(Value::as_str).collect::<Vec<_>>();
        if !lines.is_empty() {
            return Some(format!("{}\n", lines.join("\n")));
        }
    }
    data.get("chunk").and_then(Value::as_str).filter(|chunk| !chunk.is_empty()).map(|chunk| format!("{chunk}\n"))
}

fn content_size(data: &Map<String, Value>) -> Option<u64> {
    match data.get("content") {
        Some(Value::Number(number)) => {
            number.as_u64().or_else(|| {
                number.as_f64().filter(|value| value.is_finite() && *value >= 0.0).map(|value| value as u64)
            })
        }
        Some(Value::String(value)) => value.parse().ok(),
        _ => None,
    }
    .filter(|size| *size > 0)
}

fn manifest_files(data: &Map<String, Value>) -> Vec<String> {
    let value = match data.get("content") {
        Some(Value::Object(_)) => data.get("content").cloned(),
        Some(Value::String(text)) => serde_json::from_str::<Value>(text).ok(),
        _ => None,
    };
    value
        .and_then(|value| value.get("files").cloned())
        .and_then(|files| files.as_array().cloned())
        .map(|files| files.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default()
}

fn error_code(data: &Map<String, Value>) -> Option<&str> {
    data.get("error").and_then(Value::as_object)?.get("code").and_then(Value::as_str)
}

fn error_message(data: &Map<String, Value>) -> Option<&str> {
    data.get("error").and_then(Value::as_object)?.get("message").and_then(Value::as_str)
}

fn exit_failure(data: &Map<String, Value>) -> Option<String> {
    let exit = data.get("exitCode").and_then(Value::as_i64);
    if let Some(error) = data.get("error").and_then(Value::as_object) {
        let code = error.get("code").and_then(Value::as_str).unwrap_or_default();
        let message = error.get("message").and_then(Value::as_str).unwrap_or_default();
        if code == "job_exit_nonzero" {
            return Some(format!("Build failed with exit code {}.", exit.unwrap_or(-1)));
        }
        if !message.is_empty() {
            let mut message = message.to_owned();
            truncate(&mut message, 2_000);
            return Some(message);
        }
        return Some("Build failed.".to_owned());
    }
    exit.filter(|code| *code != 0).map(|code| format!("Build failed with exit code {code}."))
}

fn artifact_message(model: &Map<String, Value>, code: Option<&str>, message: Option<&str>) -> String {
    match code {
        Some("archive_empty") => "The source archive is empty.".to_owned(),
        Some("archive_unknown_format") => "The source archive format is not recognized.".to_owned(),
        Some("archive_corrupt") => {
            "The source archive is corrupt or incomplete. Re-create it and try again.".to_owned()
        }
        Some("archive_path_invalid") => {
            "The source archive contains a path or link that points outside the archive.".to_owned()
        }
        Some("archive_layout_mismatch") => {
            "No files found in the source archive at the configured root directory.".to_owned()
        }
        Some("clone_failed") => {
            "Failed to clone the repository. Check that the repository and branch exist and are accessible."
                .to_owned()
        }
        Some("download_http_error") if model.get("type").and_then(Value::as_str) == Some("vcs") => match message {
            Some("Download failed with status 401" | "Download failed with status 403") => {
                "Access to the repository was denied. Check that it is still accessible to your Git installation."
                    .to_owned()
            }
            Some("Download failed with status 404") => {
                "The repository, branch or commit could not be found. Check that it still exists.".to_owned()
            }
            _ => INTERNAL_ERROR_MESSAGE.to_owned(),
        },
        _ => INTERNAL_ERROR_MESSAGE.to_owned(),
    }
}

async fn execution_log(db: &D1Database, project: &str, id: &str, event: &Event, now: i64) -> Result<Outcome> {
    let Some(chunk) = log_chunk(&event.data) else {
        return Ok(Outcome::Ignored("empty_log"));
    };
    let Some(status) = execution_status(db, project, id).await? else {
        return Ok(Outcome::Ignored("unknown_execution"));
    };
    if matches!(status.as_str(), "completed" | "failed") {
        return Ok(Outcome::Ignored("execution_finished"));
    }
    let stamp = iso(now)?;
    db.prepare(
        "UPDATE platform_function_executions
         SET response=json_set(response,
                 '$.logs',substr(coalesce(json_extract(response,'$.logs'),'')||?3,-?4),
                 '$.\"$updatedAt\"',?5)
         WHERE project_id=?1 AND id=?2
           AND json_extract(response,'$.status') NOT IN ('completed','failed')",
    )
    .bind_refs([
        D1Type::Text(project),
        D1Type::Text(id),
        D1Type::Text(&chunk),
        D1Type::Integer(EXECUTION_LOG_LIMIT as i32),
        D1Type::Text(&stamp),
    ]
    .iter())?
    .run()
    .await?;
    Ok(Outcome::Applied)
}

/// `orchestrator.deployment.response`: the async invocation behind an
/// execution finished. Status, response, headers, logs, errors and duration
/// land on the execution row.
async fn execution_response(db: &D1Database, project: &str, id: &str, event: &Event, now: i64) -> Result<Outcome> {
    let Some(status) = execution_status(db, project, id).await? else {
        return Ok(Outcome::Ignored("unknown_execution"));
    };
    if matches!(status.as_str(), "completed" | "failed") {
        return Ok(Outcome::Ignored("execution_finished"));
    }
    let data = &event.data;
    let status_code = data.get("statusCode").and_then(Value::as_i64);
    let error = error_message(data).map(str::to_owned);
    let failed = error.is_some() || status_code.is_none_or(|code| code >= 500);
    let body = response_body(data);
    let headers = response_headers(data);
    let logs = data.get("logs").and_then(Value::as_str).map(|logs| last(logs, EXECUTION_LOG_LIMIT));
    let duration = data
        .get("durationSeconds")
        .and_then(Value::as_f64)
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
        .unwrap_or(0.0);
    let deployment = data
        .get("deploymentId")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .or_else(|| event.meta_text("deploymentId"))
        .unwrap_or_default();
    let stamp = iso(now)?;
    let headers = serde_json::to_string(&headers)?;
    let logs = logs.as_deref().map_or(D1Type::Null, D1Type::Text);
    let deployment = if deployment.is_empty() { D1Type::Null } else { D1Type::Text(deployment) };
    db.prepare(
        "UPDATE platform_function_executions
         SET response=json_set(response,
                 '$.status',?3,'$.responseStatusCode',CAST(?4 AS INTEGER),
                 '$.responseHeaders',json(?5),'$.responseBody',?6,'$.errors',?7,
                 '$.duration',?8,'$.\"$updatedAt\"',?9,
                 '$.logs',coalesce(?10,json_extract(response,'$.logs')),
                 '$.deploymentId',coalesce(?11,json_extract(response,'$.deploymentId')))
         WHERE project_id=?1 AND id=?2
           AND json_extract(response,'$.status') NOT IN ('completed','failed')",
    )
    .bind_refs([
        D1Type::Text(project),
        D1Type::Text(id),
        D1Type::Text(if failed { "failed" } else { "completed" }),
        D1Type::Real(status_code.unwrap_or(0) as f64),
        D1Type::Text(&headers),
        D1Type::Text(&body),
        D1Type::Text(error.as_deref().unwrap_or("")),
        D1Type::Real(duration),
        D1Type::Text(&stamp),
        logs,
        deployment,
    ]
    .iter())?
    .run()
    .await?;
    // A jobs-service invocation is not a D1 function job; if one was reserved
    // for this execution, the callback supersedes it.
    db.prepare("DELETE FROM platform_function_jobs WHERE project_id=?1 AND execution_id=?2")
        .bind_refs([D1Type::Text(project), D1Type::Text(id)].iter())?
        .run()
        .await?;
    Ok(Outcome::Applied)
}

async fn execution_status(db: &D1Database, project: &str, id: &str) -> Result<Option<String>> {
    let response = db
        .prepare("SELECT response FROM platform_function_executions WHERE project_id=?1 AND id=?2")
        .bind_refs([D1Type::Text(project), D1Type::Text(id)].iter())?
        .first::<String>(Some("response"))
        .await?;
    let Some(response) = response else { return Ok(None) };
    let status = serde_json::from_str::<Value>(&response)
        .ok()
        .and_then(|response| response.get("status").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default();
    Ok(Some(status))
}

fn response_body(data: &Map<String, Value>) -> String {
    let Some(body) = data.get("body").and_then(Value::as_str) else {
        return String::new();
    };
    if data.get("bodyEncoding").and_then(Value::as_str) == Some("base64") {
        use base64::{Engine, engine::general_purpose::STANDARD};
        if let Ok(bytes) = STANDARD.decode(body) {
            return String::from_utf8_lossy(&bytes).into_owned();
        }
    }
    body.to_owned()
}

fn response_headers(data: &Map<String, Value>) -> Vec<Value> {
    let headers = data.get("responseHeaders").and_then(Value::as_object).or_else(|| {
        data.get("requestHeaders").and_then(Value::as_object)
    });
    let Some(headers) = headers else { return Vec::new() };
    headers
        .iter()
        .filter_map(|(name, value)| {
            let value = match value {
                Value::String(value) => value.clone(),
                Value::Array(values) => values.first().and_then(Value::as_str)?.to_owned(),
                _ => return None,
            };
            Some(json!({"name": name, "value": value}))
        })
        .collect()
}

fn last(value: &str, limit: usize) -> String {
    let mut value = value.to_owned();
    truncate(&mut value, limit);
    value
}

fn truncate(value: &mut String, limit: usize) {
    if value.len() <= limit {
        return;
    }
    let mut start = value.len() - limit;
    while !value.is_char_boundary(start) {
        start += 1;
    }
    value.drain(..start);
}

fn identifier(value: &str) -> bool {
    !value.is_empty() && value.len() <= ID_LIMIT && !value.chars().any(char::is_control)
}

fn build_timeout(env: &Env) -> i64 {
    origin::variable(env, "_APP_COMPUTE_BUILD_TIMEOUT")
        .or_else(|| origin::variable(env, "_APP_FUNCTIONS_BUILD_TIMEOUT"))
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(DEFAULT_BUILD_TIMEOUT_SECONDS)
        .clamp(1, 3600)
}

fn named_project(request: &Request) -> Result<Option<String>> {
    let url = request.url()?;
    let project = url
        .query_pairs()
        .filter(|(key, _)| key == "project")
        .last()
        .map(|(_, value)| value.into_owned())
        .or(request.headers().get("x-appwrite-project")?);
    Ok(project.filter(|project| !project.is_empty()))
}

async fn project_exists(db: &D1Database, project: &str) -> Result<bool> {
    Ok(db
        .prepare("SELECT 1 AS ok FROM platform_projects WHERE id=?1")
        .bind_refs([D1Type::Text(project)].iter())?
        .first::<i32>(Some("ok"))
        .await?
        .is_some())
}

/// An event that names a row of another project must be rejected, not stored:
/// the HMAC secret is instance-wide, so the callback URL's project and the
/// event's project have to agree.
async fn foreign(db: &D1Database, project: &str, target: &Target) -> Result<bool> {
    let (table, id) = match target {
        Target::Deployment(id) => ("platform_compute_deployments", id),
        Target::Execution(id) => ("platform_function_executions", id),
        Target::Unknown => return Ok(false),
    };
    let present = db
        .prepare(format!("SELECT 1 AS ok FROM {table} WHERE project_id=?1 AND id=?2"))
        .bind_refs([D1Type::Text(project), D1Type::Text(id)].iter())?
        .first::<i32>(Some("ok"))
        .await?;
    if present.is_some() {
        return Ok(false);
    }
    let elsewhere = db
        .prepare(format!("SELECT 1 AS ok FROM {table} WHERE id=?1 LIMIT 1"))
        .bind_refs([D1Type::Text(id)].iter())?
        .first::<i32>(Some("ok"))
        .await?;
    Ok(elsewhere.is_some())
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

fn forbidden() -> Result<Response> {
    http::error(403, "general_access_forbidden", "The job event does not belong to this project.")
}