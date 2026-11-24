//! Resource gauges aggregated from the rows this deployment already stores.
//!
//! The reference `worker-stats-resources` counts each project and publishes
//! gauges to its usage backend. Here the same counts come straight from D1 and
//! land in the local usage store (`platform_usage_gauges`), which the usage
//! routes aggregate. An imported project therefore reports its real catalog
//! rows, not an estimate, and a deleted project stops being written when its
//! rows cascade away.
//!
//! The sweep is bounded: a page of projects per run, resumable through the job
//! cursor, wrapping at the end. A gauge is written only when the newest value
//! for that project and metric differs, so re-running the sweep (or a run whose
//! acknowledgement was lost) does not append a duplicate point.
//!
//! Per-resource breakdowns (one gauge per bucket, database or deployment) are
//! not written: the local usage store is consumed by project totals today, and
//! a per-resource series would multiply the write volume of this sweep without a
//! reader. The counts remain the reference metric names.
//!
//! Usage *events* (`platform_usage_events`) belong to the usage pipeline that
//! records the request metrics; this sweep does not fabricate them. It only
//! gauges state that already exists in D1, and `maintenance::usage_events`
//! expires the event series.

use serde::Deserialize;
use worker::{
    Date, Env, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use super::ledger;

const NAME: &str = "stats.resources";
const PROJECTS: i32 = 50;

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
    messages: i64,
    topics: i64,
}

impl Counts {
    fn gauges(&self) -> [(&'static str, i64); 14] {
        [
            ("users", self.users),
            ("teams", self.teams),
            ("sessions", self.sessions),
            ("databases", self.databases),
            ("collections", self.collections),
            ("documents", self.documents),
            ("buckets", self.buckets),
            ("files", self.files),
            ("storage", self.storage),
            ("functions", self.functions),
            ("sites", self.sites),
            ("deployments", self.deployments),
            ("messages", self.messages),
            ("topics", self.topics),
        ]
    }
}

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
    (SELECT count(*) FROM platform_messaging_messages WHERE project_id=?1) AS messages,
    (SELECT count(*) FROM platform_messaging_topics WHERE project_id=?1) AS topics"#;

const GAUGE: &str = r#"INSERT INTO platform_usage_gauges(project_id,metric,time_ms,value,dimensions)
    SELECT ?1,?2,CAST(?3 AS INTEGER),?4,'{}'
    WHERE NOT EXISTS (
        SELECT 1 FROM platform_usage_gauges g
        WHERE g.project_id=?1 AND g.metric=?2 AND g.value=?4
          AND g.sequence=(SELECT max(sequence) FROM platform_usage_gauges
                          WHERE project_id=?1 AND metric=?2))"#;

pub(crate) async fn resources(env: &Env) -> Result<usize> {
    let db = env.d1("PLATFORM")?;
    let cursor = ledger::cursor(env, NAME).await?;
    let projects = db
        .prepare("SELECT id FROM platform_projects WHERE id>?1 ORDER BY id LIMIT ?2")
        .bind_refs([&D1Type::Text(&cursor.cursor), &D1Type::Integer(PROJECTS)])?
        .all()
        .await?
        .results::<Project>()?;
    let mut written = 0;
    for project in &projects {
        let Some(counts) = db.prepare(AGGREGATE).bind_refs([&D1Type::Text(&project.id)])?.first::<Counts>(None).await?
        else {
            continue;
        };
        let time = Date::now().as_millis() as i64;
        let statements = counts
            .gauges()
            .into_iter()
            .map(|(metric, value)| gauge(&db, &project.id, metric, value, time))
            .collect::<Result<Vec<_>>>()?;
        let results = db.batch(statements).await?;
        written += results
            .iter()
            .filter_map(|result| result.meta().ok().flatten())
            .filter_map(|meta| meta.changes)
            .sum::<usize>();
    }
    let next =
        if projects.len() < PROJECTS as usize { "" } else { projects.last().map_or("", |project| project.id.as_str()) };
    // A crash before this update repeats the page; the gauge guard makes the
    // repeated writes empty. A concurrent run that already advanced the cursor
    // wins the CAS, so this run keeps its idempotent work but cannot move the
    // cursor backwards.
    ledger::set_cursor(env, NAME, &cursor, next).await?;
    Ok(written)
}

fn gauge(db: &D1Database, project: &str, metric: &'static str, value: i64, time: i64) -> Result<D1PreparedStatement> {
    db.prepare(GAUGE).bind_refs([
        &D1Type::Text(project),
        &D1Type::Text(metric),
        &D1Type::Real(time as f64),
        &D1Type::Real(value as f64),
    ])
}
