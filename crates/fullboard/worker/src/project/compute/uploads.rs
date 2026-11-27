use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use worker::{
    Date, Env, FormData, FormEntry, Request, Response, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use super::{GRANTED, Grant, private_json, resource_missing, sequence};
use crate::{
    account::{invalid_parameter, iso},
    compute_catalog::Kind,
    compute_models, compute_runtime,
    databases::valid_id,
    http, identifiers, origin,
    storage::keys,
    upload_range::ChunkRange,
};

const DEFAULT_LIMIT: u64 = 30_000_000;
const LOCAL_CHUNK_LIMIT: u64 = 32 * 1024 * 1024;
const STAGING_LIFETIME_MS: i64 = 15 * 60 * 1000;

#[derive(Deserialize)]
struct Resource {
    source_sequence: String,
    document: String,
}

#[derive(Deserialize)]
struct Stored {
    resource_kind: String,
    resource_id: String,
    resource_sequence: String,
    source_sequence: String,
    document: String,
    status: String,
    source_size: Option<u64>,
    received: Option<u16>,
    parts: Option<u16>,
    sha256: Option<String>,
}

pub(super) async fn respond(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant<'_>,
    kind: Kind,
    resource_id: &str,
    scopes: &str,
) -> Result<Response> {
    let base = [grant.project, grant.proof, scopes, kind.name(), resource_id].map(D1Type::Text);
    let row = db
        .prepare(format!(
            "SELECT source_sequence,document FROM platform_compute_resources
             WHERE project_id=?1 AND kind=?4 AND id=?5 AND {GRANTED}"
        ))
        .bind_refs(base.iter())?
        .first::<Resource>(None)
        .await?;
    let Some(row) = row else {
        return if grant.read(db).await?.is_some() { resource_missing(kind) } else { grant.denied(db).await };
    };

    let range = match request.headers().get("content-range")?.filter(|value| !value.is_empty()) {
        Some(value) => match ChunkRange::parse(&value) {
            Some(range) => Some(range),
            None => return invalid_range(),
        },
        None => None,
    };
    let deployment = match request.headers().get("x-appwrite-id")?.filter(|id| range.is_some() && !id.is_empty()) {
        Some(id) if valid_id(&id) => id,
        Some(_) => {
            return http::error(
                400,
                "storage_invalid_appwrite_id",
                "The value for x-appwrite-id header is invalid. Please check the value of the x-appwrite-id header is a valid id and not unique().",
            );
        }
        None => identifiers::unique()?,
    };
    if request
        .headers()
        .get("content-length")?
        .and_then(|value| value.parse::<u64>().ok())
        .is_some_and(|size| size > LOCAL_CHUNK_LIMIT + 65_536)
    {
        return invalid_size();
    }
    let form = request.form_data().await.ok();
    // Functions/Http/Deployments/Create.php declares `activate` without the
    // optional flag (Sites/.../Create.php marks it optional).
    if kind == Kind::Function && form.as_ref().and_then(|form| form.get_field("activate")).is_none() {
        return http::error(400, "general_argument_invalid", "Param \"activate\" is not optional.");
    }
    let configuration: Value = serde_json::from_str(&row.document)?;
    let options = match options(form.as_ref(), &configuration, kind) {
        Ok(options) => options,
        Err(response) => return response,
    };
    let Some(FormEntry::File(file)) = form.as_ref().and_then(|form| form.get("code").or_else(|| form.get("0"))) else {
        return http::error(400, "storage_file_empty", "No file sent");
    };
    let name = file.name();
    // `Utopia\Storage\Validator\FileExt` lowercases the extension and the
    // deployment routes allow only `gz`; `.gzip` is rejected like any other
    // unsupported extension.
    if name.rsplit_once('.').is_none_or(|(_, ext)| !ext.eq_ignore_ascii_case("gz")) {
        return http::error(400, "storage_file_type_unsupported", "The given file extension is not supported.");
    }
    let length = file.size() as u64;
    let range = range.unwrap_or(ChunkRange { total: length, start: 0, length, number: 1, count: 1 });
    let limit = origin::variable(env, "_APP_COMPUTE_SIZE_LIMIT")
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(DEFAULT_LIMIT);
    if range.total == 0 || length > LOCAL_CHUNK_LIMIT || (limit != 0 && range.total > limit) {
        return invalid_size();
    }
    if length != range.length {
        return invalid_range();
    }
    let bytes = file.bytes().await?;
    let hash = format!("{:x}", Sha256::digest(&bytes));
    let state_bindings =
        [&base[0], &base[1], &base[2], &D1Type::Text(&deployment), &D1Type::Integer(range.number as i32)];
    let stored = current(db, state_bindings)?.first::<Stored>(None).await?;
    if let Some(stored) = &stored {
        if !belongs(stored, kind, resource_id, &row.source_sequence) {
            return compute_runtime::deployment_missing();
        }
        if stored.source_size != Some(range.total) || stored.parts != Some(range.count) {
            return invalid_range();
        }
        if stored.received == stored.parts || stored.sha256.as_deref() == Some(&hash) {
            return accepted(&stored.document);
        }
        if stored.status != "waiting" || stored.sha256.is_some() {
            return busy();
        }
    }

    let now = Date::now().as_millis() as i64;
    let stamp = iso(now)?;
    let event = format!("{}s.{resource_id}.deployments.{deployment}.create", kind.name());
    let expected = stored.as_ref().map_or(D1Type::Null, |stored| D1Type::Text(&stored.source_sequence));
    let mut model = Value::Object(compute_models::defaults("deployment").clone());
    model["$id"] = json!(deployment);
    model["$createdAt"] = json!(stamp);
    model["$updatedAt"] = json!(stamp);
    model["type"] =
        json!(if request.headers().get("x-sdk-language")?.as_deref() == Some("cli") { "cli" } else { "manual" });
    model["resourceId"] = json!(resource_id);
    model["resourceType"] = json!(format!("{}s", kind.name()));
    model["entrypoint"] = options["entrypoint"].clone();
    model["sourceSize"] = json!(range.total);
    model["totalSize"] = json!(range.total);
    model["activate"] = options["activate"].clone();
    model["status"] = json!("waiting");

    let id = identifiers::unique()?;
    let key = keys::object(grant.project, "compute-source", &[&id])
        .ok_or_else(|| worker::Error::RustError("the compute source key is invalid".to_owned()))?;
    db.prepare("INSERT INTO platform_storage_gc(object_key,remove_after_ms) VALUES (?1,?2)")
        .bind_refs([&D1Type::Text(&key), &D1Type::Real((now + STAGING_LIFETIME_MS) as f64)])?
        .run()
        .await?;
    env.bucket("FILES")?.put(&key, bytes).execute().await?;

    let encoded = model.to_string();
    let options = options.to_string();
    let mut statements = Vec::new();
    let parent = [D1Type::Text(&deployment), D1Type::Text(&row.source_sequence)];
    let common = base.iter().chain(parent.iter());
    let new = format!(
        "{GRANTED} AND ?8 IS NULL AND EXISTS (
             SELECT 1 FROM platform_compute_resources WHERE (project_id,kind,id,source_sequence)=(?1,?4,?5,?7)
         ) AND NOT EXISTS (SELECT 1 FROM platform_compute_deployments WHERE (project_id,id)=(?1,?6))"
    );
    statements.push(sequence::allocate(db, &new).bind_refs(common.clone().chain([&expected]))?);
    let allocated_sequence = sequence::CURRENT;
    statements.push(db.prepare(format!(
        "INSERT INTO platform_compute_deployments(
             project_id,id,resource_kind,resource_id,resource_sequence,source_sequence,created_at_ms,status,document,adapter,fallback_file
         )
         SELECT ?1,?6,?4,?5,?7,{allocated_sequence},?9,'waiting',?10,
             coalesce(json_extract(?11,'$.adapter'),''),coalesce(json_extract(?11,'$.fallbackFile'),'')
         WHERE {new}"
    )).bind_refs(common.clone().chain([
        &expected, &D1Type::Real(now as f64), &D1Type::Text(&encoded), &D1Type::Text(&options),
    ]))?);
    statements.push(
        db.prepare(
            "INSERT INTO platform_compute_uploads(project_id,deployment_id,source_size,parts,options,created_at_ms)
         SELECT ?1,?2,?3,?4,?5,?6 WHERE changes()=1",
        )
        .bind_refs([
            &base[0],
            &D1Type::Text(&deployment),
            &D1Type::Real(range.total as f64),
            &D1Type::Integer(range.count as i32),
            &D1Type::Text(&options),
            &D1Type::Real(now as f64),
        ])?,
    );
    statements.push(db.prepare(format!(
        "INSERT INTO platform_compute_upload_parts(project_id,deployment_id,number,object_key,sha256,size)
         SELECT ?1,?6,?8,?9,?10,?11 FROM platform_compute_uploads u
         JOIN platform_compute_deployments d ON (d.project_id,d.id)=(u.project_id,u.deployment_id)
         WHERE (d.project_id,d.id,d.resource_kind,d.resource_id,d.resource_sequence)=(?1,?6,?4,?5,?7)
           AND {GRANTED} AND d.status='waiting' AND u.parts=?12 AND u.source_size=?13 AND u.received<u.parts
           AND (?14 IS NULL OR d.source_sequence=?14)
           AND EXISTS (SELECT 1 FROM platform_storage_gc WHERE object_key=?9 AND remove_after_ms>unixepoch('subsec')*1000)
         ON CONFLICT(project_id,deployment_id,number) DO NOTHING"
    )).bind_refs(common.chain([
        &D1Type::Integer(range.number as i32), &D1Type::Text(&key), &D1Type::Text(&hash),
        &D1Type::Real(length as f64), &D1Type::Integer(range.count as i32), &D1Type::Real(range.total as f64),
        &expected,
    ]))?);
    statements.push(
        db.prepare(
            "UPDATE platform_compute_deployments
         SET document=json_set(document,'$.\"$updatedAt\"',max(json_extract(document,'$.\"$updatedAt\"'),?3))
         WHERE (project_id,id)=(?1,?2) AND changes()=1",
        )
        .bind_refs([&base[0], &D1Type::Text(&deployment), &D1Type::Text(&stamp)])?,
    );
    statements.push(
        db.prepare(
            "INSERT INTO platform_compute_build_intents(project_id,deployment_id,created_at_ms)
         SELECT project_id,deployment_id,?3 FROM platform_compute_uploads
         WHERE (project_id,deployment_id)=(?1,?2) AND received=parts AND changes()=1
         ON CONFLICT(project_id,deployment_id) DO NOTHING",
        )
        .bind_refs([&base[0], &D1Type::Text(&deployment), &D1Type::Real(now as f64)])?,
    );
    let audit_resource = format!("{}/{resource_id}", kind.name());
    statements.push(
        db.prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT ?1,?2,?3,'deployment.create',?4,document,?5
         FROM platform_compute_deployments WHERE (project_id,id)=(?1,?6) AND changes()=1",
        )
        .bind_refs(
            [grant.project, grant.actor, &event, &audit_resource, &stamp, &deployment].map(D1Type::Text).iter(),
        )?,
    );
    statements.push(db.prepare(
        "UPDATE platform_compute_resources AS r
         SET document=json_set(r.document,'$.latestDeploymentId',d.id,
             '$.latestDeploymentCreatedAt',json_extract(d.document,'$.\"$createdAt\"'),
             '$.latestDeploymentStatus',d.status)
         FROM platform_compute_deployments d
         WHERE (r.project_id,r.kind,r.id,r.source_sequence)=(?1,?2,?3,?5) AND changes()=1
           AND (d.project_id,d.id)=(?1,?4)
           AND coalesce(json_extract(r.document,'$.latestDeploymentCreatedAt'),'')<=json_extract(d.document,'$.\"$createdAt\"')"
    ).bind_refs([grant.project,kind.name(),resource_id,&deployment,&row.source_sequence].map(D1Type::Text).iter())?);
    statements.push(db.prepare(
        "UPDATE platform_compute_deployments AS pending
         SET document=json_set(pending.document,'$.activate',json('false'))
         WHERE (pending.project_id,pending.resource_kind,pending.resource_id,pending.resource_sequence)=(?1,?2,?3,?5)
           AND pending.id<>?4 AND pending.status IN ('waiting','building') AND json_extract(pending.document,'$.activate')=1
           AND EXISTS (SELECT 1 FROM platform_compute_build_intents
                       WHERE (project_id,deployment_id)=(pending.project_id,pending.id))
           AND EXISTS (
               SELECT 1 FROM platform_compute_deployments d
               JOIN platform_compute_uploads u ON (u.project_id,u.deployment_id)=(d.project_id,d.id)
               JOIN platform_compute_upload_parts p ON (p.project_id,p.deployment_id)=(u.project_id,u.deployment_id)
               WHERE (d.project_id,d.id,p.object_key)=(?1,?4,?6) AND u.received=u.parts
                 AND json_extract(d.document,'$.activate')=1
           )"
    ).bind_refs([grant.project,kind.name(),resource_id,&deployment,&row.source_sequence,&key].map(D1Type::Text).iter())?);
    statements.push(
        db.prepare(
            "DELETE FROM platform_storage_gc WHERE object_key=?1
         AND EXISTS (SELECT 1 FROM platform_compute_upload_parts WHERE object_key=?1)",
        )
        .bind_refs([&D1Type::Text(&key)])?,
    );
    statements.push(current(db, state_bindings)?);
    let result = db.batch(statements).await?;

    let Some(stored) =
        result.last().ok_or("Missing deployment upload result.")?.results::<Stored>()?.into_iter().next()
    else {
        return if grant.read(db).await?.is_some() { busy() } else { grant.denied(db).await };
    };
    if !belongs(&stored, kind, resource_id, &row.source_sequence) {
        return compute_runtime::deployment_missing();
    }
    if stored.source_size != Some(range.total) || stored.parts != Some(range.count) {
        return invalid_range();
    }
    if stored.sha256.as_deref() != Some(&hash) {
        return busy();
    }
    if stored.received == stored.parts && stored.status == "waiting" {
        let build = crate::compute_builds::BuildWake {
            project_id: grant.project.to_owned(),
            deployment_id: deployment,
            deployment_sequence: stored.source_sequence,
        };
        if let Err(error) = crate::events::send_builds(env, vec![build]).await {
            worker::console_error!("Failed to enqueue deployment build; the scheduler will recover it: {error}");
        }
    }
    accepted(&stored.document)
}

