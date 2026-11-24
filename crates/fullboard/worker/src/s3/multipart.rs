//! S3 multipart uploads.
//!
//! Mirrors `Appwrite\Platform\Modules\S3\Http\S3` plus `Base::createMultipartUpload`,
//! `uploadMultipartPart`, `completeMultipartUpload` and `deleteMultipartUpload`.
//! A multipart upload stages an ordinary FILES row in the `uploading` state and
//! an R2 multipart upload on that row's object key; `platform_s3_uploads` maps
//! the S3 uploadId to the row. Completion commits the assembled object into the
//! normal `platform_storage_files` model, so the Storage API serves it exactly
//! like a single-request upload.

use std::collections::BTreeMap;

use md5::{Digest as Md5Digest, Md5};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Sha256;
use worker::{Date, Request, Response, Result, UploadedPart, d1::D1Type};

use super::{
    Bucket, MAX_PUT_BYTES, Outcome, Session, TOO_LARGE, content_type, empty, identifiers, invalid_request,
    not_implemented, request_body, request_metadata, sniff, time, validate_antivirus, validate_content_signature,
    validate_file_constraints, xml, xml_response,
};
use crate::storage::sanitize_svg;

const MULTIPART_TTL_MS: i64 = 86_400_000;
const MULTIPART_MAX_PARTS: i64 = 10_000;

#[derive(Deserialize)]
struct UploadRow {
    bucket_id: String,
    bucket_generation: String,
    file_id: String,
    object_key: String,
    key: String,
    folder: String,
    name: String,
    content_type: String,
    metadata: String,
    r2_upload_id: Option<String>,
}

#[derive(Deserialize)]
struct PartRow {
    number: i64,
    length: i64,
    sha256: String,
    md5: String,
    etag: Option<String>,
}

pub(super) async fn initiate(
    session: &Session<'_>,
    request: &Request,
    bucket_id: &str,
    bucket: &Bucket,
    key: &str,
) -> Outcome<Response> {
    if key.ends_with('/') {
        return Err(not_implemented("S3 folders are not supported by Appwrite Storage.").into());
    }
    let existing = session.find_object(bucket_id, bucket, key).await?;
    let (folder, name) = match &existing {
        Some(file) => (file.folder().to_owned(), file.name().to_owned()),
        None => super::new_object_path(key)?,
    };
    validate_file_constraints(&bucket.policy, &name, 0)?;
    let mime = content_type(&name, &request.headers().get("content-type")?.unwrap_or_default(), b"");
    let metadata = request_metadata(request)?;
    let upload_id = identifiers::random_hex::<16>()?;
    let file_id = identifiers::unique()?;
    let object_key = format!("fullboard/files/{}", identifiers::mutation_token()?);
    let now = Date::now().as_millis() as i64;
    let stamp = time();
    let model = json!({
        "$id": file_id,
        "bucketId": bucket_id,
        "$createdAt": stamp,
        "$updatedAt": stamp,
        "$permissions": [],
        "name": name.clone(),
        "folder": folder.clone(),
        "key": format!("{folder}{name}"),
        "signature": "",
        "mimeType": mime.clone(),
        "sizeOriginal": 0,
        "sizeActual": 0,
        "chunksTotal": 0,
        "chunksUploaded": 0,
        "compression": "none",
        "encryption": false,
        "metadata": metadata,
    });
    let response = serde_json::to_string(&model)?;

    let r2 = session.env.bucket("FILES")?;
    let upload = r2.create_multipart_upload(&object_key).execute().await?;
    let r2_upload_id = upload.upload_id().await;
    let expires = (now + MULTIPART_TTL_MS).to_string();
    let metadata = serde_json::to_string(&model["metadata"])?;
    let file = session.db.prepare(
        "INSERT INTO platform_storage_files
         (project_id, bucket_id, bucket_generation, id, object_key, state, reserved_until_ms, actor_id,
          response, multipart, upload_owner, upload_id, s3_upload_id)
         VALUES (?1, ?2, ?3, ?4, ?5, 'uploading', CAST(?6 AS INTEGER), '', ?7, 1, '', ?8, ?9)",
    );
    let mapping = session.db.prepare(
        "INSERT INTO platform_s3_uploads
         (project_id, upload_id, bucket_id, bucket_generation, file_id, object_key, key, folder, name,
          content_type, metadata, created_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, CAST(?12 AS INTEGER))",
    );
    let file = file.bind_refs(
        [
            session.project.as_str(),
            bucket_id,
            &bucket.generation,
            &file_id,
            &object_key,
            &expires,
            &response,
            &r2_upload_id,
            &upload_id,
        ]
        .map(D1Type::Text)
        .iter(),
    );
    let mapping = mapping.bind_refs(
        [
            session.project.as_str(),
            &upload_id,
            bucket_id,
            &bucket.generation,
            &file_id,
            &object_key,
            key,
            &folder,
            &name,
            &mime,
            &metadata,
            &now.to_string(),
        ]
        .map(D1Type::Text)
        .iter(),
    );
    let batch = match (file, mapping) {
        (Ok(file), Ok(mapping)) => session.db.batch(vec![file, mapping]).await,
        (Err(error), _) | (_, Err(error)) => Err(error),
    };
    if let Err(error) = batch {
        let _ = upload.abort().await;
        return Err(error.into());
    }
    xml_response(xml::initiate_multipart(bucket_id, key, &upload_id), 200)
}

