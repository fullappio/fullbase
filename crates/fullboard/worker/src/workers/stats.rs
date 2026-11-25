//! Resource gauges and usage windows aggregated from the rows this deployment
//! already stores.
//!
//! The reference splits this work between `worker-stats-resources` (gauges) and
//! `worker-stats-usage` (events). Here the same sweep covers the gauge half
//! from D1 and lands it in the local usage store (`platform_usage_gauges`),
//! which the usage routes aggregate. Usage *events* (`platform_usage_events`)
//! are written by the bounded producers in `0110_notifications_usage.sql`; this
//! sweep does not duplicate them.
//!
//! # What is written
//!
//! Per project, one point for every resource metric: users, teams, sessions,
//! databases, collections, documents, buckets, files, storage bytes, functions,
//! sites, deployments, executions, messages and topics. Every point carries the
//! canonical dimensions the console filters on:
//!
//! ```json
//! {"resourceId":"<project>","resourceType":"project","service":"storage"}
//! ```
//!
//! The metrics with a real per-resource breakdown also get one point per
//! instance: `files` and `storage` per bucket, `executions` per function. Those
//! dimensions name the bucket or function id, so `/v1/usage/gauges` can chart
//! the breakdown without inventing a series. `service` maps to the reference
//! `serviceForMetric`: storage, databases, functions, sites, messaging, project.
//!
//! # Windows
//!
//! The producers in `0110_notifications_usage.sql` bucket their points into ten
//! minute windows. This sweep samples into the same window (`WINDOW_MS`), so one
//! series never holds two points for one `/v1/usage` bucket and a value that
//! changes several times in a window is recorded once, at the first sample of
//! the window. A point is written only when the window has no point yet *and*
//! the newest value for that series differs, so an unchanged project costs
//! nothing and a replayed run appends nothing.
//!
//! # Bounds, idempotence and overlap
//!
//! The sweep pages 50 projects per run, resumable through the job cursor, and
//! wraps at the end. Each project is one `batch()`: the totals, the per-resource
//! points, the reconciliation and one bounded retention delete. Every statement
//! is guarded, so a lost acknowledgement replays into an empty selection. The
//! `cron.matrix` lease single-flights the Cron matrix; an operator run that
//! overlaps a Cron run cannot move the cursor backwards because `set_cursor`
//! only advances the revision that was read, and both runs race into the same
//! window/value guards.
//!
//! # Deletion reconciliation and retention
//!
//! A project delete cascades its gauges away. A deleted or emptied bucket or
//! function would otherwise leave its last non-zero point as the newest reading
//! of that series, so the sweep writes a zero point for every per-resource
//! series whose source row is gone. Retention keeps the newest point of every
//! series (a gauge is a level, not an event) and deletes superseded points older
//! than `_APP_MAINTENANCE_RETENTION_USAGE` (180 days by default) in batches of
//! 200 per project, so storage stays bounded while an inactive project still
//! reports its last known level.

