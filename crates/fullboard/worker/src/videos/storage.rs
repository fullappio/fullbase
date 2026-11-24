use serde::Deserialize;
use serde_json::Value;
use worker::{
    Env, Range, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::model::Actor;
use crate::http;

const RANGE_WINDOW: u64 = 20_000_000;

#[derive(Deserialize)]
struct BucketRow {
    response: String,
    generation: String,
}

#[derive(Deserialize)]
struct FileRow {
    response: String,
    object_key: String,
}

pub(super) struct SourceFile {
    pub bucket_id: String,
    pub file_id: String,
    pub name: String,
    pub mime_type: String,
    pub size: u64,
    pub object_key: String,
    pub maximum_file_size: u64,
}

pub(super) enum FileError {
    BucketMissing,
    Unauthorized,
    FileMissing,
    TooLarge,
}

impl FileError {
    pub(super) fn response(self) -> Result<Response> {
        match self {
            Self::BucketMissing => {
                http::error(404, "storage_bucket_not_found", "Storage bucket with the requested ID could not be found.")
            }
            Self::Unauthorized => http::error(
                401,
                "user_unauthorized",
                "The current user is not authorized to perform the requested action.",
            ),
            Self::FileMissing => http::error(404, "storage_file_not_found", "The requested file could not be found."),
            Self::TooLarge => http::error(
                400,
                "storage_invalid_file_size",
                "The file size is either not valid or exceeds the maximum allowed size. \
                 Please check the file or the value of the _APP_STORAGE_LIMIT environment variable.",
            ),
        }
    }
}

/// Reads the bucket and file a video or caption is created from.
///
/// Mirrors `Videos\Base::assertFileAccess()`: a bucket without `fileSecurity`
/// authorizes on its own ACL, while a file-secured bucket authorizes against
/// the file document. The source byte size is checked against the bucket limit
/// here because videos never download the file first.
pub(super) async fn source_file(
    db: &D1Database,
    actor: &Actor,
    bucket_id: &str,
    file_id: &str,
) -> Result<std::result::Result<SourceFile, FileError>> {
    let Some(bucket) = db
        .prepare("SELECT response, generation FROM platform_storage_buckets WHERE project_id = ?1 AND id = ?2")
        .bind_refs([D1Type::Text(&actor.project), D1Type::Text(bucket_id)].iter())?
        .first::<BucketRow>(None)
        .await?
    else {
        return Ok(Err(FileError::BucketMissing));
    };
    let bucket_response: Value = serde_json::from_str(&bucket.response)?;
    let enabled = bucket_response["enabled"].as_bool().unwrap_or(true);
    if !enabled && !actor.is_key() {
        return Ok(Err(FileError::BucketMissing));
    }

    let Some(file) = db
        .prepare(
            "SELECT response, object_key FROM platform_storage_files
             WHERE project_id = ?1 AND bucket_id = ?2 AND bucket_generation = ?3 AND id = ?4 AND state = 'ready'",
        )
        .bind_refs(
            [
                D1Type::Text(&actor.project),
                D1Type::Text(bucket_id),
                D1Type::Text(&bucket.generation),
                D1Type::Text(file_id),
            ]
            .iter(),
        )?
        .first::<FileRow>(None)
        .await?
    else {
        return Ok(Err(FileError::FileMissing));
    };
    let file_response: Value = serde_json::from_str(&file.response)?;

    let file_security = bucket_response["fileSecurity"].as_bool().unwrap_or(false);
    let bucket_read = actor.is_key() || actor.permits(&bucket_response, "read");
    if !file_security && !bucket_read {
        return Ok(Err(FileError::Unauthorized));
    }
    if file_security && !bucket_read && !actor.permits(&file_response, "read") {
        return Ok(Err(FileError::FileMissing));
    }

    Ok(Ok(SourceFile {
        bucket_id: bucket_response["bucketId"].as_str().unwrap_or(bucket_id).to_owned(),
        file_id: file_id.to_owned(),
        name: file_response["name"].as_str().unwrap_or_default().to_owned(),
        mime_type: file_response["mimeType"].as_str().unwrap_or_default().to_owned(),
        size: file_response["sizeOriginal"].as_u64().unwrap_or(0),
        object_key: file.object_key,
        maximum_file_size: bucket_response["maximumFileSize"].as_u64().unwrap_or(0),
    }))
}

/// Resolves an artifact row path into a key inside the FILES bucket.
///
/// Artifacts always live under `videos/{projectId}/`. A path that already
/// names another project is rejected rather than rewritten, so a row copied
/// between projects cannot read the other project's bytes.
pub(super) fn artifact_key(project: &str, path: &str) -> Option<String> {
    let path = path.trim().trim_start_matches('/');
    if path.is_empty()
        || path.split('/').any(|segment| segment.is_empty() || matches!(segment, "." | ".."))
        || path.bytes().any(|byte| byte < 32 || byte == 127)
    {
        return None;
    }
    if let Some(rest) = path.strip_prefix("videos/") {
        return rest.starts_with(&format!("{project}/")).then(|| path.to_owned());
    }
    Some(format!("videos/{project}/{path}"))
}

pub(super) fn join_path(path: &str, file_name: &str) -> String {
    format!("{}/{}", path.trim_end_matches('/'), file_name.trim_start_matches('/'))
}

pub(super) fn image_content_type(path: &str) -> &'static str {
    match path.rsplit_once('.').map(|(_, extension)| extension.to_ascii_lowercase()).as_deref() {
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("heic") => "image/heic",
        Some("avif") => "image/avif",
        _ => "image/jpeg",
    }
}

