//! Read and write the scheduled-task ledger (`platform_worker_jobs`) and the
//! claim that single-flights the Cron task matrix.

use std::collections::BTreeMap;

use serde::Deserialize;
use worker::{Date, Env, Result, d1::D1Type};

use crate::identifiers;

const MATRIX: &str = "cron.matrix";
const DEFAULT_LEASE_MS: i64 = 10 * 60 * 1000;

#[derive(Deserialize)]
struct Started {
    name: String,
    last_started_ms: i64,
}

#[derive(Deserialize)]
struct Cursor {
    cursor: String,
    revision: i64,
}

/// A cursor position together with the revision that produced it. A writer may
/// only advance the cursor while the stored revision still matches, so a run
/// that read the row before a newer run advanced it cannot move it backwards.
#[derive(Default)]
pub(super) struct Position {
    pub(super) cursor: String,
    pub(super) revision: i64,
}

pub(super) async fn load(env: &Env) -> BTreeMap<String, i64> {
    let Ok(db) = env.d1("PLATFORM") else {
        worker::console_error!("Could not read the scheduled-task ledger: the PLATFORM binding is unavailable");
        return BTreeMap::new();
    };
    match db.prepare("SELECT name,last_started_ms FROM platform_worker_jobs").all().await {
        Ok(rows) => match rows.results::<Started>() {
            Ok(rows) => rows.into_iter().map(|row| (row.name, row.last_started_ms)).collect(),
            Err(error) => {
                worker::console_error!(
                    "Could not decode the scheduled-task ledger: {}",
                    crate::observability::redact_text(&error.to_string())
                );
                BTreeMap::new()
            }
        },
        Err(error) => {
            worker::console_error!(
                "Could not load the scheduled-task ledger: {}",
                crate::observability::redact_text(&error.to_string())
            );
            BTreeMap::new()
        }
    }
}

/// Upsert the outcome of one run. `observed` is the count the task reports:
/// rows changed by a cleanup, gauges written by the stats sweep, or the pending
/// mail backlog reported by the mail census.
pub(super) async fn finish(env: &Env, name: &str, started: i64, observed: usize, error: Option<&str>) -> Result<()> {
    let finished = Date::now().as_millis() as i64;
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
        .bind_refs([
            &D1Type::Text(name),
            &D1Type::Real(started as f64),
            &D1Type::Real(finished as f64),
            &success,
            &failure,
            &D1Type::Real(observed as f64),
            &error.map_or(D1Type::Null, D1Type::Text),
        ])?
        .run()
        .await?;
    Ok(())
}

pub(super) async fn cursor(env: &Env, name: &str) -> Result<Position> {
    let row = env
        .d1("PLATFORM")?
        .prepare("SELECT cursor,revision FROM platform_worker_jobs WHERE name=?1")
        .bind_refs([&D1Type::Text(name)])?
        .first::<Cursor>(None)
        .await?;
    Ok(row.map_or(Position { cursor: String::new(), revision: 0 }, |row| Position {
        cursor: row.cursor,
        revision: row.revision,
    }))
}

/// Advance a cursor only when the row still carries the revision that was read.
/// Returns `false` when another run already moved it, so the caller keeps its
/// idempotent work but never overwrites a newer position.
pub(super) async fn set_cursor(env: &Env, name: &str, read: &Position, next: &str) -> Result<bool> {
    let updated = env
        .d1("PLATFORM")?
        .prepare(
            r#"UPDATE platform_worker_jobs SET cursor=?3, revision=revision+1
               WHERE name=?1 AND cursor=?2 AND revision=?4
               RETURNING cursor"#,
        )
        .bind_refs([
            &D1Type::Text(name),
            &D1Type::Text(&read.cursor),
            &D1Type::Text(next),
            &D1Type::Real(read.revision as f64),
        ])?
        .first::<String>(Some("cursor"))
        .await?;
    if updated.is_some() {
        return Ok(true);
    }
    // The row may not exist yet (first sweep). Insert it once with revision 1;
    // a concurrent creator wins and this run treats its own write as stale.
    if read.cursor.is_empty() && read.revision == 0 {
        let inserted = env
            .d1("PLATFORM")?
            .prepare(
                r#"INSERT INTO platform_worker_jobs
                       (name,last_started_ms,last_finished_ms,runs,observed,cursor,revision)
                   VALUES (?1,0,0,0,0,?2,1)
                   ON CONFLICT(name) DO NOTHING
                   RETURNING name"#,
            )
            .bind_refs([&D1Type::Text(name), &D1Type::Text(next)])?
            .first::<String>(Some("name"))
            .await?;
        return Ok(inserted.is_some());
    }
    Ok(false)
}