fn current(db: &D1Database, bindings: [&D1Type<'_>; 5]) -> Result<D1PreparedStatement> {
    db.prepare(format!(
        "SELECT d.resource_kind,d.resource_id,d.resource_sequence,d.source_sequence,d.document,d.status,
             u.source_size,u.received,u.parts,p.sha256
         FROM platform_compute_deployments d
         LEFT JOIN platform_compute_uploads u ON (u.project_id,u.deployment_id)=(d.project_id,d.id)
         LEFT JOIN platform_compute_upload_parts p ON (p.project_id,p.deployment_id,p.number)=(d.project_id,d.id,?5)
         WHERE d.project_id=?1 AND d.id=?4 AND {GRANTED}"
    ))
    .bind_refs(bindings)
}

fn belongs(stored: &Stored, kind: Kind, id: &str, sequence: &str) -> bool {
    stored.resource_kind == kind.name() && stored.resource_id == id && stored.resource_sequence == sequence
}

pub(super) fn options(
    form: Option<&FormData>,
    resource: &Value,
    kind: Kind,
) -> std::result::Result<Value, Result<Response>> {
    let activate = match form.and_then(|form| form.get_field("activate")).as_deref() {
        Some("true" | "1") => true,
        Some("false" | "0") | None => false,
        _ => return Err(invalid_parameter("activate", "Value must be a valid boolean")),
    };
    let field = |name, default: &str, maximum| {
        let value = form
            .and_then(|form| form.get_field(name))
            .unwrap_or_else(|| resource[default].as_str().unwrap_or_default().to_owned());
        if value.chars().count() > maximum {
            return Err(invalid_parameter(name, &format!("Value must be at most {maximum} characters")));
        }
        Ok(value)
    };
    let (entrypoint, commands, output) = match kind {
        Kind::Function => {
            let entrypoint = field("entrypoint", "entrypoint", 1028)?;
            if entrypoint.is_empty() || entrypoint == "0" {
                return Err(http::error(
                    404,
                    "function_entrypoint_missing",
                    "Entrypoint for your Appwrite Function is missing. Please specify it when making deployment or update the entrypoint under your function's \"Settings\" > \"Configuration\" > \"Entrypoint\".",
                ));
            }
            (entrypoint, field("commands", "commands", 8192)?, String::new())
        }
        Kind::Site => {
            let install = field("installCommand", "installCommand", 8192)?;
            let build = field("buildCommand", "buildCommand", 8192)?;
            let commands = [install, build]
                .into_iter()
                .filter(|command| !command.is_empty() && command != "0")
                .collect::<Vec<_>>()
                .join(" && ");
            (String::new(), commands, field("outputDirectory", "outputDirectory", 8192)?)
        }
    };
    Ok(json!({
        "entrypoint": entrypoint,
        "commands": commands,
        "output": output,
        "startCommand": resource["startCommand"].as_str().unwrap_or_default(),
        "adapter": resource["adapter"].as_str().unwrap_or_default(),
        "fallbackFile": resource["fallbackFile"].as_str().unwrap_or_default(),
        "activate": activate,
    }))
}

fn accepted(document: &str) -> Result<Response> {
    Ok(private_json(&serde_json::from_str(document)?)?.with_status(202))
}

fn invalid_range() -> Result<Response> {
    http::error(
        400,
        "storage_invalid_content_range",
        "The content range is invalid. Please check the value of the Content-Range header.",
    )
}

fn invalid_size() -> Result<Response> {
    http::error(
        400,
        "deployment_invalid_file_size",
        "The deployment file size is either not valid or exceeds the maximum allowed size. Please check the file or the value of the _APP_COMPUTE_SIZE_LIMIT environment variable.",
    )
}

fn busy() -> Result<Response> {
    let mut response = http::error(429, "general_rate_limit_exceeded", "Deployment upload is busy. Try again.")?;
    response.headers_mut().set("Retry-After", "5")?;
    Ok(response)
}