pub(super) async fn upload_part(
    session: &Session<'_>,
    request: &Request,
    bucket_id: &str,
    bucket: &Bucket,
    key: &str,
    query: &str,
    body: &[u8],
) -> Outcome<Response> {
    let upload_id = super::query_value(query, "uploadId", "");
    let upload = find_upload(session, bucket_id, bucket, key, &upload_id).await?;
    let part_number = super::parse_int(&super::query_value(query, "partNumber", ""));
    if !(1..=MULTIPART_MAX_PARTS).contains(&part_number) {
        return Err(
            invalid_request(format!("Part number must be an integer between 1 and {MULTIPART_MAX_PARTS}.")).into()
        );
    }
    let payload = request_body(request, body)?;
    let size = payload.len() as u64;
    if size == 0 {
        return Err(invalid_request("Part size must be greater than zero.").into());
    }
    if size > MAX_PUT_BYTES as u64 {
        return Err(not_implemented(TOO_LARGE).into());
    }

    let parts = parts(session, &upload.object_key).await?;
    let total =
        parts.iter().filter(|part| part.number != part_number).map(|part| part.length as u64).sum::<u64>() + size;
    validate_file_constraints(&bucket.policy, &upload.name, total)?;
    if part_number == 1 {
        let detected = sniff(&payload).unwrap_or(upload.content_type.as_str());
        validate_content_signature(&bucket.policy, &upload.name, detected)?;
    }

    let sha256 = sha256_hex(&payload);
    let md5 = md5_hex(&payload);
    if let Some(existing) = parts.iter().find(|part| part.number == part_number) {
        if existing.sha256 != sha256 {
            return Err(invalid_request(format!(
                "Part {part_number} was already uploaded with different content. Start a new multipart upload to change it."
            ))
            .into());
        }
        // The S3 ETag is the MD5 of the part bytes, matching the reference and
        // what SDKs expect to echo back at completion. R2's opaque part ETag is
        // kept separately for the R2 completion call.
        return part_response(&md5);
    }

    let Some(r2_upload_id) = upload.r2_upload_id.as_deref() else {
        return Err(invalid_request("Multipart upload not found.").into());
    };
    let r2 = session.env.bucket("FILES")?;
    let multipart = r2.resume_multipart_upload(&upload.object_key, r2_upload_id)?;
    let received = multipart.upload_part(part_number as u16, payload).await?;
    let r2_etag = received.etag();
    session
        .db
        .prepare(
            "INSERT INTO platform_storage_parts (object_key, number, length, sha256, md5, etag)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (object_key, number) DO UPDATE SET etag = excluded.etag",
        )
        .bind_refs([
            &D1Type::Text(&upload.object_key),
            &D1Type::Integer(part_number as i32),
            &D1Type::Integer(size as i32),
            &D1Type::Text(&sha256),
            &D1Type::Text(&md5),
            &D1Type::Text(&r2_etag),
        ])?
        .run()
        .await?;
    part_response(&md5)
}

fn part_response(etag: &str) -> Outcome<Response> {
    let mut response = empty(200)?;
    response.headers_mut().set("ETag", &format!("\"{etag}\""))?;
    Ok(response)
}

