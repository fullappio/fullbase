use std::collections::{HashMap, HashSet};

use md5::{Digest, Md5};
use serde_json::{Value, json};
use worker::{
    Date, Env, FormEntry, HttpMetadata, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::super::caller;
use super::compression;
use super::encryption;
use super::multipart;
use super::{
    Actor, BucketSettings, bucket_missing, encryption_key_missing, extension_allowed, file_extension_error,
    grant_error, grants, invalid_parameter, time, unsupported, valid_filename,
};
use crate::{
    access::{Denial, Scope},
    databases::valid_id,
    http, identifiers, permissions,
    upload_range::ChunkRange,
};

pub(super) const RESERVATION_MS: u64 = 15 * 60 * 1000;
pub(super) const SINGLE_UPLOAD_LIMIT: u64 = 20_000_000;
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
    let mut size = range.as_ref().map_or(file.size() as u64, |range| range.total);
    if size > maximum || size == 0 {
        return invalid_file_size();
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
    let requested = policy["compression"].as_str().unwrap_or(compression::NONE);
    if size <= SINGLE_UPLOAD_LIMIT && !compression::supported(requested) {
        // The reference stores zstd too; this build has no zstd codec.
        let message = format!("File compression `{requested}` has not been ported; use `none` or `gzip`.");
        return unsupported(&message);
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
    let mut bytes = file.bytes().await?;
    let first = range.as_ref().is_none_or(|range| range.number == 1);
    let mime = if first {
        // An `.svg` name routes the bytes through the sanitizer even when the
        // prolog hides the root from content sniffing.
        if name.rsplit_once('.').is_some_and(|(_, extension)| extension.eq_ignore_ascii_case("svg")) {
            "image/svg+xml"
        } else {
            media_type(&bytes)
        }
    } else {
        ""
    };
    if first
        && policy["allowedFileExtensions"].as_array().is_some_and(|values| !values.is_empty())
        && !signature_matches(&name, mime)
    {
        return content_type_error();
    }
    if first && mime == "image/svg+xml" {
        // Each part is stored as it arrives, so an SVG split across parts
        // could only be sanitized after assembly. Refuse it instead of
        // storing bytes that bypass the sanitizer.
        if range.is_some() {
            return unsupported("SVG uploads must be sent in a single request so they can be sanitized.");
        }
        bytes = match sanitize_svg(&bytes) {
            Ok(bytes) => bytes,
            Err(()) => return invalid_file("The SVG file is not valid XML or contains unsafe content."),
        };
        size = bytes.len() as u64;
    } else if first && policy["stripMetadata"].as_bool() == Some(true) && size <= SINGLE_UPLOAD_LIMIT {
        if range.is_some() {
            if mime.starts_with("image/") {
                return unsupported("Images with metadata removal must be sent in a single request.");
            }
        } else {
            match strip_metadata(mime, &bytes) {
                Ok(Some(stripped)) => {
                    bytes = stripped;
                    size = bytes.len() as u64;
                }
                // The reference keeps an image its stripper cannot parse:
                // `Files/Create.php::stripMetadata()` catches the exiftool
                // failure and returns null, so the uploaded bytes are stored
                // as they came (owner decision 4, docs/product-decisions.md).
                Ok(None) | Err(StripError::Invalid) => {}
                Err(StripError::Unsupported) => {
                    return unsupported(
                        "Metadata removal for TIFF, HEIC and AVIF has not been ported; upload with stripMetadata disabled.",
                    );
                }
            }
        }
    }
    if size > maximum || size == 0 {
        return invalid_file_size();
    }
    // The reference creates the file key before storing anything, so a bucket
    // that asks for encryption fails here when the instance has no key,
    // instead of writing plaintext.
    let encrypt = policy["encryption"].as_bool().unwrap_or(true);
    if encrypt && encryption::master_key(env).is_none() {
        return encryption_key_missing(env);
    }
    // Chunks are stored as they arrive, so a file sent in several requests is
    // compressed (or not) once it is assembled, and encrypted then too. A
    // single request is prepared here, after stripping and before it is
    // stored: the signature and `sizeOriginal` describe the plaintext,
    // `sizeActual` the bytes in R2. The reference strips metadata, compresses,
    // then encrypts, and so does this path. Compression is skipped above its
    // 20 MB read buffer; encryption is not.
    let algorithm =
        if range.is_none() && requested == compression::GZIP { compression::GZIP } else { compression::NONE };
    let signature = if range.is_none() { format!("{:x}", Md5::digest(&bytes)) } else { String::new() };
    if algorithm == compression::GZIP {
        bytes = match compression::gzip(&bytes) {
            Ok(bytes) => bytes,
            Err(_) => return http::error(500, "general_server_error", "Failed to compress the uploaded file."),
        };
    }
    let encrypted = encrypt && range.is_none();
    let mut custom = HashMap::new();
    if encrypted {
        let envelope = match encryption::Envelope::create(env).await {
            Ok(envelope) => envelope,
            Err(_) => return http::error(500, "general_server_error", "Failed to encrypt the uploaded file."),
        };
        bytes = match envelope.encrypt(&bytes, 0, true).await {
            Ok(bytes) => bytes,
            Err(_) => return http::error(500, "general_server_error", "Failed to encrypt the uploaded file."),
        };
        custom = envelope.fields();
    }
    let size_actual = bytes.len() as u64;
    let timestamp = time();
    let response = serde_json::to_string(&json!({
        "$id": id, "bucketId": bucket, "$createdAt": timestamp, "$updatedAt": timestamp,
        "$permissions": file_grants, "name": name, "folder": folder, "key": format!("{folder}{name}"),
        "signature": signature, "mimeType": if range.is_some() { "" } else { mime },
        "sizeOriginal": size, "sizeActual": if range.is_some() { 0 } else { size_actual },
        "chunksTotal": range.as_ref().map_or(1, |range| range.count), "chunksUploaded": u8::from(range.is_none()),
        "compression": algorithm, "encryption": encrypted
    }))?;
    if let Some(range) = range {
        let part = multipart::PartInput { range, mime, response, bytes, encrypt };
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
    let store = env.bucket("FILES")?;
    let mut put = store
        .put(&object_key, bytes)
        .http_metadata(HttpMetadata { content_type: Some(mime.to_owned()), ..HttpMetadata::default() });
    if !custom.is_empty() {
        put = put.custom_metadata(custom);
    }
    let stored = put.execute().await;
    match stored {
        Ok(Some(_)) => {}
        Ok(None) => {
            abandon(env, db, &actor.project, bucket, &id, &object_key).await?;
            return Err(worker::Error::RustError("R2 did not confirm the upload".to_owned()));
        }
        Err(error) => {
            abandon(env, db, &actor.project, bucket, &id, &object_key).await?;
            return Err(error);
        }
    }
    let fresh = match caller(request, env, Scope::FilesWrite).await {
        Ok(fresh) => fresh,
        Err(error) => {
            abandon(env, db, &actor.project, bucket, &id, &object_key).await?;
            return Err(error);
        }
    };
    let fresh = match fresh {
        Ok(fresh)
            if fresh.project == actor.project
                && fresh.user_id() == actor.user_id()
                && fresh.key == actor.key
                && fresh.admin == actor.admin
                && fresh.roles == actor.roles =>
        {
            fresh
        }
        Ok(_) => {
            abandon(env, db, &actor.project, bucket, &id, &object_key).await?;
            return Denial::Unauthorized.response();
        }
        Err(denial) => {
            abandon(env, db, &actor.project, bucket, &id, &object_key).await?;
            return denial.response();
        }
    };
    let permissions = match fresh.role_permissions("create") {
        Ok(permissions) => permissions,
        Err(error) => {
            abandon(env, db, &actor.project, bucket, &id, &object_key).await?;
            return Err(error);
        }
    };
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
    let ready = match db
        .prepare(format!(
            "UPDATE platform_storage_files SET state = 'ready'
         WHERE project_id = ?1 AND bucket_id = ?2 AND id = ?7 AND object_key = ?8 AND state = 'uploading'
           AND reserved_until_ms >= CAST(?9 AS INTEGER) AND EXISTS ({BUCKET_ALLOWED}) RETURNING response",
        ))
        .bind_refs(args.iter())
    {
        Ok(statement) => statement.first::<String>(Some("response")).await,
        Err(error) => Err(error),
    };
    let response = match ready {
        Ok(Some(response)) => response,
        Ok(None) => {
            abandon(env, db, &actor.project, bucket, &id, &object_key).await?;
            return bucket_missing();
        }
        Err(error) => {
            // A transient D1 failure here happens after the R2 put; compensate
            // before returning the original error.
            if let Err(cleanup) = abandon(env, db, &actor.project, bucket, &id, &object_key).await {
                worker::console_error!("Failed to compensate an upload after a D1 error: {cleanup}");
            }
            return Err(error);
        }
    };
    Ok(http::json_response(&serde_json::from_str::<Value>(&response)?)?.with_status(201))
}

async fn abandon(env: &Env, db: &D1Database, project: &str, bucket: &str, id: &str, object: &str) -> Result<()> {
    // Removing the reservation fires the storage cleanup trigger, which
    // records the object for the collector. Record it explicitly as well so
    // the compensation does not depend on trigger behavior, then delete the
    // object (or let the collector retry if this delete is transient).
    let removed = db
        .prepare(
            "DELETE FROM platform_storage_files
                WHERE project_id = ?1 AND bucket_id = ?2 AND id = ?3 AND object_key = ?4 AND state = 'uploading'
                RETURNING object_key",
        )
        .bind_refs([project, bucket, id, object].map(D1Type::Text).iter())?
        .first::<String>(Some("object_key"))
        .await?;
    if removed.is_none() {
        // Another request completed (or already cleaned) this reservation.
        // Its object is now referenced by a ready row and must not be deleted.
        return Ok(());
    }
    let remove_after = (Date::now().as_millis() + 300_000).to_string();
    let recorded = db
        .prepare(
            "INSERT INTO platform_storage_gc (object_key, remove_after_ms) VALUES (?1, CAST(?2 AS INTEGER))
             ON CONFLICT (object_key) DO UPDATE SET remove_after_ms = max(remove_after_ms, excluded.remove_after_ms)",
        )
        .bind_refs([object, &remove_after].map(D1Type::Text).iter())?
        .run()
        .await;
    if let Err(error) = recorded {
        worker::console_error!("Failed to record an abandoned upload for garbage collection: {error}");
    }
    if let Err(error) = env.bucket("FILES")?.delete(object).await {
        worker::console_error!("Failed to delete an abandoned upload object: {error}");
    }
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
    if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
        return "image/tiff";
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
        // Scan the whole document: a long XML prolog or comment must not hide
        // a script-bearing root from the sanitizer.
        if text.contains("<svg") {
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
        "tif" | "tiff" => mime == "image/tiff",
        "zip" => mime == "application/zip",
        "mp4" => mime == "video/mp4",
        _ => true,
    }
}

fn invalid_file(message: &str) -> Result<Response> {
    http::error(400, "storage_invalid_file", message)
}

fn invalid_file_size() -> Result<Response> {
    // The reference action raises STORAGE_INVALID_FILE_SIZE with this exact
    // message when the declared size is zero or exceeds the bucket limit.
    http::error(400, "storage_invalid_file_size", "File size not allowed")
}

fn content_type_error() -> Result<Response> {
    http::error(400, "storage_file_type_unsupported", "File content type not allowed")
}

enum StripError {
    Invalid,
    Unsupported,
}

/// Removes the metadata a bucket policy asks to drop.
///
/// The containers are rewritten instead of re-encoding the pixels: JPEG
/// marker segments, PNG chunks, WebP chunks and GIF extensions are filtered,
/// so the image data, its MIME type and its color profile stay untouched.
/// `Ok(None)` means the format carries no metadata this code can remove
/// safely, so the uploaded bytes are kept as they are. Formats whose Exif is
/// embedded in a HEIF/TIFF structure are rejected instead of silently kept.
fn strip_metadata(mime: &str, bytes: &[u8]) -> std::result::Result<Option<Vec<u8>>, StripError> {
    match mime {
        "image/jpeg" => strip_jpeg(bytes).map_err(|()| StripError::Invalid),
        "image/png" => strip_png(bytes).map_err(|()| StripError::Invalid),
        "image/gif" => strip_gif(bytes).map_err(|()| StripError::Invalid),
        "image/webp" => strip_webp(bytes).map_err(|()| StripError::Invalid),
        // AVIF and HEIC keep their Exif item inside the ISO BMFF item graph,
        // and TIFF stores it in IFD tags. Removing either without a matching
        // parser would corrupt the container, so the policy fails closed.
        "image/tiff" | "image/avif" | "image/heic" => Err(StripError::Unsupported),
        _ => Ok(None),
    }
}

/// One JPEG marker segment before the scan: its marker and the byte range of
/// the whole segment, marker included.
struct JpegSegment {
    marker: u8,
    start: usize,
    end: usize,
}

impl JpegSegment {
    fn payload<'a>(&self, bytes: &'a [u8]) -> &'a [u8] {
        bytes.get(self.start + 4..self.end).unwrap_or_default()
    }
}

/// Rewrites a JPEG the way the reference's ExifTool service does
/// (`-all= -tagsfromfile @ -icc_profile -orientation`), checked byte for byte
/// against `ghcr.io/appwrite/exiftool:0.1.1`:
///
/// - every APPn segment and comment goes, JFIF included, except the Adobe
///   APP14 segment, which carries the color transform;
/// - the first Exif APP1 is rewritten in place as a big-endian IFD0 holding
///   only the orientation (any value 1 to 8, 1 included) and the mandatory
///   `YCbCrPositioning` = 1; without an orientation no Exif is left;
/// - a valid ICC profile is written back, at its first APP marker from the
///   Exif position on, or right after the rewritten Exif.
fn strip_jpeg(bytes: &[u8]) -> std::result::Result<Option<Vec<u8>>, ()> {
    const SOI: [u8; 2] = [0xFF, 0xD8];
    const EOI: [u8; 2] = [0xFF, 0xD9];
    if !bytes.starts_with(&SOI) {
        return Err(());
    }
    let mut segments = Vec::new();
    let mut offset = 2;
    let scan = loop {
        if offset >= bytes.len() || bytes[offset] != 0xFF {
            return Err(());
        }
        let start = offset;
        while bytes.get(offset) == Some(&0xFF) {
            offset += 1;
        }
        let Some(&marker) = bytes.get(offset) else { return Err(()) };
        offset += 1;
        // A second SOI, a stuffed zero or an EOI before any scan is not an image.
        if marker == 0x00 || marker == 0xD8 || marker == 0xD9 {
            return Err(());
        }
        if (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            segments.push(JpegSegment { marker, start, end: offset });
            continue;
        }
        let Some(length) = bytes.get(offset..offset + 2) else { return Err(()) };
        let length = usize::from(u16::from_be_bytes([length[0], length[1]]));
        if length < 2 {
            return Err(());
        }
        let Some(segment_end) = offset.checked_add(length) else { return Err(()) };
        if segment_end > bytes.len() {
            return Err(());
        }
        if marker == 0xDA {
            if !bytes[segment_end..].windows(2).any(|window| window == EOI) {
                return Err(());
            }
            break start;
        }
        // Normalize the fill bytes: the segment is copied from its marker.
        segments.push(JpegSegment { marker, start: offset - 2, end: segment_end });
        offset = segment_end;
    };
    let exif_index =
        segments.iter().position(|segment| segment.marker == 0xE1 && segment.payload(bytes).starts_with(b"Exif\0\0"));
    let orientation = exif_index.and_then(|index| exif_orientation(&segments[index].payload(bytes)[6..]));
    let icc = jpeg_icc_profile(bytes, &segments);
    let mut icc_written = icc.is_none();
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&SOI);
    for (index, segment) in segments.iter().enumerate() {
        let app = (0xE0..=0xEF).contains(&segment.marker);
        if Some(index) == exif_index
            && let Some(orientation) = orientation
        {
            let mut payload = b"Exif\0\0".to_vec();
            payload.extend_from_slice(&exiftool_ifd0(orientation, false));
            write_jpeg_segment(&mut out, 0xE1, &payload);
        }
        if !icc_written && app && !matches!(segment.marker, 0xE0 | 0xEE) && exif_index.is_none_or(|exif| index >= exif)
        {
            icc.iter().flatten().for_each(|chunk| write_jpeg_segment(&mut out, 0xE2, chunk));
            icc_written = true;
        }
        let adobe = segment.marker == 0xEE && segment.payload(bytes).starts_with(b"Adobe");
        if adobe || !(app || segment.marker == 0xFE) {
            out.extend_from_slice(&bytes[segment.start..segment.end]);
        }
    }
    if !icc_written {
        icc.iter().flatten().for_each(|chunk| write_jpeg_segment(&mut out, 0xE2, chunk));
    }
    out.extend_from_slice(&bytes[scan..]);
    if out == bytes { Ok(None) } else { Ok(Some(out)) }
}

