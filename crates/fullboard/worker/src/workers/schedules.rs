//! Consume the `platform_schedules` rows written by
//! `POST /v1/projects/:projectId/schedules`.
//!
//! The API table is the schedule definition. This task gives it the runtime
//! state the reference keeps in its scheduler claim store, and reuses the
//! existing execution machinery where one already exists:
//!
//! - **function** rows are recurring. They are bridged into
//!   `platform_function_schedules`, the table `recurring::scheduled` already
//!   advances with a cursor CAS, dispatches and recovers. Bridging is bounded
//!   and only touches a row whose bridged expression/interval differs or whose
//!   function was recreated, so a steady state does no writes. A row whose
//!   function is gone is deleted, like the reference orphan cleanup. The
//!   Console row itself stays active, as a recurring schedule should.
//! - **execution** and **message** rows are one-shots. They are claimed with a
//!   lease in `platform_schedule_claims`, dispatched, and deleted together with
//!   the claim in one D1 transaction. A lost queue ack is recovered by
//!   `jobs::scheduled` (execution) or `messaging::dispatch::announce` (message);
//!   the row is already gone, so a replay cannot enqueue twice.
//!
//! Idempotency on a replay:
//!
//! - the claim lease and revision fence two overlapping invocations;
//! - an execution whose `platform_function_jobs` row already exists is not
//!   queued again; the schedule row is simply deleted;
//! - a message already in a terminal state is not re-scheduled;
//! - recurring function occurrences carry `recurring_due_at_ms`, whose unique
//!   index makes a rewound cursor re-run a no-op instead of a duplicate.
//!
//! Shape mismatches in the API table are reported in the final task summary:
//! it has no next-occurrence/lease/revision columns (hence the claim table), it
//! stores an execution payload only in `data`, and function schedules can also
//! exist in `platform_function_schedules` when they were created through the
//! function routes. The bridge makes the Console row authoritative on a changed
//! expression/interval instead of silently double-firing.

use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use worker::{
    Date, Env, Result,
    d1::{D1Database, D1Type},
};

use crate::{account::iso, events, identifiers, messaging::dispatch, project::function_executions::recurring};

const BRIDGE_BATCH: i32 = 50;
const DISPATCH_BATCH: i32 = 25;
const RECOVER_MS: i64 = 300_000;
const LEASE_MS: i64 = 120_000;
const INVALID_DUE: i64 = 9_000_000_000_000_000;

#[derive(Deserialize)]
struct FunctionRow {
    id: String,
    project_id: String,
    resource_id: String,
    schedule: String,
    interval_minutes: i32,
    sequence: Option<String>,
}

#[derive(Deserialize)]
struct OneShot {
    id: String,
    project_id: String,
    resource_type: String,
    resource_id: String,
    schedule: String,
    data: Option<String>,
    next_due_ms: Option<i64>,
}

#[derive(Deserialize)]
struct Claim {
    revision: i64,
}

#[derive(Deserialize)]
struct Execution {
    status: String,
    method: Option<String>,
    path: Option<String>,
}

#[derive(Deserialize)]
struct Message {
    status: String,
}

#[derive(Deserialize, Serialize)]
struct JobInput {
    method: String,
    path: String,
    body: String,
    headers: Vec<(String, String)>,
    user: String,
    trigger: String,
}

pub(crate) async fn scheduled(env: &Env) -> Result<usize> {
    let db = env.d1("PLATFORM")?;
    let region = crate::origin::variable(env, "_APP_REGION").unwrap_or_else(|| "default".to_owned());
    let bridged = bridge(&db, &region).await?;
    if bridged > 0 {
        // Reuse the recurring loop so a bridged row fires in the same Cron
        // instead of waiting for the next one. It is bounded and idempotent.
        recurring::scheduled(env).await?;
    }
    let dispatched = dispatch(env, &db, &region).await?;
    Ok(bridged + dispatched)
}