pub(super) async fn complete(
    session: &Session<'_>,
    request: &Request,
    bucket_id: &str,
    bucket: &Bucket,
    key: &str,
    query: &str,
    body: &[u8],
) -> Outcome<Response> {
    let upload_id = super::query_value(query, "uploadId", "");
    let upload = find_upload(session, bucket_id, bucket, key, &upload_id).await?;
    let selected = complete_parts(&String::from_utf8_lossy(&request_body(request, body)?))?;
    if selected.is_empty() {
        return Err(invalid_request("Multipart upload has no parts.").into());
    }

    let parts = parts(session, &upload.object_key).await?;
    let parts_by_number = parts.iter().map(|part| (part.number, part)).collect::<BTreeMap<_, _>>();
    let mut size = 0u64;
    let mut etag_bytes = Vec::new();
    let mut uploaded = Vec::new();
    let mut expected = 1i64;
    for (number, submitted) in &selected {
        if *number != expected || !parts_by_number.contains_key(number) {
            return Err(invalid_request("Multipart parts must be contiguous and start at part 1.").into());
        }
        let part = parts_by_number[number];
        if !etag_matches(&part.md5, submitted) {
            return Err(invalid_request(format!("Multipart ETag does not match part {number}.")).into());
        }
        let Some(stored) = part.etag.as_deref() else {
            return Err(invalid_request(format!("Multipart ETag does not match part {number}.")).into());
        };
        let Some(bytes) = hex16(&part.md5) else {
            return Err(invalid_request(format!("Multipart ETag does not match part {number}.")).into());
        };
        etag_bytes.extend_from_slice(&bytes);
        size += part.length as u64;
        uploaded.push(UploadedPart::new(*number as u16, stored.to_owned()));
        expected += 1;
    }
    validate_file_constraints(&bucket.policy, &upload.name, size)?;
    validate_antivirus(session.env, &bucket.policy, size)?;

    let Some(r2_upload_id) = upload.r2_upload_id.as_deref() else {
        return Err(invalid_request("Multipart upload not found.").into());
    };
    let r2 = session.env.bucket("FILES")?;
    let multipart = r2.resume_multipart_upload(&upload.object_key, r2_upload_id)?;
    let stored = multipart.complete(uploaded).await?;
    if stored.size() != size {
        return Err(super::internal_error().into());
    }

    let mut signature = format!("{:x}-{}", Md5::digest(&etag_bytes), selected.len());
    let mut final_size = size;
    let mut final_type = upload.content_type.clone();
    let final_metadata = serde_json::from_str::<Value>(&upload.metadata)?;

    // The bucket policy asks for sanitized SVGs and matched extensions. The
    // assembled object is checked before it becomes visible.
    let prefix = read_prefix(&r2, &upload.object_key, size).await?;
    let detected = sniff(&prefix);
    if detected == Some("image/svg+xml") || final_type == "image/svg+xml" {
        if size > MAX_PUT_BYTES as u64 {
            self::discard(session, bucket_id, &upload).await;
            return Err(not_implemented(TOO_LARGE).into());
        }
        let Some(object) = r2.get(&upload.object_key).execute().await? else {
            return Err(super::internal_error().into());
        };
        let Some(body) = object.body() else {
            return Err(super::internal_error().into());
        };
        let sanitized = match sanitize_svg(&body.bytes().await?) {
            Ok(bytes) => bytes,
            Err(()) => {
                self::discard(session, bucket_id, &upload).await;
                return Err(invalid_request("The SVG file is not valid XML or contains unsafe content.").into());
            }
        };
        let written = r2
            .put(&upload.object_key, sanitized.clone())
            .http_metadata(worker::HttpMetadata {
                content_type: Some("image/svg+xml".to_owned()),
                ..worker::HttpMetadata::default()
            })
            .execute()
            .await?;
        if written.is_none() {
            return Err(super::internal_error().into());
        }
        signature = md5_hex(&sanitized);
        final_size = sanitized.len() as u64;
        final_type = "image/svg+xml".to_owned();
    } else {
        let detected = detected.unwrap_or(final_type.as_str());
        if validate_content_signature(&bucket.policy, &upload.name, detected).is_err() {
            self::discard(session, bucket_id, &upload).await;
            return Err(invalid_request("File extension not allowed").into());
        }
    }

    let stamp = time();
    let existing = session.find_object(bucket_id, bucket, key).await?;
    let model = match &existing {
        Some(file) => {
            let mut model = file.model.clone();
            apply_model(
                &mut model,
                &upload,
                &stamp,
                final_size,
                &signature,
                &final_type,
                final_metadata,
                selected.len(),
            );
            model
        }
        None => {
            let mut model = json!({
                "$id": upload.file_id.clone(),
                "bucketId": bucket_id,
                "$createdAt": stamp,
                "$permissions": [],
                "name": upload.name.clone(),
                "folder": upload.folder.clone(),
                "key": format!("{}{}", upload.folder, upload.name),
                "algorithm": "none",
                "comment": "",
            });
            apply_model(
                &mut model,
                &upload,
                &stamp,
                final_size,
                &signature,
                &final_type,
                final_metadata,
                selected.len(),
            );
            model
        }
    };
    let response = serde_json::to_string(&model)?;

    match existing {
        Some(file) => {
            let prior = file.object_key.clone();
            let prior_size = file.size();
            let now_ms = Date::now().as_millis().to_string();
            let replace = session
                .db
                .prepare(
                    "UPDATE platform_storage_files
                     SET object_key = ?6, response = ?7, revision = revision + 1, multipart = 0,
                         upload_id = NULL, s3_upload_id = NULL, reserved_until_ms = CAST(?8 AS INTEGER)
                     WHERE project_id = ?1 AND bucket_id = ?2 AND bucket_generation = ?3 AND id = ?4
                       AND object_key = ?5 AND state = 'ready'
                     RETURNING id",
                )
                .bind_refs(
                    [
                        session.project.as_str(),
                        bucket_id,
                        &bucket.generation,
                        &file.id,
                        &prior,
                        &upload.object_key,
                        &response,
                        &now_ms,
                    ]
                    .map(D1Type::Text)
                    .iter(),
                )?;
            let reclaim = session
                .db
                .prepare(
                    "INSERT INTO platform_storage_gc (object_key, remove_after_ms)
                     SELECT ?1, 0 WHERE EXISTS (
                         SELECT 1 FROM platform_storage_files
                         WHERE project_id = ?2 AND bucket_id = ?3 AND id = ?4 AND object_key = ?5 AND state = 'ready')",
                )
                .bind_refs(
                    [prior.as_str(), session.project.as_str(), bucket_id, &file.id, &upload.object_key]
                        .map(D1Type::Text)
                        .iter(),
                )?;
            let total = session
                .db
                .prepare(
                    "UPDATE platform_storage_buckets
                     SET response = json_set(response, '$.totalSize', max(0,
                         coalesce(json_extract(response, '$.totalSize'), 0) - ?6 + ?7))
                     WHERE project_id = ?1 AND id = ?2 AND generation = ?3 AND EXISTS (
                         SELECT 1 FROM platform_storage_files
                         WHERE project_id = ?1 AND bucket_id = ?2 AND id = ?4 AND object_key = ?5 AND state = 'ready')",
                )
                .bind_refs(
                    [
                        session.project.as_str(),
                        bucket_id,
                        &bucket.generation,
                        &file.id,
                        &upload.object_key,
                        &prior_size.to_string(),
                        &final_size.to_string(),
                    ]
                    .map(D1Type::Text)
                    .iter(),
                )?;
            let drop_staging = session
                .db
                .prepare(
                    "DELETE FROM platform_storage_files
                     WHERE project_id = ?1 AND bucket_id = ?2 AND id = ?3 AND object_key = ?4 AND state = 'uploading'",
                )
                .bind_refs(
                    [session.project.as_str(), bucket_id, &upload.file_id, &upload.object_key].map(D1Type::Text).iter(),
                )?;
            let results = session.db.batch(vec![replace, reclaim, total, drop_staging]).await?;
            if results
                .first()
                .map(|result| result.results::<super::IdRow>())
                .transpose()?
                .unwrap_or_default()
                .is_empty()
            {
                return Err(super::internal_error().into());
            }
        }
        None => {
            let ready = session
                .db
                .prepare(
                    "UPDATE platform_storage_files
                     SET state = 'ready', multipart = 0, upload_id = NULL, s3_upload_id = NULL, response = ?6
                     WHERE project_id = ?1 AND bucket_id = ?2 AND id = ?3 AND object_key = ?4 AND state = 'uploading'
                     RETURNING response",
                )
                .bind_refs(
                    [session.project.as_str(), bucket_id, &upload.file_id, &upload.object_key, &upload_id, &response]
                        .map(D1Type::Text)
                        .iter(),
                )?;
            let drop_mapping = session
                .db
                .prepare("DELETE FROM platform_s3_uploads WHERE project_id = ?1 AND upload_id = ?2")
                .bind_refs([session.project.as_str(), &upload_id].map(D1Type::Text).iter())?;
            let drop_parts = session
                .db
                .prepare("DELETE FROM platform_storage_parts WHERE object_key = ?1")
                .bind_refs([&D1Type::Text(&upload.object_key)])?;
            let results = session.db.batch(vec![ready, drop_mapping, drop_parts]).await?;
            if results
                .first()
                .map(|result| result.results::<super::ReadyRow>())
                .transpose()?
                .unwrap_or_default()
                .is_empty()
            {
                return Err(super::internal_error().into());
            }
        }
    }
    xml_response(xml::complete_multipart(bucket_id, key, &signature), 200)
}

