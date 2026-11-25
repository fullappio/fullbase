//! The scheduled monitor evaluator.
//!
//! One Cron run claims a bounded page of due monitors and evaluates each
//! against a real check: usage monitors read the D1 readings in
//! `platform_monitor_usage_metrics`, and probe monitors run their HTTP, TCP,
//! DNS or SMTP check. The outcome is written to `platform_monitor_probe_signals`
//! and to the monitor's `result`/`latency`/`code`, then compared with the
//! monitor's threshold.
//!
//! ## Claim and lease
//!
//! A monitor is due when its `evaluated_at` is older than its cadence: the
//! reference interval for a probe, once a minute for a usage monitor. The
//! evaluator selects due candidates, re-checks the cadence in the Worker, and
//! claims each one with a compare-and-swap on `evaluated_at`:
//!
//! ```sql
//! UPDATE platform_monitors SET evaluated_at = :lease
//! WHERE project_id = :project AND id = :id AND enabled = 1
//!   AND evaluated_at IS :previous
//! ```
//!
//! The claim timestamp is the lease token. `evaluated_at` is also the cadence
//! clock, so the lease expires exactly when the monitor becomes due again: a
//! run that crashes after claiming delays the next check by one interval, and
//! an overlapping run cannot claim the same monitor before that. Every write
//! the evaluation makes is fenced on `evaluated_at = :lease` (and `enabled = 1`),
//! so a check that finishes after a takeover is dropped instead of overwriting
//! the newer evaluation. A monitor paused while its check runs therefore
//! records nothing and opens no alert.
//!
//! ## Limits
//!
//! `EVALUATE_BATCH` monitors per run, selected oldest-evaluated first, so the
//! next run resumes with the monitors this one did not reach. A monitor that
//! fails (a D1 error) is logged and the rest of the page continues; a probe
//! failure is a result, not an error.
//!
//! ## Alert transitions
//!
//! Entering `firing` opens one alert; staying firing folds the reading into the
//! open alert; recovering resolves it. The alert ID is derived from the
//! monitor's sequence and the claim timestamp, as the reference derives it from
//! `$sequence` and `evaluatedAt`; the insert is additionally guarded by "no
//! firing alert exists for this monitor", so a replay or an overlapping
//! evaluation opens at most one alert per firing. A monitor with no reading
//! (no usage rows in its window) keeps its status and open alert unchanged.

use chrono::{DateTime, NaiveDateTime};
use md5::{Digest, Md5};
use worker::{
    Date, Env, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use super::{
    ALERT_COLUMNS, AlertRow, CounterTotal, GAUGE_MAX_AGE_MS, LatestReading, MONITOR_COLUMNS, MonitorRow, USAGE_LAG_MS,
    alert_payload_sql, fetch_alert, probe,
};
use crate::account::iso;

/// Monitors one scheduled run evaluates.
const EVALUATE_BATCH: usize = 8;
/// Due candidates read per run. More than the batch so a candidate paused or
/// claimed between the read and the claim does not starve the page.
const EVALUATE_CANDIDATES: usize = 32;
/// Usage monitors have no Console interval; one minute matches the Cron floor.
const USAGE_INTERVAL_MS: i64 = 60_000;
/// The shortest cadence a probe can have, and the coarse SQL due filter.
const MIN_INTERVAL_MS: i64 = 30_000;
const MAX_INTERVAL_MS: i64 = 86_400_000;
/// Probe readings older than this are pruned when the next one is recorded.
const PROBE_RETENTION_MS: i64 = 300_000;

/// What one scheduled run did, for logs and proofs.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Evaluation {
    pub evaluated: usize,
    pub opened: usize,
    pub resolved: usize,
    pub failed: usize,
}

#[derive(Default)]
struct Outcome {
    opened: bool,
    resolved: bool,
}

enum Opening {
    Opened(AlertRow),
    Existing(AlertRow),
    None,
}

