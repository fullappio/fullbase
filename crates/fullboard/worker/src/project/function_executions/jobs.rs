use std::time::Duration;

use futures_util::future::{Either, select};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use worker::{
    Date, Delay, Env, Headers, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use super::{Grant, create, event_dispatch};
use crate::{
    compute_runtime::{self, Deployment},
    events,
};

#[derive(Deserialize, Serialize)]
pub(super) struct JobInput {
    pub method: String,
    pub path: String,
    pub body: String,
    pub headers: Vec<(String, String)>,
    pub user: String,
    pub trigger: String,
}

#[derive(Deserialize)]
struct JobKey {
    project_id: String,
    execution_id: String,
    #[serde(default)]
    external_input: u8,
}

#[derive(Deserialize)]
struct ClaimedJob {
    input_digest: String,
    started_at_ms: u64,
    recurring: u8,
    event_outbox: Option<String>,
}

impl ClaimedJob {
    fn uses_r2(&self) -> bool {
        self.recurring == 0 && self.event_outbox.is_none()
    }
}

#[derive(Deserialize)]
struct Context {
    function_id: String,
    function_sequence: String,
    response: String,
    timeout_seconds: u32,
    deployment: Option<String>,
    deployment_sequence: Option<String>,
}

fn input_key(project: &str, execution: &str) -> String {
    format!("function-execution-inputs/{project}/{execution}.json")
}

pub(super) async fn insert(
    env: &Env,
    db: &D1Database,
    reserve: D1PreparedStatement,
    grant: &Grant<'_>,
    id: &str,
    due: i64,
    input: &JobInput,
) -> Result<bool> {
    let body = serde_json::to_vec(input)?;
    let digest = format!("{:x}", Sha256::digest(&body));
    db.prepare(
        "INSERT INTO platform_function_input_gc(project_id,execution_id,due_at_ms)
         VALUES(?1,?2,CAST(unixepoch('subsec')*1000 AS INTEGER)+900000)",
    )
    .bind_refs([grant.project, id].map(D1Type::Text).iter())?
    .run()
    .await?;
    env.bucket("FUNCTIONS")?.put(input_key(grant.project, id), body).execute().await?;
    let publish = db
        .prepare(
            "INSERT INTO platform_function_jobs(project_id,execution_id,due_at_ms,input_digest,actor_id)
         SELECT ?1,?2,?3,?4,?5 WHERE changes()=1 RETURNING execution_id",
        )
        .bind_refs(
            [
                D1Type::Text(grant.project),
                D1Type::Text(id),
                D1Type::Real(due as f64),
                D1Type::Text(&digest),
                D1Type::Text(grant.actor),
            ]
            .iter(),
        )?;
    let stamp = create::timestamp(Date::now().as_millis())?;
    let event = db
        .prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT project_id,?3,'functions.'||function_id||'.executions.'||id||'.create','','',response,?4
         FROM platform_function_executions WHERE project_id=?1 AND id=?2 AND changes()=1",
        )
        .bind_refs([grant.project, id, grant.actor, &stamp].map(D1Type::Text).iter())?;
    let result = db.batch(vec![reserve, publish, event]).await?;
    if result[1].results::<Value>()?.is_empty() {
        cleanup_input(env, grant.project, id).await;
        return Ok(false);
    }
    Ok(true)
}

pub(super) async fn announce(env: &Env, project: &str, id: &str) {
    if let Err(error) = events::send_function_execution(env, project, id).await {
        worker::console_error!("Unable to enqueue the function execution; scheduling will retry: {error}");
    }
}

pub(crate) async fn scheduled(env: &Env) -> Result<()> {
    let db = env.d1("PLATFORM")?;
    let pending = db
        .prepare(
            "SELECT project_id,execution_id FROM platform_function_jobs
         WHERE started_at_ms IS NULL AND due_at_ms<=unixepoch('subsec')*1000 ORDER BY due_at_ms LIMIT 32",
        )
        .all()
        .await?
        .results::<JobKey>()?;
    for job in pending {
        announce(env, &job.project_id, &job.execution_id).await;
    }
    let expired = db
        .prepare(
            "SELECT j.project_id,j.execution_id,(j.recurring=0 AND j.event_outbox_id IS NULL) AS external_input FROM platform_function_jobs j
         JOIN platform_function_executions e ON (e.project_id,e.id)=(j.project_id,j.execution_id)
         JOIN platform_compute_resources r
          ON (r.project_id,r.kind,r.id,r.source_sequence)=(e.project_id,'function',e.function_id,e.function_sequence)
         WHERE j.started_at_ms IS NOT NULL
           AND j.started_at_ms+(min(r.request_timeout_seconds,900)+60)*1000<=unixepoch('subsec')*1000
         ORDER BY j.started_at_ms LIMIT 32",
        )
        .all()
        .await?
        .results::<JobKey>()?;
    for job in expired {
        if finish(
            &db,
            &job.project_id,
            &job.execution_id,
            None,
            "Execution interrupted before its result was recorded.",
        )
        .await?
            && job.external_input == 1
        {
            cleanup_input(env, &job.project_id, &job.execution_id).await;
        }
    }
    let garbage = db
        .prepare(
            "SELECT g.project_id,g.execution_id FROM platform_function_input_gc g
         WHERE g.due_at_ms<=unixepoch('subsec')*1000 AND NOT EXISTS (
            SELECT 1 FROM platform_function_jobs j WHERE (j.project_id,j.execution_id)=(g.project_id,g.execution_id)
         ) ORDER BY g.due_at_ms LIMIT 32",
        )
        .all()
        .await?
        .results::<JobKey>()?;
    for job in garbage {
        cleanup_input(env, &job.project_id, &job.execution_id).await;
    }
    Ok(())
}

