//! Durable work owned by the Cron scheduler in `events.rs`.
//!
//! Each task in this module is a bounded, idempotent statement or batch over D1
//! (and, for deployment staging, the R2 parts it releases through
//! `platform_storage_gc`). Nothing here is tied to a build, message or function
//! wake: the queue consumer keeps its own work and this module only fills the
//! gaps the reference closes with `worker-deletes`, `worker-maintenance`,
//! `worker-certificates`, `worker-stats-*` and the maintenance sweeps of
//! `worker-databases`.
//!
//! [`run`] enforces the per-task interval, catches the task error, and records
//! the outcome in `platform_worker_jobs`. The `cron.matrix` row is a lease:
//! only one invocation runs the matrix, the lease is renewed before each task
//! and released at the end, and an expired lease is taken over by the next
//! Cron. A task that throws is logged and recorded, and the rest of the matrix
//! continues. Intervals are aligned with the cost of each sweep, not with
//! correctness: every task tolerates being run at any time, and re-running a
//! sweep that already finished deletes nothing.
//!
//! `worker-screenshots` has no counterpart: this deployment has no screenshot
//! capture service, so deployment screenshot fields are preserved exactly as
//! imported and no capture, retry or clearing job is invented for them.
//! `worker-mails` has no queue either; mail is sent inline with a durable
//! per-message retry state, as documented in `workers::mail`.

pub(crate) mod certificates;
pub(crate) mod database;
pub(crate) mod deletes;
mod ledger;
pub(crate) mod mail;
pub(crate) mod maintenance;
pub(crate) mod schedules;
pub(crate) mod stats;

pub(crate) use ledger::Lease;

use std::collections::BTreeMap;
use std::future::Future;

use worker::{Date, Env, Result, d1::D1Result};

pub(crate) const MINUTE: i64 = 60_000;
pub(crate) const HOUR: i64 = 60 * MINUTE;
pub(crate) const DAY: i64 = 24 * HOUR;

/// The rows a statement reports. D1 counts rows written by triggers in the same
/// change figure, so a cleanup that also queues an R2 object reports both; the
/// ledger treats it as activity, not an exact row count.
pub(crate) fn observed(result: &D1Result) -> Result<usize> {
    Ok(result.meta()?.and_then(|meta| meta.changes).unwrap_or(0))
}

/// Read when every task last started. A missing table (a deployment that has
/// not applied migration 0119 yet) or a D1 error leaves the map empty, so every
/// task stays due and the tasks themselves report the real failure.
pub(crate) async fn load(env: &Env) -> BTreeMap<String, i64> {
    ledger::load(env).await
}

/// Try to become the only Cron invocation running the matrix.
pub(crate) async fn acquire(env: &Env) -> Option<Lease> {
    ledger::acquire(env).await
}

/// Give the matrix lease back. A stale holder (its lease already expired and
/// was taken over) updates nothing.
pub(crate) async fn release(env: &Env, lease: &Lease) {
    if let Err(error) = lease.release(env).await {
        worker::console_error!(
            "Could not release the Cron matrix lease: {}",
            crate::observability::redact_text(&error.to_string())
        );
    }
}

/// Execute one task when its interval has elapsed and record the outcome.
///
/// `last` is the map read by [`load`]; it is updated before the task runs so a
/// task cannot be selected twice in one Cron. The matrix lease is refreshed
/// before every task; once it is lost (expired and taken over), the remaining
/// tasks skip instead of racing the new owner. A crash before the task finishes
/// leaves the old `last_started_ms` in D1, so the task is due again on the next
/// Cron and resumes from its own idempotent statements.
pub(crate) async fn run<F>(
    env: &Env,
    last: &mut BTreeMap<String, i64>,
    lease: &Lease,
    name: &'static str,
    interval: i64,
    task: F,
) where
    F: Future<Output = Result<usize>>,
{
    let started = Date::now().as_millis() as i64;
    if last.get(name).is_some_and(|previous| started.saturating_sub(*previous) < interval) {
        return;
    }
    match lease.renew(env).await {
        Ok(true) => (),
        Ok(false) => {
            worker::console_log!("Cron matrix lease lost before task {name}; skipping the rest of this invocation");
            return;
        }
        Err(error) => {
            worker::console_error!(
                "Could not renew the Cron matrix lease before task {name}: {}",
                crate::observability::redact_text(&error.to_string())
            );
            return;
        }
    }
    last.insert(name.to_owned(), started);
    let outcome = task.await;
    let (observed, error) = match outcome {
        Ok(observed) => (observed, None),
        Err(error) => {
            worker::console_error!(
                "Scheduled task {name} failed: {}",
                crate::observability::redact_text(&error.to_string())
            );
            (0, Some(error.to_string()))
        }
    };
    if let Err(record) = ledger::finish(env, name, started, observed, error.as_deref()).await {
        worker::console_error!(
            "Could not record scheduled task {name}: {}",
            crate::observability::redact_text(&record.to_string())
        );
    }
}

/// Read a positive integer env value in seconds, or `default` when it is absent
/// or invalid. The caller applies the range clamp.
pub(crate) fn seconds(env: &Env, name: &str, default: i64) -> i64 {
    crate::origin::variable(env, name)
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(default)
}
