use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use worker::{
    Date, Env, Result,
    d1::{D1Database, D1Type},
};

use super::{create, jobs};
use crate::{events, identifiers, origin, project::compute::cron::Cron};

const RECOVER_MS: i64 = 300_000;
const PLAN_AHEAD_MS: i64 = 60_000;
const NO_NEXT_OCCURRENCE: i64 = 253_402_300_799_999;

#[derive(Deserialize, Serialize)]
pub(crate) struct ScheduleWake {
    project_id: String,
    function_id: String,
    function_sequence: String,
    cursor_ms: i64,
}

impl ScheduleWake {
    fn bindings(&self) -> [D1Type<'_>; 4] {
        [
            D1Type::Text(&self.project_id),
            D1Type::Text(&self.function_id),
            D1Type::Text(&self.function_sequence),
            D1Type::Real(self.cursor_ms as f64),
        ]
    }
}

#[derive(Deserialize)]
struct Schedule {
    #[serde(flatten)]
    key: ScheduleWake,
    expression: String,
    interval_minutes: u32,
}

impl Schedule {
    fn next(&self, spread: i64, from: i64) -> Option<i64> {
        let hash = i64::from(crc32fast::hash(self.key.function_id.as_bytes()));
        let interval = i64::from(self.interval_minutes) * 60_000;
        if interval != 0 {
            let phase = (hash * 1000) % interval;
            return Some(from + (phase - from).rem_euclid(interval));
        }
        let offset = if spread > 1 { (hash % spread) * 1000 } else { 0 };
        Cron::parse(&self.expression)?.next_at_or_after(from - offset).map(|time| time + offset)
    }
}

fn spread(env: &Env) -> i64 {
    origin::variable(env, "_APP_FUNCTIONS_SCHEDULE_SPREAD")
        .and_then(|value| value.parse::<i32>().ok())
        .map(i64::from)
        .unwrap_or(0)
}

pub(crate) async fn scheduled(env: &Env) -> Result<()> {
    let db = env.d1("PLATFORM")?;
    let now = Date::now().as_millis() as i64;
    let horizon = D1Type::Real((now + PLAN_AHEAD_MS) as f64);
    let schedules = db
        .prepare(
            "SELECT project_id,function_id,function_sequence,cursor_ms,expression,interval_minutes
                  FROM platform_function_schedules WHERE cursor_ms<=?1 ORDER BY cursor_ms LIMIT 32",
        )
        .bind_refs([&horizon])?
        .all()
        .await?
        .results::<Schedule>()?;
    let spread = spread(env);
    for schedule in schedules {
        if let Err(error) = drive(env, &db, schedule, spread, now).await {
            worker::console_error!("Unable to advance the function schedule: {error}");
        }
    }
    Ok(())
}

