use md5::{Digest, Md5};
use serde_json::{Value, json};
use worker::{
    Date, Env, FormEntry, HttpMetadata, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::super::caller;
use super::multipart;
use super::{
    Actor, BucketSettings, bucket_missing, extension_allowed, file_extension_error, grant_error, grants,
    invalid_parameter, time, unsupported, valid_filename,
};
use crate::{
    access::{Denial, Scope},
    databases::valid_id,
    http, identifiers, permissions,
    upload_range::ChunkRange,
};

pub(super) const RESERVATION_MS: u64 = 15 * 60 * 1000;
const SINGLE_UPLOAD_LIMIT: u64 = 20_000_000;
pub(super) const BUCKET_ALLOWED: &str = r#"
    SELECT 1 FROM platform_storage_buckets b
    WHERE b.project_id = ?1 AND b.id = ?2 AND b.generation = ?3 AND b.policy_revision = CAST(?4 AS INTEGER)
      AND (?6 = '1' OR (json_extract(b.response, '$.enabled') AND
          EXISTS (SELECT 1 FROM json_each(b.response, '$."$permissions"') p JOIN json_each(?5) a ON a.value = p.value)))
"#;

pub(super) async fn create(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    actor: &Actor,
    bucket: &str,
    settings: BucketSettings,
) -> Result<Response> {
    let range = match request.headers().get("content-range")?.filter(|value| !value.is_empty()) {
        Some(value) => match ChunkRange::parse(&value) {
            Some(range) => Some(range),
            None => return multipart::invalid_range(),
        },
        None => None,
    };
    let policy: Value = serde_json::from_str(&settings.response)?;
    let maximum = policy["maximumFileSize"].as_u64().unwrap_or(0);
    if let Some(bytes) = request.headers().get("content-length")?.and_then(|value| value.parse::<u64>().ok())
        && bytes > SINGLE_UPLOAD_LIMIT + 65_536
    {
        return unsupported("This upload requires the multipart implementation.");
    }
    let form = match request.form_data().await {
        Ok(form) => form,
        Err(_) => return http::error(400, "storage_file_empty", "Empty file passed to the endpoint."),
    };
    let Some(FormEntry::File(file)) = form.get("file") else {
        return http::error(400, "storage_file_empty", "Empty file passed to the endpoint.");
    };
    let size = range.as_ref().map_or(file.size() as u64, |range| range.total);
    if size > maximum || size == 0 {
        return http::error(
            400,
            "storage_invalid_file_size",
            "The file size is either not valid or exceeds the maximum allowed size. Please check the file or the value of the _APP_STORAGE_LIMIT environment variable.",
        );
    }
    if let Some(range) = &range {
        if range.length != file.size() as u64 {
            return multipart::invalid_range();
        }
    } else if size > SINGLE_UPLOAD_LIMIT {
        return unsupported("This upload requires the multipart implementation.");
    }
    let scanning = env.var("APP_STORAGE_ANTIVIRUS").ok().is_some_and(|value| value.to_string() == "enabled");
    if size <= SINGLE_UPLOAD_LIMIT && scanning && policy["antivirus"].as_bool().unwrap_or(true) {
        return unsupported("The configured antivirus scan has not been ported.");
    }
    if size <= SINGLE_UPLOAD_LIMIT && policy["compression"].as_str().is_some_and(|value| value != "none") {
        return unsupported("File compression has not been ported.");
    }
    let name = file.name();
    if !valid_filename(&name) {
        return invalid_parameter("file");
    }
    if !extension_allowed(&policy, &name) {
        return file_extension_error();
    }
    let folder = form.get_field("folder").unwrap_or_default();
    let Some(folder) = normalize_folder(&folder) else {
        return invalid_parameter("folder");
    };
    let Some(id) = form.get_field("fileId") else {
        return invalid_parameter("fileId");
    };
    let id = if let Some(resume_id) =
        request.headers().get("x-appwrite-id")?.filter(|id| !id.is_empty() && range.is_some())
    {
        if !valid_id(&resume_id) {
            return http::error(
                400,
                "storage_invalid_appwrite_id",
                "The value for x-appwrite-id header is invalid. Please check the value of the x-appwrite-id header is a valid id and not unique().",
            );
        }
        resume_id
    } else {
        match id.as_str() {
            "unique()" => identifiers::unique()?,
            id if valid_id(id) => id.to_owned(),
            _ => return invalid_parameter("fileId"),
        }
    };
    let mut granted_fields = form.get_all("permissions[]").unwrap_or_default();
    if let Some(fields) = form.get_all("permissions") {
        granted_fields.extend(fields);
    }
    for index in 0..=100 {
        if let Some(fields) = form.get_all(&format!("permissions[{index}]")) {
            granted_fields.extend(fields);
        }
    }
    let explicit = !granted_fields.is_empty();
    let granted_fields = granted_fields
        .into_iter()
        .map(|entry| match entry {
            FormEntry::Field(value) => Some(Value::from(value)),
            FormEntry::File(_) => None,
        })
        .collect::<Option<Vec<_>>>();
    let Some(granted_fields) = granted_fields else {
        return invalid_parameter("permissions");
    };
    let file_grants = if explicit {
        match grants(&Value::from(granted_fields), actor, false) {
            Ok(grants) => grants,
            Err(error) => return grant_error(error, actor),
        }
    } else if !actor.user_id().is_empty() {
        ["read", "update", "delete"]
            .into_iter()
            .map(|action| permissions::format(action, &format!("user:{}", actor.user_id())))
            .collect()
    } else {
        Vec::new()
    };
    let bytes = file.bytes().await?;
    let first = range.as_ref().is_none_or(|range| range.number == 1);
    let mime = if first { media_type(&bytes) } else { "" };
    if size <= SINGLE_UPLOAD_LIMIT && policy["stripMetadata"].as_bool() == Some(true) && mime.starts_with("image/") {
        return unsupported("Removing image metadata has not been ported.");
    }
    if first
        && policy["allowedFileExtensions"].as_array().is_some_and(|values| !values.is_empty())
        && !signature_matches(&name, mime)
    {
        return file_extension_error();
    }
    if mime == "image/svg+xml" {
        return unsupported("SVG upload sanitization has not been ported.");
    }
    let signature = if range.is_none() { format!("{:x}", Md5::digest(&bytes)) } else { String::new() };
    let timestamp = time();
    let response = serde_json::to_string(&json!({
        "$id": id, "bucketId": bucket, "$createdAt": timestamp, "$updatedAt": timestamp,
        "$permissions": file_grants, "name": name, "folder": folder, "key": format!("{folder}{name}"),
        "signature": signature, "mimeType": if range.is_some() { "" } else { mime },
        "sizeOriginal": size, "sizeActual": if range.is_some() { 0 } else { size },
        "chunksTotal": range.as_ref().map_or(1, |range| range.count), "chunksUploaded": u8::from(range.is_none()),
        "compression": "none", "encryption": policy["encryption"].as_bool().unwrap_or(true)
    }))?;
    if let Some(range) = range {
        let part = multipart::PartInput { range, mime, response, bytes };
        return multipart::accept(request, env, db, actor, bucket, &settings, &id, part).await;
    }
    let object_key = format!("fullboard/files/{}", identifiers::mutation_token()?);
    let expires = (Date::now().as_millis() + RESERVATION_MS).to_string();
    let permissions = actor.role_permissions("create")?;
    let args = [
        actor.project.as_str(),
        bucket,
        &settings.generation,
        &settings.revision,
        &permissions,
        actor.bypass(),
        &id,
        &object_key,
        &expires,
        actor.user_id(),
        &response,
    ]
    .map(D1Type::Text);
    let reserved = db
        .prepare(format!(
            "INSERT INTO platform_storage_files (project_id, bucket_id, bucket_generation, id, object_key, state,
                                             reserved_until_ms, actor_id, response, upload_owner)
         SELECT ?1, ?2, ?3, ?7, ?8, 'uploading', CAST(?9 AS INTEGER), ?10, ?11, ?10 WHERE EXISTS ({BUCKET_ALLOWED})
         ON CONFLICT (project_id, bucket_id, id) DO NOTHING RETURNING object_key",
        ))
        .bind_refs(args.iter())?
        .first::<String>(Some("object_key"))
        .await?;
    if reserved.is_none() {
        let duplicate = db.prepare(
            "SELECT 1 AS present FROM platform_storage_files WHERE project_id = ?1 AND bucket_id = ?2 AND id = ?3 AND bucket_generation = ?4",
        ).bind_refs([actor.project.as_str(), bucket, &id, &settings.generation].map(D1Type::Text).iter())?
            .first::<u8>(Some("present")).await?;
        return if duplicate == Some(1) {
            http::error(409, "storage_file_already_exists", "A storage file with the requested ID already exists.")
        } else {
            http::error(409, "general_conflict", "Bucket settings changed while preparing the upload.")
        };
    }
    let stored = env
        .bucket("FILES")?
        .put(&object_key, bytes)
        .http_metadata(HttpMetadata { content_type: Some(mime.to_owned()), ..HttpMetadata::default() })
        .execute()
        .await;
    match stored {
        Ok(Some(_)) => {}
        Ok(None) => {
            abandon(db, &actor.project, bucket, &id, &object_key).await?;
            return Err(worker::Error::RustError("R2 did not confirm the upload".to_owned()));
        }
        Err(error) => {
            abandon(db, &actor.project, bucket, &id, &object_key).await?;
            return Err(error);
        }
    }
    let fresh = caller(request, env, Scope::FilesWrite).await?;
    let fresh = match fresh {
        Ok(fresh)
            if fresh.project == actor.project
                && fresh.user_id() == actor.user_id()
                && fresh.key == actor.key
                && fresh.roles == actor.roles =>
        {
            fresh
        }
        Ok(_) => {
            abandon(db, &actor.project, bucket, &id, &object_key).await?;
            return Denial::Unauthorized.response();
        }
        Err(denial) => {
            abandon(db, &actor.project, bucket, &id, &object_key).await?;
            return denial.response();
        }
    };
    let permissions = fresh.role_permissions("create")?;
    let now = Date::now().as_millis().to_string();
    let args = [
        actor.project.as_str(),
        bucket,
        &settings.generation,
        &settings.revision,
        &permissions,
        actor.bypass(),
        &id,
        &object_key,
        &now,
    ]
    .map(D1Type::Text);
    let ready = db
        .prepare(format!(
            "UPDATE platform_storage_files SET state = 'ready'
         WHERE project_id = ?1 AND bucket_id = ?2 AND id = ?7 AND object_key = ?8 AND state = 'uploading'
           AND reserved_until_ms >= CAST(?9 AS INTEGER) AND EXISTS ({BUCKET_ALLOWED}) RETURNING response",
        ))
        .bind_refs(args.iter())?
        .first::<String>(Some("response"))
        .await?;
    let Some(response) = ready else {
        abandon(db, &actor.project, bucket, &id, &object_key).await?;
        return bucket_missing();
    };
    Ok(http::json_response(&serde_json::from_str::<Value>(&response)?)?.with_status(201))
}

