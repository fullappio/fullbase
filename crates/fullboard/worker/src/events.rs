use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use worker::{
    BatchMessageBuilder, Context, Date, Env, MessageBatch, MessageBuilder, MessageExt, Result, ScheduleContext,
    ScheduledEvent,
    d1::{D1Database, D1Type},
    event,
};

use crate::project::function_executions::{
    event_dispatch,
    recurring::{self, ScheduleWake},
};
use crate::{
    compute_builds::BuildWake,
    messaging::dispatch::{self, Wake as MessageWake},
    observability::{ErrorCategory, LogConfig, QueueOutcome, queue_log, redact_text, safe_label},
};

#[path = "workers/mod.rs"]
mod workers;

#[derive(Default, Deserialize, Serialize)]
pub struct Delivery {
    id: String,
    #[serde(default)]
    schema: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    function_project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    function_schedule: Option<ScheduleWake>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    build: Option<BuildWake>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    message_plan: Option<MessageWake>,
}

impl Delivery {
    /// Which durable source owns this wake. The queue body is only a hint: the
    /// named row is the source of truth and the Cron recovery path replays it.
    fn kind(&self) -> &'static str {
        if self.message_plan.is_some() {
            "message_plan"
        } else if self.build.is_some() {
            "build"
        } else if self.function_schedule.is_some() {
            "function_schedule"
        } else if self.function_project.is_some() {
            "function_execution"
        } else if self.schema {
            "schema"
        } else {
            "event"
        }
    }
}

const DEAD_LETTER_SUFFIX: &str = "-dlq";
const DEAD_LETTER_LOCAL_SUFFIX: &str = "-dlq-local";

