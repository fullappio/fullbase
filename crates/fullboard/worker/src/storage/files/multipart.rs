use std::collections::HashMap;
use std::time::Duration;

use futures_util::StreamExt;
use md5::{Digest, Md5};
use serde::Deserialize;
use serde_json::Value;
use sha2::Sha256;
use worker::{
    Bucket, Date, Delay, Env, HttpMetadata, Request, Response, Result, UploadedPart,
    d1::{D1Database, D1Type},
};

use super::super::caller;
use super::compression;
use super::encryption;
use super::upload::{BUCKET_ALLOWED, RESERVATION_MS, SINGLE_UPLOAD_LIMIT};
use super::{Actor, BucketSettings, bucket_missing, encryption_key_missing, file_missing, time};
use crate::{
    access::{Denial, Scope},
    http, identifiers,
    upload_range::ChunkRange,
};

const LEASE: u64 = 120_000;
const OWNED: &str = "SELECT 1 FROM platform_storage_files
    WHERE object_key = ?1 AND state = 'uploading' AND lock_token = ?2";

pub(super) struct PartInput {
    pub range: ChunkRange,
    pub mime: &'static str,
    pub response: String,
    pub bytes: Vec<u8>,
}

#[derive(Deserialize)]
struct Transfer {
    object_key: String,
    state: String,
    multipart: u8,
    response: String,
    total_size: u64,
    resumable: u8,
}

#[derive(Deserialize)]
struct Part {
    number: u16,
    length: u64,
    sha256: String,
    md5: String,
    etag: Option<String>,
}

struct Target<'a> {
    db: &'a D1Database,
    project: &'a str,
    bucket: &'a str,
    id: &'a str,
    settings: &'a BucketSettings,
}

pub(super) fn invalid_range() -> Result<Response> {
    http::error(
        400,
        "storage_invalid_content_range",
        "The content range is invalid. Please check the value of the Content-Range header.",
    )
}

pub(super) async fn accept(
    request: &Request,
    env: &Env,
    db: &D1Database,
    actor: &Actor,
    bucket: &str,
    settings: &BucketSettings,
    id: &str,
    input: PartInput,
) -> Result<Response> {
    let target = Target { db, project: &actor.project, bucket, id, settings };
    let new_key = format!("fullboard/files/{}", identifiers::mutation_token()?);
    let allocated = target.reserve(actor, &new_key, &input.response).await?;
    let lock = identifiers::mutation_token()?;
    for _ in 0..25 {
        let Some(transfer) = target.lookup(actor).await? else {
            return file_missing();
        };
        if transfer.resumable == 0 && !allocated.as_ref().is_some_and(|key| key == &transfer.object_key) {
            return Denial::Unauthorized.response();
        }
        if input.range.total != transfer.total_size {
            return invalid_range();
        }
        if transfer.state == "ready" {
            return model(&transfer.response, 200);
        }
        if transfer.multipart == 0 {
            return conflict("A single-request upload is already using this file ID.");
        }
        if target.lock(actor, &transfer.object_key, &lock).await? {
            let result = target.process(request, env, actor, &transfer, &lock, input).await;
            let released = release(db, &transfer.object_key, &lock).await;
            return match (result, released) {
                (Ok(response), Ok(())) => Ok(response),
                (Err(error), _) | (Ok(_), Err(error)) => Err(error),
            };
        }
        Delay::from(Duration::from_millis(80)).await;
    }
    conflict("Another chunk is being stored. Retry this chunk.")
}

