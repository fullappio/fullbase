mod archive;
mod artifacts;
mod node;
pub(crate) mod objects;
mod output;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use worker::{
    Date, Env, Result,
    d1::{D1Database, D1Type},
};

use crate::{account::iso, identifiers};

use artifacts::Artifact;

const LEASE_MS: i64 = 120_000;

#[derive(Deserialize, Serialize)]
pub(crate) struct BuildWake {
    pub project_id: String,
    pub deployment_id: String,
    pub deployment_sequence: String,
}

#[derive(Deserialize)]
struct Job {
    project_id: String,
    deployment_id: String,
    attempts: u32,
}

#[derive(Deserialize)]
struct Deployment {
    resource_kind: String,
    resource_id: String,
    resource_sequence: String,
    source_sequence: String,
    document: String,
    started_at_ms: i64,
    options: String,
    runtime: String,
    source_size: u64,
    parts: u16,
}

#[derive(Deserialize)]
struct Part {
    number: u16,
    size: u64,
    sha256: String,
    object_key: String,
}

#[derive(Deserialize)]
struct Options {
    entrypoint: String,
    commands: String,
    output: String,
    adapter: String,
}

const CLAIMED: &str = "EXISTS (
    SELECT 1 FROM platform_compute_build_intents b
    WHERE (b.project_id,b.deployment_id,b.lease)=(?1,?2,?3)
      AND b.lease_until_ms>unixepoch('subsec')*1000
)";

pub(crate) async fn scheduled(env: &Env) -> Result<()> {
    let due = env
        .d1("PLATFORM")?
        .prepare(
            "SELECT b.project_id,b.deployment_id,d.source_sequence AS deployment_sequence
         FROM platform_compute_build_intents b
         JOIN platform_compute_deployments d ON (d.project_id,d.id)=(b.project_id,b.deployment_id)
         WHERE b.lease_until_ms<=unixepoch('subsec')*1000 AND d.status IN ('waiting','building')
         ORDER BY b.lease_until_ms,b.created_at_ms,b.project_id,b.deployment_id LIMIT 100",
        )
        .all()
        .await?
        .results::<BuildWake>()?;
    crate::events::send_builds(env, due).await
}

pub(crate) async fn consume(env: &Env, db: &D1Database, wake: &BuildWake) -> Result<()> {
    let lease = identifiers::unique()?;
    let now = Date::now().as_millis() as i64;
    let job = db
        .prepare(
            "UPDATE platform_compute_build_intents SET lease=?1,lease_until_ms=?2,attempts=attempts+1
         WHERE (project_id,deployment_id)=(?4,?5) AND lease_until_ms<=?3 AND EXISTS (
           SELECT 1 FROM platform_compute_deployments WHERE (project_id,id,source_sequence)=(?4,?5,?6)
               AND status IN ('waiting','building')
         ) RETURNING project_id,deployment_id,attempts",
        )
        .bind_refs([
            &D1Type::Text(&lease),
            &D1Type::Real((now + LEASE_MS) as f64),
            &D1Type::Real(now as f64),
            &D1Type::Text(&wake.project_id),
            &D1Type::Text(&wake.deployment_id),
            &D1Type::Text(&wake.deployment_sequence),
        ])?
        .first::<Job>(None)
        .await?;
    let Some(job) = job else { return Ok(()) };
    let bindings = [job.project_id.as_str(), &job.deployment_id, &lease].map(D1Type::Text);
    let start = db
        .prepare(format!(
            "UPDATE platform_compute_deployments
             SET status='building',build_started_at_ms=coalesce(build_started_at_ms,?4)
             WHERE (project_id,id)=(?1,?2) AND {CLAIMED} AND status IN ('waiting','building')"
        ))
        .bind_refs(bindings.iter().chain([&D1Type::Real(now as f64)]))?;
    let load = db
        .prepare(format!(
            "SELECT d.resource_kind,d.resource_id,d.resource_sequence,d.source_sequence,d.document,
                    d.build_started_at_ms AS started_at_ms,u.options,u.source_size,u.parts,
                    coalesce(json_extract(r.document,'$.runtime'),'') AS runtime
             FROM platform_compute_deployments d
             JOIN platform_compute_uploads u ON (u.project_id,u.deployment_id)=(d.project_id,d.id)
             JOIN platform_compute_resources r ON (r.project_id,r.kind,r.id,r.source_sequence)
              =(d.project_id,d.resource_kind,d.resource_id,d.resource_sequence)
             WHERE (d.project_id,d.id)=(?1,?2) AND {CLAIMED} AND d.status='building' AND u.received=u.parts"
        ))
        .bind_refs(bindings.iter())?;
    let result = db.batch(vec![start, load]).await?;
    let Some(deployment) = result[1].results::<Deployment>()?.into_iter().next() else { return Ok(()) };
    let outcome = if job.attempts > 5 {
        Err("Build could not be recovered after repeated storage interruptions.".to_owned())
    } else {
        artifacts::prepare(env, db, &job, &deployment, &lease).await?
    };
    finish(db, &job, &deployment, &lease, outcome).await
}

