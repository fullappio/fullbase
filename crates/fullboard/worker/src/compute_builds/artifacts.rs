use std::collections::BTreeMap;

use serde::Serialize;
use sha2::{Digest, Sha256};
use worker::{
    Env, HttpMetadata, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use super::{CLAIMED, Deployment, Job, Options, archive, node, objects::Owner, output, source};
use crate::{site_paths, worker_bundle};

#[derive(Serialize)]
pub(super) struct Asset {
    directory: bool,
    sha256: String,
    size: u64,
    modified_at: u64,
    content_type: String,
}

pub(super) enum Artifact {
    Site { digest: String, namespace: String, assets: String, entries: usize, archive: output::Archive },
    Worker { adapter: &'static str, digest: String, key: String, size: u64, archive: output::Archive },
}

impl Artifact {
    pub fn adapter(&self) -> &'static str {
        match self {
            Self::Site { .. } => "static",
            Self::Worker { adapter, .. } => adapter,
        }
    }

    pub fn size(&self) -> u64 {
        match self {
            Self::Site { archive, .. } | Self::Worker { archive, .. } => archive.size,
        }
    }

    pub fn append_publication(
        &self,
        db: &D1Database,
        base: &[D1Type<'_>; 3],
        deployment: &Deployment,
        statements: &mut Vec<D1PreparedStatement>,
    ) -> Result<()> {
        let guard = format!(
            "{CLAIMED} AND EXISTS (
               SELECT 1 FROM platform_compute_deployments WHERE (project_id,id,source_sequence)=(?1,?2,?4) AND status='ready'
            )"
        );
        let sequence = D1Type::Text(&deployment.source_sequence);
        let common = base.iter().chain([&sequence]);
        let (published, archive) = match self {
            Self::Site { digest, namespace, assets, entries, archive } => {
                let digest_value = D1Type::Text(digest);
                statements.push(
                    db.prepare(format!(
                        "INSERT INTO platform_site_asset_sets(project_id,deployment_id,site_id,digest,entries,object_namespace)
                     SELECT ?1,?2,?5,?6,?7,?8 WHERE {guard}"
                    ))
                    .bind_refs(common.clone().chain([
                        &D1Type::Text(&deployment.resource_id),
                        &digest_value,
                        &D1Type::Integer(*entries as i32),
                        &D1Type::Text(namespace),
                    ]))?,
                );
                statements.push(db.prepare(format!(
                    "INSERT INTO platform_site_assets(project_id,deployment_id,asset_set,path,directory,sha256,size,modified_at,content_type)
                     SELECT ?1,?2,?5,key,json_extract(value,'$.directory'),json_extract(value,'$.sha256'),
                         json_extract(value,'$.size'),json_extract(value,'$.modified_at'),json_extract(value,'$.content_type')
                     FROM json_each(?6) WHERE {guard}"
                )).bind_refs(common.clone().chain([&digest_value,&D1Type::Text(assets)]))?);
                statements.push(
                    db.prepare(format!(
                        "INSERT INTO platform_site_publications(project_id,deployment_id,asset_set)
                     SELECT ?1,?2,?5 WHERE {guard}"
                    ))
                    .bind_refs(common.clone().chain([&digest_value]))?,
                );
                (digest, archive)
            }
            Self::Worker { adapter, digest, key, size, archive } => {
                statements.push(db.prepare(format!(
                    "INSERT INTO platform_compute_worker_bundles(
                         project_id,deployment_id,deployment_sequence,resource_kind,resource_id,resource_sequence,digest,byte_length,r2_key
                     ) SELECT ?1,?2,?4,?5,?6,?7,?8,?9,?10 WHERE {guard}"
                )).bind_refs(common.clone().chain([
                    &D1Type::Text(&deployment.resource_kind),&D1Type::Text(&deployment.resource_id),
                    &D1Type::Text(&deployment.resource_sequence),&D1Type::Text(digest),&D1Type::Real(*size as f64),&D1Type::Text(key),
                ]))?);
                (digest, archive)
            }
        };
        statements.push(
            db.prepare(format!(
                "UPDATE platform_compute_build_objects SET published=1
             WHERE (project_id,deployment_id,deployment_sequence,digest)=(?1,?2,?4,?5) AND {guard}"
            ))
            .bind_refs(common.chain([&D1Type::Text(published)]))?,
        );
        archive.append_publication(db, base, &sequence, statements, &guard)
    }
}

