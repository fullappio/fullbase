use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use worker::{
    Date, Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{GRANTED, Grant, downloads, private_json, remote, resource_missing, sequence, uploads};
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

enum Payload {
    Copy(Vec<downloads::Part>),
    Bytes(Vec<u8>),
}

const PART_BYTES: usize = 5 * 1024 * 1024;
const STAGING_LIFETIME_MS: i64 = 15 * 60 * 1000;

/// Stages the duplicate's source under fresh object keys and reports both the
/// copied parts and the byte size the upload manifest records.
async fn stage(
    env: &Env,
    db: &D1Database,
    project: &str,
    payload: Option<Payload>,
    provider: Option<&remote::DeploymentSource>,
) -> Result<(Vec<CopyPart>, u64)> {
    let bucket = env.bucket("FILES")?;
    if let Some(Payload::Copy(parts)) = payload {
        let mut copied = Vec::with_capacity(parts.len());
        for part in parts {
            let Some(object) =
                bucket.get(&part.object_key).execute().await?.filter(|object| object.size() == part.size)
            else {
                return Err("The source deployment part is unavailable.".into());
            };
            let Some(body) = object.body() else {
                return Err("The source deployment part has no body.".into());
            };
            let bytes = body.bytes().await?;
            if bytes.len() as u64 != part.size || format!("{:x}", Sha256::digest(&bytes)) != part.sha256 {
                return Err("The source deployment part failed digest verification.".into());
            }
            copied.push(stage_part(db, &bucket, project, copied.len() + 1, bytes).await?);
        }
        let size = copied.iter().map(|part| part.size).sum();
        return Ok((copied, size));
    }
    let bytes = match payload {
        Some(Payload::Bytes(bytes)) => bytes,
        Some(Payload::Copy(_)) => unreachable!(),
        // A Git-only provider stages a placeholder: the native build reports
        // the external reason before it reads the archive.
        None => {
            assert!(provider.is_some());
            remote::external_placeholder()
        }
    };
    let mut copied = Vec::new();
    for chunk in bytes.chunks(PART_BYTES) {
        copied.push(stage_part(db, &bucket, project, copied.len() + 1, chunk.to_vec()).await?);
    }
    let size = copied.iter().map(|part| part.size).sum();
    Ok((copied, size))
}

async fn stage_part(
    db: &D1Database,
    bucket: &worker::Bucket,
    project: &str,
    number: usize,
    bytes: Vec<u8>,
) -> Result<CopyPart> {
    let id = identifiers::unique()?;
    let object_key = keys::object(project, "compute-source", &[&id])
        .ok_or_else(|| worker::Error::RustError("the compute source key is invalid".to_owned()))?;
    let sha256 = format!("{:x}", Sha256::digest(&bytes));
    let size = bytes.len() as u64;
    let expires = Date::now().as_millis() as i64 + STAGING_LIFETIME_MS;
    db.prepare("INSERT INTO platform_storage_gc(object_key,remove_after_ms) VALUES (?1,?2)")
        .bind_refs([&D1Type::Text(&object_key), &D1Type::Real(expires as f64)])?
        .run()
        .await?;
    bucket.put(&object_key, bytes).execute().await?;
    Ok(CopyPart { number, object_key, sha256, size })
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
    let resource_type = format!("{}s", kind.name());
    if previous["resourceType"] != resource_type {
        return compute_runtime::deployment_missing();
    }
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
    let installation = previous["installationId"].as_str().unwrap_or_default();
    let owner = previous["providerRepositoryOwner"].as_str().unwrap_or_default();
    let repository = previous["providerRepositoryName"].as_str().unwrap_or_default();
    let provider_branch = previous["providerBranch"].as_str().unwrap_or_default();
    let commit_hash = previous["providerCommitHash"].as_str().unwrap_or_default();
    let mut provider = None;
    let mut payload;
    let source_size;
    if !installation.is_empty() {
        // Remote-source deployments are rebuilt from the coordinates on the
        // deployment, so a VCS redeploy picks up the resource's current root
        // directory (the kept source only serves downloads).
        let root = resource["providerRootDirectory"].as_str().unwrap_or_default();
        let (reference, reference_type) =
            if commit_hash.is_empty() { (provider_branch, "branch") } else { (commit_hash, "commit") };
        if reference.is_empty() {
            return compute_runtime::deployment_missing();
        }
        let resolved = match remote::vcs_source(
            env,
            db,
            grant.project,
            kind,
            &previous,
            id,
            reference_type,
            reference,
            root,
            true,
        )
        .await?
        {
            Ok(resolved) => resolved,
            Err(response) => return Ok(response),
        };
        model["providerBranch"] = resolved.branch.as_str().into();
        if !resolved.owner.is_empty() {
            model["providerRepositoryOwner"] = resolved.owner.as_str().into();
        }
        if !resolved.repository.is_empty() {
            model["providerRepositoryName"] = resolved.repository.as_str().into();
        }
        if !resolved.repository_url.is_empty() {
            model["providerRepositoryUrl"] = resolved.repository_url.as_str().into();
        }
        if !resolved.branch_url.is_empty() {
            model["providerBranchUrl"] = resolved.branch_url.as_str().into();
        }
        if let Some(commit) = &resolved.commit {
            model["providerCommitHash"] = commit.hash.as_str().into();
            model["providerCommitAuthor"] = commit.author.as_str().into();
            model["providerCommitAuthorUrl"] = commit.author_url.as_str().into();
            model["providerCommitMessage"] = commit.message.as_str().into();
            model["providerCommitUrl"] = commit.url.as_str().into();
        }
        model["providerRootDirectory"] = root.into();
        provider = Some(resolved);
        payload = None;
        source_size = 0;
    } else if !owner.is_empty() && !repository.is_empty() {
        // A public template deployment has no installation: re-fetch the same
        // resolved ref from codeload, exactly like its first build.
        if provider_branch.is_empty() {
            return compute_runtime::deployment_missing();
        }
        let root = previous["providerRootDirectory"].as_str().unwrap_or_default();
        let url = format!(
            "{}/{owner}/{repository}/tar.gz/{}",
            remote::template_origin(env),
            percent_encoding::utf8_percent_encode(provider_branch, percent_encoding::NON_ALPHANUMERIC)
        );
        let bytes = match remote::public_template_source(env, &url, root).await? {
            Ok(bytes) => bytes,
            Err(response) => return Ok(response),
        };
        source_size = bytes.len() as u64;
        payload = Some(Payload::Bytes(bytes));
    } else {
        let Some((size, parts)) = source.parts()? else {
            return compute_runtime::deployment_missing();
        };
        source_size = size;
        payload = Some(Payload::Copy(parts));
    }
    if let Some(resolved) = &provider {
        if let remote::SourcePayload::External(reason) = &resolved.payload {
            options["external"] = reason.as_str().into();
        }
        let bytes = match &resolved.payload {
            remote::SourcePayload::Bytes(bytes) => Some(bytes.as_slice()),
            remote::SourcePayload::External(_) => None,
        };
        remote::detect_site_adapter(kind, &resource, &mut options, bytes);
    }
    model["$id"] = deployment.as_str().into();
    // Deployments/Duplicate.php creates the copy for this resource; an
    // imported source may store its document without the owner fields.
    model["resourceId"] = id.into();
    model["resourceType"] = resource_type.as_str().into();
    model["entrypoint"] = options["entrypoint"].clone();
    model["sourceSize"] =
        if provider.as_ref().is_some_and(|source| matches!(&source.payload, remote::SourcePayload::External(_))) {
            0.into()
        } else {
            source_size.into()
        };
    model["totalSize"] = model["sourceSize"].clone();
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
    let (copied, upload_size) = stage(env, db, grant.project, payload, provider.as_ref()).await?;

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
            &D1Type::Real(upload_size as f64),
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
    let mut statements = vec![allocate, insert, upload, copy, queue, outbox, latest, deactivate, release];
    if kind == Kind::Site {
        // The reference gives every duplicated site deployment its own preview
        // rule; VCS branch/commit rules belong to the deployment that created
        // them, not to a later rebuild.
        statements.extend(remote::preview_rules(
            env,
            db,
            grant.project,
            kind,
            id,
            &deployment,
            &source.resource_generation,
            &stamp,
            "",
            None,
        )?);
    }
    let results = db.batch(statements).await?;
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