use serde::Deserialize;
use worker::{
    Date, Env, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use super::{DAY, ledger, seconds};

const NAME: &str = "stats.resources";
const PROJECTS: i32 = 50;
const PRUNE: i32 = 200;
const USAGE_RETENTION: i64 = 180 * DAY / 1000;
const WINDOW_MS: i64 = 10 * 60 * 1000;

#[derive(Deserialize)]
struct Project {
    id: String,
}

#[derive(Deserialize)]
struct Counts {
    users: i64,
    teams: i64,
    sessions: i64,
    databases: i64,
    collections: i64,
    documents: i64,
    buckets: i64,
    files: i64,
    storage: i64,
    functions: i64,
    sites: i64,
    deployments: i64,
    executions: i64,
    messages: i64,
    topics: i64,
}

impl Counts {
    /// `(metric, service, value)` in the reference metric vocabulary. The
    /// service is the tag the console filters breakdowns by, mirroring
    /// `StatsResources::serviceForMetric`.
    fn gauges(&self) -> [(&'static str, &'static str, i64); 15] {
        [
            ("users", "project", self.users),
            ("teams", "project", self.teams),
            ("sessions", "project", self.sessions),
            ("databases", "databases", self.databases),
            ("collections", "databases", self.collections),
            ("documents", "databases", self.documents),
            ("buckets", "storage", self.buckets),
            ("files", "storage", self.files),
            ("storage", "storage", self.storage),
            ("functions", "functions", self.functions),
            ("sites", "sites", self.sites),
            ("deployments", "functions", self.deployments),
            ("executions", "functions", self.executions),
            ("messages", "messaging", self.messages),
            ("topics", "messaging", self.topics),
        ]
    }
}

const PROJECT_PAGE: &str = "SELECT id FROM platform_projects WHERE id>?1 ORDER BY id LIMIT ?2";

const AGGREGATE: &str = r#"SELECT
    (SELECT count(*) FROM platform_users WHERE project_id=?1) AS users,
    (SELECT count(*) FROM platform_teams WHERE project_id=?1) AS teams,
    (SELECT count(*) FROM platform_sessions
      WHERE project_id=?1 AND expires_at_ms>CAST(unixepoch('subsec')*1000 AS INTEGER)) AS sessions,
    (SELECT count(*) FROM platform_database_catalog WHERE project_id=?1) AS databases,
    (SELECT count(*) FROM platform_collection_catalog WHERE project_id=?1) AS collections,
    (SELECT count(*) FROM platform_data_records WHERE project_id=?1) AS documents,
    (SELECT count(*) FROM platform_storage_buckets WHERE project_id=?1) AS buckets,
    (SELECT count(*) FROM platform_storage_files WHERE project_id=?1 AND state='ready') AS files,
    (SELECT coalesce(sum(CAST(json_extract(response,'$.sizeActual') AS INTEGER)),0)
      FROM platform_storage_files WHERE project_id=?1 AND state='ready') AS storage,
    (SELECT count(*) FROM platform_compute_resources WHERE project_id=?1 AND kind='function') AS functions,
    (SELECT count(*) FROM platform_compute_resources WHERE project_id=?1 AND kind='site') AS sites,
    (SELECT count(*) FROM platform_compute_deployments WHERE project_id=?1) AS deployments,
    (SELECT count(*) FROM platform_function_executions WHERE project_id=?1) AS executions,
    (SELECT count(*) FROM platform_messaging_messages WHERE project_id=?1) AS messages,
    (SELECT count(*) FROM platform_messaging_topics WHERE project_id=?1) AS topics"#;

/// One project-total point. The window guard caps a series at one point per
/// ten-minute bucket; the value guard keeps an unchanged series silent.
const GAUGE: &str = r#"INSERT INTO platform_usage_gauges(project_id,metric,time_ms,value,dimensions)
    SELECT ?1,?2,CAST(?3 AS INTEGER),?4,?5
    WHERE NOT EXISTS (
        SELECT 1 FROM platform_usage_gauges g
        WHERE g.project_id=?1 AND g.metric=?2 AND g.dimensions=?5
          AND g.time_ms=CAST(?3 AS INTEGER))
      AND NOT EXISTS (
        SELECT 1 FROM platform_usage_gauges g
        WHERE g.project_id=?1 AND g.metric=?2 AND g.dimensions=?5 AND g.value=?4
          AND g.sequence=(SELECT max(sequence) FROM platform_usage_gauges
                          WHERE project_id=?1 AND metric=?2 AND dimensions=?5))"#;

/// Per-bucket `files` and `storage` points, one source scan for both metrics.
const BUCKET_GAUGES: &str = r#"INSERT INTO platform_usage_gauges(project_id,metric,time_ms,value,dimensions)
    SELECT ?1,source.metric,CAST(?2 AS INTEGER),source.value,source.dimensions
    FROM (
        SELECT metric.metric,
               CASE metric.metric WHEN 'files' THEN b.files ELSE b.storage END AS value,
               b.dimensions
        FROM (
            SELECT bucket_id,
                   count(*) AS files,
                   coalesce(sum(CAST(json_extract(response,'$.sizeActual') AS INTEGER)),0) AS storage,
                   json_object('resourceId',bucket_id,'resourceType','bucket','service','storage') AS dimensions
            FROM platform_storage_files
            WHERE project_id=?1 AND state='ready'
            GROUP BY bucket_id
        ) AS b
        JOIN (SELECT 'files' AS metric UNION ALL SELECT 'storage') AS metric
    ) AS source
    WHERE NOT EXISTS (
        SELECT 1 FROM platform_usage_gauges g
        WHERE g.project_id=?1 AND g.metric=source.metric
          AND g.dimensions=source.dimensions AND g.time_ms=CAST(?2 AS INTEGER))
      AND NOT EXISTS (
        SELECT 1 FROM platform_usage_gauges g
        WHERE g.project_id=?1 AND g.metric=source.metric AND g.dimensions=source.dimensions
          AND g.value=source.value
          AND g.sequence=(SELECT max(sequence) FROM platform_usage_gauges
                          WHERE project_id=?1 AND metric=source.metric AND dimensions=source.dimensions))"#;

/// Per-function execution points.
const EXECUTION_GAUGES: &str = r#"INSERT INTO platform_usage_gauges(project_id,metric,time_ms,value,dimensions)
    SELECT ?1,'executions',CAST(?2 AS INTEGER),source.value,source.dimensions
    FROM (
        SELECT count(*) AS value,
               json_object('resourceId',function_id,'resourceType','function','service','functions') AS dimensions
        FROM platform_function_executions
        WHERE project_id=?1
        GROUP BY function_id
    ) AS source
    WHERE NOT EXISTS (
        SELECT 1 FROM platform_usage_gauges g
        WHERE g.project_id=?1 AND g.metric='executions'
          AND g.dimensions=source.dimensions AND g.time_ms=CAST(?2 AS INTEGER))
      AND NOT EXISTS (
        SELECT 1 FROM platform_usage_gauges g
        WHERE g.project_id=?1 AND g.metric='executions' AND g.dimensions=source.dimensions
          AND g.value=source.value
          AND g.sequence=(SELECT max(sequence) FROM platform_usage_gauges
                          WHERE project_id=?1 AND metric='executions' AND dimensions=source.dimensions))"#;

/// Zero a per-resource series whose bucket or function no longer exists, or no
/// longer has a source row (an emptied bucket, a function whose retained
/// executions were pruned). Only series inside the retention window are
/// considered, so the scan stays bounded to the points that can still be read.
const RECONCILE: &str = r#"INSERT INTO platform_usage_gauges(project_id,metric,time_ms,value,dimensions)
    SELECT ?1,source.metric,CAST(?2 AS INTEGER),0,source.dimensions
    FROM (
        SELECT DISTINCT metric,dimensions
        FROM platform_usage_gauges
        WHERE project_id=?1
          AND metric IN ('files','storage','executions')
          AND time_ms>=CAST(?3 AS INTEGER)
          AND json_extract(dimensions,'$.resourceType') IN ('bucket','function')
    ) AS source
    WHERE NOT EXISTS (
        SELECT 1 FROM platform_usage_gauges g
        WHERE g.project_id=?1 AND g.metric=source.metric
          AND g.dimensions=source.dimensions AND g.time_ms=CAST(?2 AS INTEGER))
      AND NOT EXISTS (
        SELECT 1 FROM platform_usage_gauges g
        WHERE g.project_id=?1 AND g.metric=source.metric AND g.dimensions=source.dimensions
          AND g.value=0
          AND g.sequence=(SELECT max(sequence) FROM platform_usage_gauges
                          WHERE project_id=?1 AND metric=source.metric AND dimensions=source.dimensions))
      AND NOT EXISTS (
        SELECT 1 FROM platform_storage_files f
        WHERE source.metric IN ('files','storage') AND f.project_id=?1 AND f.state='ready'
          AND f.bucket_id=json_extract(source.dimensions,'$.resourceId'))
      AND NOT EXISTS (
        SELECT 1 FROM platform_function_executions e
        WHERE source.metric='executions' AND e.project_id=?1
          AND e.function_id=json_extract(source.dimensions,'$.resourceId'))"#;

/// Delete superseded points past the usage window. The newest point of every
/// series is kept regardless of age, so an inactive project still reports its
/// last known level.
const PRUNE_SQL: &str = r#"DELETE FROM platform_usage_gauges WHERE rowid IN (
        SELECT g.rowid FROM platform_usage_gauges g
        WHERE g.project_id=?1 AND g.time_ms<CAST(?2 AS INTEGER)
          AND EXISTS (
              SELECT 1 FROM platform_usage_gauges n
              WHERE n.project_id=g.project_id AND n.metric=g.metric
                AND n.dimensions=g.dimensions AND n.sequence>g.sequence)
        ORDER BY g.time_ms LIMIT ?3)"#;

