//! Cron entry points for the retention matrix.
//!
//! `retention.rs` owns every retention statement, window and batch. This module
//! keeps the four names the Cron matrix in `events.rs` already calls, so the
//! scheduler does not need a new task:
//!
//! | Task | Interval | Retention group |
//! |---|---:|---|
//! | `maintenance.outbox` | 1 min | delivered outbox and audit windows |
//! | `maintenance.refresh_nonces` | 10 min | sessions, tokens, challenges, VCS state |
//! | `maintenance.delivery_plans` | 1 h | delivery journals, messages, VCS/console jobs |
//! | `maintenance.usage_events` | 1 h | logs, usage, compute and orphaned objects |
//!
//! `workers::run` renews the `cron.matrix` lease before each call, and every
//! statement is idempotent, so a lost acknowledgement replays into an empty
//! selection. Each family also records its own outcome under `retention.*` in
//! `platform_worker_jobs`; a failing family is visible there while the rest of
//! the group still runs.

#[path = "../retention.rs"]
mod retention;

use worker::{Env, Result};

/// Delivered platform events, the event log and the audit windows.
pub(crate) async fn outbox(env: &Env) -> Result<usize> {
    retention::outbox(env).await
}

/// Expired sessions, refresh nonces, tokens and challenges.
pub(crate) async fn refresh_nonces(env: &Env) -> Result<usize> {
    retention::auth(env).await
}

/// Terminal delivery journals, messages, VCS jobs and console stores.
pub(crate) async fn delivery_plans(env: &Env) -> Result<usize> {
    retention::delivery(env).await
}

/// Request logs, usage events, compute rows and objects with no D1 pointer.
pub(crate) async fn usage_events(env: &Env) -> Result<usize> {
    retention::logs(env).await
}
