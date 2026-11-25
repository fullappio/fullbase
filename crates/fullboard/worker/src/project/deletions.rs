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
struct TableName {
    name: String,
}

#[derive(Deserialize)]
struct ProjectRow {
    project_id: String,
}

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
pub(crate) async fn enqueue(db: &D1Database, project: &str, actor: &str, proof: &str, names: &str) -> Result<Enqueued> {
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
pub(crate) async fn enqueue_authorized(db: &D1Database, project: &str, actor: &str) -> Result<Enqueued> {
    let stamp = iso(Date::now().as_millis() as i64)?;
    let event = format!("projects.{project}.delete");
    let payload = json!({"$id": project}).to_string();
    let resource = format!("project/{project}");
    let update = db
        .prepare(
            r#"UPDATE platform_projects SET
               project_metadata=json_set(project_metadata,'$.status','deleting','$.deletedAt',?3,
                 '$."$updatedAt"',?3)
             WHERE id=?1 AND id<>'console'
               AND coalesce(json_extract(project_metadata,'$.status'),'active')<>'deleting'
             RETURNING id"#,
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
    if job.stage == "project" {
        // A row can be written by a worker that still holds the project while
        // the job waits. Go back to draining instead of running the unbounded
        // project cascade over a non-empty tenant.
        if !drained(db, project).await? {
            db.prepare(
                "UPDATE platform_project_deletions SET stage='tenant',attempts=attempts+1,updated_at=?2
                 WHERE project_id=?1 AND stage='project'",
            )
            .bind_refs([&D1Type::Text(project), &D1Type::Text(&stamp)])?
            .run()
            .await?;
            return Ok(0);
        }
        let deleted = delete_project(db, project).await?;
        finish(db, project, &stamp, job.deleted_rows, job.attempts + 1).await?;
        return Ok(deleted);
    }

    let tables =
        db.prepare(TABLES).all().await?.results::<TableName>()?.into_iter().map(|row| row.name).collect::<Vec<_>>();
    let mut deleted = 0usize;
    let mut used = 0usize;
    let mut complete = true;
    // A short batch means this table is drained, not the whole tenant: continue
    // with the next table. Only stop when the per-call batch budget is spent,
    // and only delete the project after a complete pass finds every table empty.
    'outer: for table in tables {
        let table = quote(&table);
        loop {
            if used >= batches {
                complete = false;
                break 'outer;
            }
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
            if count < BATCH as usize {
                break;
            }
        }
    }
    let total = job.deleted_rows.saturating_add(deleted as i32);
    if !complete || !drained(db, project).await? {
        db.prepare(
            "UPDATE platform_project_deletions
             SET deleted_rows=?2,attempts=attempts+1,updated_at=?3
             WHERE project_id=?1 AND stage='tenant'",
        )
        .bind_refs([&D1Type::Text(project), &D1Type::Integer(total), &D1Type::Text(&stamp)])?
        .run()
        .await?;
        return Ok(deleted);
    }

    let moved = db
        .prepare(
            "UPDATE platform_project_deletions
             SET stage='project',deleted_rows=?2,attempts=attempts+1,updated_at=?3
             WHERE project_id=?1 AND stage='tenant' RETURNING project_id",
        )
        .bind_refs([&D1Type::Text(project), &D1Type::Integer(total), &D1Type::Text(&stamp)])?
        .first::<String>(Some("project_id"))
        .await?
        .is_some();
    if !moved {
        return Ok(deleted);
    }
    if !drained(db, project).await? {
        db.prepare(
            "UPDATE platform_project_deletions SET stage='tenant',attempts=attempts+1,updated_at=?2
             WHERE project_id=?1 AND stage='project'",
        )
        .bind_refs([&D1Type::Text(project), &D1Type::Text(&stamp)])?
        .run()
        .await?;
        return Ok(deleted);
    }
    let removed = delete_project(db, project).await?;
    finish(db, project, &stamp, total, job.attempts + 1).await?;
    Ok(removed)
}

/// Completes only when no table that carries `project_id` still has a row for
/// the tenant. `LIMIT 1` across a `UNION ALL` stops at the first hit, so the
/// check is one round-trip and independent of the number of tables.
async fn drained(db: &D1Database, project: &str) -> Result<bool> {
    let tables =
        db.prepare(TABLES).all().await?.results::<TableName>()?.into_iter().map(|row| row.name).collect::<Vec<_>>();
    if tables.is_empty() {
        return Ok(true);
    }
    // D1 limits a compound SELECT to 100 terms; the catalog has more tenant
    // tables than that.
    for (index, chunk) in tables.chunks(10).enumerate() {
        let query = chunk
            .iter()
            .map(|table| format!("SELECT 1 FROM {} WHERE project_id=?1", quote(table)))
            .collect::<Vec<_>>()
            .join(" UNION ALL ");
        let present = match db
            .prepare(format!("SELECT 1 AS present FROM ({query}) LIMIT 1"))
            .bind_refs([&D1Type::Text(project)])?
            .first::<u8>(Some("present"))
            .await
        {
            Ok(present) => present.is_some(),
            Err(error) => {
                worker::console_error!("drain chunk {index} ({} tables) failed: {error}", chunk.len());
                return Err(error);
            }
        };
        if present {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn delete_project(db: &D1Database, project: &str) -> Result<usize> {
    Ok(db
        .prepare(
            "DELETE FROM platform_projects WHERE id=?1
               AND coalesce(json_extract(project_metadata,'$.status'),'active')='deleting'
             RETURNING id",
        )
        .bind_refs([&D1Type::Text(project)])?
        .all()
        .await?
        .results::<Value>()?
        .len())
}

async fn finish(db: &D1Database, project: &str, stamp: &str, deleted_rows: i32, attempts: i32) -> Result<()> {
    db.prepare(
        "UPDATE platform_project_deletions
         SET stage='done',deleted_rows=?2,attempts=?3,updated_at=?4,completed_at=?4
         WHERE project_id=?1",
    )
    .bind_refs(
        [D1Type::Text(project), D1Type::Integer(deleted_rows), D1Type::Integer(attempts), D1Type::Text(stamp)].iter(),
    )?
    .run()
    .await?;
    Ok(())
}

/// Delete completed jobs after the retention window. The job has no foreign
/// key to the project on purpose, so it survives the project row and must be
/// swept on its own.
pub(crate) async fn advance_pending(db: &D1Database, jobs: usize, batches: usize) -> Result<()> {
    let projects = db
        .prepare(
            "SELECT project_id FROM platform_project_deletions WHERE stage<>'done'
             ORDER BY updated_at LIMIT ?1",
        )
        .bind_refs([&D1Type::Integer(jobs as i32)])?
        .all()
        .await?
        .results::<ProjectRow>()?
        .into_iter()
        .map(|row| row.project_id)
        .collect::<Vec<_>>();
    for project in projects {
        advance(db, &project, batches).await?;
    }
    db.prepare(
        "DELETE FROM platform_project_deletions WHERE rowid IN (
           SELECT rowid FROM platform_project_deletions
           WHERE stage='done' AND completed_at IS NOT NULL AND completed_at<?1
           ORDER BY completed_at LIMIT ?2)",
    )
    .bind_refs([&D1Type::Text(&completed_before()?), &D1Type::Integer(jobs as i32)])?
    .run()
    .await?;
    Ok(())
}

fn completed_before() -> Result<String> {
    const RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1000;
    iso(Date::now().as_millis() as i64 - RETENTION_MS)
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}
