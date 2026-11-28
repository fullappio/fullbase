use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
};

use futures_util::StreamExt;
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
    /// A wake for one outbox row: no other job, and a numeric outbox id.
    fn is_outbox_event(&self) -> bool {
        !self.schema
            && self.message_plan.is_none()
            && self.build.is_none()
            && self.function_schedule.is_none()
            && self.function_project.is_none()
            && !self.id.is_empty()
            && self.id.bytes().all(|byte| byte.is_ascii_digit())
    }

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

/// Called by the request that queued a schema change, after its commit: apply
/// one round at once, so a column or index on a small collection is ready in
/// the time of a request instead of waiting behind the event queue (LIM-96).
/// A change still pending, or a failed round, goes to the queue; the Cron
/// republishes any job left in `platform_schema_jobs`.
pub async fn announce_schema(env: &Env, id: String, apply_now: bool) {
    // Only a creation is applied at once. A delete or update stays asynchronous
    // like the reference worker: removing a column also removes its indexes,
    // and the reference still answers the index's own delete while that runs.
    if !apply_now {
        requeue_schema(env, id).await;
        return;
    }
    let applied = async { crate::schema_writes::apply(&env.d1("PLATFORM")?, &id).await }.await;
    match applied {
        Ok(false) => return,
        Ok(true) => (),
        Err(error) => {
            worker::console_error!("Schema change was not applied inline; the queue will retry it: {error}");
        }
    }
    requeue_schema(env, id).await;
}