async fn source(
    env: &Env,
    db: &D1Database,
    job: &Job,
    deployment: &Deployment,
) -> Result<std::result::Result<archive::Source, String>> {
    if deployment.source_size > archive::MAX_SOURCE_BYTES {
        return Ok(Err("Deployment source exceeds the native build size limit.".to_owned()));
    }
    let parts = db
        .prepare(
            "SELECT number,size,sha256,object_key FROM platform_compute_upload_parts
         WHERE (project_id,deployment_id)=(?1,?2) ORDER BY number",
        )
        .bind_refs([job.project_id.as_str(), &job.deployment_id].map(D1Type::Text).iter())?
        .all()
        .await?
        .results::<Part>()?;
    if parts.len() != usize::from(deployment.parts) {
        return Err("Native build is missing an uploaded part.".into());
    }
    let bucket = env.bucket("FILES")?;
    let mut bytes = Vec::with_capacity(deployment.source_size as usize);
    for (index, part) in parts.into_iter().enumerate() {
        if index + 1 != usize::from(part.number) || bytes.len() as u64 + part.size > deployment.source_size {
            return Ok(Err("Source parts do not match the deployment manifest.".to_owned()));
        }
        let object = bucket.get(&part.object_key).execute().await?.ok_or("Native build source part is unavailable.")?;
        if object.size() != part.size {
            return Err("Native build source part has an unexpected size.".into());
        }
        let data = object.body().ok_or("Native build source has no body.")?.bytes().await?;
        if data.len() as u64 != part.size || format!("{:x}", Sha256::digest(&data)) != part.sha256 {
            return Err("Native build source part failed digest verification.".into());
        }
        bytes.extend(data);
    }
    if bytes.len() as u64 != deployment.source_size {
        return Ok(Err("Uploaded archive size does not match the deployment manifest.".to_owned()));
    }
    Ok(archive::Source::decode(&bytes))
}