#[event(scheduled)]
pub async fn schedule(_event: ScheduledEvent, env: Env, _context: ScheduleContext) {
    let prune = async { crate::presences::prune(&env.d1("PLATFORM")?).await };
    if let Err(error) = prune.await {
        worker::console_error!("Failed to prune expired presences: {error}");
    }
    if let Err(error) = crate::transactions::operations::prune_expired(&env).await {
        worker::console_error!("Failed to prune expired transaction operation batches: {error}");
    }
    let prune_operators = async { crate::records::prune_filtered_operators(&env.d1("PLATFORM")?).await };
    if let Err(error) = prune_operators.await {
        worker::console_error!("Failed to prune expired filtered operator batches: {error}");
    }
    let prune_list_cache = async { crate::records::prune_list_cache(&env.d1("PLATFORM")?).await };
    if let Err(error) = prune_list_cache.await {
        worker::console_error!("Failed to prune expired cached list responses: {error}");
    }
    if let Err(error) = publish_pending(&env).await {
        worker::console_error!("Failed to schedule pending platform events: {error}");
    }
    if let Err(error) = crate::webhooks::drain(&env, None).await {
        worker::console_error!("Failed to deliver pending webhooks: {error}");
    }
    if let Err(error) = dispatch::announce(&env, None).await {
        worker::console_error!("Failed to enqueue due messaging deliveries: {error}");
    }
    if let Err(error) = dispatch::prune_push_ledger(&env).await {
        worker::console_error!("Failed to prune expired MQTT notifications: {error}");
    }
    if let Err(error) = crate::mqtt::prune(&env).await {
        worker::console_error!("Failed to prune expired MQTT connection state: {error}");
    }
    if let Err(error) = publish_schema_pending(&env).await {
        worker::console_error!("Failed to schedule pending schema changes: {error}");
    }
    if let Err(error) = crate::storage::collect_garbage(&env).await {
        worker::console_error!("Failed to collect deleted file objects: {error}");
    }
    if let Err(error) = crate::compute_builds::objects::collect_garbage(&env).await {
        worker::console_error!("Failed to collect abandoned deployment build objects: {error}");
    }
    if let Err(error) = crate::messaging::targets::prune_expired(&env).await {
        worker::console_error!("Failed to remove expired messaging targets: {error}");
    }
    if let Err(error) = crate::account::prune_attempts(&env).await {
        worker::console_error!("Failed to prune authentication counters: {error}");
    }
    if let Err(error) = crate::account::prune_devices(&env).await {
        worker::console_error!("Failed to prune expired login devices: {error}");
    }
    if let Err(error) = crate::account::prune_passkeys(&env).await {
        worker::console_error!("Failed to prune expired passkey requests: {error}");
    }
    if let Err(error) = crate::account::oauth2::prune(&env).await {
        worker::console_error!("Failed to prune expired OAuth2 flows: {error}");
    }
    if let Err(error) = crate::account::prune_oauth2_proofs(&env).await {
        worker::console_error!("Failed to prune expired OAuth2 login proofs: {error}");
    }
    if let Err(error) = crate::project::prune_sessions(&env).await {
        worker::console_error!("Failed to remove revoked project sessions: {error}");
    }
    if let Err(error) = crate::project::keys::prune(&env).await {
        worker::console_error!("Failed to remove expired ephemeral project keys: {error}");
    }
    if let Err(error) = crate::account::mfa::send_pending_email(&env).await {
        worker::console_error!("Failed to process pending MFA mail: {error}");
    }
    if let Err(error) = crate::account::email_tokens::maintain(&env).await {
        worker::console_error!("Failed to process pending account token mail: {error}");
    }
    if let Err(error) = crate::teams::send_pending_mail(&env).await {
        worker::console_error!("Failed to process pending team invitation mail: {error}");
    }
    if let Err(error) = crate::account::mfa::prune(&env).await {
        worker::console_error!("Failed to prune expired MFA challenges: {error}");
    }
    if let Err(error) = crate::project::proxy::scheduled(&env).await {
        worker::console_error!("Failed to schedule custom hostname reconciliation: {error}");
    }
    if let Err(error) = crate::project::site_logs::prune(&env).await {
        worker::console_error!("Failed to remove expired site request logs: {error}");
    }
    if let Err(error) = crate::project::function_executions::prune(&env).await {
        worker::console_error!("Failed to remove expired function execution logs: {error}");
    }
    if let Err(error) = event_dispatch::prune(&env).await {
        worker::console_error!("Failed to prune processed function events: {error}");
    }
    if let Err(error) = recurring::scheduled(&env).await {
        worker::console_error!("Failed to discover recurring function executions: {error}");
    }
    if let Err(error) = crate::project::function_executions::jobs::scheduled(&env).await {
        worker::console_error!("Failed to dispatch or recover function executions: {error}");
    }
    if let Err(error) = crate::compute_builds::scheduled(&env).await {
        worker::console_error!("Failed to recover or process native deployment builds: {error}");
    }
    if let Err(error) = crate::migrations::scheduled(&env).await {
        worker::console_error!("Failed to process claimed migration jobs: {error}");
    }

    // Bounded cleanup and aggregation that no queue message owns. The
    // `cron.matrix` lease single-flights this block across overlapping Cron
    // invocations; each task is gated by its own interval and records its
    // outcome in `platform_worker_jobs`.
    if let Some(lease) = workers::acquire(&env).await {
        let mut previous = workers::load(&env).await;
        workers::run(
            &env,
            &mut previous,
            &lease,
            "schedules.run",
            workers::MINUTE,
            workers::schedules::scheduled(&env),
        )
        .await;
        workers::run(
            &env,
            &mut previous,
            &lease,
            "deletes.sessions",
            10 * workers::MINUTE,
            workers::deletes::sessions(&env),
        )
        .await;
        workers::run(
            &env,
            &mut previous,
            &lease,
            "deletes.file_tokens",
            10 * workers::MINUTE,
            workers::deletes::file_tokens(&env),
        )
        .await;
        workers::run(&env, &mut previous, &lease, "deletes.exports", workers::HOUR, workers::deletes::exports(&env))
            .await;
        workers::run(
            &env,
            &mut previous,
            &lease,
            "deletes.deployments",
            workers::HOUR,
            workers::deletes::deployments(&env),
        )
        .await;
        workers::run(
            &env,
            &mut previous,
            &lease,
            "deletes.canceled_uploads",
            workers::HOUR,
            workers::deletes::canceled_uploads(&env),
        )
        .await;
        workers::run(
            &env,
            &mut previous,
            &lease,
            "database.transactions",
            10 * workers::MINUTE,
            workers::database::transactions(&env),
        )
        .await;
        workers::run(
            &env,
            &mut previous,
            &lease,
            "maintenance.outbox",
            workers::MINUTE,
            workers::maintenance::outbox(&env),
        )
        .await;
        workers::run(
            &env,
            &mut previous,
            &lease,
            "maintenance.refresh_nonces",
            10 * workers::MINUTE,
            workers::maintenance::refresh_nonces(&env),
        )
        .await;
        workers::run(
            &env,
            &mut previous,
            &lease,
            "maintenance.delivery_plans",
            workers::HOUR,
            workers::maintenance::delivery_plans(&env),
        )
        .await;
        workers::run(
            &env,
            &mut previous,
            &lease,
            "maintenance.usage_events",
            workers::HOUR,
            workers::maintenance::usage_events(&env),
        )
        .await;
        workers::run(
            &env,
            &mut previous,
            &lease,
            "certificates.hostnames",
            workers::HOUR,
            workers::certificates::maintain(&env),
        )
        .await;
        workers::run(
            &env,
            &mut previous,
            &lease,
            "stats.resources",
            10 * workers::MINUTE,
            workers::stats::resources(&env),
        )
        .await;
        workers::run(&env, &mut previous, &lease, "mail.backlog", workers::DAY, workers::mail::backlog(&env)).await;
        workers::release(&env, &lease).await;
    }
}