pub(crate) async fn resources(env: &Env) -> Result<usize> {
    let db = env.d1("PLATFORM")?;
    let cursor = ledger::cursor(env, NAME).await?;
    let projects = db
        .prepare(PROJECT_PAGE)
        .bind_refs([&D1Type::Text(&cursor.cursor), &D1Type::Integer(PROJECTS)])?
        .all()
        .await?
        .results::<Project>()?;
    let now = Date::now().as_millis() as i64;
    let window = now - now.rem_euclid(WINDOW_MS);
    let retention =
        seconds(env, "_APP_MAINTENANCE_RETENTION_USAGE", USAGE_RETENTION).clamp(DAY / 1000, 3650 * DAY / 1000);
    let cutoff = now - retention * 1000;
    let mut observed = 0;
    for project in &projects {
        let Some(counts) = db.prepare(AGGREGATE).bind_refs([&D1Type::Text(&project.id)])?.first::<Counts>(None).await?
        else {
            continue;
        };
        let mut statements = Vec::with_capacity(19);
        for (metric, service, value) in counts.gauges() {
            let dimensions = dimensions("project", &project.id, service);
            statements.push(gauge(&db, &project.id, metric, value, &dimensions, window)?);
        }
        statements.push(bound(&db, BUCKET_GAUGES, &project.id, window, None)?);
        statements.push(bound(&db, EXECUTION_GAUGES, &project.id, window, None)?);
        statements.push(bound(&db, RECONCILE, &project.id, window, Some(cutoff))?);
        statements.push(prune(&db, &project.id, cutoff)?);
        let results = db.batch(statements).await?;
        observed += results
            .iter()
            .filter_map(|result| result.meta().ok().flatten())
            .filter_map(|meta| meta.changes)
            .sum::<usize>();
    }
    let next =
        if projects.len() < PROJECTS as usize { "" } else { projects.last().map_or("", |project| project.id.as_str()) };
    // A crash before this update repeats the page; the window and value guards
    // make the repeated writes empty. A concurrent run that already advanced
    // the cursor wins the revision CAS, so this run keeps its idempotent work
    // but cannot move the cursor backwards.
    ledger::set_cursor(env, NAME, &cursor, next).await?;
    Ok(observed)
}