fn apply_model(
    model: &mut Value,
    upload: &UploadRow,
    stamp: &str,
    size: u64,
    signature: &str,
    content_type: &str,
    metadata: Value,
    chunks: usize,
) {
    model["$updatedAt"] = json!(stamp);
    model["name"] = json!(upload.name);
    model["folder"] = json!(upload.folder);
    model["key"] = json!(format!("{}{}", upload.folder, upload.name));
    model["signature"] = json!(signature);
    model["mimeType"] = json!(content_type);
    model["sizeOriginal"] = json!(size);
    model["sizeActual"] = json!(size);
    model["chunksTotal"] = json!(chunks);
    model["chunksUploaded"] = json!(chunks);
    model["compression"] = json!("none");
    model["encryption"] = json!(false);
    model["metadata"] = metadata;
}

pub(super) async fn abort(
    session: &Session<'_>,
    bucket_id: &str,
    bucket: &Bucket,
    key: &str,
    query: &str,
) -> Outcome<()> {
    let upload_id = super::query_value(query, "uploadId", "");
    let upload = find_upload(session, bucket_id, bucket, key, &upload_id).await?;
    if let Some(r2_upload_id) = upload.r2_upload_id.as_deref() {
        let r2 = session.env.bucket("FILES")?;
        if let Ok(multipart) = r2.resume_multipart_upload(&upload.object_key, r2_upload_id) {
            multipart.abort().await.ok();
        }
    }
    discard(session, bucket_id, &upload).await;
    Ok(())
}