async fn publish_schema_pending(env: &Env) -> Result<()> {
    let pending = env
        .d1("PLATFORM")?
        .prepare("SELECT id FROM platform_schema_jobs ORDER BY queued_at, id LIMIT 100")
        .all()
        .await?
        .results::<Delivery>()?
        .into_iter()
        .map(|delivery| Delivery { schema: true, ..delivery })
        .collect::<Vec<_>>();
    if !pending.is_empty() {
        env.queue("EVENTS")?.send_batch(pending).await?;
    }
    Ok(())
}

pub async fn announce_schema(env: &Env, id: String) {
    if let Err(error) = send_schema(env, id).await {
        worker::console_error!("Failed to enqueue schema change; the scheduler will retry: {error}");
    }
}

async fn send_schema(env: &Env, id: String) -> Result<()> {
    env.queue("EVENTS")?.send(Delivery { id, schema: true, ..Delivery::default() }).await
}

pub(crate) async fn send_function_execution(env: &Env, project: &str, id: &str) -> Result<()> {
    env.queue("EVENTS")?
        .send(Delivery { id: id.to_owned(), function_project: Some(project.to_owned()), ..Delivery::default() })
        .await
}

pub(crate) async fn send_function_executions<'a>(
    env: &Env,
    project: &str,
    ids: impl IntoIterator<Item = &'a str>,
) -> Result<()> {
    let deliveries = ids
        .into_iter()
        .map(|id| Delivery { id: id.to_owned(), function_project: Some(project.to_owned()), ..Delivery::default() })
        .collect();
    publish_deliveries(env, deliveries).await
}

pub(crate) async fn send_builds(env: &Env, builds: Vec<BuildWake>) -> Result<()> {
    let pending = builds.into_iter().map(|build| Delivery { build: Some(build), ..Delivery::default() }).collect();
    publish_deliveries(env, pending).await
}

pub(crate) async fn defer_function_schedule(env: &Env, schedule: ScheduleWake, delay: u32) -> Result<()> {
    let wake = Delivery { function_schedule: Some(schedule), ..Delivery::default() };
    env.queue("EVENTS")?.send(MessageBuilder::new(wake).delay_seconds(delay).build()).await
}