/// The APP2 `ICC_PROFILE` payloads in sequence order, when they reassemble into
/// a profile ExifTool accepts; ExifTool drops any other.
fn jpeg_icc_profile(bytes: &[u8], segments: &[JpegSegment]) -> Option<Vec<Vec<u8>>> {
    let mut chunks = segments
        .iter()
        .filter(|segment| segment.marker == 0xE2)
        .map(|segment| segment.payload(bytes))
        .filter(|payload| payload.starts_with(b"ICC_PROFILE\0") && payload.len() >= 14)
        .collect::<Vec<_>>();
    chunks.sort_by_key(|payload| payload[12]);
    let profile = chunks.iter().flat_map(|payload| payload[14..].iter().copied()).collect::<Vec<_>>();
    valid_icc_profile(&profile).then(|| chunks.iter().map(|payload| payload.to_vec()).collect())
}

/// ExifTool's `ValidateICC`: a known profile class, and a color space and a
/// connection space it recognizes.
fn valid_icc_profile(profile: &[u8]) -> bool {
    const CLASSES: [&[u8; 4]; 8] = [b"scnr", b"mntr", b"prtr", b"link", b"spac", b"abst", b"nmcl", b"nkpf"];
    const SPACES: [&[u8; 4]; 12] = [
        b"XYZ ",
        b"Lab ",
        b"Luv ",
        b"YCbr",
        b"Yxy ",
        b"RGB ",
        b"GRAY",
        b"HSV ",
        b"HLS ",
        b"CMYK",
        b"CMY ",
        b"\0\0\0\0",
    ];
    let space = |value: &[u8]| {
        SPACES.iter().any(|known| value == known.as_slice())
            || value.starts_with(b"nc")
            || (value.ends_with(b"CLR") && matches!(value[0], b'2'..=b'9' | b'A'..=b'F'))
    };
    profile.len() >= 24
        && CLASSES.iter().any(|class| &profile[12..16] == class.as_slice())
        && space(&profile[16..20])
        && space(&profile[20..24])
}