async fn bridge(db: &D1Database, region: &str) -> Result<usize> {
    let rows = db
        .prepare(
            r#"SELECT s.id,s.project_id,s.resource_id,s.schedule,s.interval_minutes,
                      r.source_sequence AS sequence
               FROM platform_schedules s
               LEFT JOIN platform_compute_resources r
                 ON (r.project_id,r.kind,r.id)=(s.project_id,'function',s.resource_id)
               LEFT JOIN platform_function_schedules f
                 ON (f.project_id,f.function_id,f.function_sequence)
                    =(s.project_id,s.resource_id,r.source_sequence)
               WHERE s.resource_type='function' AND s.active=1 AND s.region=?1
                 AND (r.id IS NULL OR f.function_id IS NULL
                      OR f.expression<>s.schedule OR f.interval_minutes<>s.interval_minutes)
               ORDER BY s.created_at,s.id LIMIT ?2"#,
        )
        .bind_refs([&D1Type::Text(region), &D1Type::Integer(BRIDGE_BATCH)])?
        .all()
        .await?
        .results::<FunctionRow>()?;
    let now = Date::now().as_millis() as i64;
    let cursor = now - RECOVER_MS;
    let mut handled = 0;
    for row in rows {
        let Some(sequence) = row.sequence else {
            // The function was deleted or recreated between schedules: drop the
            // stale row like the reference orphan cleanup.
            let deleted = db
                .prepare(
                    "DELETE FROM platform_schedules
                     WHERE id=?1 AND project_id=?2 AND resource_type='function'
                       AND NOT EXISTS (SELECT 1 FROM platform_compute_resources
                                       WHERE (project_id,kind,id)=(?2,'function',?3))",
                )
                .bind_refs([&D1Type::Text(&row.id), &D1Type::Text(&row.project_id), &D1Type::Text(&row.resource_id)])?
                .run()
                .await?;
            handled += deleted.meta()?.and_then(|meta| meta.changes).unwrap_or(0);
            continue;
        };
        if row.schedule.trim().is_empty() == (row.interval_minutes == 0) {
            worker::console_log!("Scheduled function {} has neither a cron expression nor an interval", row.id);
            continue;
        }
        let written = db
            .prepare(
                r#"INSERT INTO platform_function_schedules
                       (project_id,function_id,function_sequence,expression,interval_minutes,cursor_ms)
                   SELECT ?1,?2,?3,?4,?5,?6
                   FROM platform_compute_resources r
                   WHERE (r.project_id,r.kind,r.id,r.source_sequence)=(?1,'function',?2,?3)
                   ON CONFLICT(project_id,function_id,function_sequence) DO UPDATE SET
                       expression=excluded.expression,
                       interval_minutes=excluded.interval_minutes,
                       cursor_ms=CASE WHEN platform_function_schedules.expression<>excluded.expression
                                        OR platform_function_schedules.interval_minutes<>excluded.interval_minutes
                                      THEN excluded.cursor_ms
                                      ELSE platform_function_schedules.cursor_ms END
                   RETURNING function_id"#,
            )
            .bind_refs([
                &D1Type::Text(&row.project_id),
                &D1Type::Text(&row.resource_id),
                &D1Type::Text(&sequence),
                &D1Type::Text(&row.schedule),
                &D1Type::Integer(row.interval_minutes),
                &D1Type::Real(cursor as f64),
            ])?
            .first::<String>(Some("function_id"))
            .await?;
        if written.is_some() {
            handled += 1;
        }
    }
    Ok(handled)
}

async fn dispatch(env: &Env, db: &D1Database, region: &str) -> Result<usize> {
    let now = Date::now().as_millis() as i64;
    let rows = db
        .prepare(
            r#"SELECT s.id,s.project_id,s.resource_type,s.resource_id,s.schedule,s.data,
                      c.next_due_ms
               FROM platform_schedules s
               LEFT JOIN platform_schedule_claims c ON c.schedule_id=s.id
               WHERE s.resource_type IN ('execution','message') AND s.active=1 AND s.region=?1
                 AND (c.schedule_id IS NULL OR (c.next_due_ms<=?2 AND c.lease_until_ms<=?2))
               ORDER BY coalesce(c.next_due_ms,0),s.created_at,s.id LIMIT ?3"#,
        )
        .bind_refs([&D1Type::Text(region), &D1Type::Real(now as f64), &D1Type::Integer(DISPATCH_BATCH)])?
        .all()
        .await?
        .results::<OneShot>()?;
    let mut handled = 0;
    for row in rows {
        let due = match row.next_due_ms {
            Some(due) => due,
            None => {
                let due = match DateTime::parse_from_rfc3339(&row.schedule) {
                    Ok(date) => date.timestamp_millis(),
                    Err(_) => {
                        db.prepare(
                            r#"INSERT INTO platform_schedule_claims(schedule_id,next_due_ms,revision,last_error)
                               VALUES (?1,?2,1,'schedule is not a valid ISO 8601 instant')
                               ON CONFLICT(schedule_id) DO NOTHING"#,
                        )
                        .bind_refs([&D1Type::Text(&row.id), &D1Type::Real(INVALID_DUE as f64)])?
                        .run()
                        .await?;
                        worker::console_error!("Schedule {} has an invalid ISO 8601 instant", row.id);
                        continue;
                    }
                };
                db.prepare(
                    r#"INSERT INTO platform_schedule_claims(schedule_id,next_due_ms,revision)
                       VALUES (?1,?2,1) ON CONFLICT(schedule_id) DO NOTHING"#,
                )
                .bind_refs([&D1Type::Text(&row.id), &D1Type::Real(due as f64)])?
                .run()
                .await?;
                due
            }
        };
        if due > now {
            continue;
        }
        let Some((token, revision)) = claim(db, &row.id, now).await? else { continue };
        let handled_row = match row.resource_type.as_str() {
            "execution" => dispatch_execution(env, db, &row, &token, revision, now).await?,
            _ => dispatch_message(env, db, &row, &token, revision, due, now).await?,
        };
        if handled_row {
            handled += 1;
        }
    }
    Ok(handled)
}

