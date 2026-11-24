//! Retention sweeps for rows that grow with every request: delivered platform
//! events, refresh nonces, finished messaging delivery journals and the local
//! usage series.
//!
//! The list cache, filtered operator runs, expired presences, MQTT connection
//! state, the push ledger, auth counters and MFA/OAuth2 challenges keep their
//! own sweeps in the modules that own the tables; the scheduler already calls
//! them. This module only adds rows those owners do not expire, so no sweep is
//! duplicated.
//!
//! `platform_outbox` is the realtime resume journal as well as the event queue:
//! a client reconnects with a cursor and replays from it. The default retention
//! is seven days, comfortably longer than any resume window, and a row is only
//! considered after the queue consumer recorded `dispatched_at`.

use worker::{Date, Env, Result, d1::D1Type};

use super::{DAY, observed, seconds};
use crate::account::iso;

const BATCH: i32 = 500;
const USAGE_BATCH: i32 = 2_000;
const EVENT_RETENTION: i64 = 7 * DAY / 1000;
const DELIVERY_RETENTION: i64 = 7 * DAY / 1000;
const USAGE_RETENTION: i64 = 180 * DAY / 1000;

/// Remove delivered events and their delivery records.
///
/// `platform_function_event_payloads` references the outbox with `ON DELETE
/// RESTRICT`, so a row whose payload is still waiting for a function job is
/// skipped instead of making the whole statement fail. The delivery record goes
/// first; both statements use the same predicate so a crash between them leaves
/// only the record for the next run.
pub(crate) async fn outbox(env: &Env) -> Result<usize> {
    let db = env.d1("PLATFORM")?;
    let retention = seconds(env, "_APP_MAINTENANCE_RETENTION_EVENTS", EVENT_RETENTION);
    let cutoff = iso(Date::now().as_millis() as i64 - retention * 1000)?;
    let deletable = r#"SELECT o.id FROM platform_outbox o
           WHERE o.dispatched_at IS NOT NULL AND o.dispatched_at<?1
             AND NOT EXISTS (SELECT 1 FROM platform_function_event_payloads p WHERE p.outbox_id=o.id)
           ORDER BY o.id LIMIT ?2"#;
    let log = db
        .prepare(format!("DELETE FROM platform_event_log WHERE outbox_id IN ({deletable})"))
        .bind_refs([&D1Type::Text(&cutoff), &D1Type::Integer(BATCH)])?;
    let events = db
        .prepare(format!("DELETE FROM platform_outbox WHERE id IN ({deletable})"))
        .bind_refs([&D1Type::Text(&cutoff), &D1Type::Integer(BATCH)])?;
    let results = db.batch(vec![log, events]).await?;
    Ok(results
        .iter()
        .skip(1)
        .filter_map(|result| result.meta().ok().flatten())
        .filter_map(|meta| meta.changes)
        .sum::<usize>())
}

/// Remove refresh nonces past their expiry. A nonce is single-use and useless
/// once its `expires_at_ms` passes, even while its session is still alive.
pub(crate) async fn refresh_nonces(env: &Env) -> Result<usize> {
    let result = env
        .d1("PLATFORM")?
        .prepare(
            r#"DELETE FROM platform_session_refresh WHERE rowid IN (
                   SELECT rowid FROM platform_session_refresh
                   WHERE expires_at_ms<CAST(unixepoch('subsec')*1000 AS INTEGER)
                   ORDER BY expires_at_ms LIMIT ?1)"#,
        )
        .bind_refs([&D1Type::Integer(BATCH)])?
        .run()
        .await?;
    observed(&result)
}

/// Remove the delivery journals of messages that reached a terminal state.
///
/// The message row keeps its visible result (`sent`/`failed`, totals and
/// errors); the per-recipient plan is only needed while delivery is running.
/// Only `ready`/`failed` plans whose message is terminal are touched, so a
/// plan that is still advancing, or a message still `processing`, is kept.
pub(crate) async fn delivery_plans(env: &Env) -> Result<usize> {
    let retention = seconds(env, "_APP_MAINTENANCE_RETENTION_DELIVERIES", DELIVERY_RETENTION);
    let cutoff = Date::now().as_millis() as i64 - retention * 1000;
    let result = env
        .d1("PLATFORM")?
        .prepare(
            r#"DELETE FROM platform_messaging_delivery_plans WHERE rowid IN (
                   SELECT p.rowid FROM platform_messaging_delivery_plans p
                   JOIN platform_messaging_messages m
                     ON (m.project_id,m.id,m.sequence)=(p.project_id,p.message_id,p.message_sequence)
                   WHERE p.phase IN ('ready','failed') AND m.status IN ('sent','failed')
                     AND p.touched_at_ms<?1
                   ORDER BY p.touched_at_ms LIMIT ?2)"#,
        )
        .bind_refs([&D1Type::Real(cutoff as f64), &D1Type::Integer(BATCH)])?
        .run()
        .await?;
    observed(&result)
}

/// Remove usage events older than the local retention. Gauges are kept: they
/// are written only when a value changes and hold the current aggregates.
pub(crate) async fn usage_events(env: &Env) -> Result<usize> {
    let retention = seconds(env, "_APP_MAINTENANCE_RETENTION_USAGE", USAGE_RETENTION);
    let cutoff = Date::now().as_millis() as i64 - retention * 1000;
    let result = env
        .d1("PLATFORM")?
        .prepare(
            r#"DELETE FROM platform_usage_events WHERE rowid IN (
                   SELECT rowid FROM platform_usage_events
                   WHERE time_ms<?1 ORDER BY time_ms LIMIT ?2)"#,
        )
        .bind_refs([&D1Type::Real(cutoff as f64), &D1Type::Integer(USAGE_BATCH)])?
        .run()
        .await?;
    observed(&result)
}
