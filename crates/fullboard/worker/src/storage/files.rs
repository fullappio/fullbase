use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::buckets::{self, BucketSettings};
use super::{
    Actor, FileAction, bucket_missing, file_missing, grant_error, grants, invalid_parameter, optional_text, time,
    unsupported,
};
use crate::{
    access::Denial,
    catalog_page::{self, Page},
    database_queries::Catalog,
    http, permissions,
};

mod compression;
mod delivery;
pub(crate) mod encryption;
mod multipart;
mod preview;
pub(crate) mod upload;

#[derive(Deserialize)]
struct FileRow {
    response: String,
    object_key: String,
    preview_name: Option<String>,
}

const FILE_KEY: &str = "project_id = ?1 AND bucket_id = ?2 AND id = ?5 AND state = 'ready'";
const FILES: &str = r#"
    SELECT f.response, f.id AS cursor_key, CAST(coalesce(f.source_sequence, f.rowid) AS INTEGER) AS sequence,
          1 AS eligible, f.object_key, f.state, f.preview_name,
           (?4 = '1' OR coalesce(json_extract(b.response, '$.transformations'), 1)) AS can_transform
    FROM platform_storage_files f
    JOIN platform_storage_buckets b
      ON b.project_id = f.project_id AND b.id = f.bucket_id AND b.generation = f.bucket_generation
    WHERE f.project_id = ?1 AND f.bucket_id = ?2 AND (f.state = 'ready' OR f.multipart = 1)
      AND (?4 = '1' OR (json_extract(b.response, '$.enabled') AND (
           EXISTS (SELECT 1 FROM json_each(b.response, '$."$permissions"') p JOIN json_each(?3) a ON a.value = p.value)
           OR (json_extract(b.response, '$.fileSecurity') AND
             EXISTS (SELECT 1 FROM json_each(f.response, '$."$permissions"') p JOIN json_each(?3) a ON a.value = p.value))
      )))
"#;

pub(super) async fn respond(
    action: FileAction,
    request: &mut Request,
    env: &Env,
    actor: &Actor,
    bucket: &str,
    id: Option<&str>,
) -> Result<Response> {
    let permission = match action {
        FileAction::Create => "create",
        FileAction::Update => "update",
        FileAction::Delete => "delete",
        _ => "read",
    };
    let db = env.d1("PLATFORM")?;
    let permissions = actor.role_permissions(permission)?;
    let Some(settings) = buckets::policy(&db, &actor.project, bucket, &permissions).await? else {
        return bucket_missing();
    };
    if settings.enabled == 0 && !actor.privileged() {
        return bucket_missing();
    }
    if matches!(action, FileAction::Preview) && settings.transformations == 0 && !actor.privileged() {
        return preview::disabled();
    }
    if matches!(action, FileAction::Download | FileAction::View | FileAction::Preview)
        && let Some(id) = id
        && let Some((_, token)) = request.url()?.query_pairs().filter(|(name, _)| name == "token").last()
        && !token.is_empty()
    {
        if token.len() > 512 {
            return invalid_parameter("token");
        }
        use super::tokens::{ReadGrant, file_grant};
        let preview = matches!(action, FileAction::Preview);
        match file_grant(env, &db, [&actor.project, bucket, id], &token, preview, actor.bypass()).await? {
            ReadGrant::Absent => (),
            ReadGrant::OtherFile => return Denial::Unauthorized.response(),
            ReadGrant::Unavailable => return file_missing(),
            ReadGrant::File { response, object_key, preview_name } => {
                let file = FileRow { response, object_key, preview_name };
                return deliver(request, env, &file, action).await;
            }
        }
    }
    if !actor.privileged()
        && settings.granted == 0
        && (settings.file_security == 0 || matches!(action, FileAction::Create))
    {
        // The reference answers with the bucket ACL check's own description
        // (Storage/Http/Buckets/Files/{Get,XList,Update,Delete,Create}.php).
        let policy: Value = serde_json::from_str(&settings.response)?;
        let granted = permissions::roles_for_action(&policy["$permissions"], permission);
        let message = permissions::authorization_message(permission, &actor.roles, &granted);
        return http::error(401, "user_unauthorized", &message);
    }
    if matches!(action, FileAction::Create) {
        return upload::create(request, env, &db, actor, bucket, settings).await;
    }
    let fixed = [actor.project.as_str(), bucket, permissions.as_str(), actor.bypass()];
    if matches!(action, FileAction::List) {
        if super::select_requested(request)? {
            return super::select_rejected();
        }
        return match catalog_page::read(request, &db, Catalog::Files, FILES, &fixed, "File").await? {
            Page::Rejected(response) => Ok(response),
            Page::Rows { total, documents } => http::json_response(&json!({ "total": total, "files": documents })),
        };
    }
    let Some(id) = id else {
        return file_missing();
    };
    let args = [fixed[0], fixed[1], fixed[2], fixed[3], id];
    let ready_only = match action {
        FileAction::Preview => "AND state = 'ready' AND can_transform",
        FileAction::Download | FileAction::View | FileAction::Update => "AND state = 'ready'",
        _ => "",
    };
    let file = db
        .prepare(format!("SELECT response, object_key, preview_name FROM ({FILES}) WHERE cursor_key = ?5 {ready_only}"))
        .bind_refs(args.map(D1Type::Text).iter())?
        .first::<FileRow>(None)
        .await?;
    let Some(file) = file else {
        return denied_or_missing(&db, actor, bucket, id, action).await;
    };
    match action {
        FileAction::Get => http::json_response(&serde_json::from_str::<Value>(&file.response)?),
        FileAction::Download | FileAction::View | FileAction::Preview => deliver(request, env, &file, action).await,
        FileAction::Update => update(request, &db, actor, args, &settings, &file).await,
        FileAction::Delete => delete(&db, actor, args, &file.object_key).await,
        _ => Err(worker::Error::RustError("unexpected storage route".to_owned())),
    }
}