fn write_jpeg_segment(out: &mut Vec<u8>, marker: u8, payload: &[u8]) {
    out.extend_from_slice(&[0xFF, marker]);
    out.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(payload);
}

fn strip_png(bytes: &[u8]) -> std::result::Result<Option<Vec<u8>>, ()> {
    const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
    if !bytes.starts_with(SIGNATURE) {
        return Err(());
    }
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(SIGNATURE);
    let mut offset = SIGNATURE.len();
    let mut first = true;
    let mut saw_image = false;
    let mut saw_end = false;
    let mut ended = false;
    let mut changed = false;
    let mut orientation_written = false;
    while offset < bytes.len() {
        if ended || offset + 12 > bytes.len() {
            return Err(());
        }
        let Some(length) = read_u32(bytes, offset, false) else { return Err(()) };
        let length = length as usize;
        let Some(kind) = bytes.get(offset + 4..offset + 8) else { return Err(()) };
        if !kind.iter().all(u8::is_ascii_alphabetic) {
            return Err(());
        }
        let Some(data_start) = offset.checked_add(8) else { return Err(()) };
        let Some(data_end) = data_start.checked_add(length) else { return Err(()) };
        let Some(crc_end) = data_end.checked_add(4) else { return Err(()) };
        if crc_end > bytes.len() {
            return Err(());
        }
        let Some(stored) = read_u32(bytes, data_end, false) else { return Err(()) };
        let mut crc = crc32fast::Hasher::new();
        crc.update(kind);
        crc.update(&bytes[data_start..data_end]);
        if crc.finalize() != stored {
            return Err(());
        }
        if first && (kind != b"IHDR" || length != 13) {
            return Err(());
        }
        first = false;
        let data = &bytes[data_start..data_end];
        match kind {
            b"IHDR" => {
                let Some(width) = read_u32(data, 0, false) else { return Err(()) };
                let Some(height) = read_u32(data, 4, false) else { return Err(()) };
                if width == 0 || height == 0 {
                    return Err(());
                }
                write_png_chunk(&mut out, kind, data);
            }
            b"IDAT" => {
                saw_image = true;
                write_png_chunk(&mut out, kind, data);
            }
            b"IEND" => {
                if length != 0 {
                    return Err(());
                }
                saw_end = true;
                ended = true;
                write_png_chunk(&mut out, kind, data);
            }
            b"eXIf" => {
                changed = true;
                if !orientation_written
                    && let Some(orientation) = exif_orientation(data).filter(|orientation| *orientation != 1)
                {
                    write_png_chunk(&mut out, b"eXIf", &minimal_exif(orientation));
                    orientation_written = true;
                }
            }
            b"tEXt" | b"zTXt" | b"iTXt" | b"tIME" => {
                changed = true;
            }
            _ => write_png_chunk(&mut out, kind, data),
        }
        offset = crc_end;
    }
    if !saw_image || !saw_end || offset != bytes.len() {
        return Err(());
    }
    if changed { Ok(Some(out)) } else { Ok(None) }
}

