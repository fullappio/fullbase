//! Retention sweeps for the rows `docs/retention.md` says outlive their
//! intended window.
//!
//! The module is the retention authority for the Worker: it owns one bounded
//! statement per family, the retention variable, the batch limit and the
//! predicate that keeps a row referenced by a live job. `workers/maintenance.rs`
//! exposes the four entry points the Cron matrix already calls, so no new Cron
//! entry or `events.rs` change is needed:
//!
//! | Entry point (`maintenance`) | Interval | Families |
//! |---|---:|---|
//! | `outbox` | 1 min | delivered outbox, event log, audit windows |
//! | `refresh_nonces` | 10 min | sessions, nonces, file/account/OAuth tokens, MFA/passkey challenges, VCS state, device metadata |
//! | `delivery_plans` | 1 h | terminal delivery plans, webhook deliveries, messages, VCS jobs, transfers, migrations, notifications, invite mail |
//! | `usage_events` | 1 h | usage events, site/function logs, compute uploads/deployments, orphaned R2 avatars and function inputs |
//!
//! Every statement is a single `DELETE`/`UPDATE` over a range index, bounded by
//! a `LIMIT`, and guarded by an existence check for the job or resource that
//! still owns the row. Re-running a family after a lost acknowledgement is a
//! no-op: the second statement selects nothing. The outer `cron.matrix` lease in
//! `workers::run` single-flights a group across overlapping Cron invocations;
//! the families are also idempotent if that lease is taken over mid-group.
//!
//! Families already swept by the module that owns their table (the
//! `deletes::sessions` entry, `webhooks::drain`, `project::site_logs::prune`,
//! `project::function_executions::prune` and the account/VCS sweeps) are listed
//! here as well because this is the retention matrix. Those calls are bounded
//! too, and a row can only be deleted once, so the overlap is a no-op rather
//! than a second retention window. The audit windows were not read anywhere
//! before this module: `platform_outbox` rows with `audit_event<>''` are now
//! kept for `_APP_MAINTENANCE_RETENTION_AUDIT` (14 days) and console audit rows
//! for `_APP_MAINTENANCE_RETENTION_AUDIT_CONSOLE` (180 days), while event rows
//! without an audit entry keep the seven-day realtime resume window.
//!
//! Rows that a live job still references are never deleted:
//!
//! - an outbox row with a `platform_function_event_payloads` row is skipped
//!   (the foreign key is `ON DELETE RESTRICT`);
//! - a function execution with a `platform_function_jobs` row is skipped;
//! - a message with a delivery plan outside `ready`/`failed`, or a schedule
//!   that can still fire it, is skipped;
//! - a deployment that is the resource's `active_deployment_id` or
//!   `latestDeploymentId`, or whose build intent still holds a lease, is kept;
//! - only terminal VCS jobs (`done`/`failed` with `finished_at_ms`) expire; a
//!   `processing` row with a live lease is untouched;
//! - webhook deliveries are only expired after their terminal status, and an
//!   abandoned `pending`/`sending` row after the longer pending window.
//!
//! No statement deletes a `platform_projects` row and none adds a foreign key
//! or trigger: a project cascade is never blocked by retention. The two R2
//! families (avatars and function inputs) list a bounded page, compare the key
//! with its D1 pointer and delete only objects older than the grace period, so
//! an object written just before its row is visible is never collected.

use std::future::Future;

use serde::Deserialize;
use worker::{
    Bucket, Date, Env, Result,
    d1::{D1Database, D1Result, D1Type},
};

use crate::account::iso;

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;

const BATCH: i32 = 500;
const LOG_BATCH: i32 = 1_000;
const USAGE_BATCH: i32 = 2_000;
const COMPUTE_BATCH: i32 = 100;
const OUTBOX_DEFAULT_BATCH: i64 = 5_000;
const OUTBOX_MAX_BATCH: i64 = 50_000;

const EVENT_RETENTION: i64 = 7 * DAY / 1000;
const AUDIT_RETENTION: i64 = 14 * DAY / 1000;
const AUDIT_CONSOLE_RETENTION: i64 = 180 * DAY / 1000;
const DELIVERY_RETENTION: i64 = 7 * DAY / 1000;
const PENDING_RETENTION: i64 = 30 * DAY / 1000;
const MESSAGE_RETENTION: i64 = 30 * DAY / 1000;
const VCS_RETENTION: i64 = 7 * DAY / 1000;
const MIGRATION_RETENTION: i64 = 30 * DAY / 1000;
const NOTIFICATION_RETENTION: i64 = 90 * DAY / 1000;
const EXECUTION_RETENTION: i64 = 14 * DAY / 1000;
const USAGE_RETENTION: i64 = 180 * DAY / 1000;
const DEPLOYMENT_RETENTION: i64 = 30 * DAY / 1000;

const TRANSFER_GRACE: i64 = DAY / 1000;
const INVITE_GRACE: i64 = DAY / 1000;
const DANGLING_GRACE: i64 = DAY / 1000;

const OBJECT_BATCH: u32 = 100;
const OBJECT_GRACE: i64 = DAY;