pub(crate) async fn wake(env: &Env, db: &D1Database, key: &ScheduleWake) -> Result<()> {
    let schedule = db
        .prepare("SELECT project_id,function_id,function_sequence,cursor_ms,expression,interval_minutes
                  FROM platform_function_schedules WHERE (project_id,function_id,function_sequence,cursor_ms)=(?1,?2,?3,?4)")
        .bind_refs(key.bindings().iter())?
        .first::<Schedule>(None).await?;
    if let Some(schedule) = schedule {
        drive(env, db, schedule, spread(env), Date::now().as_millis() as i64).await?;
    }
    Ok(())
}

async fn drive(env: &Env, db: &D1Database, mut schedule: Schedule, spread: i64, now: i64) -> Result<()> {
    let mut due = schedule.next(spread, schedule.key.cursor_ms.max(now - RECOVER_MS));
    while let Some(current) = due.filter(|due| *due <= now) {
        due = schedule.next(spread, current + 1);
        let next = due.unwrap_or(NO_NEXT_OCCURRENCE);
        if !reserve(env, db, &schedule.key, current, next).await? {
            return Ok(());
        }
        schedule.key.cursor_ms = next;
    }
    let next = due.unwrap_or(NO_NEXT_OCCURRENCE);
    if schedule.key.cursor_ms != next {
        let bindings = schedule.key.bindings();
        let next_value = D1Type::Real(next as f64);
        let replaced = db
            .prepare(
                "UPDATE platform_function_schedules SET cursor_ms=?5
                      WHERE (project_id,function_id,function_sequence,cursor_ms)=(?1,?2,?3,?4) RETURNING cursor_ms",
            )
            .bind_refs(bindings.iter().chain([&next_value]))?
            .first::<i64>(Some("cursor_ms"))
            .await?;
        if replaced.is_none() {
            return Ok(());
        }
        schedule.key.cursor_ms = next;
    }
    if next <= now + PLAN_AHEAD_MS {
        let delay = ((next - Date::now().as_millis() as i64).max(0) + 999) / 1000;
        events::defer_function_schedule(env, schedule.key, delay as u32).await?;
    }
    Ok(())
}

async fn reserve(env: &Env, db: &D1Database, key: &ScheduleWake, due: i64, next: i64) -> Result<bool> {
    let id = identifiers::unique()?;
    let now = Date::now().as_millis();
    let stamp = create::timestamp(now)?;
    let model = json!({
        "$id":id,"$createdAt":stamp,"$updatedAt":stamp,"$permissions":[],
        "resourceId":key.function_id,"resourceType":"functions","trigger":"schedule",
        "status":"waiting","requestMethod":"POST","requestPath":"/","requestHeaders":[],
        "responseStatusCode":0,"responseHeaders":[],"responseBody":"","errors":"","logs":"","duration":0.0,
        "scheduledAt":Value::Null
    })
    .to_string();
    // The cursor is the reservation. Its movement and the job are committed in the same batch.
    let advance = db
        .prepare(
            "UPDATE platform_function_schedules SET cursor_ms=?5
         WHERE (project_id,function_id,function_sequence,cursor_ms)=(?1,?2,?3,?4) RETURNING cursor_ms",
        )
        .bind_refs(key.bindings().iter().chain([&D1Type::Real(next as f64)]))?;
    let execution = db
        .prepare(
            "INSERT INTO platform_function_executions(
             project_id,function_id,function_sequence,id,created_at_ms,source_order,response,recurring_due_at_ms)
         SELECT project_id,id,source_sequence,?4,?5,?5*1000,json_set(?6,'$.deploymentId',active_deployment_id),?7
         FROM platform_compute_resources WHERE (project_id,kind,id,source_sequence)=(?1,'function',?2,?3)
           AND active_deployment_id<>'' AND changes()=1
         ON CONFLICT(project_id,function_id,function_sequence,recurring_due_at_ms)
           WHERE recurring_due_at_ms IS NOT NULL DO NOTHING",
        )
        .bind_refs(
            [
                D1Type::Text(&key.project_id),
                D1Type::Text(&key.function_id),
                D1Type::Text(&key.function_sequence),
                D1Type::Text(&id),
                D1Type::Real(now as f64),
                D1Type::Text(&model),
                D1Type::Real(due as f64),
            ]
            .iter(),
        )?;
    let job = db
        .prepare(
            "INSERT INTO platform_function_jobs(project_id,execution_id,due_at_ms,input_digest,actor_id,recurring)
         SELECT ?1,?2,?3,printf('%064d',0),'',1 WHERE changes()=1 RETURNING execution_id",
        )
        .bind_refs([D1Type::Text(&key.project_id), D1Type::Text(&id), D1Type::Real(due as f64)].iter())?;
    let outbox = db
        .prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT project_id,'','functions.'||function_id||'.executions.'||id||'.create','','',response,?3
         FROM platform_function_executions WHERE (project_id,id)=(?1,?2) AND changes()=1",
        )
        .bind_refs([key.project_id.as_str(), id.as_str(), stamp.as_str()].map(D1Type::Text).iter())?;
    let result = db.batch(vec![advance, execution, job, outbox]).await?;
    if !result[2].results::<Value>()?.is_empty() {
        jobs::announce(env, &key.project_id, &id).await;
    }
    Ok(!result[0].results::<Value>()?.is_empty())
}