pub(crate) async fn send_message_plans(env: &Env, wakes: Vec<(MessageWake, u32)>) -> Result<()> {
    if wakes.is_empty() {
        return Ok(());
    }
    let deliveries = wakes.into_iter().map(|(wake, delay)| {
        MessageBuilder::new(Delivery { message_plan: Some(wake), ..Delivery::default() }).delay_seconds(delay).build()
    });
    env.queue("EVENTS")?.send_batch(BatchMessageBuilder::new().messages(deliveries).build()).await
}

async fn publish_pending(env: &Env) -> Result<()> {
    let db = env.d1("PLATFORM")?;
    let pending = db
        .prepare("SELECT CAST(id AS TEXT) AS id FROM platform_outbox WHERE dispatched_at IS NULL ORDER BY id LIMIT 100")
        .all()
        .await?
        .results::<Delivery>()?;
    publish_deliveries(env, pending).await
}

pub async fn publish_project(env: &Env, project: &str) -> Result<()> {
    let pending = env
        .d1("PLATFORM")?
        .prepare(
            "SELECT CAST(id AS TEXT) AS id FROM platform_outbox
            WHERE project_id = ?1 AND dispatched_at IS NULL ORDER BY id LIMIT 100",
        )
        .bind_refs([&D1Type::Text(project)])?
        .all()
        .await?
        .results::<Delivery>()?;
    publish_deliveries(env, pending).await
}

async fn publish_deliveries(env: &Env, pending: Vec<Delivery>) -> Result<()> {
    if !pending.is_empty() {
        env.queue("EVENTS")?.send_batch(pending).await?;
    }
    Ok(())
}

/// A delivered outbox row plus the state a redelivery needs to decide whether
/// any side effect is still owed.
#[derive(Deserialize)]
struct OutboxState {
    dispatched_at: Option<String>,
    logged: u8,
}

/// The row's durable delivery state. A missing row means the event was pruned
/// (retention or project deletion), so a late redelivery is acknowledged
/// without replaying it.
async fn outbox_state(db: &D1Database, id: &str) -> Result<Option<OutboxState>> {
    db.prepare(
        "SELECT o.dispatched_at,
                EXISTS (SELECT 1 FROM platform_event_log l WHERE l.outbox_id = o.id) AS logged
         FROM platform_outbox o WHERE o.id = CAST(?1 AS INTEGER)",
    )
    .bind_refs([&D1Type::Text(id)])?
    .first::<OutboxState>(None)
    .await
}

/// Finish a delivery whose event log already exists but whose confirmation was
/// lost. This is the state a manual replay of a logged event produces; the log
/// timestamp stays the authoritative first receipt.
async fn settle_outbox(db: &D1Database, id: &str) -> Result<()> {
    db.prepare(
        "UPDATE platform_outbox
         SET dispatched_at = (SELECT received_at FROM platform_event_log WHERE outbox_id = ?1)
         WHERE id = ?1 AND dispatched_at IS NULL",
    )
    .bind_refs([&D1Type::Text(id)])?
    .run()
    .await?;
    Ok(())
}

/// A dead-letter queue is a parking lot, never a second dispatch path. The
/// documented topology names it with a `-dlq` suffix (local and production), so
/// the same Worker can be bound to it without re-running a build, a function
/// execution or a messaging plan.
fn is_dead_letter(queue: &str) -> bool {
    let queue = queue.trim().to_ascii_lowercase();
    queue.ends_with(DEAD_LETTER_SUFFIX) || queue.ends_with(DEAD_LETTER_LOCAL_SUFFIX)
}

/// Free-text delivery diagnostics: only a fixed label, a system message id and
/// the error after [`redact_text`]. The wake body, URLs, payloads, request
/// headers and `X-Appwrite-*` values never reach a log line.
fn failed(kind: &str, message: &str, error: &worker::Error) {
    worker::console_error!("Failed to process {kind} {message}: {}", redact_text(&error.to_string()));
}