/// Evaluates a bounded page of enabled, due monitors.
pub async fn evaluate(env: &Env) -> Result<Evaluation> {
    let db = env.d1("PLATFORM")?;
    let now = Date::now().as_millis() as i64;
    let claim = iso(now)?;
    let coarse = iso(now - MIN_INTERVAL_MS)?;
    let candidates = db
        .prepare(format!(
            "SELECT {MONITOR_COLUMNS} FROM platform_monitors
             WHERE enabled=1 AND (evaluated_at IS NULL OR evaluated_at <= ?1)
             ORDER BY coalesce(evaluated_at,''), sequence, project_id, id
             LIMIT {EVALUATE_CANDIDATES}"
        ))
        .bind_refs([&D1Type::Text(&coarse)])?
        .all()
        .await?
        .results::<MonitorRow>()?;
    let mut evaluation = Evaluation::default();
    for candidate in &candidates {
        if evaluation.evaluated >= EVALUATE_BATCH {
            break;
        }
        if !due(candidate.evaluated_at.as_deref(), now, due_interval_ms(candidate)) {
            continue;
        }
        let Some(monitor) = claim_monitor(&db, candidate, &claim).await? else {
            continue;
        };
        evaluation.evaluated += 1;
        match evaluate_monitor(&db, &monitor, now, &claim).await {
            Ok(outcome) => {
                evaluation.opened += usize::from(outcome.opened);
                evaluation.resolved += usize::from(outcome.resolved);
            }
            Err(error) => {
                evaluation.failed += 1;
                worker::console_error!("Monitor {}/{} failed to evaluate: {error}", monitor.project_id, monitor.id);
            }
        }
    }
    Ok(evaluation)
}

/// The `workers::run` entry point: the number of rows the run observed, so the
/// Cron matrix can record the task in `platform_worker_jobs`. The detailed
/// counts stay in [`Evaluation`] for logs and proofs.
pub async fn scheduled(env: &Env) -> Result<usize> {
    let evaluation = evaluate(env).await?;
    Ok(evaluation.evaluated + evaluation.opened + evaluation.resolved)
}

/// A monitor is due when its last evaluation is at least one cadence old. A
/// missing or malformed timestamp is due: it was never evaluated here.
fn due(at: Option<&str>, now: i64, interval_ms: i64) -> bool {
    let Some(at) = at.and_then(timestamp) else {
        return true;
    };
    now.saturating_sub(at) >= interval_ms
}