/// Delivered outbox rows and the two audit windows.
pub(crate) async fn outbox(env: &Env) -> Result<usize> {
    let db = env.d1("PLATFORM")?;
    let now = now_ms();
    let events =
        clamp(seconds(env, "_APP_MAINTENANCE_RETENTION_EVENTS", EVENT_RETENTION), HOUR / 1000, 90 * DAY / 1000);
    let audit = clamp(seconds(env, "_APP_MAINTENANCE_RETENTION_AUDIT", AUDIT_RETENTION), HOUR / 1000, 365 * DAY / 1000);
    let console = clamp(
        seconds(env, "_APP_MAINTENANCE_RETENTION_AUDIT_CONSOLE", AUDIT_CONSOLE_RETENTION),
        DAY / 1000,
        3 * 365 * DAY / 1000,
    );
    let batch = outbox_batch(env);
    let events_cutoff = iso(now - events * 1000)?;
    let audit_cutoff = iso(now - audit * 1000)?;
    let console_cutoff = iso(now - console * 1000)?;

    let mut total = Total::default();
    total.add(env, "retention.outbox", expire_outbox(&db, "o.audit_event=''", &events_cutoff, &batch)).await;
    total
        .add(
            env,
            "retention.audit",
            expire_outbox(&db, "o.audit_event<>'' AND o.project_id<>'console'", &audit_cutoff, &batch),
        )
        .await;
    total
        .add(
            env,
            "retention.audit_console",
            expire_outbox(&db, "o.audit_event<>'' AND o.project_id='console'", &console_cutoff, &batch),
        )
        .await;
    total.finish()
}

/// Sessions, nonces, tokens, challenges and abandoned OAuth/VCS state.
pub(crate) async fn auth(env: &Env) -> Result<usize> {
    let db = env.d1("PLATFORM")?;
    let now = now_ms();
    let args = [D1Type::Real(now as f64), D1Type::Integer(BATCH)];
    let device_args = [D1Type::Real((now - DAY) as f64), D1Type::Integer(BATCH)];

    let mut total = Total::default();
    // The dedicated `deletes.sessions` task reports a blocked session deletion.
    // This pass keeps the family ledger row and the documented SQL, but its
    // failure must not make the shared maintenance task fail a second time.
    let started = now_ms();
    let sessions = prune(&db, SQL_SESSIONS, &args).await;
    let rows = match &sessions {
        Ok(rows) => *rows,
        Err(error) => {
            worker::console_error!("Retention family retention.sessions failed: {error}");
            0
        }
    };
    total.rows += rows;
    // Record the family without claiming the failure: the dedicated
    // deletes.sessions task is the one failure an operator sees.
    if let Err(record_error) = record(env, "retention.sessions", started, rows, None).await {
        worker::console_error!("Could not record retention family retention.sessions: {record_error}");
    }
    total.add(env, "retention.refresh_nonces", prune(&db, SQL_REFRESH_NONCES, &args)).await;
    total.add(env, "retention.file_tokens", prune(&db, SQL_FILE_TOKENS, &args)).await;
    total.add(env, "retention.account_tokens", prune(&db, SQL_ACCOUNT_TOKENS, &args)).await;
    total.add(env, "retention.mfa_challenges", prune(&db, SQL_MFA_CHALLENGES, &args)).await;
    total.add(env, "retention.passkey_challenges", prune(&db, SQL_PASSKEY_CHALLENGES, &args)).await;
    total.add(env, "retention.passkey_tokens", prune(&db, SQL_PASSKEY_TOKENS, &args)).await;
    total.add(env, "retention.oauth2_flows", prune(&db, SQL_OAUTH2_FLOWS, &args)).await;
    total.add(env, "retention.oauth2_proofs", prune(&db, SQL_OAUTH2_PROOFS, &args)).await;
    total.add(env, "retention.vcs_pkce", prune(&db, SQL_VCS_PKCE, &args)).await;
    total.add(env, "retention.vcs_state_locks", prune(&db, SQL_VCS_STATE_LOCKS, &args)).await;
    total.add(env, "retention.device_metadata", prune(&db, SQL_DEVICE_METADATA, &device_args)).await;
    total.finish()
}