async fn deliver(request: &Request, env: &Env, file: &FileRow, action: FileAction) -> Result<Response> {
    if matches!(action, FileAction::Preview) {
        return preview::send(request, env, file).await;
    }
    delivery::send(request, env, file, matches!(action, FileAction::Download)).await
}

async fn denied_or_missing(
    db: &D1Database,
    actor: &Actor,
    bucket: &str,
    id: &str,
    action: FileAction,
) -> Result<Response> {
    if matches!(action, FileAction::Update | FileAction::Delete) {
        let exists = db
            .prepare(
                "SELECT 1 AS present FROM platform_storage_files
                                  WHERE project_id = ?1 AND bucket_id = ?2 AND id = ?3 AND (state = 'ready' OR multipart = 1)",
            )
            .bind_refs([actor.project.as_str(), bucket, id].map(D1Type::Text).iter())?
            .first::<u8>(Some("present"))
            .await?;
        if exists == Some(1) {
            return Denial::Unauthorized.response();
        }
    }
    file_missing()
}

async fn update(
    request: &mut Request,
    db: &D1Database,
    actor: &Actor,
    args: [&str; 5],
    settings: &BucketSettings,
    file: &FileRow,
) -> Result<Response> {
    let body = if request.inner().body().is_none() || request.headers().get("content-length")?.as_deref() == Some("0") {
        Map::new()
    } else {
        match request.json::<Map<String, Value>>().await {
            Ok(body) => body,
            Err(_) => return http::error(400, "general_argument_invalid", "Invalid JSON object"),
        }
    };
    let name = match optional_text(&body, "name", 1, 128) {
        Ok(name) if name.is_none_or(valid_filename) => name,
        _ => return invalid_parameter("name"),
    };
    let prior: Value = serde_json::from_str(&file.response)?;
    let policy: Value = serde_json::from_str(&settings.response)?;
    let mut patch = Map::new();
    if let Some(name) = name {
        if prior["name"].as_str() != Some(name) && !extension_allowed(&policy, name) {
            return file_extension_error();
        }
        patch.insert("name".to_owned(), Value::from(name));
    }
    if let Some(value) = body.get("permissions").filter(|value| !value.is_null()) {
        match grants(value, actor, true) {
            Ok(grants) => {
                patch.insert("$permissions".to_owned(), Value::from(grants));
            }
            Err(error) => return grant_error(error, actor),
        }
    }
    let patch = serde_json::to_string(&patch)?;
    let now = time();
    let updated = db.prepare(format!(
        r#"UPDATE platform_storage_files AS f SET
                response = CASE WHEN json_patch(f.response, ?6) = f.response THEN f.response
                           ELSE json_set(json_patch(f.response, ?6), '$."$updatedAt"', ?7,
                                  '$.key', coalesce(json_extract(f.response, '$.folder'), '') ||
                                           coalesce(json_extract(?6, '$.name'), json_extract(f.response, '$.name'))) END,
                preview_name = coalesce(f.preview_name, json_extract(f.response, '$.name')),
                revision = f.revision + 1, actor_id = ?8
           WHERE {FILE_KEY} AND f.object_key = ?11 AND EXISTS (SELECT 1 FROM ({FILES}) WHERE cursor_key = ?5)
             AND EXISTS (SELECT 1 FROM platform_storage_buckets
                         WHERE project_id = ?1 AND id = ?2 AND generation = ?9 AND policy_revision = CAST(?10 AS INTEGER))
           RETURNING response"#,
    )).bind_refs(args.into_iter().chain([patch.as_str(), &now, actor.user_id(), &settings.generation, &settings.revision, &file.object_key])
        .map(D1Type::Text).collect::<Vec<_>>().iter())?.first::<String>(Some("response")).await?;
    match updated {
        Some(updated) => http::json_response(&serde_json::from_str::<Value>(&updated)?),
        None => denied_or_missing(db, actor, args[1], args[4], FileAction::Update).await,
    }
}