pub(super) fn image_type(output: &str) -> Option<&'static str> {
    match output {
        "jpg" | "jpeg" => Some("image/jpeg"),
        "png" => Some("image/png"),
        "webp" => Some("image/webp"),
        "heic" => Some("image/heic"),
        "avif" => Some("image/avif"),
        "gif" => Some("image/gif"),
        _ => None,
    }
}

enum ByteRange {
    Full,
    Partial((u64, u64)),
    Unsatisfiable,
}

fn byte_range(request: &Request, size: u64) -> Result<ByteRange> {
    let Some(header) = request.headers().get("range")?.filter(|value| !value.is_empty()) else {
        return Ok(ByteRange::Full);
    };
    Ok(parse_range(&header, size))
}

fn parse_range(header: &str, size: u64) -> ByteRange {
    let Some(spec) = header.strip_prefix("bytes=") else { return ByteRange::Unsatisfiable };
    if spec.contains(',') || size == 0 {
        return ByteRange::Unsatisfiable;
    }
    let Some((start, end)) = spec.split_once('-') else { return ByteRange::Unsatisfiable };
    if start.is_empty() {
        let Ok(suffix) = end.parse::<u64>() else { return ByteRange::Unsatisfiable };
        if suffix == 0 {
            return ByteRange::Unsatisfiable;
        }
        let start = size.saturating_sub(suffix);
        return ByteRange::Partial((start, size - 1));
    }
    let Ok(start) = start.parse::<u64>() else { return ByteRange::Unsatisfiable };
    if start >= size {
        return ByteRange::Unsatisfiable;
    }
    let end = if end.is_empty() {
        (start + RANGE_WINDOW - 1).min(size - 1)
    } else {
        let Ok(end) = end.parse::<u64>() else { return ByteRange::Unsatisfiable };
        if end < start {
            return ByteRange::Unsatisfiable;
        }
        end.min(size - 1)
    };
    let end = end.min(start + RANGE_WINDOW - 1);
    ByteRange::Partial((start, end))
}

/// Serves an imported R2 artifact, including a single byte range.
pub(super) async fn send_artifact(
    request: &Request,
    env: &Env,
    key: &str,
    content_type: &str,
    cache_control: &str,
) -> Result<Option<Response>> {
    let r2 = env.bucket("FILES")?;
    let Some(object) = r2.get(key.to_owned()).execute().await? else {
        return Ok(None);
    };
    let size = object.size();
    let range = match byte_range(request, size)? {
        ByteRange::Unsatisfiable => return Ok(Some(invalid_range(size)?)),
        range => range,
    };
    let bytes = match range {
        ByteRange::Partial((start, end)) => {
            let Some(object) = r2
                .get(key.to_owned())
                .range(Range::OffsetWithLength { offset: start, length: end - start + 1 })
                .execute()
                .await?
            else {
                return Ok(None);
            };
            match object.body() {
                Some(body) => body.bytes().await?,
                None => return Ok(None),
            }
        }
        _ => match object.body() {
            Some(body) => body.bytes().await?,
            None => return Ok(None),
        },
    };
    Ok(Some(artifact_response(bytes, size, range, content_type, cache_control)?))
}

pub(super) fn send_bytes(
    request: &Request,
    bytes: Vec<u8>,
    content_type: &str,
    cache_control: &str,
) -> Result<Response> {
    let size = bytes.len() as u64;
    let range = match byte_range(request, size)? {
        ByteRange::Unsatisfiable => return invalid_range(size),
        range => range,
    };
    let body = match range {
        ByteRange::Partial((start, end)) => {
            bytes.get(start as usize..=end as usize).map(<[u8]>::to_vec).unwrap_or_default()
        }
        _ => bytes,
    };
    artifact_response(body, size, range, content_type, cache_control)
}

fn artifact_response(
    bytes: Vec<u8>,
    size: u64,
    range: ByteRange,
    content_type: &str,
    cache_control: &str,
) -> Result<Response> {
    let status = if matches!(range, ByteRange::Partial(_)) { 206 } else { 200 };
    let mut response = Response::from_bytes(bytes)?.with_status(status);
    let headers = response.headers_mut();
    headers.set("Content-Type", content_type)?;
    headers.set("Cache-Control", cache_control)?;
    headers.set("Accept-Ranges", "bytes")?;
    match range {
        ByteRange::Partial((start, end)) => {
            headers.set("Content-Range", &format!("bytes {start}-{end}/{size}"))?;
            headers.set("Content-Length", &(end - start + 1).to_string())?;
        }
        _ => {
            headers.set("Content-Length", &size.to_string())?;
        }
    }
    Ok(response)
}

fn invalid_range(size: u64) -> Result<Response> {
    let mut response = http::error(
        416,
        "storage_invalid_range",
        "The requested range is not satisfiable. Please check the value of the Range header.",
    )?;
    response.headers_mut().set("Content-Range", &format!("bytes */{size}"))?;
    Ok(response)
}