async fn requeue_schema(env: &Env, id: String) {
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

/// The Cron recovery: rows still undispatched whose claim is missing or older
/// than [`REPUBLISH_AFTER_MS`] (a lost send, an exhausted retry), oldest first.
async fn publish_pending(env: &Env) -> Result<()> {
    let now = Date::now().as_millis() as f64;
    let pending = env
        .d1("PLATFORM")?
        .prepare(
            "UPDATE platform_outbox SET published_at_ms = ?1
             WHERE id IN (SELECT id FROM platform_outbox
                          WHERE dispatched_at IS NULL AND (published_at_ms IS NULL OR published_at_ms < ?1 - ?2)
                          ORDER BY id LIMIT 1000)
             RETURNING CAST(id AS TEXT) AS id",
        )
        .bind_refs([&D1Type::Real(now), &D1Type::Real(REPUBLISH_AFTER_MS)])?
        .all()
        .await?
        .results::<Delivery>()?;
    publish_deliveries(env, pending).await
}

/// After a write: claim and enqueue the project's rows nobody has published yet.
/// A row already claimed (by an earlier request or the Cron) is never sent again
/// from here, so a burst of writes sends each event once.
pub async fn publish_project(env: &Env, project: &str) -> Result<()> {
    let now = Date::now().as_millis() as f64;
    let pending = env
        .d1("PLATFORM")?
        .prepare(
            "UPDATE platform_outbox SET published_at_ms = ?2
             WHERE id IN (SELECT id FROM platform_outbox
                          WHERE project_id = ?1 AND dispatched_at IS NULL AND published_at_ms IS NULL
                          ORDER BY id LIMIT 100)
             RETURNING CAST(id AS TEXT) AS id",
        )
        .bind_refs([&D1Type::Text(project), &D1Type::Real(now)])?
        .all()
        .await?
        .results::<Delivery>()?;
    publish_deliveries(env, pending).await
}

/// A claimed row that is still undispatched after this long is republished by
/// the Cron: longer than a queue delivery with its retries (5 x 30 s).
const REPUBLISH_AFTER_MS: f64 = 300_000.0;

async fn publish_deliveries(env: &Env, mut pending: Vec<Delivery>) -> Result<()> {
    // `sendBatch` takes at most 100 messages per call.
    while !pending.is_empty() {
        let rest = pending.split_off(pending.len().min(100));
        env.queue("EVENTS")?.send_batch(pending).await?;
        pending = rest;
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
    // Schema changes first and in order: they gate the columns and indexes a
    // client is waiting for, and they must not queue behind an event burst.
    // Everything else runs a few at a time; each message is an independent
    // durable row, and D1 round trips, not D1 work, bound a sequential batch.
    let all = batch.messages()?;
    messages = all.len();
    let mut schema = Vec::new();
    let mut outbox = Vec::new();
    let mut rest = Vec::new();
    for message in &all {
        match serde_json::from_value::<Delivery>(message.body().clone()) {
            Ok(body) if body.schema => schema.push(message),
            Ok(body) if body.is_outbox_event() => outbox.push((message, body.id)),
            _ => rest.push(message),
        }
    }
    let signaled = RefCell::new(BTreeSet::new());
    let mut outcomes = Vec::with_capacity(messages);
    for message in schema {
        outcomes.push(handle(&env, &db, &queue, message, &signaled).await);
    }
    // Outbox events are settled together: one state read, one confirmation.
    outcomes.extend(dispatch_outbox(&env, &db, &outbox, &signaled).await);
    outcomes.extend(
        futures_util::stream::iter(rest.into_iter().map(|message| handle(&env, &db, &queue, message, &signaled)))
            .buffer_unordered(CONSUME_PARALLELISM)
            .collect::<Vec<_>>()
            .await,
    );
    for outcome in outcomes {
        match outcome {
            Handled::Acked => (),
            Handled::Retried => retried = true,
            Handled::Dropped => dropped = true,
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

/// How many non-schema messages of a batch run at once.
const CONSUME_PARALLELISM: usize = 6;

#[derive(Clone, Copy)]
enum Handled {
    Acked,
    Retried,
    Dropped,
}

/// One queue message: the body of the former sequential loop. Each arm acks or
/// retries its own message and reports which.
async fn handle(
    env: &Env,
    db: &D1Database,
    queue: &str,
    message: &worker::Message<serde_json::Value>,
    signaled: &RefCell<BTreeSet<String>>,
) -> Handled {
    match handle_message(env, db, queue, message, signaled).await {
        Ok(handled) => handled,
        Err(error) => {
            failed("a platform delivery", &safe_label(&message.id()), &error);
            message.retry();
            Handled::Retried
        }
    }
}

async fn handle_message(
    env: &Env,
    db: &D1Database,
    queue: &str,
    message: &worker::Message<serde_json::Value>,
    signaled: &RefCell<BTreeSet<String>>,
) -> Result<Handled> {
    let message_id = safe_label(&message.id());
    // Ack or retry from a job's own result.
    let settle = |what: &str, result: Result<()>| match result {
        Ok(()) => {
            message.ack();
            Handled::Acked
        }
        Err(error) => {
            failed(what, &message_id, &error);
            message.retry();
            Handled::Retried
        }
    };
    // A body that is valid JSON but not a Delivery (a string, an unrelated
    // object) must be acknowledged. An unacked message is retried forever
    // and stalls every message behind it in the local queue.
    let body: Delivery = match serde_json::from_value(message.body().clone()) {
        Ok(body) => body,
        Err(_) => {
            message.ack();
            worker::console_error!(
                "Dropped malformed platform delivery {} from queue {queue}: body is not a Delivery; replay from the D1 outbox or owning job table",
                &message_id
            );
            return Ok(Handled::Dropped);
        }
    };
    if let Some(wake) = &body.message_plan {
        return Ok(settle("a messaging delivery", dispatch::consume(env, db, wake).await));
    }
    if let Some(build) = &body.build {
        return Ok(settle("a deployment build", crate::compute_builds::consume(env, db, build).await));
    }
    if let Some(key) = &body.function_schedule {
        return Ok(settle("a function schedule", recurring::wake(env, db, key).await));
    }
    let id = body.id.as_str();
    if let Some(project) = &body.function_project {
        let result = crate::project::function_executions::jobs::consume(env, db, project, id).await;
        return Ok(settle("a function execution", result));
    }
    if body.schema {
        return Ok(match crate::schema_writes::apply(db, id).await {
            Ok(pending) => {
                message.ack();
                if pending {
                    requeue_schema(env, id.to_owned()).await;
                }
                Handled::Acked
            }
            Err(error) => settle("a schema change", Err(error)),
        });
    }

    // The outbox branch: decide from the durable row before event dispatch,
    // function fan-out or the realtime pulse. A duplicate wake for a settled
    // row costs one read and one ack.
    if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
        worker::console_error!("Dropped malformed platform event delivery {message_id}: outbox id is not an integer");
        return Ok(Handled::Dropped);
    }
    match outbox_state(db, id).await {
        Ok(Some(state)) if state.dispatched_at.is_some() => {
            message.ack();
            return Ok(Handled::Acked);
        }
        Ok(Some(state)) if state.logged != 0 => {
            return Ok(settle("a platform event confirmation", settle_outbox(db, id).await));
        }
        Ok(None) => {
            // Retention or project deletion removed the row after it was
            // published. There is nothing left to dispatch.
            message.ack();
            return Ok(Handled::Acked);
        }
        Ok(Some(_)) => (),
        Err(error) => return Ok(settle("the platform outbox state", Err(error))),
    }

    if let Err(error) = event_dispatch::schedule(env, db, id).await {
        return Ok(settle("function event deliveries", Err(error)));
    }
    let id_value = D1Type::Text(id);
    let project = match db.prepare("SELECT project_id FROM platform_outbox WHERE id = ?1").bind_refs([&id_value]) {
        Ok(statement) => statement.first::<String>(Some("project_id")).await,
        Err(error) => Err(error),
    };
    let project = match project {
        Ok(project) => project,
        Err(error) => return Ok(settle("the platform outbox project", Err(error))),
    };
    // One pulse per project and batch. Two messages of the same project in
    // flight together may both pulse; the realtime object only rereads its
    // outbox cursor, so a second pulse is harmless.
    if let Some(project) = project
        && !signaled.borrow().contains(&project)
    {
        if let Err(error) = crate::realtime::pulse(env, &project).await {
            return Ok(settle("the realtime notification", Err(error)));
        }
        signaled.borrow_mut().insert(project);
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
    let confirmed = db.batch(vec![record, confirm]).await.map(|_| ());
    Ok(settle("a platform event confirmation", confirmed))
}

/// The durable state of each outbox row of a batch, and whether its project has
/// any function subscribed to events (the only case that needs a function fan-out).
#[derive(Deserialize)]
struct OutboxBatchRow {
    id: String,
    project_id: String,
    dispatched: u8,
    logged: u8,
    functions: u8,
}

/// Settle a batch's outbox wakes with two D1 round trips when no function
/// listens: one state read for every row, one confirmation batch. Rows already
/// dispatched or pruned are acked, rows logged but unconfirmed are confirmed,
/// and the others get their function fan-out (only when the project has an
/// event-triggered function) and one realtime pulse per project first. A
/// failure retries only the messages it concerns.
async fn dispatch_outbox(
    env: &Env,
    db: &D1Database,
    items: &[(&worker::Message<serde_json::Value>, String)],
    signaled: &RefCell<BTreeSet<String>>,
) -> Vec<Handled> {
    let mut outcomes = vec![Handled::Acked; items.len()];
    if items.is_empty() {
        return outcomes;
    }
    let retry = |index: usize, what: &str, error: &worker::Error, outcomes: &mut Vec<Handled>| {
        failed(what, &safe_label(&items[index].0.id()), error);
        items[index].0.retry();
        outcomes[index] = Handled::Retried;
    };
    let ids = items.iter().map(|(_, id)| id.as_str()).collect::<Vec<_>>();
    let ids_json = serde_json::to_string(&ids).unwrap_or_else(|_| "[]".to_owned());
    let rows = async {
        db.prepare(
            "SELECT CAST(o.id AS TEXT) AS id, o.project_id, o.dispatched_at IS NOT NULL AS dispatched,
                    EXISTS (SELECT 1 FROM platform_event_log l WHERE l.outbox_id = o.id) AS logged,
                    EXISTS (SELECT 1 FROM platform_function_event_origins origin WHERE origin.outbox_id = o.id)
                    AND EXISTS (SELECT 1 FROM platform_compute_resources r
                                WHERE r.project_id = o.project_id AND r.kind = 'function'
                                  AND json_array_length(r.document, '$.events') > 0) AS functions
             FROM platform_outbox o WHERE o.id IN (SELECT CAST(value AS INTEGER) FROM json_each(?1))",
        )
        .bind_refs([&D1Type::Text(&ids_json)])?
        .all()
        .await?
        .results::<OutboxBatchRow>()
    }
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => {
            for index in 0..items.len() {
                retry(index, "the platform outbox state", &error, &mut outcomes);
            }
            return outcomes;
        }
    };
    let state = rows.into_iter().map(|row| (row.id.clone(), row)).collect::<BTreeMap<_, _>>();
    let mut confirm = Vec::new();
    for (index, (message, id)) in items.iter().enumerate() {
        let Some(row) = state.get(id) else {
            // Retention or project deletion removed the row after it was
            // published. There is nothing left to dispatch.
            message.ack();
            continue;
        };
        if row.dispatched != 0 {
            message.ack();
            continue;
        }
        if row.logged == 0 && row.functions != 0 {
            if let Err(error) = event_dispatch::schedule(env, db, id).await {
                retry(index, "function event deliveries", &error, &mut outcomes);
                continue;
            }
        }
        if row.logged == 0 && !signaled.borrow().contains(&row.project_id) {
            if let Err(error) = crate::realtime::pulse(env, &row.project_id).await {
                retry(index, "the realtime notification", &error, &mut outcomes);
                continue;
            }
            signaled.borrow_mut().insert(row.project_id.clone());
        }
        confirm.push(index);
    }
    if confirm.is_empty() {
        return outcomes;
    }
    let confirmed = confirm.iter().map(|&index| items[index].1.as_str()).collect::<Vec<_>>();
    let confirmed_json = serde_json::to_string(&confirmed).unwrap_or_else(|_| "[]".to_owned());
    let settled = async {
        let id_list = D1Type::Text(&confirmed_json);
        let record = db
            .prepare(
                "INSERT INTO platform_event_log (outbox_id, received_at)
                 SELECT id, strftime('%Y-%m-%dT%H:%M:%fZ', 'now') FROM platform_outbox
                 WHERE id IN (SELECT CAST(value AS INTEGER) FROM json_each(?1))
                 ON CONFLICT (outbox_id) DO NOTHING",
            )
            .bind_refs([&id_list])?;
        let mark = db
            .prepare(
                "UPDATE platform_outbox
                 SET dispatched_at = (SELECT received_at FROM platform_event_log WHERE outbox_id = platform_outbox.id)
                 WHERE id IN (SELECT CAST(value AS INTEGER) FROM json_each(?1)) AND dispatched_at IS NULL",
            )
            .bind_refs([&id_list])?;
        db.batch(vec![record, mark]).await.map(|_| ())
    }
    .await;
    for index in confirm {
        match &settled {
            Ok(()) => items[index].0.ack(),
            Err(error) => retry(index, "a platform event confirmation", error, &mut outcomes),
        }
    }
    outcomes
}
