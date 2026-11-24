//! Read and write the scheduled-task ledger (`platform_worker_jobs`).

use std::collections::BTreeMap;

use serde::Deserialize;
use worker::{Date, Env, Result, d1::D1Type};

#[derive(Deserialize)]
struct Started {
    name: String,
    last_started_ms: i64,
}

#[derive(Deserialize)]
struct Cursor {
    cursor: String,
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
                worker::console_error!("Could not decode the scheduled-task ledger: {error}");
                BTreeMap::new()
            }
        },
        Err(error) => {
            worker::console_error!("Could not load the scheduled-task ledger: {error}");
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

pub(super) async fn cursor(env: &Env, name: &str) -> Result<String> {
    Ok(env
        .d1("PLATFORM")?
        .prepare("SELECT cursor FROM platform_worker_jobs WHERE name=?1")
        .bind_refs([&D1Type::Text(name)])?
        .first::<Cursor>(None)
        .await?
        .map_or_else(String::new, |row| row.cursor))
}

pub(super) async fn set_cursor(env: &Env, name: &str, cursor: &str) -> Result<()> {
    // Upsert: the gauge sweep advances its cursor before `finish` has inserted
    // the task's first ledger row.
    env.d1("PLATFORM")?
        .prepare(
            r#"INSERT INTO platform_worker_jobs(name,last_started_ms,last_finished_ms,runs,observed,cursor)
               VALUES(?1,0,0,0,0,?2)
               ON CONFLICT(name) DO UPDATE SET cursor=excluded.cursor"#,
        )
        .bind_refs([&D1Type::Text(name), &D1Type::Text(cursor)])?
        .run()
        .await?;
    Ok(())
}