fn write_png_chunk(out: &mut Vec<u8>, kind: &[u8], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc = crc32fast::Hasher::new();
    crc.update(kind);
    crc.update(data);
    out.extend_from_slice(&crc.finalize().to_be_bytes());
}

fn strip_gif(bytes: &[u8]) -> std::result::Result<Option<Vec<u8>>, ()> {
    if !(bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) || bytes.len() < 13 {
        return Err(());
    }
    let packed = bytes[10];
    let mut offset = 13usize;
    if packed & 0x80 != 0 {
        offset = offset.checked_add(3usize << ((packed & 0x07) + 1)).ok_or(())?;
    }
    if offset > bytes.len() {
        return Err(());
    }
    let mut out = bytes[..offset].to_vec();
    let mut images = 0usize;
    let mut changed = false;
    loop {
        let Some(&block) = bytes.get(offset) else { return Err(()) };
        match block {
            0x3B => {
                out.push(block);
                offset += 1;
                break;
            }
            0x2C => {
                images += 1;
                let start = offset;
                let Some(&flags) = bytes.get(offset + 9) else { return Err(()) };
                offset = offset.checked_add(10).ok_or(())?;
                if flags & 0x80 != 0 {
                    offset = offset.checked_add(3usize << ((flags & 0x07) + 1)).ok_or(())?;
                }
                if bytes.get(offset).is_none() {
                    return Err(());
                }
                // The LZW minimum code size is followed by data sub-blocks.
                offset += 1;
                let end = skip_gif_sub_blocks(bytes, offset).ok_or(())?;
                out.extend_from_slice(&bytes[start..end]);
                offset = end;
            }
            0x21 => {
                let Some(&label) = bytes.get(offset + 1) else { return Err(()) };
                let end = skip_gif_sub_blocks(bytes, offset + 2).ok_or(())?;
                let xmp = label == 0xFF
                    && bytes.get(offset + 3) == Some(&11)
                    && bytes.get(offset + 4..offset + 15) == Some(b"XMP DataXMP");
                if label == 0xFE || xmp {
                    changed = true;
                } else {
                    out.extend_from_slice(&bytes[offset..end]);
                }
                offset = end;
            }
            _ => return Err(()),
        }
    }
    if images == 0
        || offset > bytes.len()
        || bytes[offset..].iter().any(|byte| *byte != 0 && !byte.is_ascii_whitespace())
    {
        return Err(());
    }
    if changed { Ok(Some(out)) } else { Ok(None) }
}