/// The canonical dimension object. Key order is fixed (and matches
/// `json_object()` in the per-resource statements) so the guards compare byte
/// for byte.
fn dimensions(resource_type: &str, resource_id: &str, service: &str) -> String {
    format!(
        r#"{{"resourceId":{},"resourceType":{},"service":{}}}"#,
        quote(resource_id),
        quote(resource_type),
        quote(service)
    )
}

fn quote(value: &str) -> String {
    serde_json::to_string(value).expect("a string serializes")
}

fn gauge(
    db: &D1Database,
    project: &str,
    metric: &'static str,
    value: i64,
    dimensions: &str,
    window: i64,
) -> Result<D1PreparedStatement> {
    db.prepare(GAUGE).bind_refs([
        &D1Type::Text(project),
        &D1Type::Text(metric),
        &D1Type::Real(window as f64),
        &D1Type::Real(value as f64),
        &D1Type::Text(dimensions),
    ])
}

fn bound(db: &D1Database, sql: &str, project: &str, window: i64, cutoff: Option<i64>) -> Result<D1PreparedStatement> {
    match cutoff {
        Some(cutoff) => db.prepare(sql).bind_refs([
            &D1Type::Text(project),
            &D1Type::Real(window as f64),
            &D1Type::Real(cutoff as f64),
        ]),
        None => db.prepare(sql).bind_refs([&D1Type::Text(project), &D1Type::Real(window as f64)]),
    }
}

fn prune(db: &D1Database, project: &str, cutoff: i64) -> Result<D1PreparedStatement> {
    db.prepare(PRUNE_SQL).bind_refs([&D1Type::Text(project), &D1Type::Real(cutoff as f64), &D1Type::Integer(PRUNE)])
}