async fn finish(
    db: &D1Database,
    job: &Job,
    deployment: &Deployment,
    lease: &str,
    output: std::result::Result<Artifact, String>,
) -> Result<()> {
    let mut model: Value = serde_json::from_str(&deployment.document)?;
    let now = Date::now().as_millis() as i64;
    let stamp = iso(now)?;
    let (status, adapter, size, logs) = match &output {
        Ok(artifact) => ("ready", artifact.adapter(), artifact.size(), "Native Cloudflare build completed."),
        Err(error) => ("failed", "", 0, error.as_str()),
    };
    model["status"] = status.into();
    model["buildLogs"] = format!("\n{logs}\n").into();
    model["buildDuration"] = (now.saturating_sub(deployment.started_at_ms) / 1000).max(0).into();
    model["buildSize"] = size.into();
    model["totalSize"] = (deployment.source_size + size).into();
    model["$updatedAt"] = stamp.as_str().into();
    let document = model.to_string();
    let base = [job.project_id.as_str(), &job.deployment_id, lease].map(D1Type::Text);
    let update = db
        .prepare(format!(
            "UPDATE platform_compute_deployments
         SET status=?4,adapter=?5,document=json_set(?6,'$.activate',json(coalesce(document -> '$.activate','false'))),
             build_ended_at_ms=?7
         WHERE (project_id,id,source_sequence)=(?1,?2,?8) AND {CLAIMED} AND status='building'"
        ))
        .bind_refs(base.iter().chain([
            &D1Type::Text(status),
            &D1Type::Text(adapter),
            &D1Type::Text(&document),
            &D1Type::Real(now as f64),
            &D1Type::Text(&deployment.source_sequence),
        ]))?;
    let mut statements = vec![update];
    if let Ok(artifact) = &output {
        artifact.append_publication(db, &base, deployment, &mut statements)?;
        append_activation(db, job, deployment, &base, &stamp, &mut statements)?;
    }
    let resource = format!("{}/{}", deployment.resource_kind, deployment.resource_id);
    let event =
        format!("{}s.{}.deployments.{}.update", deployment.resource_kind, deployment.resource_id, job.deployment_id);
    statements.push(
        db.prepare(format!(
            "UPDATE platform_compute_resources
         SET document=json_set(document,'$.latestDeploymentStatus',?7)
         WHERE (project_id,kind,id,source_sequence)=(?1,?4,?5,?6)
           AND json_extract(document,'$.latestDeploymentId')=?2 AND {CLAIMED}"
        ))
        .bind_refs(base.iter().chain([
            &D1Type::Text(&deployment.resource_kind),
            &D1Type::Text(&deployment.resource_id),
            &D1Type::Text(&deployment.resource_sequence),
            &D1Type::Text(status),
        ]))?,
    );
    statements.push(
        db.prepare(format!(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT ?1,'',?4,'deployment.update',?5,document,?6 FROM platform_compute_deployments
         WHERE (project_id,id,source_sequence,status)=(?1,?2,?7,?8) AND {CLAIMED}"
        ))
        .bind_refs(base.iter().chain([
            &D1Type::Text(&event),
            &D1Type::Text(&resource),
            &D1Type::Text(&stamp),
            &D1Type::Text(&deployment.source_sequence),
            &D1Type::Text(status),
        ]))?,
    );
    statements.push(db.prepare(
        "DELETE FROM platform_compute_build_intents WHERE (project_id,deployment_id,lease)=(?1,?2,?3)
         AND EXISTS (SELECT 1 FROM platform_compute_deployments WHERE (project_id,id)=(?1,?2) AND status IN ('ready','failed'))"
    ).bind_refs(base.iter())?);
    db.batch(statements).await?;
    Ok(())
}

fn append_activation(
    db: &D1Database,
    job: &Job,
    deployment: &Deployment,
    base: &[D1Type<'_>; 3],
    stamp: &str,
    statements: &mut Vec<worker::d1::D1PreparedStatement>,
) -> Result<()> {
    statements.push(
        db.prepare(format!(
            "UPDATE platform_compute_resources AS r
         SET active_deployment_id=d.id,document=json_set(r.document,'$.deploymentId',d.id,
            '$.deploymentCreatedAt',json_extract(d.document,'$.\"$createdAt\"'),'$.\"$updatedAt\"',?8)
         FROM platform_compute_deployments d
         WHERE (r.project_id,r.kind,r.id,r.source_sequence)=(?1,?4,?5,?6) AND {CLAIMED}
           AND (d.project_id,d.id,d.source_sequence)=(?1,?2,?7) AND d.status='ready'
           AND json_extract(d.document,'$.activate')=1"
        ))
        .bind_refs(base.iter().chain([
            &D1Type::Text(&deployment.resource_kind),
            &D1Type::Text(&deployment.resource_id),
            &D1Type::Text(&deployment.resource_sequence),
            &D1Type::Text(&deployment.source_sequence),
            &D1Type::Text(stamp),
        ]))?,
    );
    statements.push(
        db.prepare(
            "UPDATE platform_proxy_rules
         SET document=json_set(document,'$.deploymentId',?2,'$.\"$updatedAt\"',?7),
             metadata=json_set(metadata,'$.deploymentInternalId',?6)
         WHERE project_id=?1 AND changes()=1 AND json_extract(document,'$.type')='deployment'
           AND json_extract(document,'$.trigger')='manual'
           AND json_extract(document,'$.deploymentResourceType')=?3
           AND json_extract(document,'$.deploymentResourceId')=?4
           AND CAST(json_extract(metadata,'$.deploymentResourceInternalId') AS TEXT)=?5
           AND coalesce(json_extract(document,'$.deploymentVcsProviderBranch'),'')=''",
        )
        .bind_refs(
            [
                job.project_id.as_str(),
                &job.deployment_id,
                &deployment.resource_kind,
                &deployment.resource_id,
                &deployment.resource_sequence,
                &deployment.source_sequence,
                stamp,
            ]
            .map(D1Type::Text)
            .iter(),
        )?,
    );
    Ok(())
}