/// Delivery journals, terminal messages and the VCS/console job stores.
pub(crate) async fn delivery(env: &Env) -> Result<usize> {
    let db = env.d1("PLATFORM")?;
    let now = now_ms();
    let plans =
        clamp(seconds(env, "_APP_MAINTENANCE_RETENTION_DELIVERIES", DELIVERY_RETENTION), HOUR / 1000, 90 * DAY / 1000);
    let pending = clamp(
        seconds(env, "_APP_MAINTENANCE_RETENTION_DELIVERIES_PENDING", PENDING_RETENTION),
        DAY / 1000,
        365 * DAY / 1000,
    );
    let messages =
        clamp(seconds(env, "_APP_MAINTENANCE_RETENTION_MESSAGES", MESSAGE_RETENTION), DAY / 1000, 365 * DAY / 1000);
    let vcs = clamp(seconds(env, "_APP_MAINTENANCE_RETENTION_VCS", VCS_RETENTION), HOUR / 1000, 90 * DAY / 1000);
    let migrations =
        clamp(seconds(env, "_APP_MAINTENANCE_RETENTION_MIGRATIONS", MIGRATION_RETENTION), DAY / 1000, 365 * DAY / 1000);
    let notifications =
        clamp(seconds(env, "_APP_MAINTENANCE_RETENTION_ALERTS", NOTIFICATION_RETENTION), DAY / 1000, 365 * DAY / 1000);

    let plans_cutoff = (now - plans * 1000) as f64;
    let pending_cutoff = (now - pending * 1000) as f64;
    let messages_cutoff = iso(now - messages * 1000)?;
    let vcs_cutoff = (now - vcs * 1000) as f64;
    let transfers_cutoff = (now - TRANSFER_GRACE * 1000) as f64;
    let migrations_cutoff = iso(now - migrations * 1000)?;
    let notifications_cutoff = iso(now - notifications * 1000)?;
    let dangling_cutoff = iso(now - DANGLING_GRACE * 1000)?;
    let invite_cutoff = (now - INVITE_GRACE * 1000) as f64;

    let mut total = Total::default();
    let plans_args = [D1Type::Real(plans_cutoff), D1Type::Integer(BATCH)];
    total.add(env, "retention.delivery_plans", prune(&db, SQL_DELIVERY_PLANS, &plans_args)).await;
    let webhook_args = [D1Type::Real(plans_cutoff), D1Type::Integer(BATCH)];
    total.add(env, "retention.webhook_deliveries", prune(&db, SQL_WEBHOOK_DELIVERIES, &webhook_args)).await;
    let webhook_pending_args = [D1Type::Real(pending_cutoff), D1Type::Integer(BATCH)];
    total.add(env, "retention.webhook_pending", prune(&db, SQL_WEBHOOK_PENDING, &webhook_pending_args)).await;
    let message_args = [D1Type::Text(messages_cutoff.as_str()), D1Type::Integer(BATCH)];
    total.add(env, "retention.messages", prune(&db, SQL_MESSAGES, &message_args)).await;
    let vcs_args = [D1Type::Real(vcs_cutoff), D1Type::Integer(BATCH)];
    total.add(env, "retention.vcs_jobs", prune(&db, SQL_VCS_JOBS, &vcs_args)).await;
    let transfer_args = [D1Type::Real(transfers_cutoff), D1Type::Integer(BATCH)];
    total.add(env, "retention.transfers", prune(&db, SQL_TRANSFERS, &transfer_args)).await;
    let migration_args = [D1Type::Text(migrations_cutoff.as_str()), D1Type::Real(now as f64), D1Type::Integer(BATCH)];
    total.add(env, "retention.migrations", prune(&db, SQL_MIGRATIONS, &migration_args)).await;
    let notification_args =
        [D1Type::Text(notifications_cutoff.as_str()), D1Type::Text(dangling_cutoff.as_str()), D1Type::Integer(BATCH)];
    total.add(env, "retention.notifications", prune(&db, SQL_NOTIFICATIONS, &notification_args)).await;
    let invite_args = [D1Type::Real(invite_cutoff), D1Type::Integer(BATCH)];
    total.add(env, "retention.invite_mail", prune(&db, SQL_INVITE_SANITIZE, &invite_args)).await;
    total.add(env, "retention.invite_rows", prune(&db, SQL_INVITE_DELETE, &invite_args)).await;
    total.finish()
}

/// Request logs, usage, terminal deployments and objects with no D1 pointer.
pub(crate) async fn logs(env: &Env) -> Result<usize> {
    let db = env.d1("PLATFORM")?;
    let now = now_ms();
    let executions =
        clamp(seconds(env, "_APP_MAINTENANCE_RETENTION_EXECUTION", EXECUTION_RETENTION), HOUR / 1000, 365 * DAY / 1000);
    let usage = clamp(seconds(env, "_APP_MAINTENANCE_RETENTION_USAGE", USAGE_RETENTION), DAY / 1000, 3650 * DAY / 1000);
    let deployments = clamp(
        seconds(env, "_APP_MAINTENANCE_RETENTION_DEPLOYMENTS", DEPLOYMENT_RETENTION),
        DAY / 1000,
        365 * DAY / 1000,
    );

    let executions_cutoff = (now - executions * 1000) as f64;
    let usage_cutoff = (now - usage * 1000) as f64;
    let deployments_cutoff = (now - deployments * 1000) as f64;

    let mut total = Total::default();
    let usage_args = [D1Type::Real(usage_cutoff), D1Type::Integer(USAGE_BATCH)];
    total.add(env, "retention.usage_events", prune(&db, SQL_USAGE_EVENTS, &usage_args)).await;
    let log_args = [D1Type::Real(executions_cutoff), D1Type::Integer(LOG_BATCH)];
    total.add(env, "retention.site_logs", prune(&db, SQL_SITE_LOGS, &log_args)).await;
    total.add(env, "retention.executions", prune(&db, SQL_EXECUTIONS, &log_args)).await;
    let upload_args = [D1Type::Integer(COMPUTE_BATCH), D1Type::Real(now as f64)];
    total.add(env, "retention.uploads", prune(&db, SQL_CANCELED_UPLOADS, &upload_args)).await;
    let deployment_args = [D1Type::Real(deployments_cutoff), D1Type::Real(now as f64), D1Type::Integer(COMPUTE_BATCH)];
    total.add(env, "retention.deployments", prune(&db, SQL_DEPLOYMENTS, &deployment_args)).await;
    total.add(env, "retention.objects", objects(env)).await;
    total.finish()
}

// ---------------------------------------------------------------------------
// Outbox
// ---------------------------------------------------------------------------