/// Returns the index just past the zero-length sub-block terminator.
fn skip_gif_sub_blocks(bytes: &[u8], mut offset: usize) -> Option<usize> {
    loop {
        let length = usize::from(*bytes.get(offset)?);
        offset = offset.checked_add(1)?;
        if length == 0 {
            return Some(offset);
        }
        offset = offset.checked_add(length)?;
        if offset > bytes.len() {
            return None;
        }
    }
}

/// Rewrites a WebP the way the reference's ExifTool service does (see
/// `strip_jpeg`): XMP goes; the first EXIF chunk is rewritten in place with
/// only the orientation and `YCbCrPositioning`, or dropped without an
/// orientation; the VP8X header gains the EXIF bit (and is created, with the
/// frame's canvas, for a simple file) and loses the XMP bit.
fn strip_webp(bytes: &[u8]) -> std::result::Result<Option<Vec<u8>>, ()> {
    if bytes.len() < 12 || bytes.get(..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WEBP") {
        return Err(());
    }
    let Some(declared) = read_u32(bytes, 4, true) else { return Err(()) };
    if (declared as usize).checked_add(8) != Some(bytes.len()) {
        return Err(());
    }
    // (kind, data range, chunk end including the padding byte)
    let mut chunks = Vec::new();
    let mut offset = 12;
    while offset < bytes.len() {
        if offset + 8 > bytes.len() {
            return Err(());
        }
        let Some(length) = read_u32(bytes, offset + 4, true) else { return Err(()) };
        let length = length as usize;
        let data_start = offset + 8;
        let Some(data_end) = data_start.checked_add(length) else { return Err(()) };
        let Some(padded_end) = data_end.checked_add(length & 1) else { return Err(()) };
        if padded_end > bytes.len() {
            return Err(());
        }
        chunks.push((&bytes[offset..offset + 4], data_start..data_end, offset..padded_end));
        offset = padded_end;
    }
    let orientation = chunks.iter().find(|(kind, ..)| *kind == b"EXIF").and_then(|(_, data, _)| {
        let tiff = &bytes[data.clone()];
        exif_orientation(tiff.strip_prefix(b"Exif\0\0").unwrap_or(tiff))
    });
    let mut out = Vec::with_capacity(bytes.len() + 64);
    out.extend_from_slice(b"RIFF\0\0\0\0WEBP");
    let has_header = chunks.first().is_some_and(|(kind, ..)| *kind == b"VP8X");
    if !has_header && orientation.is_some() {
        let Some((width, height)) = webp_canvas(bytes, &chunks) else { return Err(()) };
        let mut header = vec![0x08, 0, 0, 0];
        header.extend_from_slice(&(width - 1).to_le_bytes()[..3]);
        header.extend_from_slice(&(height - 1).to_le_bytes()[..3]);
        write_webp_chunk(&mut out, b"VP8X", &header);
    }
    let mut exif_written = false;
    for (kind, data, chunk) in &chunks {
        match *kind {
            b"XMP " => {}
            b"EXIF" => {
                if let Some(orientation) = orientation.filter(|_| !exif_written) {
                    write_webp_chunk(&mut out, b"EXIF", &exiftool_ifd0(orientation, true));
                    exif_written = true;
                }
            }
            b"VP8X" => {
                let mut header = bytes[data.clone()].to_vec();
                let Some(flags) = header.first_mut() else { return Err(()) };
                *flags &= !0x0C;
                if orientation.is_some() {
                    *flags |= 0x08;
                }
                write_webp_chunk(&mut out, b"VP8X", &header);
            }
            _ => out.extend_from_slice(&bytes[chunk.clone()]),
        }
    }
    let riff = (out.len() - 8) as u32;
    out[4..8].copy_from_slice(&riff.to_le_bytes());
    if out == bytes { Ok(None) } else { Ok(Some(out)) }
}

/// The canvas of a simple (VP8 or VP8L) WebP, from its first frame header.
fn webp_canvas(bytes: &[u8], chunks: &[(&[u8], std::ops::Range<usize>, std::ops::Range<usize>)]) -> Option<(u32, u32)> {
    chunks.iter().find_map(|(kind, data, _)| {
        let data = &bytes[data.clone()];
        match *kind {
            b"VP8 " if data.get(3..6) == Some(&[0x9D, 0x01, 0x2A]) => {
                let width = u32::from(read_u16(data, 6, true)? & 0x3FFF);
                let height = u32::from(read_u16(data, 8, true)? & 0x3FFF);
                (width > 0 && height > 0).then_some((width, height))
            }
            b"VP8L" if data.first() == Some(&0x2F) => {
                let bits = read_u32(data, 1, true)?;
                Some(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1))
            }
            _ => None,
        }
    })
}

fn write_webp_chunk(out: &mut Vec<u8>, kind: &[u8], data: &[u8]) {
    out.extend_from_slice(kind);
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
}

/// The EXIF orientation (1 to 8) of a TIFF structure, when it has one.
fn exif_orientation(tiff: &[u8]) -> Option<u16> {
    let little = match tiff.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    if read_u16(tiff, 2, little)? != 42 {
        return None;
    }
    let directory = read_u32(tiff, 4, little)? as usize;
    let entries = usize::from(read_u16(tiff, directory, little)?);
    if entries > 1024 {
        return None;
    }
    for index in 0..entries {
        let entry = directory.checked_add(2 + index * 12)?;
        let tag = read_u16(tiff, entry, little)?;
        let kind = read_u16(tiff, entry + 2, little)?;
        let count = read_u32(tiff, entry + 4, little)?;
        if tag != 0x0112 || kind != 3 || count == 0 {
            continue;
        }
        let value = if count == 1 {
            read_u16(tiff, entry + 8, little)?
        } else {
            read_u16(tiff, read_u32(tiff, entry + 8, little)? as usize, little)?
        };
        return (1..=8).contains(&value).then_some(value);
    }
    None
}