async fn claim(db: &D1Database, schedule: &str, now: i64) -> Result<Option<(String, i64)>> {
    let token = identifiers::mutation_token()?;
    let until = now + LEASE_MS;
    let row = db
        .prepare(
            r#"UPDATE platform_schedule_claims
               SET lease_token=?2,lease_until_ms=?3,revision=revision+1
               WHERE schedule_id=?1 AND next_due_ms<=?4 AND lease_until_ms<=?4
               RETURNING next_due_ms,revision"#,
        )
        .bind_refs([
            &D1Type::Text(schedule),
            &D1Type::Text(&token),
            &D1Type::Real(until as f64),
            &D1Type::Real(now as f64),
        ])?
        .first::<Claim>(None)
        .await?;
    Ok(row.map(|claim| (token, claim.revision)))
}

async fn dispatch_execution(
    env: &Env,
    db: &D1Database,
    row: &OneShot,
    token: &str,
    revision: i64,
    now: i64,
) -> Result<bool> {
    let execution = db
        .prepare(
            r#"SELECT coalesce(json_extract(response,'$.status'),'') AS status,
                      json_extract(response,'$.requestMethod') AS method,
                      json_extract(response,'$.requestPath') AS path
               FROM platform_function_executions WHERE (project_id,id)=(?1,?2)"#,
        )
        .bind_refs([&D1Type::Text(&row.project_id), &D1Type::Text(&row.resource_id)])?
        .first::<Execution>(None)
        .await?;
    let Some(execution) = execution else {
        return delete_schedule(db, row, token, revision).await;
    };
    if !matches!(execution.status.as_str(), "scheduled" | "waiting") {
        return delete_schedule(db, row, token, revision).await;
    }
    let queued = db
        .prepare("SELECT 1 AS queued FROM platform_function_jobs WHERE (project_id,execution_id)=(?1,?2)")
        .bind_refs([&D1Type::Text(&row.project_id), &D1Type::Text(&row.resource_id)])?
        .first::<i32>(Some("queued"))
        .await?;
    if queued.is_some() {
        // The execution already has a durable job (it was created with
        // `scheduledAt`, or an earlier attempt queued it). Do not queue twice.
        return delete_schedule(db, row, token, revision).await;
    }

    let input = job_input(row, &execution)?;
    let body = serde_json::to_vec(&input)?;
    let digest = format!("{:x}", Sha256::digest(&body));
    let key = format!("function-execution-inputs/{}/{}.json", row.project_id, row.resource_id);
    db.prepare(
        r#"INSERT INTO platform_function_input_gc(project_id,execution_id,due_at_ms)
           VALUES (?1,?2,CAST(unixepoch('subsec')*1000 AS INTEGER)+900000)
           ON CONFLICT(project_id,execution_id) DO UPDATE SET due_at_ms=excluded.due_at_ms"#,
    )
    .bind_refs([&D1Type::Text(&row.project_id), &D1Type::Text(&row.resource_id)])?
    .run()
    .await?;
    env.bucket("FUNCTIONS")?.put(key, body).execute().await?;

    let job = db
        .prepare(
            r#"INSERT INTO platform_function_jobs
                   (project_id,execution_id,due_at_ms,input_digest,actor_id,recurring)
               SELECT ?1,?2,?3,?4,'',0
               WHERE EXISTS (SELECT 1 FROM platform_schedule_claims
                             WHERE schedule_id=?5 AND lease_token=?6 AND revision=?7)
                 AND EXISTS (SELECT 1 FROM platform_function_executions WHERE (project_id,id)=(?1,?2))
                 AND NOT EXISTS (SELECT 1 FROM platform_function_jobs WHERE (project_id,execution_id)=(?1,?2))
               ON CONFLICT(project_id,execution_id) DO NOTHING
               RETURNING execution_id"#,
        )
        .bind_refs([
            &D1Type::Text(&row.project_id),
            &D1Type::Text(&row.resource_id),
            &D1Type::Real(now as f64),
            &D1Type::Text(&digest),
            &D1Type::Text(&row.id),
            &D1Type::Text(token),
            &D1Type::Real(revision as f64),
        ])?
        .first::<String>(Some("execution_id"))
        .await?;
    if job.is_none() {
        // The job disappeared or the claim moved between the check and the
        // insert. The input GC row expires unless a job references it.
        return delete_schedule(db, row, token, revision).await;
    }
    events::send_function_execution(env, &row.project_id, &row.resource_id).await?;
    delete_schedule(db, row, token, revision).await
}