/// One outbox window: the event-log row first, then the outbox row.
///
/// `platform_event_log.outbox_id` references the outbox without a cascade and
/// `platform_function_event_payloads.outbox_id` is `ON DELETE RESTRICT`, so the
/// selection excludes rows that still have a function payload and the event-log
/// delete runs in the same batch before the outbox delete.
async fn expire_outbox(db: &D1Database, predicate: &str, cutoff: &str, batch: &D1Type<'_>) -> Result<usize> {
    let deletable = format!(
        r#"SELECT o.id FROM platform_outbox o
           WHERE {predicate} AND o.dispatched_at IS NOT NULL AND o.dispatched_at<?1
             AND NOT EXISTS (SELECT 1 FROM platform_function_event_payloads p WHERE p.outbox_id=o.id)
           ORDER BY o.dispatched_at,o.id LIMIT ?2"#
    );
    let log = db
        .prepare(format!("DELETE FROM platform_event_log WHERE outbox_id IN ({deletable})"))
        .bind_refs([&D1Type::Text(cutoff), batch])?;
    let events = db
        .prepare(format!("DELETE FROM platform_outbox WHERE id IN ({deletable})"))
        .bind_refs([&D1Type::Text(cutoff), batch])?;
    let results = db.batch(vec![log, events]).await?;
    Ok(results.get(1).and_then(|result| result.meta().ok().flatten()).and_then(|meta| meta.changes).unwrap_or(0))
}

fn outbox_batch(env: &Env) -> D1Type<'static> {
    let batch = crate::origin::variable(env, "_APP_MAINTENANCE_OUTBOX_BATCH")
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value >= 100)
        .unwrap_or(OUTBOX_DEFAULT_BATCH)
        .min(OUTBOX_MAX_BATCH);
    D1Type::Integer(batch as i32)
}

// ---------------------------------------------------------------------------
// Auth state
// ---------------------------------------------------------------------------

const SQL_SESSIONS: &str = r#"DELETE FROM platform_sessions WHERE rowid IN (
    SELECT rowid FROM platform_sessions
    WHERE expires_at_ms<?1 ORDER BY expires_at_ms LIMIT ?2)"#;

const SQL_REFRESH_NONCES: &str = r#"DELETE FROM platform_session_refresh WHERE rowid IN (
    SELECT rowid FROM platform_session_refresh
    WHERE expires_at_ms<?1 ORDER BY expires_at_ms LIMIT ?2)"#;

const SQL_FILE_TOKENS: &str = r#"DELETE FROM platform_file_tokens WHERE rowid IN (
    SELECT rowid FROM platform_file_tokens
    WHERE expires_at_ms IS NOT NULL AND expires_at_ms<?1
    ORDER BY expires_at_ms LIMIT ?2)"#;

/// Recovery, verification, login and generic tokens share the table; an expired
/// token is useless for every kind.
const SQL_ACCOUNT_TOKENS: &str = r#"DELETE FROM platform_account_tokens WHERE rowid IN (
    SELECT rowid FROM platform_account_tokens
    WHERE expires_at_ms<?1 ORDER BY expires_at_ms LIMIT ?2)"#;

const SQL_MFA_CHALLENGES: &str = r#"DELETE FROM platform_mfa_challenges WHERE rowid IN (
    SELECT rowid FROM platform_mfa_challenges
    WHERE expires_at_ms<?1 ORDER BY expires_at_ms LIMIT ?2)"#;

const SQL_PASSKEY_CHALLENGES: &str = r#"DELETE FROM platform_passkey_challenges WHERE rowid IN (
    SELECT rowid FROM platform_passkey_challenges
    WHERE expires_at_ms<?1 ORDER BY expires_at_ms LIMIT ?2)"#;

const SQL_PASSKEY_TOKENS: &str = r#"DELETE FROM platform_passkey_tokens WHERE rowid IN (
    SELECT rowid FROM platform_passkey_tokens
    WHERE expires_at_ms<?1 ORDER BY expires_at_ms LIMIT ?2)"#;

const SQL_OAUTH2_FLOWS: &str = r#"DELETE FROM platform_oauth2_flows WHERE rowid IN (
    SELECT rowid FROM platform_oauth2_flows
    WHERE expires_at_ms<?1 ORDER BY expires_at_ms LIMIT ?2)"#;

const SQL_OAUTH2_PROOFS: &str = r#"DELETE FROM platform_oauth2_login_proofs WHERE rowid IN (
    SELECT rowid FROM platform_oauth2_login_proofs
    WHERE expires_at_ms<?1 ORDER BY expires_at_ms LIMIT ?2)"#;

const SQL_VCS_PKCE: &str = r#"DELETE FROM platform_vcs_pkce WHERE rowid IN (
    SELECT rowid FROM platform_vcs_pkce
    WHERE expires_at_ms<?1 ORDER BY expires_at_ms LIMIT ?2)"#;

const SQL_VCS_STATE_LOCKS: &str = r#"DELETE FROM platform_vcs_state_locks WHERE rowid IN (
    SELECT rowid FROM platform_vcs_state_locks
    WHERE expires_at_ms<?1 ORDER BY expires_at_ms LIMIT ?2)"#;