/// A TIFF structure carrying only the orientation tag.
fn minimal_exif(orientation: u16) -> Vec<u8> {
    let mut exif = Vec::with_capacity(26);
    exif.extend_from_slice(b"MM\x00\x2A\x00\x00\x00\x08");
    exif.extend_from_slice(&1u16.to_be_bytes());
    exif.extend_from_slice(&0x0112u16.to_be_bytes());
    exif.extend_from_slice(&3u16.to_be_bytes());
    exif.extend_from_slice(&1u32.to_be_bytes());
    exif.extend_from_slice(&orientation.to_be_bytes());
    exif.extend_from_slice(&[0, 0]);
    exif.extend_from_slice(&0u32.to_be_bytes());
    exif
}

/// The IFD0 ExifTool writes once every other tag is gone: big-endian, the
/// orientation and the mandatory `YCbCrPositioning` (centered). In a WebP
/// EXIF chunk ExifTool puts the directory behind an `ExifMeta` pad.
fn exiftool_ifd0(orientation: u16, webp: bool) -> Vec<u8> {
    let mut exif = Vec::with_capacity(46);
    exif.extend_from_slice(b"MM\x00\x2A");
    if webp {
        exif.extend_from_slice(&16u32.to_be_bytes());
        exif.extend_from_slice(b"ExifMeta");
    } else {
        exif.extend_from_slice(&8u32.to_be_bytes());
    }
    exif.extend_from_slice(&2u16.to_be_bytes());
    for (tag, value) in [(0x0112u16, orientation), (0x0213, 1)] {
        exif.extend_from_slice(&tag.to_be_bytes());
        exif.extend_from_slice(&3u16.to_be_bytes());
        exif.extend_from_slice(&1u32.to_be_bytes());
        exif.extend_from_slice(&value.to_be_bytes());
        exif.extend_from_slice(&[0, 0]);
    }
    exif.extend_from_slice(&0u32.to_be_bytes());
    exif
}

fn read_u16(bytes: &[u8], offset: usize, little: bool) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let value: [u8; 2] = bytes.get(offset..end)?.try_into().ok()?;
    Some(if little { u16::from_le_bytes(value) } else { u16::from_be_bytes(value) })
}

fn read_u32(bytes: &[u8], offset: usize, little: bool) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let value: [u8; 4] = bytes.get(offset..end)?.try_into().ok()?;
    Some(if little { u32::from_le_bytes(value) } else { u32::from_be_bytes(value) })
}

/// An SVG element may not carry more attributes than this; the cap keeps a
/// hostile document from spending the request budget on attribute parsing.
const SVG_MAX_ATTRIBUTES: usize = 1024;

const SVG_ELEMENTS: &[&str] = &[
    "svg",
    "g",
    "defs",
    "symbol",
    "use",
    "switch",
    "view",
    "path",
    "rect",
    "circle",
    "ellipse",
    "line",
    "polyline",
    "polygon",
    "text",
    "tspan",
    "textPath",
    "title",
    "desc",
    "linearGradient",
    "radialGradient",
    "stop",
    "clipPath",
    "mask",
    "pattern",
    "marker",
    "filter",
    "feBlend",
    "feColorMatrix",
    "feComponentTransfer",
    "feComposite",
    "feConvolveMatrix",
    "feDiffuseLighting",
    "feDisplacementMap",
    "feDistantLight",
    "feDropShadow",
    "feFlood",
    "feFuncA",
    "feFuncB",
    "feFuncG",
    "feFuncR",
    "feGaussianBlur",
    "feMerge",
    "feMergeNode",
    "feMorphology",
    "feOffset",
    "fePointLight",
    "feSpecularLighting",
    "feSpotLight",
    "feTile",
    "feTurbulence",
];