async fn abandon(db: &D1Database, project: &str, bucket: &str, id: &str, object: &str) -> Result<()> {
    db.prepare(
        "DELETE FROM platform_storage_files
                WHERE project_id = ?1 AND bucket_id = ?2 AND id = ?3 AND object_key = ?4 AND state = 'uploading'",
    )
    .bind_refs([project, bucket, id, object].map(D1Type::Text).iter())?
    .run()
    .await?;
    Ok(())
}

fn normalize_folder(value: &str) -> Option<String> {
    if value.is_empty() {
        return Some(String::new());
    }
    let folder = value.strip_suffix('/').unwrap_or(value);
    if folder.len() >= 2048
        || folder.bytes().any(|byte| byte < 32 || byte == 127)
        || folder.split('/').any(|segment| matches!(segment, "" | "." | ".."))
    {
        return None;
    }
    Some(format!("{folder}/"))
}

fn media_type(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return "image/png";
    }
    if bytes.starts_with(b"\xff\xd8\xff") {
        return "image/jpeg";
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return "image/gif";
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        return "image/webp";
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE") {
        return "audio/x-wav";
    }
    if bytes.starts_with(b"%PDF-") {
        return "application/pdf";
    }
    if bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06") {
        return "application/zip";
    }
    if bytes.starts_with(b"\x1f\x8b") {
        return "application/gzip";
    }
    if bytes.starts_with(b"OggS") {
        return "audio/ogg";
    }
    if bytes.starts_with(b"ID3") {
        return "audio/mpeg";
    }
    if bytes.get(4..8) == Some(b"ftyp") {
        return match bytes.get(8..12) {
            Some(b"avif" | b"avis") => "image/avif",
            Some(b"heic" | b"heix") => "image/heic",
            _ => "video/mp4",
        };
    }
    if let Ok(text) = std::str::from_utf8(bytes)
        && !bytes.contains(&0)
    {
        let prefix =
            text.get(..text.floor_char_boundary(text.len().min(2048))).unwrap_or_default().to_ascii_lowercase();
        if prefix.contains("<svg") {
            return "image/svg+xml";
        }
        if serde_json::from_str::<Value>(text).is_ok() {
            return "application/json";
        }
        return "text/plain";
    }
    "application/octet-stream"
}

fn signature_matches(name: &str, mime: &str) -> bool {
    let info = name.rsplit_once('.').map(|(_, extension)| extension.to_ascii_lowercase()).unwrap_or_default();
    match info.as_str() {
        "png" => mime == "image/png",
        "jpg" | "jpeg" => mime == "image/jpeg",
        "gif" => mime == "image/gif",
        "webp" => mime == "image/webp",
        "pdf" => mime == "application/pdf",
        "svg" => mime == "image/svg+xml",
        "zip" => mime == "application/zip",
        "mp4" => mime == "video/mp4",
        _ => true,
    }
}