/// A device whose session ended keeps the credential but no longer needs the
/// client IP or user agent that signed it in (`docs/privacy.md` P-13). An active
/// device and a device that signed in during the last day are untouched.
const SQL_DEVICE_METADATA: &str = r#"UPDATE platform_auth_devices SET client_metadata='{}'
WHERE rowid IN (
    SELECT rowid FROM platform_auth_devices
    WHERE active_user_id IS NULL AND client_metadata<>'{}' AND updated_at_ms<?1
    ORDER BY updated_at_ms LIMIT ?2)"#;

// ---------------------------------------------------------------------------
// Delivery journals and console stores
// ---------------------------------------------------------------------------

const SQL_DELIVERY_PLANS: &str = r#"DELETE FROM platform_messaging_delivery_plans WHERE rowid IN (
    SELECT p.rowid FROM platform_messaging_delivery_plans p
    JOIN platform_messaging_messages m
      ON (m.project_id,m.id,m.sequence)=(p.project_id,p.message_id,p.message_sequence)
    WHERE p.phase IN ('ready','failed') AND m.status IN ('sent','failed')
      AND p.touched_at_ms<?1
    ORDER BY p.touched_at_ms LIMIT ?2)"#;

const SQL_WEBHOOK_DELIVERIES: &str = r#"DELETE FROM platform_webhook_deliveries WHERE rowid IN (
    SELECT rowid FROM platform_webhook_deliveries
    WHERE status IN ('delivered','failed','skipped') AND created_at_ms<?1
    ORDER BY created_at_ms LIMIT ?2)"#;

const SQL_WEBHOOK_PENDING: &str = r#"DELETE FROM platform_webhook_deliveries WHERE rowid IN (
    SELECT rowid FROM platform_webhook_deliveries
    WHERE status IN ('pending','sending') AND created_at_ms<?1
    ORDER BY created_at_ms LIMIT ?2)"#;

/// A terminal message is deleted once its delivery journal is terminal and no
/// schedule can still fire it. The FTS row follows through the existing delete
/// trigger; the sequence high-water row is permanent.
const SQL_MESSAGES: &str = r#"DELETE FROM platform_messaging_messages WHERE rowid IN (
    SELECT m.rowid FROM platform_messaging_messages m
    WHERE m.status IN ('sent','failed') AND m.updated_at<?1
      AND NOT EXISTS (
          SELECT 1 FROM platform_messaging_delivery_plans p
          WHERE (p.project_id,p.message_id,p.message_sequence)=(m.project_id,m.id,m.sequence)
            AND p.phase NOT IN ('ready','failed'))
      AND NOT EXISTS (
          SELECT 1 FROM platform_schedules s
          WHERE s.project_id=m.project_id AND s.resource_type='message' AND s.resource_id=m.id)
    ORDER BY m.updated_at,m.sequence LIMIT ?2)"#;

/// Only a terminal job (`done`/`failed` with `finished_at_ms`) expires. A
/// `pending` row waiting for its retry deadline and a `processing` row holding a
/// live lease stay.
const SQL_VCS_JOBS: &str = r#"DELETE FROM platform_vcs_jobs WHERE rowid IN (
    SELECT rowid FROM platform_vcs_jobs
    WHERE status IN ('done','failed') AND finished_at_ms IS NOT NULL AND finished_at_ms<?1
    ORDER BY finished_at_ms LIMIT ?2)"#;

const SQL_TRANSFERS: &str = r#"DELETE FROM platform_project_transfers WHERE rowid IN (
    SELECT rowid FROM platform_project_transfers
    WHERE expires_at_ms<?1 ORDER BY expires_at_ms LIMIT ?2)"#;

/// A migration row is kept while a scheduler run holds its claim, and for the
/// configured window after a terminal status.
const SQL_MIGRATIONS: &str = r#"DELETE FROM platform_migrations WHERE rowid IN (
    SELECT rowid FROM platform_migrations
    WHERE status IN ('failed','completed') AND updated_at<?1 AND claim_until_ms<=?2
    ORDER BY updated_at LIMIT ?3)"#;

/// Two windows: the channel retention (`read` and unread alike) and the shorter
/// grace after the target project disappeared. `project_id` is the console
/// tenant, so a project delete cannot cascade these rows (`F-08`, `P-17`).
const SQL_NOTIFICATIONS: &str = r#"DELETE FROM platform_notifications WHERE sequence IN (
    SELECT n.sequence FROM platform_notifications n
    WHERE n.created_at<?1
       OR (n.target_project_id<>'' AND n.created_at<?2 AND NOT EXISTS (
               SELECT 1 FROM platform_projects p WHERE p.id=n.target_project_id))
    ORDER BY n.created_at,n.sequence LIMIT ?3)"#;

/// Once the invitation is terminal the recipient address and the sealed link are
/// no longer needed (`docs/privacy.md` P-23). The revision/digest identifiers
/// stay so a later invite can still be deduplicated.
const SQL_INVITE_SANITIZE: &str = r#"UPDATE platform_team_invite_mail SET destination='',content='{}'
WHERE rowid IN (
    SELECT rowid FROM platform_team_invite_mail
    WHERE state IN ('sent','failed') AND attempt_at_ms IS NOT NULL AND attempt_at_ms<?1
      AND (destination<>'' OR content<>'{}')
    ORDER BY attempt_at_ms LIMIT ?2)"#;