impl Target<'_> {
    fn bucket_args<'a>(&'a self, grants: &'a str, bypass: &'a str) -> [&'a str; 6] {
        [self.project, self.bucket, &self.settings.generation, &self.settings.revision, grants, bypass]
    }

    async fn reserve(&self, actor: &Actor, key: &str, response: &str) -> Result<Option<String>> {
        let grants = actor.role_permissions("create")?;
        let expires = (Date::now().as_millis() + RESERVATION_MS).to_string();
        let args = self
            .bucket_args(&grants, actor.bypass())
            .into_iter()
            .chain([self.id, key, &expires, actor.user_id(), response])
            .map(D1Type::Text)
            .collect::<Vec<_>>();
        self.db.prepare(format!(
            "INSERT INTO platform_storage_files
             (project_id, bucket_id, bucket_generation, id, object_key, state, reserved_until_ms, actor_id, response, multipart, upload_owner)
             SELECT ?1, ?2, ?3, ?7, ?8, 'uploading', CAST(?9 AS INTEGER), ?10, ?11, 1, ?10
             WHERE EXISTS ({BUCKET_ALLOWED})
             ON CONFLICT(project_id, bucket_id, id) DO NOTHING RETURNING object_key"
        )).bind_refs(args.iter())?.first::<String>(Some("object_key")).await
    }

    async fn lookup(&self, actor: &Actor) -> Result<Option<Transfer>> {
        let update = actor.role_permissions("update")?;
        self.db.prepare(
            r#"SELECT f.object_key, f.state, f.multipart, f.response,
                   json_extract(f.response, '$.sizeOriginal') AS total_size,
                   (?5 = '1' OR (?6 <> '' AND ?6 = f.upload_owner)
                      OR EXISTS (SELECT 1 FROM json_each(b.response, '$."$permissions"') p JOIN json_each(?7) a ON a.value = p.value)
                      OR (json_extract(b.response, '$.fileSecurity') AND
                        EXISTS (SELECT 1 FROM json_each(f.response, '$."$permissions"') p JOIN json_each(?7) a ON a.value = p.value))) AS resumable
               FROM platform_storage_files f JOIN platform_storage_buckets b
                 ON b.project_id = f.project_id AND b.id = f.bucket_id AND b.generation = f.bucket_generation
               WHERE f.project_id = ?1 AND f.bucket_id = ?2 AND f.bucket_generation = ?3 AND f.id = ?4"#,
        ).bind_refs([self.project, self.bucket, &self.settings.generation, self.id, actor.bypass(), actor.user_id(), &update]
            .map(D1Type::Text).iter())?.first::<Transfer>(None).await
    }

    async fn lock(&self, actor: &Actor, object: &str, token: &str) -> Result<bool> {
        let grants = actor.role_permissions("create")?;
        let now = Date::now().as_millis();
        let expires = (now + RESERVATION_MS).to_string();
        let lease = (now + LEASE).to_string();
        let now = now.to_string();
        let args = self
            .bucket_args(&grants, actor.bypass())
            .into_iter()
            .chain([object, token, &lease, &now, &expires])
            .map(D1Type::Text)
            .collect::<Vec<_>>();
        let taken = self
            .db
            .prepare(format!(
                "UPDATE platform_storage_files
             SET lock_token = ?8, lock_until_ms = CAST(?9 AS INTEGER), reserved_until_ms = CAST(?11 AS INTEGER)
             WHERE object_key = ?7 AND state = 'uploading' AND multipart = 1
               AND reserved_until_ms >= CAST(?10 AS INTEGER)
               AND (lock_token IS NULL OR lock_until_ms < CAST(?10 AS INTEGER))
               AND EXISTS ({BUCKET_ALLOWED}) RETURNING object_key"
            ))
            .bind_refs(args.iter())?
            .first::<String>(Some("object_key"))
            .await?;
        Ok(taken.is_some())
    }

    async fn process(
        &self,
        request: &Request,
        env: &Env,
        actor: &Actor,
        transfer: &Transfer,
        lock: &str,
        input: PartInput,
    ) -> Result<Response> {
        let object = transfer.object_key.as_str();
        let bucket = env.bucket("FILES")?;
        // Reload the upload ID after taking the lease. A parallel request may
        // have attached it while this one was waiting.
        let attached = self
            .db
            .prepare("SELECT upload_id FROM platform_storage_files WHERE object_key = ?1 AND lock_token = ?2")
            .bind_refs([object, lock].map(D1Type::Text).iter())?
            .first::<Attached>(None)
            .await?;
        let Some(attached) = attached else {
            return file_missing();
        };
        let multipart = if let Some(id) = attached.upload_id {
            bucket.resume_multipart_upload(object, id)?
        } else {
            let upload = bucket.create_multipart_upload(object).execute().await?;
            let id = upload.upload_id().await;
            let saved = self
                .db
                .prepare(
                    "UPDATE platform_storage_files SET upload_id = ?3
                 WHERE object_key = ?1 AND lock_token = ?2 AND state = 'uploading' RETURNING object_key",
                )
                .bind_refs([object, lock, &id].map(D1Type::Text).iter())?
                .first::<String>(Some("object_key"))
                .await?;
            if saved.is_none() {
                if let Err(error) = upload.abort().await {
                    worker::console_error!("Failed to abort unattached multipart upload: {error}");
                }
                return file_missing();
            }
            upload
        };

        let sha = format!("{:x}", Sha256::digest(&input.bytes));
        let md5 = format!("{:x}", Md5::digest(&input.bytes));
        let number = input.range.number;
        let n = i32::from(number);
        let length = input.range.length as i32;
        self.db
            .prepare(format!(
                "INSERT INTO platform_storage_parts (object_key, number, length, sha256, md5)
             SELECT ?1, ?3, ?4, ?5, ?6 WHERE EXISTS ({OWNED})
             ON CONFLICT (object_key, number) DO NOTHING",
            ))
            .bind_refs([
                &D1Type::Text(object),
                &D1Type::Text(lock),
                &D1Type::Integer(n),
                &D1Type::Integer(length),
                &D1Type::Text(&sha),
                &D1Type::Text(&md5),
            ])?
            .run()
            .await?;
        let part = self
            .db
            .prepare(format!(
                "SELECT number, length, sha256, md5, etag FROM platform_storage_parts
             WHERE object_key = ?1 AND number = ?3 AND EXISTS ({OWNED})",
            ))
            .bind_refs([&D1Type::Text(object), &D1Type::Text(lock), &D1Type::Integer(n)])?
            .first::<Part>(None)
            .await?;
        let Some(part) = part else {
            return file_missing();
        };
        if part.sha256 != sha || part.length != input.range.length {
            return conflict("This chunk was already reserved for different bytes.");
        }
        if number == 1 {
            let mime = self
                .db
                .prepare(
                    "UPDATE platform_storage_files SET upload_mime = ?3
                 WHERE object_key = ?1 AND lock_token = ?2 AND state = 'uploading' RETURNING object_key",
                )
                .bind_refs([object, lock, input.mime].map(D1Type::Text).iter())?
                .first::<String>(Some("object_key"))
                .await?;
            if mime.is_none() {
                return file_missing();
            }
        }
        if part.etag.is_none() {
            let received = multipart.upload_part(number, input.bytes).await?;
            let etag = received.etag();
            let saved = self
                .db
                .prepare(format!(
                    "UPDATE platform_storage_parts SET etag = ?4
                 WHERE object_key = ?1 AND number = ?3 AND EXISTS ({OWNED}) RETURNING etag",
                ))
                .bind_refs([&D1Type::Text(object), &D1Type::Text(lock), &D1Type::Integer(n), &D1Type::Text(&etag)])?
                .first::<String>(Some("etag"))
                .await?;
            if saved.is_none() {
                return file_missing();
            }
        }

        let parts = self
            .db
            .prepare(format!(
                "SELECT number, length, sha256, md5, etag FROM platform_storage_parts
             WHERE object_key = ?1 AND etag IS NOT NULL AND EXISTS ({OWNED}) ORDER BY number",
            ))
            .bind_refs([object, lock].map(D1Type::Text).iter())?
            .all()
            .await?
            .results::<Part>()?;
        if parts.is_empty() {
            return file_missing();
        }
        let received = parts.len().min(usize::from(input.range.count.saturating_sub(1))) as i32;
        let now = time();
        let snapshot = self
            .db
            .prepare(
                r#"UPDATE platform_storage_files
               SET response = json_set(response, '$."$updatedAt"', ?4, '$.chunksUploaded', ?3)
               WHERE object_key = ?1 AND lock_token = ?2 AND state = 'uploading' RETURNING response, upload_mime"#,
            )
            .bind_refs([&D1Type::Text(object), &D1Type::Text(lock), &D1Type::Integer(received), &D1Type::Text(&now)])?
            .first::<Snapshot>(None)
            .await?;
        let Some(snapshot) = snapshot else {
            return file_missing();
        };
        if parts.len() != usize::from(input.range.count) {
            return model(&snapshot.response, 201);
        }
        let s3_signature = multipart_signature(&parts)?;
        if parts.iter().map(|part| part.length).sum::<u64>() != input.range.total
            || parts.iter().enumerate().any(|(index, part)| usize::from(part.number) != index + 1)
        {
            return invalid_range();
        }

        let stored = if let Some(object) = bucket.head(object).await? {
            object
        } else {
            let r2_parts = parts
                .into_iter()
                .map(|part| UploadedPart::new(part.number, part.etag.expect("only confirmed parts are selected")))
                .collect::<Vec<_>>();
            match multipart.complete(r2_parts).await {
                Ok(stored) => stored,
                Err(error) => match bucket.head(object).await? {
                    Some(stored) => stored,
                    None => return Err(error),
                },
            }
        };
        if stored.size() != input.range.total {
            return invalid_range();
        }
        // The signature describes the plaintext, so it is computed before the
        // assembled object is compressed.
        let signature = if input.range.count > 1
            && env.var("APP_STORAGE_SIGNATURE").ok().is_some_and(|value| value.to_string() == "local")
        {
            whole_signature(&bucket, object, input.range.total).await?
        } else {
            s3_signature
        };
        // The assembled plaintext is what the policy transforms. Like the
        // single-request path, compression is skipped above the read buffer
        // and encryption is not; chunks are stored as they arrive, so the
        // assembled object is compressed and then encrypted once, when the
        // last part completes. The signature keeps describing the plaintext.
        let policy: Value = serde_json::from_str(&self.settings.response)?;
        let requested = policy["compression"].as_str().unwrap_or(compression::NONE);
        let encrypt = policy["encryption"].as_bool().unwrap_or(true);
        if encrypt && encryption::master_key(env).is_none() {
            return encryption_key_missing(env);
        }
        // Chunk 1 carries the MIME type of the assembled file; fall back to
        // whatever R2 stored when it is unavailable.
        let mut content_type: Option<String> = None;
        let mut algorithm = compression::NONE;
        let mut payload = None;
        if input.range.total <= SINGLE_UPLOAD_LIMIT && requested == compression::GZIP {
            let Some(source) = bucket.get(object).execute().await? else {
                return file_missing();
            };
            if source.size() != input.range.total {
                return invalid_range();
            }
            if snapshot.upload_mime.is_empty() {
                content_type = source.http_metadata().content_type;
            }
            let Some(body) = source.body() else {
                return file_missing();
            };
            payload = Some(
                compression::gzip(&body.bytes().await?)
                    .map_err(|_| worker::Error::RustError("failed to compress the assembled upload".to_owned()))?,
            );
            algorithm = compression::GZIP;
        }
        let mut custom = HashMap::new();
        let size = if encrypt || payload.is_some() {
            let plain = match payload {
                Some(packed) => packed,
                None => {
                    let Some(source) = bucket.get(object).execute().await? else {
                        return file_missing();
                    };
                    if source.size() != input.range.total {
                        return invalid_range();
                    }
                    if snapshot.upload_mime.is_empty() {
                        content_type = source.http_metadata().content_type;
                    }
                    let Some(body) = source.body() else {
                        return file_missing();
                    };
                    body.bytes().await?
                }
            };
            let bytes = if encrypt {
                let envelope = match encryption::Envelope::create(env).await {
                    Ok(envelope) => envelope,
                    Err(_) => {
                        return http::error(500, "general_server_error", "Failed to encrypt the uploaded file.");
                    }
                };
                custom = envelope.fields();
                envelope
                    .encrypt(&plain, 0, true)
                    .await
                    .map_err(|_| worker::Error::RustError("failed to encrypt the assembled upload".to_owned()))?
            } else {
                plain
            };
            let size = bytes.len() as u64;
            let content_type = if snapshot.upload_mime.is_empty() {
                content_type.filter(|value| !value.is_empty())
            } else {
                Some(snapshot.upload_mime.clone())
            };
            let mut put =
                bucket.put(object, bytes).http_metadata(HttpMetadata { content_type, ..HttpMetadata::default() });
            if !custom.is_empty() {
                put = put.custom_metadata(custom);
            }
            if put.execute().await?.is_none() {
                return Err(worker::Error::RustError("R2 did not confirm the transformed upload".to_owned()));
            }
            size
        } else {
            stored.size()
        };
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
            Ok(_) => return Denial::Unauthorized.response(),
            Err(denial) => return denial.response(),
        };
        let grant = fresh.role_permissions("create")?;
        let size = size.to_string();
        let count = input.range.count.to_string();
        // The assembled object is encrypted exactly when the finalize request
        // said so; the model has to say the same, since readers trust it no
        // more than the object's own metadata.
        let encrypted = if encrypt { "true" } else { "false" };
        let ready = self.db.prepare(format!(
            r#"UPDATE platform_storage_files SET state = 'ready', upload_id = NULL, lock_token = NULL, lock_until_ms = 0,
                   response = json_set(response, '$."$updatedAt"', ?12, '$.chunksUploaded', CAST(?9 AS INTEGER),
                                             '$.sizeActual', CAST(?10 AS INTEGER), '$.signature', ?11,
                                             '$.mimeType', upload_mime, '$.compression', ?13,
                                             '$.encryption', json(?14))
               WHERE object_key = ?7 AND lock_token = ?8 AND state = 'uploading' AND upload_mime <> ''
                 AND EXISTS ({BUCKET_ALLOWED}) RETURNING response"#,
        )).bind_refs(self.bucket_args(&grant, fresh.bypass()).into_iter().chain([object, lock, &count, &size, &signature, &now, algorithm, encrypted])
            .map(D1Type::Text).collect::<Vec<_>>().iter())?.first::<String>(Some("response")).await?;
        match ready {
            Some(ready) => model(&ready, 201),
            None => bucket_missing(),
        }
    }
}