/// Emit one `queue_batch` line per invocation. `queue_log` sanitizes the queue
/// name and keeps the free-form error out of the line.
fn log_batch(env: &Env, queue: &str, messages: usize, started: u64, outcome: QueueOutcome) {
    let config = LogConfig::from_env(|name| crate::origin::variable(env, name));
    let correlation = crate::identifiers::mutation_token().unwrap_or_default();
    let category = matches!(outcome, QueueOutcome::Dropped).then_some(ErrorCategory::Queue);
    if let Some(line) = queue_log(
        &config,
        queue,
        messages,
        Date::now().as_millis().saturating_sub(started),
        outcome,
        category,
        &correlation,
    ) {
        worker::console_log!("{line}");
    }
}

/// Consume one batch of platform wakes.
///
/// Delivery is at least once: every branch either reaches a durable row (the
/// outbox, a schema job, a function job, a build intent, a recurring schedule)
/// or is retried. The outbox branch checks the row before any side effect, so a
/// redelivery after a lost ack - or a simultaneous duplicate publish - does not
/// dispatch a function event or pulse realtime a second time. The log insert and
/// the `dispatched_at` confirmation share one D1 batch, so the row is either
/// fully settled or still pending for the next attempt.
///
/// A malformed or exhausted body is acknowledged and logged, never retried
/// forever; the owning table is the replay source. A batch arriving from a
/// `-dlq` queue is only logged and acknowledged: replay never re-executes the
/// original wake.
#[event(queue)]
pub async fn consume(batch: MessageBatch<serde_json::Value>, env: Env, _context: Context) -> Result<()> {
    let queue = batch.queue();
    let started = Date::now().as_millis();
    let mut messages = 0_usize;
    let mut retried = false;
    let mut dropped = false;

    if is_dead_letter(&queue) {
        for raw in batch.raw_iter() {
            messages += 1;
            let message = safe_label(&raw.id());
            let kind = worker::js_sys::JSON::stringify(&raw.body())
                .ok()
                .and_then(|text| text.as_string())
                .and_then(|text| serde_json::from_str::<Delivery>(&text).ok())
                .map(|body| body.kind().to_owned())
                .unwrap_or_else(|| "invalid".to_owned());
            worker::console_error!(
                "Dead-lettered platform delivery {message} ({kind}) from queue {queue}; the D1 outbox or owning job table is the replay source"
            );
        }
        batch.ack_all();
        log_batch(&env, &queue, messages, started, QueueOutcome::Dropped);
        return Ok(());
    }

    let db = env.d1("PLATFORM")?;
    let mut signaled = BTreeSet::new();
    for message in batch.messages()? {
        messages += 1;
        let message_id = safe_label(&message.id());
        // A body that is valid JSON but not a Delivery (a string, an unrelated
        // object) must be acknowledged. An unacked message is retried forever
        // and stalls every message behind it in the local queue.
        let body: Delivery = match serde_json::from_value(message.body().clone()) {
            Ok(body) => body,
            Err(_) => {
                dropped = true;
                message.ack();
                worker::console_error!(
                    "Dropped malformed platform delivery {} from queue {queue}: body is not a Delivery; replay from the D1 outbox or owning job table",
                    &message_id
                );
                continue;
            }
        };
        if let Some(wake) = &body.message_plan {
            match dispatch::consume(&env, &db, wake).await {
                Ok(()) => message.ack(),
                Err(error) => {
                    retried = true;
                    failed("a messaging delivery", &message_id, &error);
                    message.retry();
                }
            }
            continue;
        }
        if let Some(build) = &body.build {
            match crate::compute_builds::consume(&env, &db, build).await {
                Ok(()) => message.ack(),
                Err(error) => {
                    retried = true;
                    failed("a deployment build", &message_id, &error);
                    message.retry();
                }
            }
            continue;
        }
        if let Some(key) = &body.function_schedule {
            match recurring::wake(&env, &db, key).await {
                Ok(()) => message.ack(),
                Err(error) => {
                    retried = true;
                    failed("a function schedule", &message_id, &error);
                    message.retry();
                }
            }
            continue;
        }
        let id = body.id.as_str();
        if let Some(project) = &body.function_project {
            match crate::project::function_executions::jobs::consume(&env, &db, project, id).await {
                Ok(()) => message.ack(),
                Err(error) => {
                    retried = true;
                    failed("a function execution", &message_id, &error);
                    message.retry();
                }
            }
            continue;
        }
        if body.schema {
            match crate::schema_writes::apply(&db, id).await {
                Ok(pending) => {
                    message.ack();
                    if pending {
                        announce_schema(&env, id.to_owned()).await;
                    }
                }
                Err(error) => {
                    retried = true;
                    failed("a schema change", &message_id, &error);
                    message.retry();
                }
            }
            continue;
        }

        // The outbox branch: decide from the durable row before event dispatch,
        // function fan-out or the realtime pulse. A duplicate wake for a settled
        // row costs one read and one ack.
        if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
            dropped = true;
            worker::console_error!(
                "Dropped malformed platform event delivery {message_id}: outbox id is not an integer"
            );
            continue;
        }
        match outbox_state(&db, id).await {
            Ok(Some(state)) if state.dispatched_at.is_some() => {
                message.ack();
                continue;
            }
            Ok(Some(state)) if state.logged != 0 => {
                if let Err(error) = settle_outbox(&db, id).await {
                    retried = true;
                    failed("a platform event confirmation", &message_id, &error);
                    message.retry();
                    continue;
                }
                message.ack();
                continue;
            }
            Ok(None) => {
                // Retention or project deletion removed the row after it was
                // published. There is nothing left to dispatch.
                message.ack();
                continue;
            }
            Ok(Some(_)) => (),
            Err(error) => {
                retried = true;
                failed("the platform outbox state", &message_id, &error);
                message.retry();
                continue;
            }
        }

        if let Err(error) = event_dispatch::schedule(&env, &db, id).await {
            retried = true;
            failed("function event deliveries", &message_id, &error);
            message.retry();
            continue;
        }
        let id_value = D1Type::Text(id);
        let project = match db.prepare("SELECT project_id FROM platform_outbox WHERE id = ?1").bind_refs([&id_value]) {
            Ok(statement) => statement.first::<String>(Some("project_id")).await,
            Err(error) => Err(error),
        };
        let project = match project {
            Ok(project) => project,
            Err(error) => {
                retried = true;
                failed("the platform outbox project", &message_id, &error);
                message.retry();
                continue;
            }
        };
        if let Some(project) = project
            && !signaled.contains(&project)
        {
            if let Err(error) = crate::realtime::pulse(&env, &project).await {
                retried = true;
                failed("the realtime notification", &message_id, &error);
                message.retry();
                continue;
            }
            signaled.insert(project);
        }
        let record = db
            .prepare(
                "INSERT INTO platform_event_log (outbox_id, received_at)
                 SELECT id, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                 FROM platform_outbox WHERE id = ?1
                 ON CONFLICT (outbox_id) DO NOTHING",
            )
            .bind_refs([&id_value])?;
        let confirm = db
            .prepare(
                "UPDATE platform_outbox
                 SET dispatched_at = (SELECT received_at FROM platform_event_log WHERE outbox_id = ?1)
                 WHERE id = ?1 AND dispatched_at IS NULL",
            )
            .bind_refs([&id_value])?;
        match db.batch(vec![record, confirm]).await {
            Ok(_) => message.ack(),
            Err(error) => {
                retried = true;
                failed("a platform event confirmation", &message_id, &error);
                message.retry();
            }
        }
    }
    let outcome = if dropped {
        QueueOutcome::Dropped
    } else if retried {
        QueueOutcome::Retry
    } else {
        QueueOutcome::Ok
    };
    log_batch(&env, &queue, messages, started, outcome);
    Ok(())
}