/// A confirmed member no longer needs the delivered invitation row at all.
const SQL_INVITE_DELETE: &str = r#"DELETE FROM platform_team_invite_mail WHERE rowid IN (
    SELECT q.rowid FROM platform_team_invite_mail q
    JOIN platform_memberships m ON (m.project_id,m.id)=(q.project_id,q.membership_id)
    WHERE m.confirmed=1 AND q.state IN ('sent','failed') AND q.attempt_at_ms IS NOT NULL
      AND q.attempt_at_ms<?1
    ORDER BY q.attempt_at_ms LIMIT ?2)"#;

// ---------------------------------------------------------------------------
// Request logs, usage and compute
// ---------------------------------------------------------------------------

const SQL_USAGE_EVENTS: &str = r#"DELETE FROM platform_usage_events WHERE rowid IN (
    SELECT rowid FROM platform_usage_events
    WHERE time_ms<?1 ORDER BY time_ms LIMIT ?2)"#;

const SQL_SITE_LOGS: &str = r#"DELETE FROM platform_site_logs WHERE sequence IN (
    SELECT sequence FROM platform_site_logs
    WHERE created_at_ms<?1 ORDER BY created_at_ms,sequence LIMIT ?2)"#;

/// An execution with a `platform_function_jobs` row is a live job: deleting the
/// execution would cascade the job.
const SQL_EXECUTIONS: &str = r#"DELETE FROM platform_function_executions WHERE sequence IN (
    SELECT e.sequence FROM platform_function_executions e
    WHERE e.created_at_ms<?1
      AND NOT EXISTS (
          SELECT 1 FROM platform_function_jobs j
          WHERE (j.project_id,j.execution_id)=(e.project_id,e.id))
    ORDER BY e.created_at_ms,e.sequence LIMIT ?2)"#;

const SQL_CANCELED_UPLOADS: &str = r#"DELETE FROM platform_compute_uploads WHERE rowid IN (
    SELECT u.rowid FROM platform_compute_uploads u
    JOIN platform_compute_deployments d ON (d.project_id,d.id)=(u.project_id,u.deployment_id)
    WHERE d.status IN ('failed','canceled','ready') AND u.received<u.parts
      AND NOT EXISTS (
          SELECT 1 FROM platform_compute_build_intents b
          WHERE (b.project_id,b.deployment_id)=(u.project_id,u.deployment_id) AND b.lease_until_ms>?2)
    ORDER BY u.created_at_ms LIMIT ?1)"#;

/// A terminal deployment is deleted only when it is neither the active nor the
/// latest deployment of its resource and no build intent still holds a lease.
/// Its uploads, parts and archives cascade; the part trigger queues the R2
/// fragments in `platform_storage_gc`.
const SQL_DEPLOYMENTS: &str = r#"DELETE FROM platform_compute_deployments WHERE rowid IN (
    SELECT d.rowid FROM platform_compute_deployments d
    WHERE d.status IN ('failed','canceled') AND d.created_at_ms<?1
      AND NOT EXISTS (
          SELECT 1 FROM platform_compute_resources r
          WHERE (r.project_id,r.kind,r.id,r.source_sequence)
                =(d.project_id,d.resource_kind,d.resource_id,d.resource_sequence)
            AND (r.active_deployment_id=d.id
                 OR json_extract(r.document,'$.latestDeploymentId')=d.id))
      AND NOT EXISTS (
          SELECT 1 FROM platform_compute_build_intents b
          WHERE (b.project_id,b.deployment_id)=(d.project_id,d.id) AND b.lease_until_ms>?2)
    ORDER BY d.created_at_ms,d.id LIMIT ?3)"#;

// ---------------------------------------------------------------------------
// R2 objects with no D1 pointer
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct CursorRow {
    cursor: String,
    revision: i64,
}

#[derive(Default)]
struct Cursor {
    value: String,
    revision: i64,
}

struct Avatar<'a> {
    project: Option<&'a str>,
    team: bool,
    owner: &'a str,
    photo: &'a str,
}

/// Bounded listing of the avatar bucket. Every key carries either the current
/// `{project}/avatars/{users|teams}/{owner}/{photo}` shape or the legacy
/// `_photos[_teams]/{owner}/{photo}` shape; the photo row is the D1 pointer. An
/// object is deleted only after a one-day grace period, so a write that has not
/// committed its photo row yet is never collected.
async fn objects(env: &Env) -> Result<usize> {
    let db = env.d1("PLATFORM")?;
    let mut deleted = 0;
    match env.bucket("AVATARS") {
        Ok(bucket) => deleted += avatars(&db, &bucket).await?,
        Err(_) => {
            worker::console_log!("Retention: the AVATARS binding is unavailable; orphaned avatar objects stay pending")
        }
    }
    match env.bucket("FUNCTIONS") {
        Ok(bucket) => deleted += function_inputs(&db, &bucket).await?,
        Err(_) => worker::console_log!(
            "Retention: the FUNCTIONS binding is unavailable; orphaned function inputs stay pending"
        ),
    }
    Ok(deleted)
}