async fn discard(session: &Session<'_>, bucket_id: &str, upload: &UploadRow) {
    // The staging reservation keeps R2 alive for a day. Force the cleanup
    // trigger's deadline to the floor so a rejected completion is collected on
    // the next storage GC pass instead of after the multipart TTL.
    let expire = session.db.prepare(
        "UPDATE platform_storage_files SET reserved_until_ms = 0
         WHERE project_id = ?1 AND bucket_id = ?2 AND id = ?3 AND object_key = ?4 AND state = 'uploading'",
    );
    let delete = session.db.prepare(
        "DELETE FROM platform_storage_files
         WHERE project_id = ?1 AND bucket_id = ?2 AND id = ?3 AND object_key = ?4 AND state = 'uploading'",
    );
    let arguments = [session.project.as_str(), bucket_id, &upload.file_id, &upload.object_key].map(D1Type::Text);
    let (Ok(expire), Ok(delete)) = (expire.bind_refs(arguments.iter()), delete.bind_refs(arguments.iter())) else {
        return;
    };
    session.db.batch(vec![expire, delete]).await.ok();
}

pub(super) async fn list_parts(
    session: &Session<'_>,
    bucket_id: &str,
    bucket: &Bucket,
    key: &str,
    query: &str,
) -> Outcome<Response> {
    let upload_id = super::query_value(query, "uploadId", "");
    let upload = find_upload(session, bucket_id, bucket, key, &upload_id).await?;
    let parts = parts(session, &upload.object_key).await?;
    let parts = parts.iter().map(|part| (part.number as u16, part.md5.clone(), part.length as u64)).collect::<Vec<_>>();
    xml_response(xml::list_parts(bucket_id, key, &upload_id, &parts), 200)
}