/// The Cron matrix lease. Only the invocation holding `token` may run the
/// matrix; the claim expires so a crashed invocation is replaced instead of
/// blocking every later Cron.
pub(crate) struct Lease {
    token: String,
}

impl Lease {
    pub(super) async fn renew(&self, env: &Env) -> Result<bool> {
        let db = env.d1("PLATFORM")?;
        let until = Date::now().as_millis() as i64 + lease_ms(env);
        let row = db
            .prepare(
                r#"UPDATE platform_worker_jobs SET lease_until_ms=?2
                   WHERE name=?1 AND lease_token=?3
                   RETURNING lease_token"#,
            )
            .bind_refs([&D1Type::Text(MATRIX), &D1Type::Real(until as f64), &D1Type::Text(&self.token)])?
            .first::<String>(Some("lease_token"))
            .await?;
        Ok(row.is_some())
    }

    pub(super) async fn release(&self, env: &Env) -> Result<()> {
        let db = env.d1("PLATFORM")?;
        let now = Date::now().as_millis() as i64;
        db.prepare(
            r#"UPDATE platform_worker_jobs
               SET lease_token=NULL, lease_until_ms=0, last_finished_ms=?2,
                   last_success_ms=?2, runs=runs+1
               WHERE name=?1 AND lease_token=?3"#,
        )
        .bind_refs([&D1Type::Text(MATRIX), &D1Type::Real(now as f64), &D1Type::Text(&self.token)])?
        .run()
        .await?;
        Ok(())
    }
}

/// Try to become the only invocation running the matrix. Returns `None` when a
/// live claim already belongs to another invocation.
pub(super) async fn acquire(env: &Env) -> Option<Lease> {
    let db = match env.d1("PLATFORM") {
        Ok(db) => db,
        Err(error) => {
            worker::console_error!(
                "Cron matrix lease unavailable: {}",
                crate::observability::redact_text(&error.to_string())
            );
            return None;
        }
    };
    let token = match identifiers::mutation_token() {
        Ok(token) => token,
        Err(error) => {
            worker::console_error!(
                "Could not mint the Cron matrix token: {}",
                crate::observability::redact_text(&error.to_string())
            );
            return None;
        }
    };
    let now = Date::now().as_millis() as i64;
    let until = now + lease_ms(env);
    let prepared = db.prepare(
        r#"INSERT INTO platform_worker_jobs
               (name,last_started_ms,last_finished_ms,runs,observed,lease_token,lease_until_ms)
           VALUES (?1,0,0,0,0,?2,?3)
           ON CONFLICT(name) DO UPDATE SET
               lease_token=excluded.lease_token, lease_until_ms=excluded.lease_until_ms
           WHERE platform_worker_jobs.lease_until_ms<=?4
           RETURNING lease_token"#,
    );
    let bound = match prepared.bind_refs([
        &D1Type::Text(MATRIX),
        &D1Type::Text(&token),
        &D1Type::Real(until as f64),
        &D1Type::Real(now as f64),
    ]) {
        Ok(bound) => bound,
        Err(error) => {
            worker::console_error!(
                "Could not bind the Cron matrix lease: {}",
                crate::observability::redact_text(&error.to_string())
            );
            return None;
        }
    };
    match bound.first::<String>(Some("lease_token")).await {
        Ok(Some(claimed)) if claimed == token => Some(Lease { token }),
        Ok(_) => {
            worker::console_log!("Cron matrix already leased by another invocation; skipping this run");
            None
        }
        Err(error) => {
            worker::console_error!(
                "Could not acquire the Cron matrix lease: {}",
                crate::observability::redact_text(&error.to_string())
            );
            None
        }
    }
}

fn lease_ms(env: &Env) -> i64 {
    crate::origin::variable(env, "_APP_WORKER_CRON_LEASE")
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_LEASE_MS / 1000)
        .saturating_mul(1000)
        .clamp(60_000, 3_600_000)
}