pub(crate) async fn consume(env: &Env, db: &D1Database, project: &str, id: &str) -> Result<()> {
    let args = [project, id].map(D1Type::Text);
    let claim = db
        .prepare(
            "UPDATE platform_function_jobs SET started_at_ms=CAST(unixepoch('subsec')*1000 AS INTEGER)
         WHERE project_id=?1 AND execution_id=?2 AND started_at_ms IS NULL
           AND due_at_ms<=unixepoch('subsec')*1000 RETURNING input_digest,started_at_ms,recurring,CAST(event_outbox_id AS TEXT) AS event_outbox",
        )
        .bind_refs(args.iter())?;
    let start = db
        .prepare(
            "UPDATE platform_function_executions
           SET response=json_set(response,'$.status','processing')
         WHERE project_id=?1 AND id=?2 AND changes()=1",
        )
        .bind_refs(args.iter())?;
    let result = db.batch(vec![claim, start]).await?;
    let Some(claimed) = result[0].results::<ClaimedJob>()?.into_iter().next() else { return Ok(()) };
    let context = db
        .prepare(
            "SELECT e.function_id,e.function_sequence,e.response,r.request_timeout_seconds AS timeout_seconds,
                d.id AS deployment,d.source_sequence AS deployment_sequence
         FROM platform_function_executions e
         JOIN platform_compute_resources r ON
              (r.project_id,r.kind,r.id,r.source_sequence)=(e.project_id,'function',e.function_id,e.function_sequence)
         LEFT JOIN platform_compute_deployments d
           ON (d.project_id,d.resource_kind,d.resource_id,d.resource_sequence,d.id)=
              (r.project_id,r.kind,r.id,r.source_sequence,r.active_deployment_id) AND d.status='ready'
         WHERE e.project_id=?1 AND e.id=?2",
        )
        .bind_refs(args.iter())?
        .first::<Context>(None)
        .await?;
    let Some(context) = context else {
        if claimed.uses_r2() {
            cleanup_input(env, project, id).await;
        }
        return Ok(());
    };
    let timeout_ms = u64::from(context.timeout_seconds.min(900)) * 1000;
    let remaining = timeout_ms.saturating_sub(Date::now().as_millis().saturating_sub(claimed.started_at_ms));
    let task = invoke(env, db, &context, project, id, &claimed);
    let (result, error) = match select(Box::pin(task), Box::pin(Delay::from(Duration::from_millis(remaining)))).await {
        Either::Left((Ok(outcome), _)) => (Some(outcome), ""),
        Either::Left((Err(error), _)) => {
            worker::console_error!("Function job could not execute: {error}");
            (None, "The function Worker could not execute.")
        }
        Either::Right(_) => (None, "Asynchronous function execution timed out."),
    };
    if finish(db, project, id, result.as_ref(), error).await? && claimed.uses_r2() {
        cleanup_input(env, project, id).await;
    }
    Ok(())
}

struct Outcome {
    status: u16,
    headers: Vec<Value>,
    deployment: String,
}

