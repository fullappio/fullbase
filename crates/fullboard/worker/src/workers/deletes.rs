//! Asynchronous deletions the reference performs in `worker-deletes` plus the
//! maintenance sweep it triggers for every project.
//!
//! Covered here:
//!
//! - sessions past their own expiry (the revoked-session sweep lives in
//!   `project::prune_sessions` and stays untouched);
//! - file access tokens past their expiry;
//! - deployments whose upload or build never finished. Failing the deployment
//!   releases its upload parts through the `platform_compute_upload_part_removed`
//!   trigger, so `storage::collect_garbage` removes the R2 fragments on a later
//!   Cron; the deployment row is kept so the API can report a failed build.
//!
//! Anything already owned by a module is called from the scheduler as before and
//! is not repeated here: expired account tokens, MFA and passkey challenges,
//! OAuth2 flows, auth devices, auth counters, presences, site logs, function
//! executions, list caches, filtered operator rows, MQTT sessions and the push
//! ledger. Orphaned build, site and function artifacts are collected by
//! `compute_builds::objects::collect_garbage`, and deleted file objects by
//! `storage::collect_garbage`; both already run in `events.rs`.

use serde::Deserialize;
use serde_json::{Value, json};
use worker::{Date, Env, Result, d1::D1Type};

use super::{DAY, observed, seconds};
use crate::account::iso;

const BATCH: i32 = 500;
const DEPLOYMENTS: i32 = 50;

pub(crate) async fn sessions(env: &Env) -> Result<usize> {
    let result = env
        .d1("PLATFORM")?
        .prepare(
            r#"DELETE FROM platform_sessions WHERE rowid IN (
                   SELECT rowid FROM platform_sessions
                   WHERE expires_at_ms<CAST(unixepoch('subsec')*1000 AS INTEGER)
                   ORDER BY expires_at_ms LIMIT ?1)"#,
        )
        .bind_refs([&D1Type::Integer(BATCH)])?
        .run()
        .await?;
    observed(&result)
}

pub(crate) async fn file_tokens(env: &Env) -> Result<usize> {
    let result = env
        .d1("PLATFORM")?
        .prepare(
            r#"DELETE FROM platform_file_tokens WHERE rowid IN (
                   SELECT rowid FROM platform_file_tokens
                   WHERE expires_at_ms IS NOT NULL
                     AND expires_at_ms<CAST(unixepoch('subsec')*1000 AS INTEGER)
                   ORDER BY expires_at_ms LIMIT ?1)"#,
        )
        .bind_refs([&D1Type::Integer(BATCH)])?
        .run()
        .await?;
    observed(&result)
}

#[derive(Deserialize)]
struct Staged {
    project_id: String,
    id: String,
    resource_kind: String,
    resource_id: String,
    source_sequence: String,
    document: String,
}