pub(super) async fn list_uploads(session: &Session<'_>, bucket_id: &str, bucket: &Bucket) -> Outcome<Response> {
    let cutoff = (Date::now().as_millis() as i64 - MULTIPART_TTL_MS).to_string();
    #[derive(Deserialize)]
    struct Row {
        key: String,
        upload_id: String,
        created_ms: i64,
    }
    let rows = session
        .db
        .prepare(
            "SELECT \"key\", upload_id, created_ms FROM platform_s3_uploads
             WHERE project_id = ?1 AND bucket_id = ?2 AND bucket_generation = ?3 AND created_ms >= CAST(?4 AS INTEGER)
             ORDER BY created_ms",
        )
        .bind_refs([session.project.as_str(), bucket_id, &bucket.generation, &cutoff].map(D1Type::Text).iter())?
        .all()
        .await?
        .results::<Row>()?;
    let uploads = rows
        .into_iter()
        .map(|row| {
            let initiated = chrono::DateTime::from_timestamp_millis(row.created_ms)
                .map(|date| date.format("%Y-%m-%dT%H:%M:%S.000Z").to_string())
                .unwrap_or_default();
            (row.key, row.upload_id, initiated)
        })
        .collect::<Vec<_>>();
    xml_response(xml::list_multipart_uploads(bucket_id, &uploads), 200)
}

async fn find_upload(
    session: &Session<'_>,
    bucket_id: &str,
    bucket: &Bucket,
    key: &str,
    upload_id: &str,
) -> Outcome<UploadRow> {
    if upload_id.is_empty() {
        return Err(invalid_request("Multipart upload not found.").into());
    }
    let row = session
        .db
        .prepare(
            "SELECT u.bucket_id, u.bucket_generation, u.file_id, u.object_key, u.\"key\", u.folder, u.name,
                    u.content_type, u.metadata, f.upload_id AS r2_upload_id
             FROM platform_s3_uploads u
             JOIN platform_storage_files f ON f.project_id = u.project_id AND f.object_key = u.object_key
             WHERE u.project_id = ?1 AND u.upload_id = ?2",
        )
        .bind_refs([session.project.as_str(), upload_id].map(D1Type::Text).iter())?
        .first::<UploadRow>(None)
        .await?;
    match row {
        Some(row)
            if row.bucket_id == bucket_id
                && row.bucket_generation == bucket.generation
                && row.key == key
                && row.r2_upload_id.is_some() =>
        {
            Ok(row)
        }
        _ => Err(invalid_request("Multipart upload not found.").into()),
    }
}

async fn parts(session: &Session<'_>, object_key: &str) -> Result<Vec<PartRow>> {
    session
        .db
        .prepare(
            "SELECT number, length, sha256, md5, etag FROM platform_storage_parts
             WHERE object_key = ?1 ORDER BY number",
        )
        .bind_refs([&D1Type::Text(object_key)])?
        .all()
        .await?
        .results::<PartRow>()
}

async fn read_prefix(r2: &worker::Bucket, object_key: &str, size: u64) -> Outcome<Vec<u8>> {
    let length = size.min(4096);
    if length == 0 {
        return Ok(Vec::new());
    }
    let Some(object) =
        r2.get(object_key.to_owned()).range(worker::Range::OffsetWithLength { offset: 0, length }).execute().await?
    else {
        return Err(super::internal_error().into());
    };
    let Some(body) = object.body() else {
        return Err(super::internal_error().into());
    };
    Ok(body.bytes().await?)
}