async fn avatars(db: &D1Database, bucket: &Bucket) -> Result<usize> {
    let name = "retention.objects.avatars";
    let cursor = read_cursor(db, name).await?;
    let list = bucket.list().limit(OBJECT_BATCH);
    let list = if cursor.value.is_empty() { list } else { list.start_after(cursor.value.clone()) };
    let listed = list.execute().await?;
    let truncated = listed.truncated();
    let now = now_ms();
    let mut last = String::new();
    let mut doomed = Vec::new();
    for object in listed.objects() {
        let key = object.key();
        last.clone_from(&key);
        if object.uploaded().as_millis() as i64 + OBJECT_GRACE > now {
            continue;
        }
        let Some(avatar) = parse_avatar(&key) else { continue };
        if avatar_live(db, &avatar).await? {
            continue;
        }
        doomed.push(key);
    }
    let count = doomed.len();
    if count > 0 {
        bucket.delete_multiple(doomed.iter().map(String::as_str).collect()).await?;
    }
    write_cursor(db, name, &cursor, if truncated { &last } else { "" }).await?;
    Ok(count)
}

fn parse_avatar(key: &str) -> Option<Avatar<'_>> {
    let parts = key.split('/').collect::<Vec<_>>();
    match parts.as_slice() {
        ["_photos", owner, photo] => Some(Avatar { project: None, team: false, owner: *owner, photo: *photo }),
        ["_photos_teams", owner, photo] => Some(Avatar { project: None, team: true, owner: *owner, photo: *photo }),
        [project, "avatars", "users", owner, photo] => {
            Some(Avatar { project: Some(*project), team: false, owner: *owner, photo: *photo })
        }
        [project, "avatars", "teams", owner, photo] => {
            Some(Avatar { project: Some(*project), team: true, owner: *owner, photo: *photo })
        }
        _ => None,
    }
}

async fn avatar_live(db: &D1Database, avatar: &Avatar<'_>) -> Result<bool> {
    let table = if avatar.team { "platform_team_photos" } else { "platform_user_photos" };
    let column = if avatar.team { "team_id" } else { "user_id" };
    let sql = match avatar.project {
        Some(_) => format!("SELECT 1 AS live FROM {table} WHERE project_id=?1 AND {column}=?2 AND photo_id=?3 LIMIT 1"),
        None => format!("SELECT 1 AS live FROM {table} WHERE {column}=?1 AND photo_id=?2 LIMIT 1"),
    };
    let row = match avatar.project {
        Some(project) => {
            db.prepare(sql)
                .bind_refs([D1Type::Text(project), D1Type::Text(avatar.owner), D1Type::Text(avatar.photo)].iter())?
                .first::<i32>(Some("live"))
                .await?
        }
        None => {
            db.prepare(sql)
                .bind_refs([D1Type::Text(avatar.owner), D1Type::Text(avatar.photo)].iter())?
                .first::<i32>(Some("live"))
                .await?
        }
    };
    Ok(row.is_some())
}

/// Function input objects are staged under
/// `function-execution-inputs/{project}/{execution}.json`. The
/// `platform_function_input_gc` row is the pointer while the input is waiting,
/// and the `platform_function_jobs` row is the pointer while the execution runs.
async fn function_inputs(db: &D1Database, bucket: &Bucket) -> Result<usize> {
    let name = "retention.objects.inputs";
    let cursor = read_cursor(db, name).await?;
    let list = bucket.list().prefix("function-execution-inputs/").limit(OBJECT_BATCH);
    let list = if cursor.value.is_empty() { list } else { list.start_after(cursor.value.clone()) };
    let listed = list.execute().await?;
    let truncated = listed.truncated();
    let now = now_ms();
    let mut last = String::new();
    let mut doomed = Vec::new();
    for object in listed.objects() {
        let key = object.key();
        last.clone_from(&key);
        if object.uploaded().as_millis() as i64 + OBJECT_GRACE > now {
            continue;
        }
        let Some((project, execution)) = input_pointer(&key) else { continue };
        if input_live(db, project, execution).await? {
            continue;
        }
        doomed.push(key);
    }
    let count = doomed.len();
    if count > 0 {
        bucket.delete_multiple(doomed.iter().map(String::as_str).collect()).await?;
    }
    write_cursor(db, name, &cursor, if truncated { &last } else { "" }).await?;
    Ok(count)
}

fn input_pointer(key: &str) -> Option<(&str, &str)> {
    let rest = key.strip_prefix("function-execution-inputs/")?;
    let (project, file) = rest.split_once('/')?;
    let execution = file.strip_suffix(".json")?;
    (!project.is_empty() && !execution.is_empty() && !execution.contains('/')).then_some((project, execution))
}

async fn input_live(db: &D1Database, project: &str, execution: &str) -> Result<bool> {
    let row = db
        .prepare(
            r#"SELECT 1 AS live WHERE
                 EXISTS (SELECT 1 FROM platform_function_input_gc WHERE project_id=?1 AND execution_id=?2)
              OR EXISTS (SELECT 1 FROM platform_function_jobs WHERE project_id=?1 AND execution_id=?2)"#,
        )
        .bind_refs([D1Type::Text(project), D1Type::Text(execution)].iter())?
        .first::<i32>(Some("live"))
        .await?;
    Ok(row.is_some())
}