/// Parses the two forms a monitor timestamp can take: the Worker's RFC 3339
/// (`2026-03-01T00:00:00.000Z`) and SQLite's space-separated form an import can
/// carry (`2026-03-01 00:00:00`).
fn timestamp(value: &str) -> Option<i64> {
    if let Ok(date) = DateTime::parse_from_rfc3339(value) {
        return Some(date.timestamp_millis());
    }
    NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.f")
        .or_else(|_| NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S"))
        .ok()
        .map(|date| date.and_utc().timestamp_millis())
}

fn due_interval_ms(monitor: &MonitorRow) -> i64 {
    if monitor.kind == "usage" {
        USAGE_INTERVAL_MS
    } else {
        (monitor.interval_seconds * 1000).clamp(MIN_INTERVAL_MS, MAX_INTERVAL_MS)
    }
}

/// Takes the lease for one monitor. The compare-and-swap on the exact
/// `evaluated_at` value read by the candidate query makes two overlapping runs
/// unable to claim the same monitor, even when the Worker-side due check raced.
async fn claim_monitor(db: &D1Database, candidate: &MonitorRow, claim: &str) -> Result<Option<MonitorRow>> {
    db.prepare(format!(
        "UPDATE platform_monitors SET evaluated_at=?3
         WHERE project_id=?1 AND id=?2 AND enabled=1 AND evaluated_at IS ?4
         RETURNING {MONITOR_COLUMNS}"
    ))
    .bind_refs([
        &D1Type::Text(&candidate.project_id),
        &D1Type::Text(&candidate.id),
        &D1Type::Text(claim),
        &candidate.evaluated_at.as_deref().map(D1Type::Text).unwrap_or(D1Type::Null),
    ])?
    .first(None)
    .await
}

async fn evaluate_monitor(db: &D1Database, monitor: &MonitorRow, now: i64, claim: &str) -> Result<Outcome> {
    let evaluated_at = iso(now)?;
    let (matches, value, result, latency, code, certificate) = if monitor.kind == "usage" {
        let Some(value) = measure_usage(db, monitor, now - USAGE_LAG_MS).await? else {
            // Nothing recorded to compare: neither a breach nor a recovery.
            db.prepare(
                "UPDATE platform_monitors SET value=NULL
                 WHERE project_id=?1 AND id=?2 AND enabled=1 AND evaluated_at=?3",
            )
            .bind_refs([&D1Type::Text(&monitor.project_id), &D1Type::Text(&monitor.id), &D1Type::Text(claim)])?
            .run()
            .await?;
            return Ok(Outcome::default());
        };
        (comparator_matches(&monitor.comparator, value, monitor.threshold), Some(value), None, None, None, None)
    } else {
        let check = probe::run(monitor).await;
        record_signal(db, monitor, now, claim, &check).await?;
        (
            check.result != "ok",
            None,
            Some(check.result.to_owned()),
            Some(check.latency_ms),
            check.code,
            check.certificate_expires_at,
        )
    };

    if matches {
        return open_or_continue(db, monitor, claim, &evaluated_at, value, result, latency, code, certificate).await;
    }
    if monitor.status == "firing" || !monitor.alert_id.is_empty() {
        return resolve_alert(
            db,
            monitor,
            claim,
            &evaluated_at,
            value,
            result.as_deref(),
            latency,
            code,
            certificate.as_deref(),
        )
        .await;
    }
    update_monitor_state(
        db,
        monitor,
        claim,
        "ok",
        value,
        "",
        monitor.triggered_at.as_deref(),
        result.as_deref(),
        latency,
        code,
        certificate.as_deref(),
        &evaluated_at,
    )
    .await?;
    Ok(Outcome::default())
}

/// Records the check in `platform_monitor_probe_signals` and prunes the
/// monitor's older readings in the same batch, so the signal table grows with
/// the monitors rather than with time. Both statements are fenced on the
/// lease: a monitor paused mid-check records nothing.
async fn record_signal(
    db: &D1Database,
    monitor: &MonitorRow,
    now: i64,
    claim: &str,
    check: &probe::Probe,
) -> Result<()> {
    let retention = (monitor.interval_seconds.max(60) * 3_000).max(PROBE_RETENTION_MS);
    db.batch(vec![
        db.prepare(
            "INSERT INTO platform_monitor_probe_signals
               (project_id,monitor_id,checked_at_ms,result,latency_ms,code,certificate_expires_at)
             SELECT ?1,?2,?3,?4,?5,?6,?7
             WHERE EXISTS (SELECT 1 FROM platform_monitors m
                           WHERE m.project_id=?1 AND m.id=?2 AND m.enabled=1 AND m.evaluated_at=?8)
             ON CONFLICT (project_id,monitor_id,checked_at_ms) DO UPDATE SET
               result=excluded.result, latency_ms=excluded.latency_ms, code=excluded.code,
               certificate_expires_at=excluded.certificate_expires_at",
        )
        .bind_refs([
            &D1Type::Text(&monitor.project_id),
            &D1Type::Text(&monitor.id),
            &D1Type::Real(now as f64),
            &D1Type::Text(check.result),
            &D1Type::Real(check.latency_ms as f64),
            &check.code.map(|value| D1Type::Real(value as f64)).unwrap_or(D1Type::Null),
            &check.certificate_expires_at.as_deref().map(D1Type::Text).unwrap_or(D1Type::Null),
            &D1Type::Text(claim),
        ])?,
        db.prepare(
            "DELETE FROM platform_monitor_probe_signals
             WHERE project_id=?1 AND monitor_id=?2 AND checked_at_ms<?3
               AND EXISTS (SELECT 1 FROM platform_monitors m
                           WHERE m.project_id=?1 AND m.id=?2 AND m.enabled=1 AND m.evaluated_at=?4)",
        )
        .bind_refs([
            &D1Type::Text(&monitor.project_id),
            &D1Type::Text(&monitor.id),
            &D1Type::Real((now - retention) as f64),
            &D1Type::Text(claim),
        ])?,
    ])
    .await?;
    Ok(())
}

fn metric_kind(metric: &str) -> MetricKind {
    match metric {
        "realtime.connections" | "users.mau" | "databases.storage" | "storage" | "files.storage" => MetricKind::Gauge,
        "users" => MetricKind::Growth,
        _ => MetricKind::Counter,
    }
}

enum MetricKind {
    Counter,
    Gauge,
    Growth,
}

fn comparator_matches(comparator: &str, value: f64, threshold: f64) -> bool {
    match comparator {
        "greaterThan" => value > threshold,
        "greaterThanEqual" => value >= threshold,
        "lessThan" => value < threshold,
        "lessThanEqual" => value <= threshold,
        _ => false,
    }
}

fn worse(comparator: &str, value: f64, peak: f64) -> bool {
    match comparator {
        "lessThan" | "lessThanEqual" => value < peak,
        _ => value > peak,
    }
}

/// The reading a usage monitor compares: a counter summed over its window, a
/// gauge's latest sample, or a gauge's growth over the window. No rows means no
/// reading at all; the caller leaves the monitor and its alert untouched.
async fn measure_usage(db: &D1Database, monitor: &MonitorRow, end: i64) -> Result<Option<f64>> {
    let project_scope = monitor.resource_type == "project";
    let kind = metric_kind(&monitor.metric);
    let since = end - monitor.window_seconds * 1000;
    match kind {
        MetricKind::Counter => {
            let sql = if project_scope {
                "SELECT sum(value) AS total, count(*) AS samples FROM platform_monitor_usage_metrics
                 WHERE project_id=?1 AND metric=?2 AND resource_type IN ('', 'project')
                   AND kind='counter' AND time_ms>=?3 AND time_ms<?4"
            } else {
                "SELECT sum(value) AS total, count(*) AS samples FROM platform_monitor_usage_metrics
                 WHERE project_id=?1 AND metric=?2 AND resource_type=?3 AND resource_id=?4
                   AND kind='counter' AND time_ms>=?5 AND time_ms<?6"
            };
            let total = if project_scope {
                db.prepare(sql)
                    .bind_refs([
                        &D1Type::Text(&monitor.project_id),
                        &D1Type::Text(&monitor.metric),
                        &D1Type::Real(since as f64),
                        &D1Type::Real(end as f64),
                    ])?
                    .first::<CounterTotal>(None)
                    .await?
            } else {
                db.prepare(sql)
                    .bind_refs([
                        &D1Type::Text(&monitor.project_id),
                        &D1Type::Text(&monitor.metric),
                        &D1Type::Text(&monitor.resource_type),
                        &D1Type::Text(&monitor.resource_id),
                        &D1Type::Real(since as f64),
                        &D1Type::Real(end as f64),
                    ])?
                    .first::<CounterTotal>(None)
                    .await?
            };
            Ok(total.filter(|total| total.samples > 0).map(|total| total.total.unwrap_or_default().max(0.0)))
        }
        MetricKind::Gauge => {
            let sql = if project_scope {
                "SELECT kind,value,time_ms FROM platform_monitor_usage_metrics
                 WHERE project_id=?1 AND metric=?2 AND resource_type IN ('', 'project')
                   AND time_ms<=?3 AND time_ms>=?4 ORDER BY time_ms DESC LIMIT 1"
            } else {
                "SELECT kind,value,time_ms FROM platform_monitor_usage_metrics
                 WHERE project_id=?1 AND metric=?2 AND resource_type=?3 AND resource_id=?4
                   AND time_ms<=?5 AND time_ms>=?6 ORDER BY time_ms DESC LIMIT 1"
            };
            let latest = if project_scope {
                db.prepare(sql)
                    .bind_refs([
                        &D1Type::Text(&monitor.project_id),
                        &D1Type::Text(&monitor.metric),
                        &D1Type::Real(end as f64),
                        &D1Type::Real((end - GAUGE_MAX_AGE_MS) as f64),
                    ])?
                    .first::<LatestReading>(None)
                    .await?
            } else {
                db.prepare(sql)
                    .bind_refs([
                        &D1Type::Text(&monitor.project_id),
                        &D1Type::Text(&monitor.metric),
                        &D1Type::Text(&monitor.resource_type),
                        &D1Type::Text(&monitor.resource_id),
                        &D1Type::Real(end as f64),
                        &D1Type::Real((end - GAUGE_MAX_AGE_MS) as f64),
                    ])?
                    .first::<LatestReading>(None)
                    .await?
            };
            Ok(latest.map(|latest| latest.value.max(0.0)))
        }
        MetricKind::Growth => {
            let Some(latest) = latest_gauge(db, monitor, end, Some(end - GAUGE_MAX_AGE_MS)).await? else {
                return Ok(None);
            };
            let before = latest_gauge(db, monitor, since, None).await?;
            let previous = before.map_or(0.0, |reading| reading.value);
            Ok(Some((latest.value - previous).max(0.0)))
        }
    }
}

async fn latest_gauge(
    db: &D1Database,
    monitor: &MonitorRow,
    at: i64,
    floor: Option<i64>,
) -> Result<Option<LatestReading>> {
    let project_scope = monitor.resource_type == "project";
    let floor_value = floor.unwrap_or(i64::MIN);
    let sql = if project_scope {
        "SELECT kind,value,time_ms FROM platform_monitor_usage_metrics
         WHERE project_id=?1 AND metric=?2 AND resource_type IN ('', 'project')
           AND kind='gauge' AND time_ms<=?3 AND time_ms>=?4 ORDER BY time_ms DESC LIMIT 1"
    } else {
        "SELECT kind,value,time_ms FROM platform_monitor_usage_metrics
         WHERE project_id=?1 AND metric=?2 AND resource_type=?3 AND resource_id=?4
           AND kind='gauge' AND time_ms<=?5 AND time_ms>=?6 ORDER BY time_ms DESC LIMIT 1"
    };
    if project_scope {
        db.prepare(sql)
            .bind_refs([
                &D1Type::Text(&monitor.project_id),
                &D1Type::Text(&monitor.metric),
                &D1Type::Real(at as f64),
                &D1Type::Real(floor_value as f64),
            ])?
            .first(None)
            .await
    } else {
        db.prepare(sql)
            .bind_refs([
                &D1Type::Text(&monitor.project_id),
                &D1Type::Text(&monitor.metric),
                &D1Type::Text(&monitor.resource_type),
                &D1Type::Text(&monitor.resource_id),
                &D1Type::Real(at as f64),
                &D1Type::Real(floor_value as f64),
            ])?
            .first(None)
            .await
    }
}

#[allow(clippy::too_many_arguments)]
async fn open_or_continue(
    db: &D1Database,
    monitor: &MonitorRow,
    claim: &str,
    evaluated_at: &str,
    value: Option<f64>,
    result: Option<String>,
    latency: Option<i64>,
    code: Option<i64>,
    certificate: Option<String>,
) -> Result<Outcome> {
    if let Some(alert) = find_open_alert(db, monitor).await? {
        return continue_alert(db, monitor, claim, alert, evaluated_at, value, result, latency, code, certificate)
            .await;
    }
    match open_alert(db, monitor, claim, evaluated_at, value, result.as_deref(), latency, code, certificate.as_deref())
        .await?
    {
        Opening::Opened(_) => Ok(Outcome { opened: true, resolved: false }),
        Opening::Existing(alert) => {
            continue_alert(db, monitor, claim, alert, evaluated_at, value, result, latency, code, certificate).await
        }
        Opening::None => {
            // The insert and its state write are fenced on the lease. No alert
            // and no monitor update means the monitor was paused or reclaimed
            // while the check ran: the run that owns it now decides, so this
            // evaluation is dropped rather than reported as a failure.
            if claim_live(db, monitor, claim).await? {
                Err(worker::Error::RustError("could not open a unique alert".into()))
            } else {
                Ok(Outcome::default())
            }
        }
    }
}

async fn claim_live(db: &D1Database, monitor: &MonitorRow, claim: &str) -> Result<bool> {
    Ok(db
        .prepare(
            "SELECT 1 AS present FROM platform_monitors
             WHERE project_id=?1 AND id=?2 AND enabled=1 AND evaluated_at=?3",
        )
        .bind_refs([&D1Type::Text(&monitor.project_id), &D1Type::Text(&monitor.id), &D1Type::Text(claim)])?
        .first::<u8>(Some("present"))
        .await?
        .is_some())
}

/// Folds a reading into the monitor's open alert and keeps the monitor firing.
#[allow(clippy::too_many_arguments)]
async fn continue_alert(
    db: &D1Database,
    monitor: &MonitorRow,
    claim: &str,
    mut alert: AlertRow,
    evaluated_at: &str,
    value: Option<f64>,
    result: Option<String>,
    latency: Option<i64>,
    code: Option<i64>,
    certificate: Option<String>,
) -> Result<Outcome> {
    let peak = match value {
        Some(value) if worse(&monitor.comparator, value, alert.peak) => value,
        _ => alert.peak,
    };
    alert.value = value.unwrap_or(alert.value);
    alert.peak = peak;
    if result.is_some() {
        alert.result = result.clone();
    }
    let update = db
        .prepare(
            "UPDATE platform_monitor_alerts
             SET value=?3, peak=?4, result=?5, updated_at=?6
             WHERE project_id=?1 AND id=?2 AND status='firing'
               AND EXISTS (SELECT 1 FROM platform_monitors m
                           WHERE m.project_id=?1 AND m.id=?7 AND m.enabled=1 AND m.evaluated_at=?8)",
        )
        .bind_refs([
            &D1Type::Text(&monitor.project_id),
            &D1Type::Text(&alert.id),
            &D1Type::Real(alert.value),
            &D1Type::Real(alert.peak),
            &result.as_deref().map(D1Type::Text).unwrap_or(D1Type::Null),
            &D1Type::Text(evaluated_at),
            &D1Type::Text(&monitor.id),
            &D1Type::Text(claim),
        ])?;
    let state = monitor_state_statement(
        db,
        monitor,
        claim,
        "firing",
        value,
        &alert.id,
        monitor.triggered_at.as_deref().or(Some(evaluated_at)),
        result.as_deref(),
        latency,
        code,
        certificate.as_deref(),
        evaluated_at,
    )?;
    db.batch(vec![update, state]).await?;
    Ok(Outcome::default())
}

#[allow(clippy::too_many_arguments)]
async fn open_alert(
    db: &D1Database,
    monitor: &MonitorRow,
    claim: &str,
    evaluated_at: &str,
    value: Option<f64>,
    result: Option<&str>,
    latency: Option<i64>,
    code: Option<i64>,
    certificate: Option<&str>,
) -> Result<Opening> {
    let base = alert_id(monitor);
    for id in [base.clone(), format!("{base}-2")] {
        let insert = db
            .prepare(format!(
                "INSERT INTO platform_monitor_alerts
                 (project_id,id,monitor_id,name,status,type,resource_type,resource_id,metric,
                  comparator,threshold,value,peak,notifications,rules,severity,result,
                  resolved_at,acknowledged_at,acknowledged_by,acknowledged_by_name,created_at,updated_at)
                 SELECT ?1,?2,?3,?4,'firing',?5,?6,?7,?8,?9,?10,?11,?11,0,?12,?13,?14,
                        NULL,NULL,'','',?15,?15
                 WHERE EXISTS (SELECT 1 FROM platform_monitors m
                               WHERE m.project_id=?1 AND m.id=?3 AND m.enabled=1 AND m.evaluated_at=?16)
                   AND NOT EXISTS (SELECT 1 FROM platform_monitor_alerts a
                                   WHERE a.project_id=?1 AND a.monitor_id=?3 AND a.status='firing')
                 ON CONFLICT (project_id,id) DO NOTHING
                 RETURNING {ALERT_COLUMNS}"
            ))
            .bind_refs([
                &D1Type::Text(&monitor.project_id),
                &D1Type::Text(&id),
                &D1Type::Text(&monitor.id),
                &D1Type::Text(&monitor.name),
                &D1Type::Text(&monitor.kind),
                &D1Type::Text(&monitor.resource_type),
                &D1Type::Text(&monitor.resource_id),
                &D1Type::Text(&monitor.metric),
                &D1Type::Text(&monitor.comparator),
                &D1Type::Real(monitor.threshold),
                &D1Type::Real(value.unwrap_or_default()),
                &D1Type::Text(&monitor.rules),
                &D1Type::Text(&monitor.severity),
                &result.map(D1Type::Text).unwrap_or(D1Type::Null),
                &D1Type::Text(evaluated_at),
                &D1Type::Text(claim),
            ])?;
        let event = format!("monitors.{}.alerts.{id}.firing", monitor.id);
        let outbox = db
            .prepare(format!(
                "INSERT INTO platform_outbox (project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
                 SELECT a.project_id, '', ?2, '', '', {}, ?4
                 FROM platform_monitor_alerts a
                 WHERE (a.project_id,a.id)=(?1,?3) AND changes()=1",
                alert_payload_sql("a")
            ))
            .bind_refs([
                &D1Type::Text(&monitor.project_id),
                &D1Type::Text(&event),
                &D1Type::Text(&id),
                &D1Type::Text(evaluated_at),
            ])?;
        let state = monitor_state_statement(
            db,
            monitor,
            claim,
            "firing",
            value,
            &id,
            monitor.triggered_at.as_deref().or(Some(evaluated_at)),
            result,
            latency,
            code,
            certificate,
            evaluated_at,
        )?;
        let results = db.batch(vec![insert, outbox, state]).await?;
        let inserted = results
            .first()
            .ok_or_else(|| worker::Error::RustError("missing alert open result".into()))?
            .results::<AlertRow>()?
            .into_iter()
            .next();
        if let Some(alert) = inserted {
            return Ok(Opening::Opened(alert));
        }
        if let Some(alert) = find_open_alert(db, monitor).await? {
            return Ok(Opening::Existing(alert));
        }
    }
    Ok(Opening::None)
}

#[allow(clippy::too_many_arguments)]
async fn resolve_alert(
    db: &D1Database,
    monitor: &MonitorRow,
    claim: &str,
    evaluated_at: &str,
    value: Option<f64>,
    result: Option<&str>,
    latency: Option<i64>,
    code: Option<i64>,
    certificate: Option<&str>,
) -> Result<Outcome> {
    let Some(alert) = find_open_alert(db, monitor).await? else {
        update_monitor_state(
            db,
            monitor,
            claim,
            "ok",
            value,
            "",
            monitor.triggered_at.as_deref(),
            result,
            latency,
            code,
            certificate,
            evaluated_at,
        )
        .await?;
        return Ok(Outcome::default());
    };
    let event = format!("monitors.{}.alerts.{}.resolved", monitor.id, alert.id);
    let resolve = db
        .prepare(
            "UPDATE platform_monitor_alerts
             SET status='resolved', resolved_at=?3, updated_at=?3
             WHERE project_id=?1 AND id=?2 AND status='firing'
               AND EXISTS (SELECT 1 FROM platform_monitors m
                           WHERE m.project_id=?1 AND m.id=?4 AND m.enabled=1 AND m.evaluated_at=?5)",
        )
        .bind_refs([
            &D1Type::Text(&monitor.project_id),
            &D1Type::Text(&alert.id),
            &D1Type::Text(evaluated_at),
            &D1Type::Text(&monitor.id),
            &D1Type::Text(claim),
        ])?;
    let outbox = db
        .prepare(format!(
            "INSERT INTO platform_outbox (project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT a.project_id, '', ?2, '', '', {}, ?4
             FROM platform_monitor_alerts a
             WHERE (a.project_id,a.id)=(?1,?3) AND changes()=1",
            alert_payload_sql("a")
        ))
        .bind_refs([
            &D1Type::Text(&monitor.project_id),
            &D1Type::Text(&event),
            &D1Type::Text(&alert.id),
            &D1Type::Text(evaluated_at),
        ])?;
    let state = monitor_state_statement(
        db,
        monitor,
        claim,
        "ok",
        value,
        "",
        monitor.triggered_at.as_deref(),
        result,
        latency,
        code,
        certificate,
        evaluated_at,
    )?;
    let results = db.batch(vec![resolve, outbox, state]).await?;
    let resolved =
        results.first().and_then(|result| result.meta().ok().flatten()).and_then(|meta| meta.changes).unwrap_or(0) > 0;
    Ok(Outcome { opened: false, resolved })
}

async fn find_open_alert(db: &D1Database, monitor: &MonitorRow) -> Result<Option<AlertRow>> {
    if !monitor.alert_id.is_empty()
        && let Some(alert) = fetch_alert(db, &monitor.project_id, &monitor.alert_id).await?
        && alert.status == "firing"
    {
        return Ok(Some(alert));
    }
    db.prepare(format!(
        "SELECT {ALERT_COLUMNS} FROM platform_monitor_alerts
         WHERE project_id=?1 AND monitor_id=?2 AND status='firing'
         ORDER BY sequence DESC LIMIT 1"
    ))
    .bind_refs([&D1Type::Text(&monitor.project_id), &D1Type::Text(&monitor.id)])?
    .first(None)
    .await
}

fn alert_id(monitor: &MonitorRow) -> String {
    let seed = monitor.evaluated_at.as_deref().unwrap_or(&monitor.created_at);
    format!("{:x}", Md5::digest(format!("{}:{}", monitor.sequence.unwrap_or(0), seed).as_bytes()))
}

/// The monitor transition, fenced on the claim: a monitor paused or reclaimed
/// while the check ran is left to the run that owns it now.
#[allow(clippy::too_many_arguments)]
fn monitor_state_statement<'a>(
    db: &D1Database,
    monitor: &'a MonitorRow,
    claim: &'a str,
    status: &str,
    value: Option<f64>,
    alert_id: &str,
    triggered_at: Option<&str>,
    result: Option<&str>,
    latency: Option<i64>,
    code: Option<i64>,
    certificate: Option<&str>,
    evaluated_at: &str,
) -> Result<D1PreparedStatement> {
    db.prepare(
        "UPDATE platform_monitors
         SET status=?3, value=?4, evaluated_at=?5, alert_id=?6, triggered_at=?7,
             result=?8, latency=?9, code=?10, certificate_expires_at=?11
         WHERE project_id=?1 AND id=?2 AND enabled=1 AND evaluated_at=?12",
    )
    .bind_refs([
        &D1Type::Text(&monitor.project_id),
        &D1Type::Text(&monitor.id),
        &D1Type::Text(status),
        &value.map(D1Type::Real).unwrap_or(D1Type::Null),
        &D1Type::Text(evaluated_at),
        &D1Type::Text(alert_id),
        &triggered_at.map(D1Type::Text).unwrap_or(D1Type::Null),
        &result.map(D1Type::Text).unwrap_or(D1Type::Null),
        &latency.map(|value| D1Type::Real(value as f64)).unwrap_or(D1Type::Null),
        &code.map(|value| D1Type::Real(value as f64)).unwrap_or(D1Type::Null),
        &certificate.map(D1Type::Text).unwrap_or(D1Type::Null),
        &D1Type::Text(claim),
    ])
}

#[allow(clippy::too_many_arguments)]
async fn update_monitor_state(
    db: &D1Database,
    monitor: &MonitorRow,
    claim: &str,
    status: &str,
    value: Option<f64>,
    alert_id: &str,
    triggered_at: Option<&str>,
    result: Option<&str>,
    latency: Option<i64>,
    code: Option<i64>,
    certificate: Option<&str>,
    evaluated_at: &str,
) -> Result<()> {
    monitor_state_statement(
        db,
        monitor,
        claim,
        status,
        value,
        alert_id,
        triggered_at,
        result,
        latency,
        code,
        certificate,
        evaluated_at,
    )?
    .run()
    .await?;
    Ok(())
}