#[derive(Deserialize)]
struct Attached {
    upload_id: Option<String>,
}

#[derive(Deserialize)]
struct Snapshot {
    response: String,
    upload_mime: String,
}

async fn release(db: &D1Database, object: &str, token: &str) -> Result<()> {
    db.prepare(
        "UPDATE platform_storage_files SET lock_token = NULL, lock_until_ms = 0
         WHERE object_key = ?1 AND lock_token = ?2",
    )
    .bind_refs([object, token].map(D1Type::Text).iter())?
    .run()
    .await?;
    Ok(())
}

fn multipart_signature(parts: &[Part]) -> Result<String> {
    if let [part] = parts {
        return Ok(part.md5.clone());
    }
    let mut digest = Md5::new();
    for part in parts {
        let mut bytes = [0u8; 16];
        if part.md5.len() != 32 || !part.md5.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(worker::Error::RustError("invalid saved part digest".to_owned()));
        }
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&part.md5[index * 2..index * 2 + 2], 16)
                .map_err(|error| worker::Error::RustError(error.to_string()))?;
        }
        digest.update(bytes);
    }
    Ok(format!("{:x}-{}", digest.finalize(), parts.len()))
}

async fn whole_signature(bucket: &Bucket, key: &str, size: u64) -> Result<String> {
    let object = bucket
        .get(key)
        .execute()
        .await?
        .ok_or_else(|| worker::Error::RustError("completed multipart object disappeared".to_owned()))?;
    let body =
        object.body().ok_or_else(|| worker::Error::RustError("completed multipart object has no body".to_owned()))?;
    let mut stream = body.stream()?;
    let mut digest = Md5::new();
    let mut length = 0u64;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        length += chunk.len() as u64;
        digest.update(chunk);
    }
    if length != size {
        return Err(worker::Error::RustError("completed multipart body size changed".to_owned()));
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn model(response: &str, status: u16) -> Result<Response> {
    Ok(http::json_response(&serde_json::from_str::<Value>(response)?)?.with_status(status))
}

fn conflict(message: &str) -> Result<Response> {
    http::error(409, "general_conflict", message)
}
