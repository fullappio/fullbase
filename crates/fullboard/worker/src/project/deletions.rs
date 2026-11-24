use serde::Deserialize;
use serde_json::{Value, json};
use worker::{
    Date, Result,
    d1::{D1Database, D1Type},
};

use super::GRANTED_ANY;
use crate::account::iso;

pub(crate) const BATCH: i32 = 100;

#[derive(Deserialize)]
struct Job {
    stage: String,
    deleted_rows: i32,
    attempts: i32,
}

pub(crate) enum Enqueued {
    New,
    Pending,
    Missing,
}

const TABLES: &str = r#"
    SELECT m.name FROM sqlite_master m
    WHERE m.type='table' AND m.name LIKE 'platform_%'
      AND m.name NOT IN ('platform_projects','platform_project_deletions','platform_outbox')
      AND EXISTS (SELECT 1 FROM pragma_table_info(m.name) WHERE name='project_id')
    ORDER BY m.name
"#;

/// Marks the project deleting and records a durable deletion job. The audit is
/// written exactly once, with the same event and resource as the reference.
pub(crate) async fn enqueue(
    db: &D1Database,
    project: &str,
    actor: &str,
    proof: &str,
    names: &str,
) -> Result<Enqueued> {
    let stamp = iso(Date::now().as_millis() as i64)?;
    let event = format!("projects.{project}.delete");
    let payload = json!({"$id": project}).to_string();
    let resource = format!("project/{project}");
    let update = db
        .prepare(format!(
            "UPDATE platform_projects SET
               project_metadata=json_set(project_metadata,'$.status','deleting','$.deletedAt',?4,
                 '$.\"$updatedAt\"',?4)
             WHERE id=?1 AND coalesce(json_extract(project_metadata,'$.status'),'active')<>'deleting'
               AND {GRANTED_ANY}
             RETURNING id"
        ))
        .bind_refs([project, proof, names, &stamp].map(D1Type::Text).iter())?;
    let job = db
        .prepare(
            "INSERT INTO platform_project_deletions(project_id,actor_id,stage,deleted_rows,attempts,created_at,updated_at)
             SELECT ?1,?2,'tenant',0,0,?3,?3 WHERE changes()=1
             ON CONFLICT(project_id) DO NOTHING",
        )
        .bind_refs([project, actor, &stamp].map(D1Type::Text).iter())?;
    let outbox = db
        .prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT ?1,?2,?3,'project.delete',?4,?5,?6 WHERE changes()=1",
        )
        .bind_refs([project, actor, &event, &resource, &payload, &stamp].map(D1Type::Text).iter())?;
    let results = db.batch(vec![update, job, outbox]).await?;
    if !results
        .first()
        .ok_or_else(|| worker::Error::RustError("missing project deletion result".into()))?
        .results::<Value>()?
        .is_empty()
    {
        return Ok(Enqueued::New);
    }
    let visible = db
        .prepare(format!("SELECT 1 AS present FROM platform_projects WHERE id=?1 AND {GRANTED_ANY}"))
        .bind_refs([project, proof, names].map(D1Type::Text).iter())?
        .first::<u8>(Some("present"))
        .await?
        .is_some();
    Ok(if visible { Enqueued::Pending } else { Enqueued::Missing })
}

/// Same durable job for callers already authorized by the console ACL (the
/// organization and legacy project directories).
pub(crate) async fn enqueue_authorized(
    db: &D1Database,
    project: &str,
    actor: &str,
) -> Result<Enqueued> {
    let stamp = iso(Date::now().as_millis() as i64)?;
    let event = format!("projects.{project}.delete");
    let payload = json!({"$id": project}).to_string();
    let resource = format!("project/{project}");
    let update = db
        .prepare(
            "UPDATE platform_projects SET
               project_metadata=json_set(project_metadata,'$.status','deleting','$.deletedAt',?3,
                 '$."$updatedAt"',?3)
             WHERE id=?1 AND id<>'console'
               AND coalesce(json_extract(project_metadata,'$.status'),'active')<>'deleting'
             RETURNING id",
        )
        .bind_refs([project, actor, &stamp].map(D1Type::Text).iter())?;
    let job = db
        .prepare(
            "INSERT INTO platform_project_deletions(project_id,actor_id,stage,deleted_rows,attempts,created_at,updated_at)
             SELECT ?1,?2,'tenant',0,0,?3,?3 WHERE changes()=1
             ON CONFLICT(project_id) DO NOTHING",
        )
        .bind_refs([project, actor, &stamp].map(D1Type::Text).iter())?;
    let outbox = db
        .prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT ?1,?2,?3,'project.delete',?4,?5,?6 WHERE changes()=1",
        )
        .bind_refs([project, actor, &event, &resource, &payload, &stamp].map(D1Type::Text).iter())?;
    let results = db.batch(vec![update, job, outbox]).await?;
    if !results
        .first()
        .ok_or_else(|| worker::Error::RustError("missing project deletion result".into()))?
        .results::<Value>()?
        .is_empty()
    {
        return Ok(Enqueued::New);
    }
    let present = db
        .prepare("SELECT 1 AS present FROM platform_projects WHERE id=?1 AND id<>'console'")
        .bind_refs([&D1Type::Text(project)])?
        .first::<u8>(Some("present"))
        .await?
        .is_some();
    Ok(if present { Enqueued::Pending } else { Enqueued::Missing })
}

