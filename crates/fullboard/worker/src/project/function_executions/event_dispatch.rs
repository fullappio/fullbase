use serde::Deserialize;
use worker::{
    Date, Env, Result,
    d1::{D1Database, D1Type},
};

use super::{create, jobs};
use crate::{events, http::API_VERSION, realtime::function_event};

#[derive(Deserialize)]
struct Execution {
    execution_id: String,
}

pub(crate) async fn schedule(env: &Env, db: &D1Database, id: &str) -> Result<()> {
    let Some(event) = function_event(db, id).await? else { return Ok(()) };
    let Some(name) = event.names.first() else { return Ok(()) };
    let body = serde_json::to_string(&event.body)?;
    let names = serde_json::to_string(&event.names)?;
    let now = Date::now().as_millis();
    let stamp = create::timestamp(now)?;
    let saved = db
        .prepare(
            "INSERT INTO platform_function_event_payloads(outbox_id,project_id,name,body)
             SELECT e.id,e.project_id,?3,?4 FROM platform_outbox e JOIN platform_function_event_origins origin
                 ON (origin.outbox_id,origin.project_id)=(e.id,e.project_id)
             WHERE e.id=CAST(?1 AS INTEGER) AND e.project_id=?2 AND e.dispatched_at IS NULL
               AND EXISTS (
                 SELECT 1 FROM platform_compute_resources r, json_each(r.document,'$.events') AS configured
                 WHERE r.project_id=e.project_id AND r.kind='function'
                   AND configured.value IN (SELECT value FROM json_each(?5))
               )
             ON CONFLICT(outbox_id) DO NOTHING",
        )
        .bind_refs([id, &event.project, name, &body, &names].map(D1Type::Text).iter())?;
    let executions = db
        .prepare(
            r#"WITH selected AS MATERIALIZED (
             SELECT r.project_id,r.id AS function_id,r.source_sequence AS function_sequence,
                    r.active_deployment_id AS deployment,lower(hex(randomblob(12))) AS id
             FROM platform_compute_resources r
             WHERE r.project_id=?2 AND r.kind='function' AND changes()=1
               AND EXISTS (
                 SELECT 1 FROM json_each(r.document,'$.events') configured
                 WHERE configured.value IN (SELECT value FROM json_each(?3))
               )
             ORDER BY r.rowid
           )
           INSERT INTO platform_function_executions
             (project_id,function_id,function_sequence,id,created_at_ms,source_order,response,event_outbox_id)
           SELECT project_id,function_id,function_sequence,id,?4,?4*1000,
              json_object('$id',id,'$createdAt',?5,'$updatedAt',?5,'$permissions',json('[]'),
                'resourceId',function_id,'resourceType','functions','deploymentId',deployment,
                'trigger','event','status','waiting','requestMethod','POST','requestPath','/',
                'requestHeaders',json('[{"name":"content-type","value":"application/json"}]'),
                'responseStatusCode',0,'responseHeaders',json('[]'),'responseBody','','logs','','errors','',
                'duration',0.0,'scheduledAt',NULL), CAST(?1 AS INTEGER)
           FROM selected
           WHERE true
           ON CONFLICT(event_outbox_id,project_id,function_id,function_sequence)
             WHERE event_outbox_id IS NOT NULL DO NOTHING"#,
        )
        .bind_refs(
            [
                D1Type::Text(id),
                D1Type::Text(&event.project),
                D1Type::Text(&names),
                D1Type::Real(now as f64),
                D1Type::Text(&stamp),
            ]
            .iter(),
        )?;
    let queued = db
        .prepare(
            "INSERT INTO platform_function_jobs
             (project_id,execution_id,due_at_ms,input_digest,actor_id,event_outbox_id)
         SELECT project_id,id,?3,printf('%064d',0),'',event_outbox_id
         FROM platform_function_executions
         WHERE project_id=?2 AND event_outbox_id=CAST(?1 AS INTEGER) AND changes()>0
         RETURNING execution_id",
        )
        .bind_refs([D1Type::Text(id), D1Type::Text(&event.project), D1Type::Real(now as f64)].iter())?;
    let notices = db
        .prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT project_id,'','functions.'||function_id||'.executions.'||id||'.create','','',response,?3
         FROM platform_function_executions
         WHERE project_id=?2 AND event_outbox_id=CAST(?1 AS INTEGER) AND changes()>0",
        )
        .bind_refs([id, &event.project, &stamp].map(D1Type::Text).iter())?;
    let results = db.batch(vec![saved, executions, queued, notices]).await?;
    let executions = results[2].results::<Execution>()?;
    let ids = executions.iter().take(32).map(|execution| execution.execution_id.as_str());
    if let Err(error) = events::send_function_executions(env, &event.project, ids).await {
        worker::console_error!("Unable to enqueue function events; scheduling will retry: {error}");
    }
    Ok(())
}

#[derive(Deserialize)]
struct Input {
    name: String,
    body: String,
}

pub(super) async fn input(db: &D1Database, project: &str, id: &str) -> Result<(jobs::JobInput, String)> {
    let row = db
        .prepare(
            "SELECT name,body FROM platform_function_event_payloads
             WHERE project_id=?1 AND outbox_id=CAST(?2 AS INTEGER)",
        )
        .bind_refs([project, id].map(D1Type::Text).iter())?
        .first::<Input>(None)
        .await?
        .ok_or("Function event payload is unavailable.")?;
    Ok((
        jobs::JobInput {
            method: "POST".to_owned(),
            path: "/".to_owned(),
            body: row.body,
            headers: vec![
                ("content-type".to_owned(), "application/json".to_owned()),
                ("user-agent".to_owned(), format!("Appwrite/{API_VERSION}")),
            ],
            user: String::new(),
            trigger: "event".to_owned(),
        },
        row.name,
    ))
}

pub(crate) async fn prune(env: &Env) -> Result<()> {
    env.d1("PLATFORM")?
        .prepare(
            "DELETE FROM platform_function_event_payloads WHERE outbox_id IN (
                SELECT p.outbox_id FROM platform_function_event_payloads p
                JOIN platform_outbox e ON p.outbox_id=e.id
                WHERE e.dispatched_at IS NOT NULL AND NOT EXISTS (
                    SELECT 1 FROM platform_function_jobs j WHERE j.event_outbox_id=p.outbox_id
                )
                ORDER BY p.outbox_id LIMIT 100
             )",
        )
        .run()
        .await?;
    Ok(())
}