async fn invoke(
    env: &Env,
    db: &D1Database,
    context: &Context,
    project: &str,
    id: &str,
    job: &ClaimedJob,
) -> Result<Outcome> {
    let response: Value = serde_json::from_str(&context.response)?;
    let (Some(deployment), Some(sequence)) = (&context.deployment, &context.deployment_sequence) else {
        return Err("no ready function deployment".into());
    };
    let (input, event_name) = if let Some(event) = &job.event_outbox {
        let (input, name) = event_dispatch::input(db, project, event).await?;
        (input, Some(name))
    } else if job.recurring == 1 {
        (
            JobInput {
                method: "POST".to_owned(),
                path: "/".to_owned(),
                body: String::new(),
                headers: Vec::new(),
                user: String::new(),
                trigger: "schedule".to_owned(),
            },
            None,
        )
    } else {
        (load_input(env, project, id, &job.input_digest).await?, None)
    };
    let method = create::parse_method(&input.method).ok_or("invalid saved execution method")?;
    let headers = Headers::new();
    for (name, value) in &input.headers {
        headers.set(name, value)?;
    }
    let trigger = response["trigger"].as_str().unwrap_or("http");
    if trigger != input.trigger {
        return Err("function job trigger does not match".into());
    }
    let mut request = create::runtime_request(method, &input.path, headers, id, trigger, &input.user)?;
    if let Some(event) = event_name {
        request.headers_mut()?.set("x-appwrite-event", &event)?;
    }
    let target = Deployment {
        project,
        kind: "function",
        resource: &context.function_id,
        resource_sequence: &context.function_sequence,
        id: deployment,
        sequence,
    };
    let bundle = target.prepare(env, db).await?.map_err(|_| "function bundle is unavailable")?;
    let mut response = compute_runtime::run(env, db, &target, bundle, &mut request, &input.body).await?;
    let body = create::response_text(&mut response).await?;
    let headers = create::recorded_headers(response.headers(), &body);
    Ok(Outcome { status: response.status_code(), headers, deployment: deployment.clone() })
}

async fn load_input(env: &Env, project: &str, id: &str, digest: &str) -> Result<JobInput> {
    let object = env
        .bucket("FUNCTIONS")?
        .get(input_key(project, id))
        .execute()
        .await?
        .filter(|object| object.size() <= 6 * create::LIMIT as u64 + 65_536)
        .ok_or("function job input is unavailable")?;
    let bytes = object.body().ok_or("function job input body is unavailable")?.bytes().await?;
    if format!("{:x}", Sha256::digest(&bytes)) != digest {
        return Err("function job input digest does not match".into());
    }
    Ok(serde_json::from_slice(&bytes)?)
}

/// Records a queued execution's outcome. The reference functions worker
/// writes the status, headers and errors but never the response body
/// (src/Appwrite/Platform/Workers/Functions.php:497-503, 800-815), so an
/// asynchronous, scheduled or event execution keeps `responseBody` empty.
async fn finish(db: &D1Database, project: &str, id: &str, outcome: Option<&Outcome>, error: &str) -> Result<bool> {
    let status = outcome.map_or(500, |outcome| outcome.status);
    let stamp = create::timestamp(Date::now().as_millis())?;
    let data = json!({
        "status":if status>=500 {"failed"} else {"completed"},
        "responseStatusCode":status,"responseHeaders":outcome.map_or_else(Vec::new,|outcome| outcome.headers.clone()),
        "errors":error,"$updatedAt":stamp,"deploymentId":outcome.map(|outcome| &outcome.deployment),
    })
    .to_string();
    let write = db
        .prepare(
            "UPDATE platform_function_executions AS e SET response=(
         SELECT json_set(e.response,
             '$.status',json_extract(?3,'$.status'),'$.responseStatusCode',json_extract(?3,'$.responseStatusCode'),
             '$.responseHeaders',json_extract(?3,'$.responseHeaders'),
             '$.responseBody','',
             '$.errors',json_extract(?3,'$.errors'),
             '$.deploymentId',coalesce(json_extract(?3,'$.deploymentId'),json_extract(e.response,'$.deploymentId')),
             '$.duration',max((unixepoch('subsec')*1000-j.started_at_ms)/1000,0),
             '$.\"$updatedAt\"',json_extract(?3,'$.\"$updatedAt\"'))
         FROM platform_function_jobs j WHERE (j.project_id,j.execution_id)=(e.project_id,e.id))
         WHERE project_id=?1 AND id=?2 AND json_extract(response,'$.status')='processing' AND EXISTS (
           SELECT 1 FROM platform_function_jobs j WHERE (j.project_id,j.execution_id)=(e.project_id,e.id)
             AND j.started_at_ms IS NOT NULL
         ) RETURNING id",
        )
        .bind_refs([project, id, &data].map(D1Type::Text).iter())?;
    let delete = db
        .prepare("DELETE FROM platform_function_jobs WHERE project_id=?1 AND execution_id=?2 AND changes()=1")
        .bind_refs([project, id].map(D1Type::Text).iter())?;
    let result = db.batch(vec![write, delete]).await?;
    Ok(!result[0].results::<Value>()?.is_empty())
}

pub(super) async fn cleanup_input(env: &Env, project: &str, id: &str) {
    let result = async {
        env.bucket("FUNCTIONS")?.delete(input_key(project, id)).await?;
        env.d1("PLATFORM")?
            .prepare("DELETE FROM platform_function_input_gc WHERE project_id=?1 AND execution_id=?2")
            .bind_refs([project, id].map(D1Type::Text).iter())?
            .run()
            .await?;
        Ok::<_, worker::Error>(())
    }
    .await;
    if let Err(error) = result {
        worker::console_error!("Unable to delete a finished function job's input: {error}");
    }
}