async fn delete(db: &D1Database, actor: &Actor, args: [&str; 5], object_key: &str) -> Result<Response> {
    let target = format!(
        "project_id = ?1 AND bucket_id = ?2 AND id = ?5 AND object_key = ?6
                          AND EXISTS (SELECT 1 FROM ({FILES}) WHERE cursor_key = ?5)"
    );
    let values = args.into_iter().chain([object_key]).map(D1Type::Text).collect::<Vec<_>>();
    let event = db
        .prepare(format!(
        "INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
         SELECT ?1, ?7, 'buckets.' || ?2 || '.files.' || ?5 || '.delete', 'file.delete', 'file/' || ?5,
                response, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
         FROM platform_storage_files WHERE {target} RETURNING payload",
    ))
        .bind_refs(values.iter().chain([&D1Type::Text(actor.user_id())]))?;
    let deletion = db.prepare(format!("DELETE FROM platform_storage_files WHERE {target}")).bind_refs(values.iter())?;
    let results = db.batch(vec![event, deletion]).await?;
    let Some(log) = results.first() else {
        return Err(worker::Error::RustError("missing file deletion result".to_owned()));
    };
    if log.results::<Map<String, Value>>()?.is_empty() {
        return denied_or_missing(db, actor, args[1], args[4], FileAction::Delete).await;
    }
    Ok(Response::empty()?.with_status(204))
}

fn valid_filename(name: &str) -> bool {
    !name.is_empty() && !name.bytes().any(|byte| byte < 32 || byte == 127)
}

fn extension_allowed(settings: &Value, name: &str) -> bool {
    let Some(allowed) = settings.get("allowedFileExtensions").and_then(Value::as_array) else {
        return true;
    };
    allowed.is_empty()
        || name.rsplit_once('.').is_some_and(|(_, extension)| {
            allowed.iter().filter_map(Value::as_str).any(|value| value.eq_ignore_ascii_case(extension))
        })
}

fn file_extension_error() -> Result<Response> {
    http::error(400, "storage_file_type_unsupported", "File extension not allowed")
}

/// The reference refuses to store a new file when the bucket asks for
/// encryption and the instance has no key, instead of writing plaintext.
pub(super) fn encryption_key_missing(env: &Env) -> Result<Response> {
    http::error(500, "general_server_error", &encryption::key_missing_message(env))
}

pub(super) async fn push(
    request: &Request,
    env: &Env,
    project: &str,
    bucket: &str,
    file: &str,
    privileged: bool,
    download: bool,
) -> Result<Response> {
    #[derive(Deserialize)]
    struct PushFile {
        response: Option<String>,
        object_key: Option<String>,
        enabled: Option<i32>,
    }

    let row = env.d1("PLATFORM")?.prepare(
        "SELECT f.response,f.object_key,json_extract(b.response,'$.enabled') AS enabled
         FROM platform_storage_buckets b LEFT JOIN platform_storage_files f
           ON (f.project_id,f.bucket_id,f.bucket_generation)=(b.project_id,b.id,b.generation) AND f.id=?3 AND f.state='ready'
         WHERE b.project_id=?1 AND b.id=?2"
    ).bind_refs([project,bucket,file].map(D1Type::Text).iter())?.first::<PushFile>(None).await?;
    let Some(row) = row.filter(|row| privileged || row.enabled == Some(1)) else { return bucket_missing() };
    let (Some(response), Some(object_key)) = (row.response, row.object_key) else { return file_missing() };
    let mut response =
        delivery::send(request, env, &FileRow { response, object_key, preview_name: None }, download).await?;
    if matches!(response.status_code(), 200 | 206) {
        response.headers_mut().set("Cache-Control", "private, max-age=3888000")?;
    }
    Ok(response)
}
