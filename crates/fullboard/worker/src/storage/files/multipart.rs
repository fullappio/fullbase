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
    /// Whether this upload's chunks must be encrypted before every R2 part.
    pub encrypt: bool,
}

#[derive(Deserialize)]
struct Transfer {
    object_key: String,
    state: String,
    multipart: u8,
    response: String,
    total_size: u64,
    resumable: u8,
    encryption_envelope: String,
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
    // The envelope is created before the first chunk leaves the Worker and is
    // stored wrapped in D1. Every part is encrypted with it, so neither a
    // chunk nor the assembled object is ever plaintext at rest.
    let envelope = if input.encrypt {
        match encryption::Envelope::create(env).await {
            Ok(envelope) => match envelope.fields_json() {
                Ok(fields) => fields,
                Err(_) => return http::error(500, "general_server_error", "Failed to encrypt the uploaded file."),
            },
            Err(_) => return http::error(500, "general_server_error", "Failed to encrypt the uploaded file."),
        }
    } else {
        String::new()
    };
    let allocated = target.reserve(actor, &new_key, &input.response, &envelope).await?;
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

    async fn reserve(&self, actor: &Actor, key: &str, response: &str, envelope: &str) -> Result<Option<String>> {
        let grants = actor.role_permissions("create")?;
        let expires = (Date::now().as_millis() + RESERVATION_MS).to_string();
        let args = self
            .bucket_args(&grants, actor.bypass())
            .into_iter()
            .chain([self.id, key, &expires, actor.user_id(), response, envelope])
            .map(D1Type::Text)
            .collect::<Vec<_>>();
        self.db
            .prepare(format!(
                "INSERT INTO platform_storage_files
             (project_id, bucket_id, bucket_generation, id, object_key, state, reserved_until_ms, actor_id, response,
              encryption_envelope, multipart, upload_owner)
             SELECT ?1, ?2, ?3, ?7, ?8, 'uploading', CAST(?9 AS INTEGER), ?10, ?11, ?12, 1, ?10
             WHERE EXISTS ({BUCKET_ALLOWED})
             ON CONFLICT(project_id, bucket_id, id) DO NOTHING RETURNING object_key"
            ))
            .bind_refs(args.iter())?
            .first::<String>(Some("object_key"))
            .await
    }