/// Rebuilds an SVG from a whitelist of inert elements and attributes.
///
/// Scripts, event handlers, external references, styles and every element
/// the renderer does not need are dropped with their subtree. The XML subset
/// is parsed strictly: no DTD or entity declarations, balanced tags, quoted
/// attributes, and only the five predefined entities or numeric references.
/// A document that does not fit is rejected instead of passed through.
pub(crate) fn sanitize_svg(bytes: &[u8]) -> std::result::Result<Vec<u8>, ()> {
    let text = std::str::from_utf8(bytes).map_err(|_| ())?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let source = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let limit = text.len().saturating_mul(2).saturating_add(4096);
    let mut stack: Vec<String> = Vec::new();
    let mut skipped = 0usize;
    let mut root = false;
    let mut offset = 0usize;
    while offset < source.len() {
        if out.len() > limit {
            return Err(());
        }
        if source[offset] != b'<' {
            let end = text[offset..].find('<').map_or(source.len(), |index| offset + index);
            let raw = &text[offset..end];
            if skipped == 0 {
                if stack.is_empty() {
                    if !raw.trim().is_empty() {
                        return Err(());
                    }
                } else {
                    escape_svg_text(raw, &mut out, limit)?;
                }
            }
            offset = end;
            continue;
        }
        if text[offset..].starts_with("<!--") {
            offset = text[offset + 4..].find("-->").ok_or(())? + offset + 7;
        } else if text[offset..].starts_with("<![CDATA[") {
            let end = text[offset + 9..].find("]]>").ok_or(())? + offset + 12;
            if skipped == 0 {
                escape_svg_text(&text[offset + 9..end - 3], &mut out, limit)?;
            }
            offset = end;
        } else if text[offset..].starts_with("<!") {
            // A DTD can declare entities or default attributes, so it has no
            // place in an upload.
            return Err(());
        } else if text[offset..].starts_with("<?") {
            // Processing instructions, including xml-stylesheet, are inert
            // once dropped.
            offset = text[offset + 2..].find("?>").ok_or(())? + offset + 4;
        } else if text[offset..].starts_with("</") {
            let (name, next) = parse_xml_name(text, offset + 2)?;
            let end = skip_xml_space(source, next);
            if source.get(end) != Some(&b'>') {
                return Err(());
            }
            offset = end + 1;
            if skipped > 0 {
                skipped -= 1;
            } else {
                let Some(open) = stack.pop() else { return Err(()) };
                if svg_element(&name) != Some(open.as_str()) {
                    return Err(());
                }
                out.push_str("</");
                out.push_str(&open);
                out.push('>');
            }
        } else {
            let (name, mut next) = parse_xml_name(text, offset + 1)?;
            let mut attributes = Vec::new();
            let self_closing;
            loop {
                next = skip_xml_space(source, next);
                match source.get(next) {
                    Some(b'>') => {
                        self_closing = false;
                        next += 1;
                        break;
                    }
                    Some(b'/') => {
                        if source.get(next + 1) != Some(&b'>') {
                            return Err(());
                        }
                        self_closing = true;
                        next += 2;
                        break;
                    }
                    Some(_) => {
                        let (attribute, after_name) = parse_xml_name(text, next)?;
                        let mut cursor = skip_xml_space(source, after_name);
                        if source.get(cursor) != Some(&b'=') {
                            return Err(());
                        }
                        cursor = skip_xml_space(source, cursor + 1);
                        let quote = *source.get(cursor).ok_or(())?;
                        if quote != b'"' && quote != b'\'' {
                            return Err(());
                        }
                        cursor += 1;
                        let value_start = cursor;
                        while source.get(cursor).is_some_and(|byte| *byte != quote) {
                            if source[cursor] == b'<' {
                                return Err(());
                            }
                            cursor += 1;
                        }
                        if source.get(cursor) != Some(&quote) {
                            return Err(());
                        }
                        let value = decode_svg_entities(&text[value_start..cursor])?;
                        if !valid_xml_text(&value) {
                            return Err(());
                        }
                        attributes.push((attribute, value));
                        next = cursor + 1;
                    }
                    None => return Err(()),
                }
            }
            if attributes.len() > SVG_MAX_ATTRIBUTES {
                return Err(());
            }
            let mut seen = HashSet::with_capacity(attributes.len());
            for (attribute, _) in &attributes {
                if !seen.insert(attribute.as_str()) {
                    return Err(());
                }
            }
            let element = svg_element(&name);
            if skipped > 0 {
                if !self_closing {
                    skipped += 1;
                }
            } else if element.is_none() {
                if !self_closing {
                    skipped = 1;
                }
            } else {
                let element = element.unwrap_or_default();
                if stack.is_empty() && root {
                    return Err(());
                }
                if !root {
                    if element != "svg" || !stack.is_empty() || !out.is_empty() {
                        return Err(());
                    }
                    root = true;
                }
                out.push('<');
                out.push_str(element);
                for (attribute, value) in &attributes {
                    if svg_attribute(attribute, value) {
                        out.push(' ');
                        out.push_str(attribute);
                        out.push_str("=\"");
                        escape_svg_attribute(value, &mut out, limit)?;
                        out.push('"');
                    }
                }
                if self_closing {
                    out.push_str("/>");
                } else {
                    if stack.len() >= 512 {
                        return Err(());
                    }
                    out.push('>');
                    stack.push(element.to_owned());
                }
            }
            offset = next;
        }
    }
    if !root || skipped != 0 || !stack.is_empty() {
        return Err(());
    }
    Ok(out.into_bytes())
}

fn svg_element(name: &str) -> Option<&str> {
    let local = match name.split_once(':') {
        Some((prefix, local)) if prefix.eq_ignore_ascii_case("svg") => local,
        Some(_) => return None,
        None => name,
    };
    SVG_ELEMENTS.iter().copied().find(|allowed| *allowed == local)
}

fn svg_attribute(name: &str, value: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("on") {
        return false;
    }
    if matches!(
        lower.as_str(),
        "style"
            | "src"
            | "srcdoc"
            | "action"
            | "formaction"
            | "poster"
            | "background"
            | "base"
            | "xml:base"
            | "http-equiv"
            | "target"
            | "download"
            | "ping"
            | "rel"
    ) {
        return false;
    }
    if lower == "href" || lower == "xlink:href" {
        let Some(id) = value.trim().strip_prefix('#') else { return false };
        return !id.is_empty()
            && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'));
    }
    if lower == "xmlns" || lower.starts_with("xmlns:") {
        return matches!(
            value,
            "http://www.w3.org/2000/svg" | "http://www.w3.org/1999/xlink" | "http://www.w3.org/XML/1998/namespace"
        );
    }
    if let Some((prefix, _)) = name.split_once(':')
        && prefix != "xlink"
        && prefix != "xml"
    {
        return false;
    }
    if value.contains('\\') {
        return false;
    }
    let lower_value = value.to_ascii_lowercase();
    if [
        "javascript:",
        "vbscript:",
        "data:text/html",
        "data:image/svg",
        "expression(",
        "@import",
        "-moz-binding",
        "behavior:",
    ]
    .iter()
    .any(|needle| lower_value.contains(needle))
    {
        return false;
    }
    let mut rest = lower_value.as_str();
    while let Some(index) = rest.find("url(") {
        let target = rest[index + 4..].trim_start_matches(|character: char| {
            character.is_ascii_whitespace() || character == '\'' || character == '"'
        });
        if !target.starts_with('#') {
            return false;
        }
        rest = &rest[index + 4..];
    }
    true
}

fn parse_xml_name(text: &str, mut offset: usize) -> std::result::Result<(String, usize), ()> {
    let bytes = text.as_bytes();
    let start = offset;
    let Some(first) = bytes.get(offset) else { return Err(()) };
    if !(first.is_ascii_alphabetic() || matches!(*first, b'_' | b':')) {
        return Err(());
    }
    offset += 1;
    while let Some(byte) = bytes.get(offset) {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'_' | b'-' | b'.' | b':') {
            offset += 1;
        } else {
            break;
        }
    }
    if offset - start > 128 {
        return Err(());
    }
    Ok((text[start..offset].to_owned(), offset))
}