pub(super) async fn prepare(
    env: &Env,
    db: &D1Database,
    job: &Job,
    deployment: &Deployment,
    lease: &str,
) -> Result<std::result::Result<Artifact, String>> {
    let options: Options = serde_json::from_str(&deployment.options)?;
    if !options.external.is_empty() {
        return Ok(Err(options.external));
    }
    if !options.commands.trim().is_empty() {
        return Ok(Err("Native builds require a prepared archive and cannot run shell build commands.".to_owned()));
    }
    let archive = match source(env, db, job, deployment).await? {
        Ok(archive) => archive,
        Err(error) => return Ok(Err(error)),
    };
    let owner = Owner { job, deployment, lease };
    match deployment.resource_kind.as_str() {
        "site" => {
            // A site template may not pin a rendering mode. An archive that
            // ships a Worker descriptor is SSR; anything else is static output
            // the site builder can publish as-is.
            let is_static_site = options.adapter == "static"
                || options.adapter.is_empty() && !archive.contains(&options.output, "worker.json");
            if is_static_site {
                static_site(env, db, &owner, archive, &options.output).await
            } else {
                match compute_bundle(archive, &options, deployment) {
                    Ok(bytes) => publish_bundle(env, db, &owner, bytes, "ssr").await.map(Ok),
                    Err(error) => Ok(Err(error)),
                }
            }
        }
        "function" => match compute_bundle(archive, &options, deployment) {
            Ok(bytes) => publish_bundle(env, db, &owner, bytes, "").await.map(Ok),
            Err(error) => Ok(Err(error)),
        },
        _ => Err("Unknown native build resource type.".into()),
    }
}

async fn static_site(
    env: &Env,
    db: &D1Database,
    owner: &Owner<'_>,
    source: archive::Source,
    output: &str,
) -> Result<std::result::Result<Artifact, String>> {
    let (files, directories) = match source.into_output(output) {
        Ok(output) => output,
        Err(error) => return Ok(Err(error)),
    };
    let packed = output::site(&files, &directories)?;
    let mut assets = BTreeMap::new();
    for directory in directories {
        assets.insert(
            directory,
            Asset { directory: true, sha256: String::new(), size: 0, modified_at: 0, content_type: String::new() },
        );
    }
    for (path, file) in &files {
        let length = file.bytes.len() as u64;
        assets.insert(
            path.clone(),
            Asset {
                directory: false,
                sha256: file.digest.clone(),
                size: length,
                modified_at: file.modified_at,
                content_type: mime_guess::from_path(path).first_or_octet_stream().to_string(),
            },
        );
    }
    let manifest = serde_json::to_string(&assets)?;
    let digest = format!("{:x}", Sha256::digest(manifest.as_bytes()));
    let namespace = owner.namespace(&digest);
    let keys = files
        .keys()
        .map(|path| {
            site_paths::object_key(
                &owner.job.project_id,
                &owner.deployment.resource_id,
                &owner.job.deployment_id,
                &namespace,
                path,
            )
        })
        .collect::<Vec<_>>();
    if keys.iter().any(|key| key.len() > 1024) {
        return Ok(Err("Deployment asset path exceeds the R2 object key size limit.".into()));
    }
    owner.record(db, "SITES", &digest, &keys).await?;
    let bucket = env.bucket("SITES")?;
    for ((path, file), key) in files.into_iter().zip(keys) {
        bucket
            .put(key, file.bytes)
            .http_metadata(HttpMetadata {
                content_type: Some(assets[&path].content_type.clone()),
                ..Default::default()
            })
            .execute()
            .await?;
    }
    let archive = output::Archive::stage(db, env, owner, packed).await?;
    Ok(Ok(Artifact::Site { digest, namespace, assets: manifest, entries: assets.len(), archive }))
}

fn compute_bundle(
    source: archive::Source,
    options: &Options,
    deployment: &Deployment,
) -> std::result::Result<Vec<u8>, String> {
    let (mut files, _) = source.into_output(&options.output)?;
    let entrypoint = if deployment.resource_kind == "site" { "worker.json" } else { &options.entrypoint };
    let entrypoint = archive::normalize(entrypoint)?;
    if deployment.runtime.starts_with("node-") && !entrypoint.ends_with(".json") {
        return node::bundle(files, &entrypoint);
    }
    let file =
        files.remove(&entrypoint).ok_or_else(|| "Deployment entrypoint is absent from the archive.".to_owned())?;
    worker_bundle::Bundle::parse(&file.bytes)?;
    Ok(file.bytes)
}

async fn publish_bundle(
    env: &Env,
    db: &D1Database,
    owner: &Owner<'_>,
    bytes: Vec<u8>,
    adapter: &'static str,
) -> Result<Artifact> {
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let size = bytes.len() as u64;
    let key = worker_bundle::object_key(
        &owner.job.project_id,
        &owner.deployment.resource_kind,
        &owner.deployment.resource_id,
        &owner.job.deployment_id,
        &owner.namespace(&digest),
    );
    owner.record(db, "BUILDS", &digest, std::slice::from_ref(&key)).await?;
    let packed = output::worker(&bytes)?;
    env.bucket("BUILDS")?.put(&key, bytes).execute().await?;
    let archive = output::Archive::stage(db, env, owner, packed).await?;
    Ok(Artifact::Worker { adapter, digest, key, size, archive })
}