    async fn lookup(&self, actor: &Actor) -> Result<Option<Transfer>> {
        let update = actor.role_permissions("update")?;
        self.db.prepare(
            r#"SELECT f.object_key, f.state, f.multipart, f.response, f.encryption_envelope,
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
        let envelope = if input.encrypt {
            match encryption::Envelope::open_stored(env, &transfer.encryption_envelope).await {
                Ok(Some(envelope)) => Some(envelope),
                _ => {
                    return http::error(
                        500,
                        "general_server_error",
                        "The upload encryption envelope is missing or invalid.",
                    );
                }
            }
        } else {
            None
        };
        let multipart = if let Some(id) = attached.upload_id {
            bucket.resume_multipart_upload(object, id)?
        } else {
            let mut create = bucket.create_multipart_upload(object);
            if let Some(envelope) = &envelope {
                create = create.custom_metadata(envelope.fields());
            }
            if !input.mime.is_empty() {
                create = create.http_metadata(HttpMetadata {
                    content_type: Some(input.mime.to_owned()),
                    ..HttpMetadata::default()
                });
            }
            let upload = create.execute().await?;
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
            let stored = match &envelope {
                Some(envelope) => envelope
                    .encrypt(
                        &input.bytes,
                        input.range.start / encryption::SEGMENT,
                        input.range.number == input.range.count,
                    )
                    .await
                    .map_err(|_| worker::Error::RustError("failed to encrypt the uploaded chunk".to_owned()))?,
                None => input.bytes,
            };
            let received = multipart.upload_part(number, stored).await?;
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
        let expected_size = if input.encrypt { encryption::size(input.range.total) } else { input.range.total };
        if stored.size() != expected_size {
            return invalid_range();
        }
        // The signature describes the plaintext, so it is computed before the
        // assembled object is compressed.
        let signature = if input.range.count > 1
            && env.var("APP_STORAGE_SIGNATURE").ok().is_some_and(|value| value.to_string() == "local")
        {
            whole_signature(&bucket, object, input.range.total, envelope.as_ref()).await?
        } else {
            s3_signature
        };
        // Each chunk was encrypted before it reached R2, so the assembled
        // object is already ciphertext. Compression still applies to the whole
        // plaintext: decrypt the ciphertext in memory, gzip it, and re-encrypt
        // with the same envelope before the single overwrite. No plaintext
        // object is ever written at the final key.
        let policy: Value = serde_json::from_str(&self.settings.response)?;
        let requested = policy["compression"].as_str().unwrap_or(compression::NONE);
        let encrypt = policy["encryption"].as_bool().unwrap_or(true);
        if encrypt != input.encrypt {
            return http::error(500, "general_server_error", "Bucket encryption policy changed during the upload.");
        }
        if encrypt && encryption::master_key(env).is_none() {
            return encryption_key_missing(env);
        }
        let mut algorithm = compression::NONE;
        let mut size = stored.size();
        if input.range.total <= SINGLE_UPLOAD_LIMIT && requested == compression::GZIP {
            let Some(source) = bucket.get(object).execute().await? else {
                return file_missing();
            };
            if source.size() != expected_size {
                return invalid_range();
            }
            let Some(body) = source.body() else {
                return file_missing();
            };
            let stored_bytes = body.bytes().await?;
            let plaintext = if let Some(envelope) = &envelope {
                envelope
                    .decrypt_all(&stored_bytes)
                    .await
                    .map_err(|_| worker::Error::RustError("failed to decrypt the assembled upload".to_owned()))?
            } else {
                stored_bytes
            };
            if plaintext.len() as u64 != input.range.total {
                return invalid_range();
            }
            let packed = compression::gzip(&plaintext)
                .map_err(|_| worker::Error::RustError("failed to compress the assembled upload".to_owned()))?;
            let (bytes, custom) = if let Some(envelope) = &envelope {
                let bytes = envelope
                    .encrypt(&packed, 0, true)
                    .await
                    .map_err(|_| worker::Error::RustError("failed to encrypt the assembled upload".to_owned()))?;
                (bytes, Some(envelope.fields()))
            } else {
                (packed, None)
            };
            let size_after = bytes.len() as u64;
            let content_type = if snapshot.upload_mime.is_empty() {
                source.http_metadata().content_type.filter(|value| !value.is_empty())
            } else {
                Some(snapshot.upload_mime.clone())
            };
            let mut put =
                bucket.put(object, bytes).http_metadata(HttpMetadata { content_type, ..HttpMetadata::default() });
            if let Some(custom) = custom {
                put = put.custom_metadata(custom);
            }
            if put.execute().await?.is_none() {
                return Err(worker::Error::RustError("R2 did not confirm the transformed upload".to_owned()));
            }
            algorithm = compression::GZIP;
            size = size_after;
        } else if let Some(envelope) = &envelope {
            // The multipart creation carried the envelope metadata. If R2
            // dropped it, rewrite the ciphertext with the envelope rather than
            // leaving an object that readers cannot decrypt.
            let fields = envelope.fields();
            let recorded = stored
                .custom_metadata()
                .map(|metadata| fields.iter().all(|(key, value)| metadata.get(key) == Some(value)))
                .unwrap_or(false);
            if !recorded {
                let Some(source) = bucket.get(object).execute().await? else {
                    return file_missing();
                };
                if source.size() != expected_size {
                    return invalid_range();
                }
                let Some(body) = source.body() else {
                    return file_missing();
                };
                let bytes = body.bytes().await?;
                let content_type = if snapshot.upload_mime.is_empty() {
                    source.http_metadata().content_type.filter(|value| !value.is_empty())
                } else {
                    Some(snapshot.upload_mime.clone())
                };
                let stored = bucket
                    .put(object, bytes)
                    .http_metadata(HttpMetadata { content_type, ..HttpMetadata::default() })
                    .custom_metadata(fields)
                    .execute()
                    .await?;
                if stored.is_none() {
                    return Err(worker::Error::RustError("R2 did not confirm the encrypted upload".to_owned()));
                }
            }
        }
        let fresh = caller(request, env, Scope::FilesWrite).await?;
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

async fn whole_signature(
    bucket: &Bucket,
    key: &str,
    size: u64,
    envelope: Option<&encryption::Envelope>,
) -> Result<String> {
    let object = bucket
        .get(key)
        .execute()
        .await?
        .ok_or_else(|| worker::Error::RustError("completed multipart object disappeared".to_owned()))?;
    let body =
        object.body().ok_or_else(|| worker::Error::RustError("completed multipart object has no body".to_owned()))?;
    if let Some(envelope) = envelope {
        let stored = body.bytes().await?;
        let plaintext = envelope
            .decrypt_all(&stored)
            .await
            .map_err(|_| worker::Error::RustError("failed to decrypt the completed multipart upload".to_owned()))?;
        if plaintext.len() as u64 != size {
            return Err(worker::Error::RustError("completed multipart body size changed".to_owned()));
        }
        return Ok(format!("{:x}", Md5::digest(&plaintext)));
    }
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