fn complete_parts(body: &str) -> std::result::Result<BTreeMap<i64, String>, super::Failure> {
    let mut parts = BTreeMap::new();
    if body.trim().is_empty() {
        return Ok(parts);
    }
    let mut rest = body;
    while let Some(start) = rest.find('<') {
        let tail = &rest[start + 1..];
        if tail.starts_with('/') || tail.starts_with('!') || tail.starts_with('?') {
            rest = tail;
            continue;
        }
        let Some(name_end) = tail.find(|character: char| character == '>' || character.is_ascii_whitespace()) else {
            break;
        };
        let name = &tail[..name_end];
        if name.rsplit(':').next() != Some("Part") {
            let Some(close) = tail.find('>') else {
                break;
            };
            rest = &tail[close + 1..];
            continue;
        }
        let Some(close) = tail.find('>') else {
            break;
        };
        if tail[..close].ends_with('/') {
            rest = &tail[close + 1..];
            continue;
        }
        let content_start = close + 1;
        let Some(end) = find_close(&tail[content_start..], "Part") else {
            return Err(super::invalid_request(
                "Malformed CompleteMultipartUpload XML. Each Part needs a PartNumber and an ETag.",
            ));
        };
        let block = &tail[content_start..content_start + end];
        let number = tag_value(block, "PartNumber").unwrap_or_default();
        let etag = tag_value(block, "ETag").unwrap_or_default();
        if number.is_empty()
            || !number.bytes().all(|byte| byte.is_ascii_digit())
            || etag
                .trim_matches(|character: char| character.is_whitespace() || character == '"' || character == '\'')
                .is_empty()
        {
            return Err(super::invalid_request(
                "Malformed CompleteMultipartUpload XML. Each Part needs a PartNumber and an ETag.",
            ));
        }
        let number = number.parse::<i64>().map_err(|_| {
            super::invalid_request("Malformed CompleteMultipartUpload XML. Each Part needs a PartNumber and an ETag.")
        })?;
        parts.insert(
            number,
            etag.trim_matches(|character: char| character.is_whitespace() || character == '"' || character == '\'')
                .to_owned(),
        );
        let Some(close_end) = tail[content_start + end..].find('>') else {
            return Err(super::invalid_request(
                "Malformed CompleteMultipartUpload XML. Each Part needs a PartNumber and an ETag.",
            ));
        };
        rest = &tail[content_start + end + close_end + 1..];
    }
    Ok(parts)
}

fn tag_value(block: &str, local: &str) -> Option<String> {
    let mut rest = block;
    while let Some(start) = rest.find('<') {
        let tail = &rest[start + 1..];
        if tail.starts_with('/') || tail.starts_with('!') || tail.starts_with('?') {
            rest = tail;
            continue;
        }
        let name_end = tail.find(|character: char| character == '>' || character.is_ascii_whitespace())?;
        let name = &tail[..name_end];
        let close = tail.find('>')?;
        if name.rsplit(':').next() == Some(local) && !tail[..close].ends_with('/') {
            let content_start = close + 1;
            let end = find_close(&tail[content_start..], local)?;
            return Some(tail[content_start..content_start + end].trim().to_owned());
        }
        rest = &tail[close + 1..];
    }
    None
}

fn find_close(value: &str, local: &str) -> Option<usize> {
    let mut rest = value;
    let mut offset = 0;
    while let Some(start) = rest.find("</") {
        let tail = &rest[start + 2..];
        let end = tail.find('>')?;
        let name = tail[..end].trim();
        if name.rsplit(':').next() == Some(local) {
            return Some(offset + start);
        }
        offset += start + 2 + end + 1;
        rest = &tail[end + 1..];
    }
    None
}

fn etag_matches(stored: &str, submitted: &str) -> bool {
    let stored = stored.trim_matches('"');
    let submitted = submitted.trim_matches('"');
    stored.eq_ignore_ascii_case(submitted)
}

fn hex16(value: &str) -> Option<[u8; 16]> {
    if value.len() != 32 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut bytes = [0u8; 16];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(bytes)
}

fn md5_hex(value: &[u8]) -> String {
    format!("{:x}", Md5::digest(value))
}

fn sha256_hex(value: &[u8]) -> String {
    format!("{:x}", Sha256::digest(value))
}

#[cfg(test)]
mod tests {
    use super::complete_parts;

    #[test]
    fn parses_complete_multipart_parts_by_name() {
        let body = r#"<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>"abc"</ETag></Part>"#.to_owned()
            + r#"<Part><ETag>"def"</ETag><PartNumber>2</PartNumber></Part></CompleteMultipartUpload>"#;
        let parts = complete_parts(&body).expect("valid completion XML");
        assert_eq!(parts.get(&1).map(String::as_str), Some("abc"));
        assert_eq!(parts.get(&2).map(String::as_str), Some("def"));
    }

    #[test]
    fn rejects_a_part_without_an_etag() {
        assert!(
            complete_parts(
                "<CompleteMultipartUpload><Part><PartNumber>1</PartNumber></Part></CompleteMultipartUpload>"
            )
            .is_err()
        );
    }
}