fn job_input(row: &OneShot, execution: &Execution) -> Result<JobInput> {
    let data = row
        .data
        .as_deref()
        .and_then(|data| serde_json::from_str::<Value>(data).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    let text = |field: &str| data.get(field).and_then(Value::as_str).map(str::to_owned);
    let headers = match data.get("headers") {
        Some(Value::Object(headers)) => headers
            .iter()
            .filter_map(|(name, value)| value.as_str().map(|value| (name.clone(), value.to_owned())))
            .collect(),
        Some(Value::Array(headers)) => headers
            .iter()
            .filter_map(|header| {
                Some((header.get("name")?.as_str()?.to_owned(), header.get("value")?.as_str()?.to_owned()))
            })
            .collect(),
        _ => Vec::new(),
    };
    Ok(JobInput {
        method: text("method").or_else(|| execution.method.clone()).unwrap_or_else(|| "POST".to_owned()),
        path: text("path").or_else(|| execution.path.clone()).unwrap_or_else(|| "/".to_owned()),
        body: text("body").unwrap_or_default(),
        headers,
        user: text("userId").unwrap_or_default(),
        trigger: "schedule".to_owned(),
    })
}

async fn dispatch_message(
    env: &Env,
    db: &D1Database,
    row: &OneShot,
    token: &str,
    revision: i64,
    due: i64,
    now: i64,
) -> Result<bool> {
    let message = db
        .prepare("SELECT status FROM platform_messaging_messages WHERE (project_id,id)=(?1,?2)")
        .bind_refs([&D1Type::Text(&row.project_id), &D1Type::Text(&row.resource_id)])?
        .first::<Message>(None)
        .await?;
    let Some(message) = message else {
        return delete_schedule(db, row, token, revision).await;
    };
    if matches!(message.status.as_str(), "sent" | "failed") {
        return delete_schedule(db, row, token, revision).await;
    }
    let stamp = iso(now)?;
    let scheduled = iso(due)?;
    let gate = "EXISTS (SELECT 1 FROM platform_schedule_claims
                         WHERE schedule_id=?3 AND lease_token=?4 AND revision=?5)";
    let update = db
        .prepare(format!(
            r#"UPDATE platform_messaging_messages
               SET status=CASE WHEN status='draft' THEN 'scheduled' ELSE status END,
                   scheduled_at=?6,scheduled_at_ms=?7,dispatch_due_at_ms=?8,
                   updated_at=?9,revision=revision+1
               WHERE (project_id,id)=(?1,?2) AND status IN ('draft','scheduled','processing') AND {gate}"#
        ))
        .bind_refs([
            &D1Type::Text(&row.project_id),
            &D1Type::Text(&row.resource_id),
            &D1Type::Text(&row.id),
            &D1Type::Text(token),
            &D1Type::Real(revision as f64),
            &D1Type::Text(&scheduled),
            &D1Type::Real(due as f64),
            &D1Type::Real(now as f64),
            &D1Type::Text(&stamp),
        ])?
        .run()
        .await?;
    let deleted = delete_schedule_changes(db, row, token, revision).await?;
    let changed = update.meta()?.and_then(|meta| meta.changes).unwrap_or(0) > 0 || deleted > 0;
    if changed {
        dispatch::announce(env, Some(&row.project_id)).await?;
    }
    Ok(changed)
}

async fn delete_schedule(db: &D1Database, row: &OneShot, token: &str, revision: i64) -> Result<bool> {
    Ok(delete_schedule_changes(db, row, token, revision).await? > 0)
}

async fn delete_schedule_changes(db: &D1Database, row: &OneShot, token: &str, revision: i64) -> Result<usize> {
    let deleted = db
        .prepare(
            r#"DELETE FROM platform_schedules
               WHERE id=?1 AND project_id=?2
                 AND EXISTS (SELECT 1 FROM platform_schedule_claims
                             WHERE schedule_id=?1 AND lease_token=?3 AND revision=?4)
               RETURNING id"#,
        )
        .bind_refs([
            &D1Type::Text(&row.id),
            &D1Type::Text(&row.project_id),
            &D1Type::Text(token),
            &D1Type::Real(revision as f64),
        ])?
        .all()
        .await?
        .results::<Value>()?
        .len();
    Ok(deleted)
}