/// Fail deployments whose source upload or build has been idle past the
/// retention window and whose build lease is free.
///
/// A deployment is only touched while it is `waiting` or `building`, so an
/// active deployment, a ready one and one a build is currently holding are
/// never selected. While building, the build start is the idle reference; while
/// waiting, every accepted upload part bumps the deployment's `$updatedAt`, so
/// a slow upload that keeps making progress is not failed. The upload creation
/// and deployment creation are the fallbacks for a row without a document.
pub(crate) async fn deployments(env: &Env) -> Result<usize> {
    let db = env.d1("PLATFORM")?;
    let retention = seconds(env, "_APP_STORAGE_UPLOAD_RETENTION", 7 * DAY / 1000).min(30 * DAY / 1000);
    let now = Date::now().as_millis() as i64;
    let idle = now - retention * 1000;
    let due = db
        .prepare(
            r#"SELECT d.project_id,d.id,d.resource_kind,d.resource_id,d.source_sequence,d.document
               FROM platform_compute_deployments d
               LEFT JOIN platform_compute_uploads u ON (u.project_id,u.deployment_id)=(d.project_id,d.id)
               LEFT JOIN platform_compute_build_intents b ON (b.project_id,b.deployment_id)=(d.project_id,d.id)
               WHERE d.status IN ('waiting','building')
                 AND d.created_at_ms<=?1
                 AND coalesce(
                       d.build_started_at_ms,
                       CAST(strftime('%s',json_extract(d.document,'$."$updatedAt"')) AS INTEGER)*1000,
                       u.created_at_ms,
                       d.created_at_ms
                     )<=?1
                 AND coalesce(b.lease_until_ms,0)<=?2
                 AND NOT EXISTS (
                     SELECT 1 FROM platform_compute_resources r
                     WHERE (r.project_id,r.kind,r.id,r.source_sequence)
                           =(d.project_id,d.resource_kind,d.resource_id,d.resource_sequence)
                       AND r.active_deployment_id=d.id)
               ORDER BY d.created_at_ms,d.id LIMIT ?3"#,
        )
        .bind_refs([&D1Type::Real(idle as f64), &D1Type::Real(now as f64), &D1Type::Integer(DEPLOYMENTS)])?
        .all()
        .await?
        .results::<Staged>()?;
    let stamp = iso(now)?;
    let mut failed = 0;
    for deployment in due {
        let mut document: Value = serde_json::from_str(&deployment.document).unwrap_or_else(|_| json!({}));
        document["status"] = json!("failed");
        document["$updatedAt"] = json!(stamp);
        let mut logs = document["buildLogs"].as_str().unwrap_or_default().to_owned();
        logs.push_str("\nBuild did not start before the deployment upload expired.\n");
        document["buildLogs"] = json!(logs);
        let document = document.to_string();
        let kind = deployment.resource_kind.as_str();
        let event = format!("{kind}s.{}.deployments.{}.update", deployment.resource_id, deployment.id);
        let resource = format!("{kind}/{}", deployment.resource_id);
        let update = db
            .prepare(
                r#"UPDATE platform_compute_deployments
                   SET status='failed',build_ended_at_ms=CAST(?4 AS INTEGER),document=?5
                   WHERE (project_id,id,source_sequence)=(?1,?2,?3) AND status IN ('waiting','building')
                     AND NOT EXISTS (
                         SELECT 1 FROM platform_compute_resources r
                         WHERE (r.project_id,r.kind,r.id,r.source_sequence)
                               =(platform_compute_deployments.project_id,platform_compute_deployments.resource_kind,
                                 platform_compute_deployments.resource_id,platform_compute_deployments.resource_sequence)
                           AND r.active_deployment_id=platform_compute_deployments.id)
                   RETURNING id"#,
            )
            .bind_refs([
                &D1Type::Text(&deployment.project_id),
                &D1Type::Text(&deployment.id),
                &D1Type::Text(&deployment.source_sequence),
                &D1Type::Real(now as f64),
                &D1Type::Text(&document),
            ])?;
        let publish = db
            .prepare(
                r#"INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
                   SELECT ?1,'',?2,'deployment.update',?3,?4,?5 WHERE changes()=1"#,
            )
            .bind_refs([
                &D1Type::Text(&deployment.project_id),
                &D1Type::Text(&event),
                &D1Type::Text(&resource),
                &D1Type::Text(&document),
                &D1Type::Text(&stamp),
            ])?;
        let latest = db
            .prepare(
                r#"UPDATE platform_compute_resources
                   SET document=json_set(document,'$.latestDeploymentStatus','failed')
                   WHERE (project_id,kind,id,source_sequence)=(?1,?2,?3,?4)
                     AND json_extract(document,'$.latestDeploymentId')=?5 AND changes()=1"#,
            )
            .bind_refs([
                &D1Type::Text(&deployment.project_id),
                &D1Type::Text(kind),
                &D1Type::Text(&deployment.resource_id),
                &D1Type::Text(&deployment.source_sequence),
                &D1Type::Text(&deployment.id),
            ])?;
        let intents = db
            .prepare(
                r#"DELETE FROM platform_compute_build_intents
                   WHERE (project_id,deployment_id)=(?1,?2) AND NOT EXISTS (
                       SELECT 1 FROM platform_compute_deployments
                       WHERE (project_id,id)=(?1,?2) AND status IN ('waiting','building'))"#,
            )
            .bind_refs([&D1Type::Text(&deployment.project_id), &D1Type::Text(&deployment.id)])?;
        let upload = db
            .prepare(
                r#"DELETE FROM platform_compute_uploads
                   WHERE (project_id,deployment_id)=(?1,?2) AND NOT EXISTS (
                       SELECT 1 FROM platform_compute_deployments
                       WHERE (project_id,id)=(?1,?2) AND status IN ('waiting','building'))"#,
            )
            .bind_refs([&D1Type::Text(&deployment.project_id), &D1Type::Text(&deployment.id)])?;
        let results = db.batch(vec![update, publish, latest, intents, upload]).await?;
        // Count the rows the guarded UPDATE returned; `meta.changes` also counts
        // rows a trigger touched on the deployment.
        failed += results.first().and_then(|result| result.results::<Value>().ok()).map_or(0, |rows| rows.len());
    }
    Ok(failed)
}

/// Remove export files the migration exporter staged in the project's default
/// bucket. The reference expires them after `DATA_EXPORT_RETENTION`; the D1 row
/// goes first and the `platform_storage_file_cleanup` trigger queues the R2
/// object, so a failed object delete is retried by `storage::collect_garbage`
/// instead of losing the row that names the object.
pub(crate) async fn exports(env: &Env) -> Result<usize> {
    let retention = seconds(env, "_APP_MAINTENANCE_RETENTION_EXPORTS", 7 * DAY / 1000).min(30 * DAY / 1000);
    let cutoff = iso(Date::now().as_millis() as i64 - retention * 1000)?;
    let result = env
        .d1("PLATFORM")?
        .prepare(
            r#"DELETE FROM platform_storage_files WHERE rowid IN (
                   SELECT rowid FROM platform_storage_files
                   WHERE bucket_id='default' AND state='ready'
                     AND substr(object_key,1,21)='fullboard/migrations/'
                     AND julianday(json_extract(response,'$."$createdAt"'))<=julianday(?1)
                   ORDER BY rowid LIMIT ?2)"#,
        )
        .bind_refs([&D1Type::Text(&cutoff), &D1Type::Integer(DEPLOYMENTS)])?
        .run()
        .await?;
    observed(&result)
}

/// Release a source upload whose deployment was deleted or canceled by the
/// user. The deployment FK cascades this for a hard delete, but a canceled
/// deployment keeps its row, so its fragments would otherwise stay in R2.
pub(crate) async fn canceled_uploads(env: &Env) -> Result<usize> {
    let result = env
        .d1("PLATFORM")?
        .prepare(
            r#"DELETE FROM platform_compute_uploads WHERE rowid IN (
                   SELECT u.rowid FROM platform_compute_uploads u
                   JOIN platform_compute_deployments d ON (d.project_id,d.id)=(u.project_id,u.deployment_id)
                   WHERE d.status IN ('failed','canceled','ready') AND u.received<u.parts
                   ORDER BY u.created_at_ms LIMIT ?1)"#,
        )
        .bind_refs([&D1Type::Integer(DEPLOYMENTS)])?
        .run()
        .await?;
    observed(&result)
}
