use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use worker::{
    Date, Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{GRANTED, Grant, downloads, private_json, resource_missing, sequence, uploads};
use crate::{
    account::{input, invalid_parameter, iso},
    collections::decode_id,
    compute_builds::BuildWake,
    compute_catalog::Kind,
    compute_models, compute_runtime,
    databases::valid_id,
    http, identifiers,
    storage::keys,
};

#[derive(Serialize)]
struct CopyPart {
    number: usize,
    object_key: String,
    sha256: String,
    size: u64,
}

#[derive(Deserialize)]
struct Created {
    source_sequence: String,
}

pub(super) async fn respond(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant<'_>,
    kind: Kind,
    id: &str,
    alias: Option<&str>,
    build: Option<&str>,
    scopes: &str,
) -> Result<Response> {
    if build.is_some_and(|id| decode_id(id).is_none()) {
        return invalid_parameter("buildId", "Value is not a valid identifier");
    }
    let original = match alias {
        Some(deployment) => decode_id(deployment).map(|id| id.into_owned()),
        None if request.inner().body().is_some() => match input::<Value>(request).await? {
            Ok(input) => input["deploymentId"].as_str().filter(|id| valid_id(id)).map(str::to_owned),
            Err(response) => return Ok(response),
        },
        None => None,
    };
    let Some(original) = original else {
        return invalid_parameter("deploymentId", "Value is not a valid identifier");
    };
    let Some(source) = downloads::lookup(db, grant, kind, id, &original, scopes, "source").await? else {
        return if grant.read(db).await?.is_some() { resource_missing(kind) } else { grant.denied(db).await };
    };
    let Some(generation) = source.deployment_generation.as_deref() else {
        return compute_runtime::deployment_missing();
    };
    let Some(document) = source.deployment_document.as_deref() else {
        return compute_runtime::deployment_missing();
    };
    let previous: Value = serde_json::from_str(document)?;
    if previous["providerRepositoryOwner"].as_str().is_some_and(|owner| !owner.is_empty())
        && previous["providerRepositoryName"].as_str().is_some_and(|name| !name.is_empty())
    {
        return http::error(
            501,
            "general_service_unavailable",
            "Git deployment rebuilds require a compatible repository binding.",
        );
    }
    let resource_type = format!("{}s", kind.name());
    if previous["resourceType"] != resource_type {
        return compute_runtime::deployment_missing();
    }
    let Some((size, parts)) = source.parts()? else {
        return compute_runtime::deployment_missing();
    };
    let resource: Value = serde_json::from_str(&source.resource_document)?;
    let mut options = match uploads::options(None, &resource, kind) {
        Ok(options) => options,
        Err(response) => return response,
    };
    options["activate"] = json!(true);
    let deployment = identifiers::unique()?;
    let mut model = Value::Object(compute_models::defaults("deployment").clone());
    if let Some(prior) = previous.as_object() {
        model.as_object_mut().expect("deployment model is an object").extend(prior.clone());
    }
    model["$id"] = deployment.as_str().into();
    model["entrypoint"] = options["entrypoint"].clone();
    model["sourceSize"] = size.into();
    model["totalSize"] = size.into();
    model["buildId"] = "".into();
    model["buildSize"] = 0.into();
    model["buildDuration"] = 0.into();
    model["buildLogs"] = "".into();
    model["status"] = "waiting".into();
    model["activate"] = true.into();
    if kind == Kind::Site {
        let deployment_type =
            if request.headers().get("x-sdk-language")?.as_deref() == Some("cli") { "cli" } else { "manual" };
        model["type"] = deployment_type.into();
        model["screenshotLight"] = "".into();
        model["screenshotDark"] = "".into();
    }

    let bucket = env.bucket("FILES")?;
    let mut copied = Vec::with_capacity(parts.len());
    for (offset, part) in parts.into_iter().enumerate() {
        let Some(object) = bucket.get(&part.object_key).execute().await?.filter(|object| object.size() == part.size)
        else {
            return compute_runtime::deployment_missing();
        };
        let Some(body) = object.body() else {
            return compute_runtime::deployment_missing();
        };
        let bytes = body.bytes().await?;
        if bytes.len() as u64 != part.size || format!("{:x}", Sha256::digest(&bytes)) != part.sha256 {
            return compute_runtime::deployment_missing();
        }
        let id = identifiers::unique()?;
        let object_key = keys::object(grant.project, "compute-source", &[&id])
            .ok_or_else(|| worker::Error::RustError("the compute source key is invalid".to_owned()))?;
        let expires = Date::now().as_millis() + 15 * 60 * 1000;
        db.prepare("INSERT INTO platform_storage_gc(object_key,remove_after_ms) VALUES (?1,?2)")
            .bind_refs([&D1Type::Text(&object_key), &D1Type::Real(expires as f64)])?
            .run()
            .await?;
        bucket.put(&object_key, bytes).execute().await?;
        copied.push(CopyPart { number: offset + 1, object_key, sha256: part.sha256, size: part.size });
    }
    let now = Date::now().as_millis() as i64;
    let stamp = iso(now)?;
    model["$createdAt"] = stamp.as_str().into();
    model["$updatedAt"] = stamp.as_str().into();
    let encoded = model.to_string();
    let options = options.to_string();
    let parts = serde_json::to_string(&copied)?;
    let base = [
        grant.project,
        grant.proof,
        scopes,
        kind.name(),
        id,
        &source.resource_generation,
        &source.resource_revision,
        &original,
        generation,
        &deployment,
    ]
    .map(D1Type::Text);
    let owner_guard = format!(
        "{GRANTED} AND EXISTS (
             SELECT 1 FROM platform_compute_resources r
             JOIN platform_compute_deployments d ON (d.project_id,d.resource_kind,d.resource_id,d.resource_sequence)=
                 (r.project_id,r.kind,r.id,r.source_sequence)
             WHERE (r.project_id,r.kind,r.id,r.source_sequence,r.revision)=(?1,?4,?5,?6,?7)
               AND (d.id,d.source_sequence)=(?8,?9)
        ) AND NOT EXISTS (SELECT 1 FROM platform_compute_deployments WHERE (project_id,id)=(?1,?10))"
    );
    let allocate = sequence::allocate(db, &owner_guard).bind_refs(base.iter())?;
    let allocated_sequence = sequence::CURRENT;
    let insert = db
        .prepare(format!(
            "INSERT INTO platform_compute_deployments(
            project_id,id,resource_kind,resource_id,resource_sequence,source_sequence,
            created_at_ms,status,document,adapter,fallback_file
         )
         SELECT ?1,?10,?4,?5,?6,{allocated_sequence},?11,'waiting',?12,
            coalesce(json_extract(?13,'$.adapter'),''),coalesce(json_extract(?13,'$.fallbackFile'),'')
         WHERE {owner_guard}
         RETURNING source_sequence"
        ))
        .bind_refs(base.iter().chain([&D1Type::Real(now as f64), &D1Type::Text(&encoded), &D1Type::Text(&options)]))?;
    let common = [D1Type::Text(grant.project), D1Type::Text(&deployment)];
    let upload = db
        .prepare(
            "INSERT INTO platform_compute_uploads(project_id,deployment_id,source_size,parts,options,created_at_ms)
         SELECT ?1,?2,?3,?4,?5,?6 WHERE changes()=1",
        )
        .bind_refs(common.iter().chain([
            &D1Type::Real(size as f64),
            &D1Type::Integer(copied.len() as i32),
            &D1Type::Text(&options),
            &D1Type::Real(now as f64),
        ]))?;
    let copy = db
        .prepare(
            "INSERT INTO platform_compute_upload_parts(project_id,deployment_id,number,object_key,sha256,size)
         SELECT ?1,?2,json_extract(value,'$.number'),json_extract(value,'$.object_key'),
               json_extract(value,'$.sha256'),json_extract(value,'$.size')
         FROM json_each(?3) WHERE changes()=1",
        )
        .bind_refs(common.iter().chain([&D1Type::Text(&parts)]))?;
    let queue = db
        .prepare(
            "INSERT INTO platform_compute_build_intents(project_id,deployment_id,created_at_ms)
         SELECT project_id,deployment_id,?3 FROM platform_compute_uploads
         WHERE (project_id,deployment_id)=(?1,?2) AND received=parts AND changes()>0",
        )
        .bind_refs(common.iter().chain([&D1Type::Real(now as f64)]))?;
    let event = format!("{resource_type}.{id}.deployments.{deployment}.update");
    let reference = format!("{}/{id}", kind.name());
    let outbox = db
        .prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT ?1,?2,?3,'deployment.update',?4,?5,?6 WHERE changes()=1",
        )
        .bind_refs([grant.project, grant.actor, &event, &reference, &encoded, &stamp].map(D1Type::Text).iter())?;
    let latest = db.prepare(
        "UPDATE platform_compute_resources
         SET document=json_set(document,'$.latestDeploymentId',?4,'$.latestDeploymentCreatedAt',?5,'$.latestDeploymentStatus','waiting')
         WHERE (project_id,kind,id,source_sequence)=(?1,?2,?3,?6) AND changes()=1"
    ).bind_refs([grant.project,kind.name(),id,&deployment,&stamp,&source.resource_generation].map(D1Type::Text).iter())?;
    let deactivate = db
        .prepare(
            "UPDATE platform_compute_deployments SET document=json_set(document,'$.activate',json('false'))
         WHERE (project_id,resource_kind,resource_id,resource_sequence)=(?1,?2,?3,?4) AND id<>?5
             AND json_extract(document,'$.activate')=1 AND changes()=1",
        )
        .bind_refs(
            [grant.project, kind.name(), id, &source.resource_generation, &deployment].map(D1Type::Text).iter(),
        )?;
    let release = db
        .prepare(
            "DELETE FROM platform_storage_gc
         WHERE object_key IN (SELECT json_extract(value,'$.object_key') FROM json_each(?1))
           AND EXISTS (SELECT 1 FROM platform_compute_upload_parts WHERE object_key=platform_storage_gc.object_key)",
        )
        .bind_refs([&D1Type::Text(&parts)])?;
    let results = db.batch(vec![allocate, insert, upload, copy, queue, outbox, latest, deactivate, release]).await?;
    let Some(Created { source_sequence }) = results[1].results::<Created>()?.into_iter().next() else {
        return if grant.read(db).await?.is_some() {
            http::error(409, "general_conflict", "Deployment or resource changed while copying the source archive.")
        } else {
            grant.denied(db).await
        };
    };
    let build = BuildWake {
        project_id: grant.project.to_owned(),
        deployment_id: deployment,
        deployment_sequence: source_sequence,
    };
    if let Err(error) = crate::events::send_builds(env, vec![build]).await {
        worker::console_error!("Failed to enqueue duplicate build; the scheduler will recover it: {error}");
    }
    Ok(private_json(&model)?.with_status(202))
}