fn skip_xml_space(bytes: &[u8], mut offset: usize) -> usize {
    while bytes.get(offset).is_some_and(|byte| matches!(*byte, b' ' | b'\t' | b'\r' | b'\n')) {
        offset += 1;
    }
    offset
}

fn valid_xml_text(value: &str) -> bool {
    value.chars().all(|character| {
        matches!(character, '\t' | '\n' | '\r')
            || (character >= ' ' && character != '\u{fffe}' && character != '\u{ffff}')
    })
}

fn decode_svg_entities(raw: &str) -> std::result::Result<String, ()> {
    let mut out = String::with_capacity(raw.len());
    let mut offset = 0;
    while offset < raw.len() {
        let rest = &raw[offset..];
        let character = rest.chars().next().ok_or(())?;
        if character != '&' {
            out.push(character);
            offset += character.len_utf8();
            continue;
        }
        let end = rest.find(';').ok_or(())?;
        match &rest[1..end] {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            entity => {
                let value = if let Some(hex) = entity.strip_prefix("#x").or_else(|| entity.strip_prefix("#X")) {
                    u32::from_str_radix(hex, 16).ok()
                } else if let Some(decimal) = entity.strip_prefix('#') {
                    decimal.parse::<u32>().ok()
                } else {
                    None
                };
                out.push(value.and_then(char::from_u32).ok_or(())?);
            }
        }
        offset += end + 1;
    }
    Ok(out)
}

fn escape_svg_text(raw: &str, out: &mut String, limit: usize) -> std::result::Result<(), ()> {
    let decoded = decode_svg_entities(raw)?;
    if !valid_xml_text(&decoded) {
        return Err(());
    }
    for character in decoded.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(character),
        }
        if out.len() > limit {
            return Err(());
        }
    }
    Ok(())
}

fn escape_svg_attribute(value: &str, out: &mut String, limit: usize) -> std::result::Result<(), ()> {
    for character in value.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(character),
        }
        if out.len() > limit {
            return Err(());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use md5::{Digest, Md5};

    use super::{strip_jpeg, strip_webp};

    const TAGGED_JPEG: &[u8] = include_bytes!("../../../../migration/fixtures/storage-policy-tagged.jpg");
    const TAGGED_WEBP: &[u8] = include_bytes!("../../../../migration/fixtures/storage-policy-metadata.webp");

    fn md5(bytes: &[u8]) -> String {
        format!("{:x}", Md5::digest(bytes))
    }

    fn segment(marker: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0xFF, marker];
        out.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    // Digests and sizes of `ghcr.io/appwrite/exiftool:0.1.1` (the reference's
    // `_APP_EXIFTOOL_HOST`) answering `POST /strip` with these fixtures; the
    // reference stores the same bytes (storage-upload-policy.json).
    #[test]
    fn jpeg_matches_the_reference_exiftool() {
        let stripped = strip_jpeg(TAGGED_JPEG).unwrap().unwrap();
        assert_eq!(stripped.len(), 353);
        assert_eq!(md5(&stripped), "eba583150130ab9572ec38a6b8efad4e");
    }

    #[test]
    fn webp_matches_the_reference_exiftool() {
        let stripped = strip_webp(TAGGED_WEBP).unwrap().unwrap();
        assert_eq!(stripped.len(), 3580);
        assert_eq!(md5(&stripped), "301b518a7ae9cc581355e9551cb1a27b");
    }

    #[test]
    fn jpeg_keeps_adobe_in_place_and_moves_the_profile_after_exif() {
        // ExifTool answers Adobe, ICC, Exif(orientation 1), JFIF, COM, DQT with
        // Adobe, Exif(1 + YCbCrPositioning), ICC, DQT.
        let mut profile = vec![0u8; 132];
        profile[12..24].copy_from_slice(b"mntrRGB XYZ ");
        let icc = segment(0xE2, &[b"ICC_PROFILE\0\x01\x01".as_slice(), &profile].concat());
        let adobe = segment(0xEE, b"Adobe\0\x64\0\0\0\0\x01");
        let exif = segment(0xE1, b"Exif\0\0MM\0\x2A\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x01\0\0\0\0\0\0");
        let jfif = segment(0xE0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
        let comment = segment(0xFE, b"note");
        let tables = segment(0xDB, &[0u8; 65]);
        let scan = [0xFF, 0xDA, 0x00, 0x02, 0x00, 0xFF, 0xD9];
        let input = [&[0xFF, 0xD8][..], &adobe, &icc, &exif, &jfif, &comment, &tables, &scan].concat();
        let written = segment(
            0xE1,
            b"Exif\0\0MM\0\x2A\0\0\0\x08\0\x02\x01\x12\0\x03\0\0\0\x01\0\x01\0\0\x02\x13\0\x03\0\0\0\x01\0\x01\0\0\0\0\0\0",
        );
        let expected = [&[0xFF, 0xD8][..], &adobe, &written, &icc, &tables, &scan].concat();
        assert_eq!(strip_jpeg(&input).unwrap().unwrap(), expected);
    }

    #[test]
    fn jpeg_without_orientation_keeps_no_exif_and_drops_jfif() {
        let jfif = segment(0xE0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
        let exif = segment(0xE1, b"Exif\0\0MM\0\x2A\0\0\0\x08\0\x01\x01\x28\0\x03\0\0\0\x01\0\x02\0\0\0\0\0\0");
        let tables = segment(0xDB, &[0u8; 65]);
        let scan = [0xFF, 0xDA, 0x00, 0x02, 0x00, 0xFF, 0xD9];
        let input = [&[0xFF, 0xD8][..], &jfif, &exif, &tables, &scan].concat();
        let expected = [&[0xFF, 0xD8][..], &tables, &scan].concat();
        assert_eq!(strip_jpeg(&input).unwrap().unwrap(), expected);
    }
}