async fn read_cursor(db: &D1Database, name: &str) -> Result<Cursor> {
    let row = db
        .prepare("SELECT cursor,revision FROM platform_worker_jobs WHERE name=?1")
        .bind_refs([D1Type::Text(name)].iter())?
        .first::<CursorRow>(None)
        .await?;
    Ok(row.map_or_else(Cursor::default, |row| Cursor { value: row.cursor, revision: row.revision }))
}

/// Advance a listing cursor only while the row still carries the revision that
/// was read, so two overlapping Cron invocations cannot move it backwards.
async fn write_cursor(db: &D1Database, name: &str, read: &Cursor, next: &str) -> Result<()> {
    let updated = db
        .prepare(
            r#"UPDATE platform_worker_jobs SET cursor=?3,revision=revision+1
               WHERE name=?1 AND cursor=?2 AND revision=?4 RETURNING name"#,
        )
        .bind_refs(
            [
                D1Type::Text(name),
                D1Type::Text(read.value.as_str()),
                D1Type::Text(next),
                D1Type::Real(read.revision as f64),
            ]
            .iter(),
        )?
        .first::<String>(Some("name"))
        .await?;
    if updated.is_some() || !read.value.is_empty() || read.revision != 0 {
        return Ok(());
    }
    db.prepare(
        r#"INSERT INTO platform_worker_jobs(name,last_started_ms,last_finished_ms,runs,observed,cursor,revision)
           VALUES (?1,0,0,0,0,?2,1) ON CONFLICT(name) DO NOTHING"#,
    )
    .bind_refs([D1Type::Text(name), D1Type::Text(next)].iter())?
    .run()
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Bounded statement helpers
// ---------------------------------------------------------------------------

async fn prune(db: &D1Database, sql: &str, args: &[D1Type<'_>]) -> Result<usize> {
    let result = db.prepare(sql).bind_refs(args.iter())?.run().await?;
    observed(&result)
}

fn observed(result: &D1Result) -> Result<usize> {
    Ok(result.meta()?.and_then(|meta| meta.changes).unwrap_or(0))
}

fn seconds(env: &Env, name: &str, default: i64) -> i64 {
    crate::origin::variable(env, name)
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(default)
}

fn clamp(value: i64, min: i64, max: i64) -> i64 {
    value.max(min).min(max)
}

fn now_ms() -> i64 {
    Date::now().as_millis() as i64
}

/// Outcome of one family in a group. A failure is recorded in its own
/// `platform_worker_jobs` row and does not stop the rest of the group, so one
/// broken statement cannot starve every other retention family. The group
/// still reports an error to the Cron ledger once it is done.
#[derive(Default)]
struct Total {
    rows: usize,
    error: Option<String>,
}

impl Total {
    async fn add<F>(&mut self, env: &Env, name: &'static str, task: F)
    where
        F: Future<Output = Result<usize>>,
    {
        let started = now_ms();
        let outcome = task.await;
        let (rows, error) = match outcome {
            Ok(rows) => (rows, None),
            Err(error) => {
                worker::console_error!("Retention family {name} failed: {error}");
                (0, Some(error.to_string()))
            }
        };
        self.rows += rows;
        if self.error.is_none() {
            self.error.clone_from(&error);
        }
        if let Err(record) = record(env, name, started, rows, error.as_deref()).await {
            worker::console_error!("Could not record retention family {name}: {record}");
        }
    }

    fn finish(self) -> Result<usize> {
        match self.error {
            Some(error) => Err(worker::Error::RustError(error)),
            None => Ok(self.rows),
        }
    }
}

/// Per-family ledger row. The group keeps its existing `maintenance.*` row for
/// the Cron matrix; these rows make each retention window visible to an
/// operator without adding a column or a second scheduler entry.
async fn record(env: &Env, name: &str, started: i64, observed: usize, error: Option<&str>) -> Result<()> {
    let finished = now_ms();
    let success = if error.is_none() { D1Type::Real(finished as f64) } else { D1Type::Null };
    let failure = D1Type::Integer(i32::from(error.is_some()));
    env.d1("PLATFORM")?
        .prepare(
            r#"INSERT INTO platform_worker_jobs
                   (name,last_started_ms,last_finished_ms,last_success_ms,runs,failures,observed,last_error)
               VALUES (?1,CAST(?2 AS INTEGER),CAST(?3 AS INTEGER),CAST(?4 AS INTEGER),1,?5,CAST(?6 AS INTEGER),?7)
               ON CONFLICT(name) DO UPDATE SET
                   last_started_ms=CAST(?2 AS INTEGER),
                   last_finished_ms=CAST(?3 AS INTEGER),
                   last_success_ms=CASE WHEN ?4 IS NULL THEN platform_worker_jobs.last_success_ms
                                        ELSE CAST(?4 AS INTEGER) END,
                   runs=platform_worker_jobs.runs+1,
                   failures=CASE WHEN ?5=0 THEN max(platform_worker_jobs.failures-1,0)
                                 ELSE min(platform_worker_jobs.failures+1,1000) END,
                   observed=CAST(?6 AS INTEGER),
                   last_error=?7"#,
        )
        .bind_refs(
            [
                D1Type::Text(name),
                D1Type::Real(started as f64),
                D1Type::Real(finished as f64),
                success,
                failure,
                D1Type::Real(observed as f64),
                error.map_or(D1Type::Null, D1Type::Text),
            ]
            .iter(),
        )?
        .run()
        .await?;
    Ok(())
}