/// Drains tenant rows in fixed-size batches, then removes the project row. Each
/// call is bounded by `batches` and is safe to retry from the persisted job.
pub(crate) async fn advance(db: &D1Database, project: &str, batches: usize) -> Result<usize> {
    let Some(job) = db
        .prepare(
            "SELECT stage,deleted_rows,attempts FROM platform_project_deletions
             WHERE project_id=?1 AND stage<>'done'",
        )
        .bind_refs([&D1Type::Text(project)])?
        .first::<Job>(None)
        .await?
    else {
        return Ok(0);
    };
    let stamp = iso(Date::now().as_millis() as i64)?;
    let mut stage = job.stage;
    if stage == "project" {
        let deleted = db
            .prepare(
                "DELETE FROM platform_projects WHERE id=?1
                   AND coalesce(json_extract(project_metadata,'$.status'),'active')='deleting'
                 RETURNING id",
            )
            .bind_refs([&D1Type::Text(project)])?
            .all()
            .await?
            .results::<Value>()?
            .len();
        finish(db, project, &stamp, job.deleted_rows, job.attempts).await?;
        return Ok(deleted);
    }

    let tables = db.prepare(TABLES).all().await?.results::<String>()?;
    let mut deleted = 0usize;
    let mut used = 0usize;
    'outer: for table in tables {
        let table = quote(&table);
        loop {
            let result = db
                .prepare(format!(
                    "DELETE FROM {table} WHERE rowid IN (
                       SELECT rowid FROM {table} WHERE project_id=?1 LIMIT ?2
                     ) RETURNING rowid"
                ))
                .bind_refs([&D1Type::Text(project), &D1Type::Integer(BATCH)])?
                .all()
                .await?;
            let count = result.results::<Value>()?.len();
            if count > 0 {
                deleted += count;
                used += 1;
            }
            if count < BATCH as usize || used >= batches {
                break 'outer;
            }
        }
    }
    if deleted > 0 || used > 0 {
        db.prepare(
            "UPDATE platform_project_deletions
             SET deleted_rows=deleted_rows+?2,attempts=attempts+1,updated_at=?3
             WHERE project_id=?1 AND stage='tenant'",
        )
        .bind_refs([&D1Type::Text(project), &D1Type::Integer(deleted as i32), &D1Type::Text(&stamp)])?
        .run()
        .await?;
        return Ok(deleted);
    }

    stage = "project".to_owned();
    db.prepare(
        "UPDATE platform_project_deletions SET stage=?3,attempts=attempts+1,updated_at=?2
         WHERE project_id=?1 AND stage='tenant'",
    )
    .bind_refs([&D1Type::Text(project), &D1Type::Text(&stamp), &D1Type::Text(&stage)])?
    .run()
    .await?;
    let deleted = db
        .prepare(
            "DELETE FROM platform_projects WHERE id=?1
               AND coalesce(json_extract(project_metadata,'$.status'),'active')='deleting'
             RETURNING id",
        )
        .bind_refs([&D1Type::Text(project)])?
        .all()
        .await?
        .results::<Value>()?
        .len();
    finish(db, project, &stamp, job.deleted_rows, job.attempts + 1).await?;
    Ok(deleted)
}

async fn finish(
    db: &D1Database,
    project: &str,
    stamp: &str,
    deleted_rows: i32,
    attempts: i32,
) -> Result<()> {
    db.prepare(
        "UPDATE platform_project_deletions
         SET stage='done',deleted_rows=?2,attempts=?3,updated_at=?4,completed_at=?4
         WHERE project_id=?1",
    )
    .bind_refs(
        [
            D1Type::Text(project),
            D1Type::Integer(deleted_rows),
            D1Type::Integer(attempts),
            D1Type::Text(stamp),
        ]
        .iter(),
    )?
    .run()
    .await?;
    Ok(())
}

pub(crate) async fn advance_pending(db: &D1Database, jobs: usize, batches: usize) -> Result<()> {
    let projects = db
        .prepare(
            "SELECT project_id FROM platform_project_deletions WHERE stage<>'done'
             ORDER BY updated_at LIMIT ?1",
        )
        .bind_refs([&D1Type::Integer(jobs as i32)])?
        .all()
        .await?
        .results::<String>()?;
    for project in projects {
        advance(db, &project, batches).await?;
    }
    Ok(())
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}