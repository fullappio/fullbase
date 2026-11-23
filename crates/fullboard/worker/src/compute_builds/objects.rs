use serde::Deserialize;
use worker::{
    Date, Env, Result,
    d1::{D1Database, D1Type},
};

use super::{CLAIMED, Deployment, Job};

const CLEANUP_GRACE_MS: i64 = 15 * 60 * 1000;

pub(super) struct Owner<'a> {
    pub job: &'a Job,
    pub deployment: &'a Deployment,
    pub lease: &'a str,
}

impl Owner<'_> {
    pub fn namespace(&self, digest: &str) -> String {
        format!("native-{}/{digest}", self.deployment.source_sequence)
    }

    pub async fn record(&self, db: &D1Database, bucket: &str, digest: &str, keys: &[String]) -> Result<()> {
        let encoded = serde_json::to_string(keys)?;
        let until = Date::now().as_millis() as i64 + CLEANUP_GRACE_MS;
        let recorded = db.prepare(format!(
            "INSERT INTO platform_compute_build_objects(bucket,object_key,project_id,deployment_id,deployment_sequence,digest,cleanup_from_ms)
             SELECT ?4,value,?1,?2,?5,?6,?7 FROM json_each(?8)
             WHERE {CLAIMED} AND EXISTS (
                 SELECT 1 FROM platform_compute_deployments
                 WHERE (project_id,id,source_sequence)=(?1,?2,?5) AND status='building'
             )
             ON CONFLICT(bucket,object_key) DO UPDATE SET cleanup_from_ms=max(cleanup_from_ms,excluded.cleanup_from_ms)"
        )).bind_refs([
            &D1Type::Text(&self.job.project_id), &D1Type::Text(&self.job.deployment_id), &D1Type::Text(self.lease),
            &D1Type::Text(bucket), &D1Type::Text(&self.deployment.source_sequence), &D1Type::Text(digest),
            &D1Type::Real(until as f64), &D1Type::Text(&encoded),
        ])?.run().await?.meta()?.and_then(|meta| meta.changes);
        if recorded.is_none_or(|count| count as usize != keys.len()) {
            return Err("Build lease ended before the objects were reserved.".into());
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct Object {
    object_key: String,
}

pub(crate) async fn collect_garbage(env: &Env) -> Result<()> {
    let db = env.d1("PLATFORM")?;
    for binding in ["BUILDS", "SITES"] {
        let due = db
            .prepare(
                "SELECT object_key FROM platform_compute_build_objects o
             WHERE o.bucket=?1 AND o.cleanup_from_ms<=unixepoch('subsec')*1000
               AND NOT EXISTS (
                   SELECT 1 FROM platform_compute_deployments d
                   WHERE (d.project_id,d.id,d.source_sequence)=(o.project_id,o.deployment_id,o.deployment_sequence)
                      AND (d.status IN ('building','waiting') OR (o.published=1 AND d.status='ready'))
               )
             ORDER BY cleanup_from_ms,object_key LIMIT 100",
            )
            .bind_refs([&D1Type::Text(binding)])?
            .all()
            .await?
            .results::<Object>()?;
        if due.is_empty() {
            continue;
        }
        let keys = due.iter().map(|entry| entry.object_key.as_str()).collect::<Vec<_>>();
        let encoded = serde_json::to_string(&keys)?;
        env.bucket(binding)?.delete_multiple(keys).await?;
        db.prepare(
            "DELETE FROM platform_compute_build_objects
             WHERE bucket=?1 AND object_key IN (SELECT value FROM json_each(?2))",
        )
        .bind_refs([&D1Type::Text(binding), &D1Type::Text(&encoded)])?
        .run()
        .await?;
    }
    Ok(())
}
