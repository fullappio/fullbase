//! S3-compatible gateway on `/v1/s3`.
//!
//! Mirrors `Appwrite\Platform\Modules\S3\Http\S3` (`Base`, `Create`, `Get`,
//! `Delete`): AWS Signature V4 authenticates a standard project API key, the
//! bucket ID is an Appwrite storage bucket, and an object key is the
//! `folder + name` that the Storage API already stores. Objects therefore live
//! in the same D1 rows and R2 objects as the REST upload, and both APIs read
//! each other's files.

use std::borrow::Cow;
use std::collections::HashSet;

use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use md5::{Digest as Md5Digest, Md5};
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Date, Env, HttpMetadata, Method, Range, Request, Response, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
    js_sys::Date as JsDate,
};

use crate::{
    databases::valid_id,
    http, identifiers,
    storage::{encryption, sanitize_svg},
};

mod auth;
mod multipart;
mod xml;

const PREFIX: &str = "/v1/s3";
const TOO_LARGE: &str =
    "This S3 object exceeds the 32 MiB single-request limit; S3 multipart uploads are not supported.";
const FOLDER_DESCRIPTION: &str = "Folder must be `/`-separated segments without empty, `.`, or `..` segments, must not start with `/`, must not contain control characters, and must be at most 2048 characters long including the trailing slash.";
const NOT_SUPPORTED: &str = "This S3 feature is not supported by Appwrite Storage.";
/// Memory ceiling for one buffered request: the reference reads the payload
/// into memory too, but Workers cannot hold an arbitrary object.
const MAX_PUT_BYTES: usize = 32 * 1024 * 1024;
const LIST_LIMIT: usize = 10_000;
const DEFAULT_BUCKET_LIMIT: u64 = 30_000_000;
const FOLDER_MAX_LEN: usize = 2048;
const NAME_MAX_LEN: usize = 1024;
const ANTIVIRUS_LIMIT: u64 = 20_000_000;
/// Objects up to this size are buffered so the response carries an explicit
/// `Content-Length`, like the reference; larger reads stream chunked.
const READ_BUFFER: u64 = 20_000_000;
const RESERVATION_MS: u64 = 15 * 60 * 1000;
const INLINE_MIMES: &str = include_str!("../../../../app/config/storage/mimes.php");
const AMBIGUOUS: [&str; 5] = [
    "application/octet-stream",
    "application/vnd.android.package-archive",
    "application/vnd.ms-opentype",
    "application/zip",
    "font/sfnt",
];
const FORMATS: [(&str, &str); 11] = [
    ("3mf", "model/3mf"),
    ("aar", "application/java-archive"),
    ("apk", "application/vnd.android.package-archive"),
    ("jar", "application/java-archive"),
    ("kmz", "application/vnd.google-earth.kmz"),
    ("msix", "application/msix"),
    ("otf", "font/otf"),
    ("ttf", "font/ttf"),
    ("usdz", "model/vnd.usdz+zip"),
    ("war", "application/java-archive"),
    ("xpi", "application/x-xpinstall"),
];
const BY_EXTENSION: [(&str, &str); 25] = [
    ("avif", "image/avif"),
    ("bmp", "image/bmp"),
    ("css", "text/css"),
    ("csv", "text/csv"),
    ("gif", "image/gif"),
    ("htm", "text/html"),
    ("html", "text/html"),
    ("ico", "image/x-icon"),
    ("jpeg", "image/jpeg"),
    ("jpg", "image/jpeg"),
    ("js", "text/javascript"),
    ("json", "application/json"),
    ("m4v", "video/x-m4v"),
    ("mov", "video/quicktime"),
    ("mp3", "audio/mpeg"),
    ("mp4", "video/mp4"),
    ("pdf", "application/pdf"),
    ("png", "image/png"),
    ("svg", "image/svg+xml"),
    ("txt", "text/plain"),
    ("wasm", "application/wasm"),
    ("webm", "video/webm"),
    ("webp", "image/webp"),
    ("xml", "application/xml"),
    ("zip", "application/zip"),
];

pub fn matches(path: &str) -> bool {
    path == PREFIX || path.starts_with("/v1/s3/")
}

/// An S3 error document, mapped from the reference's exception types.
#[derive(Debug)]
pub(crate) struct Failure {
    pub code: &'static str,
    pub message: String,
    pub status: u16,
}

impl Failure {
    pub(crate) fn new(code: &'static str, message: impl Into<String>, status: u16) -> Self {
        Self { code, message: message.into(), status }
    }
}

pub(crate) fn access_denied(message: &str) -> Failure {
    Failure::new("AccessDenied", message, 403)
}

fn no_such_bucket() -> Failure {
    Failure::new("NoSuchBucket", "Storage bucket with the requested ID could not be found.", 404)
}

fn no_such_key() -> Failure {
    Failure::new("NoSuchKey", "The requested file could not be found.", 404)
}

fn invalid_request(message: impl Into<String>) -> Failure {
    Failure::new("InvalidRequest", message, 400)
}

fn not_implemented(message: &str) -> Failure {
    Failure::new("NotImplemented", message, 501)
}

fn internal_error() -> Failure {
    Failure::new("InternalError", "An internal error occurred.", 500)
}

fn invalid_file_size() -> Failure {
    Failure::new(
        "InvalidRequest",
        "The file size is either not valid or exceeds the maximum allowed size. Please check the file or the value of the _APP_STORAGE_LIMIT environment variable.",
        400,
    )
}

fn malformed(reason: &str) -> Failure {
    invalid_request(format!("Malformed aws-chunked payload. {reason}"))
}

enum Error {
    S3(Failure),
    Worker(worker::Error),
}

impl From<Failure> for Error {
    fn from(failure: Failure) -> Self {
        Self::S3(failure)
    }
}

impl From<worker::Error> for Error {
    fn from(error: worker::Error) -> Self {
        Self::Worker(error)
    }
}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Self::Worker(worker::Error::SerdeJsonError(error))
    }
}

type Outcome<T> = std::result::Result<T, Error>;

pub async fn respond(request: &mut Request, env: &Env) -> Result<Response> {
    let path = request.path();
    let query = request.url()?.query().unwrap_or_default().to_owned();
    let method = request.method();
    match dispatch(request, env, &path, &query, &method).await {
        Ok(response) => Ok(response),
        Err(Error::S3(failure)) => error_response(&failure, &path, &query),
        Err(Error::Worker(error)) => {
            worker::console_error!("S3 request failed: {error}");
            error_response(&internal_error(), &path, &query)
        }
    }
}

struct Plan {
    scopes: &'static [&'static str],
    body: BodyMode,
}

enum BodyMode {
    None,
    Read { soft: bool },
}

/// Route the request without touching its body. The scope list and whether a
/// body is read at all are decided from the method, path, query and the
/// `x-amz-copy-source` header only, so authentication comes first.
fn plan(request: &Request, method: &Method, bucket: &str, key: &str, query: &str) -> Outcome<Option<Plan>> {
    let head = matches!(method, Method::Head)
        || matches!(query_value(query, "x-id", "").as_str(), "HeadObject" | "HeadBucket");
    let write_scope = if key.is_empty() { &["buckets.write"][..] } else { &["files.write"][..] };
    let plan = match method {
        Method::Get | Method::Head => {
            if bucket.is_empty() {
                Plan { scopes: &["buckets.read"], body: BodyMode::None }
            } else if key.is_empty() {
                let bucket_operation =
                    head || has_query(query, "acl") || has_query(query, "location") || unsupported_subresource(query);
                Plan {
                    scopes: if bucket_operation { &["buckets.read"] } else { &["files.read"] },
                    body: BodyMode::None,
                }
            } else {
                Plan { scopes: &["files.read"], body: BodyMode::None }
            }
        }
        Method::Put | Method::Post => {
            if bucket.is_empty() {
                return Err(invalid_request("Bucket is required.").into());
            }
            let copy = request.headers().get("x-amz-copy-source")?.is_some_and(|value| !value.is_empty());
            if unsupported_subresource(query) || has_query(query, "acl") {
                Plan { scopes: write_scope, body: BodyMode::None }
            } else if matches!(method, Method::Post) && key.is_empty() && has_query(query, "delete") {
                // The XML key list is not an object, so the bucket's file-size
                // policy does not apply; only the Worker memory ceiling does.
                Plan { scopes: &["files.write"], body: BodyMode::Read { soft: false } }
            } else if matches!(method, Method::Post) && !key.is_empty() && has_query(query, "uploads") {
                Plan { scopes: &["files.write"], body: BodyMode::None }
            } else if matches!(method, Method::Put)
                && !key.is_empty()
                && !query_value(query, "uploadId", "").is_empty()
                && !query_value(query, "partNumber", "").is_empty()
            {
                Plan { scopes: &["files.write"], body: BodyMode::Read { soft: false } }
            } else if matches!(method, Method::Post)
                && !key.is_empty()
                && !query_value(query, "uploadId", "").is_empty()
            {
                Plan { scopes: &["files.write"], body: BodyMode::Read { soft: false } }
            } else if key.is_empty() {
                Plan { scopes: &["buckets.write"], body: BodyMode::None }
            } else if key.ends_with('/') {
                Plan { scopes: &["files.write"], body: BodyMode::None }
            } else if copy {
                // A copy reads the source bytes, so the key also needs files.read.
                Plan { scopes: &["files.write", "files.read"], body: BodyMode::None }
            } else {
                Plan { scopes: &["files.write"], body: BodyMode::Read { soft: true } }
            }
        }
        Method::Delete => {
            if bucket.is_empty() {
                return Err(invalid_request("Bucket is required.").into());
            }
            Plan { scopes: write_scope, body: BodyMode::None }
        }
        _ => return Ok(None),
    };
    Ok(Some(plan))
}

async fn dispatch(request: &mut Request, env: &Env, path: &str, query: &str, method: &Method) -> Outcome<Response> {
    let (bucket_id, key) = parts(path);
    let Some(plan) = plan(request, method, &bucket_id, &key, query)? else {
        return Ok(http::route_not_found()?);
    };
    let session = Session::open(env, request, query).await?;
    let session = session.authorize(request, plan.scopes).await?;
    let body = match plan.body {
        BodyMode::None => Vec::new(),
        BodyMode::Read { soft } => {
            // The bucket's own limit is checked before buffering; the hard
            // memory ceiling stays in place for buckets without one.
            let maximum = if soft {
                let bucket = session.bucket(&bucket_id).await?;
                bucket.policy["maximumFileSize"].as_u64().filter(|value| *value > 0)
            } else {
                None
            };
            read_body(request, maximum).await?
        }
    };
    if !session.presigned {
        auth::verify_payload(request, &body).map_err(|message| access_denied(message))?;
    }
    match method {
        Method::Get | Method::Head => get(&session, request, path, query, matches!(method, Method::Head)).await,
        Method::Put | Method::Post => put(&session, request, path, query, method, &body).await,
        Method::Delete => delete(&session, path, query).await,
        _ => Ok(http::route_not_found()?),
    }
}

/// Read the body after authentication, streaming it into memory only up to the
/// bucket limit and the Worker memory ceiling.
async fn read_body(request: &mut Request, soft: Option<u64>) -> Outcome<Vec<u8>> {
    let limit = soft.map_or(MAX_PUT_BYTES as u64, |soft| soft.min(MAX_PUT_BYTES as u64));
    let declared = request.headers().get("content-length")?.and_then(|value| value.parse::<u64>().ok()).unwrap_or(0);
    if declared > limit {
        return Err(body_too_large(soft, limit).into());
    }
    let mut body = Vec::new();
    let Ok(mut stream) = request.stream() else {
        return Ok(body);
    };
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if body.len() as u64 + chunk.len() as u64 > limit {
            return Err(body_too_large(soft, limit).into());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn body_too_large(soft: Option<u64>, limit: u64) -> Failure {
    if soft.is_some_and(|soft| soft <= MAX_PUT_BYTES as u64) && soft == Some(limit) {
        invalid_file_size()
    } else {
        not_implemented(TOO_LARGE)
    }
}

struct Session<'a> {
    env: &'a Env,
    db: D1Database,
    project: String,
    query: &'a str,
    presigned: bool,
}

impl<'a> Session<'a> {
    async fn open(env: &'a Env, request: &Request, query: &'a str) -> Outcome<Session<'a>> {
        let db = env.d1("PLATFORM")?;
        let project = selected_project(request, query, &db).await?;
        Ok(Self { env, db, project, query, presigned: false })
    }

    async fn authorize(mut self, request: &Request, required: &[&str]) -> Outcome<Self> {
        match auth::verify(self.env, &self.db, request, self.query, &self.project, required).await? {
            Ok(verified) => {
                self.presigned = verified.presigned;
                Ok(self)
            }
            Err(failure) => Err(failure.into()),
        }
    }

    async fn bucket(&self, id: &str) -> Outcome<Bucket> {
        if !valid_id(id) {
            return Err(no_such_bucket().into());
        }
        let row = self
            .db
            .prepare("SELECT generation, response FROM platform_storage_buckets WHERE project_id = ?1 AND id = ?2")
            .bind_refs([self.project.as_str(), id].map(D1Type::Text).iter())?
            .first::<BucketRow>(None)
            .await?;
        let Some(row) = row else {
            return Err(no_such_bucket().into());
        };
        let policy: Value = serde_json::from_str(&row.response)?;
        if !policy["enabled"].as_bool().unwrap_or(true) {
            return Err(no_such_bucket().into());
        }
        // S3 clients expect stored bytes to match the upload, so settings that
        // rewrite files are refused, exactly like the reference gateway. Every
        // S3 write therefore lands in a bucket whose objects are stored as
        // plaintext and carry `encryption: false` in their model. An object an
        // older policy left encrypted is still read through its own R2
        // envelope below, so a policy change cannot turn it into ciphertext.
        if policy["encryption"].as_bool().unwrap_or(true)
            || policy["compression"].as_str().unwrap_or("none") != "none"
            || policy["stripMetadata"].as_bool().unwrap_or(false)
        {
            return Err(invalid_request(
                "S3 access requires a bucket with encryption, compression and metadata stripping disabled.",
            )
            .into());
        }
        Ok(Bucket { generation: row.generation, policy })
    }

    async fn find_object(&self, bucket_id: &str, bucket: &Bucket, key: &str) -> Outcome<Option<ObjectRow>> {
        let (folder, name) = object_path(key)?;
        let raw = self
            .db
            .prepare(
                r#"SELECT id, object_key, response FROM platform_storage_files
                   WHERE project_id = ?1 AND bucket_id = ?2 AND bucket_generation = ?3 AND state = 'ready'
                     AND coalesce(json_extract(response, '$.folder'), '') = ?4
                     AND coalesce(json_extract(response, '$.name'), id) = ?5
                   ORDER BY rowid LIMIT 1"#,
            )
            .bind_refs([self.project.as_str(), bucket_id, &bucket.generation, &folder, &name].map(D1Type::Text).iter())?
            .first::<RawObject>(None)
            .await?;
        raw.map(ObjectRow::parse).transpose()
    }

    async fn get_object(&self, bucket_id: &str, bucket: &Bucket, key: &str) -> Outcome<ObjectRow> {
        self.find_object(bucket_id, bucket, key).await?.ok_or_else(|| no_such_key().into())
    }

    async fn put_object(
        &self,
        bucket_id: &str,
        bucket: &Bucket,
        key: &str,
        body: &[u8],
        content_type_header: &str,
        metadata: Value,
    ) -> Outcome<ObjectRow> {
        if body.len() > MAX_PUT_BYTES {
            return Err(not_implemented(TOO_LARGE).into());
        }
        let existing = self.find_object(bucket_id, bucket, key).await?;
        let (folder, name) = match &existing {
            Some(file) => (file.folder().to_owned(), file.name().to_owned()),
            None => new_object_path(key)?,
        };
        // The Storage API rebuilds every SVG from its inert allowlist and
        // checks the body against the file extension. The S3 gateway must not
        // store bytes the other upload path would refuse, so apply the same
        // policy here, including copies.
        let detected = sniff(body);
        let mut content_type = content_type(&name, content_type_header, body);
        let mut data = Cow::Borrowed(body);
        if detected == Some("image/svg+xml") || content_type == "image/svg+xml" {
            let sanitized = sanitize_svg(body)
                .map_err(|_| invalid_request("The SVG file is not valid XML or contains unsafe content."))?;
            data = Cow::Owned(sanitized);
            content_type = "image/svg+xml".to_owned();
        }
        let body = data.as_ref();
        let size = body.len() as u64;
        validate_file_constraints(&bucket.policy, &name, size)?;
        validate_content_signature(&bucket.policy, &name, detected.unwrap_or(content_type.as_str()))?;
        validate_antivirus(self.env, &bucket.policy, size)?;
        let signature = format!("{:x}", Md5::digest(body));
        let object_key = format!("fullboard/files/{}", identifiers::mutation_token()?);
        let now = time();

        // R2 and D1 are not one transaction. Register the new version in the
        // cleanup ledger before writing it: a crash before the D1 batch leaves
        // an unreferenced object the collector removes after the deadline, and
        // the successful batch releases the fence in the same transaction that
        // makes the row point at these bytes.
        let deadline = (Date::now().as_millis() + RESERVATION_MS + 300_000).to_string();
        gc_at(&self.db, &object_key, &deadline)?.run().await?;

        let r2 = self.env.bucket("FILES")?;
        let stored = r2
            .put(&object_key, body.to_vec())
            .http_metadata(HttpMetadata { content_type: Some(content_type.clone()), ..HttpMetadata::default() })
            .execute()
            .await;
        match stored {
            Ok(Some(_)) => (),
            Ok(None) => {
                r2.delete(&object_key).await.ok();
                return Err(internal_error().into());
            }
            Err(error) => {
                r2.delete(&object_key).await.ok();
                return Err(error.into());
            }
        }

        match existing {
            Some(file) => {
                let prior = file.object_key.clone();
                let prior_size = file.size();
                let mut model = file.model.clone();
                model["$updatedAt"] = json!(now);
                model["name"] = json!(name);
                model["folder"] = json!(folder);
                model["key"] = json!(format!("{folder}{name}"));
                model["signature"] = json!(signature);
                model["mimeType"] = json!(content_type);
                model["sizeOriginal"] = json!(size);
                model["sizeActual"] = json!(size);
                model["chunksTotal"] = json!(1);
                model["chunksUploaded"] = json!(1);
                model["compression"] = json!("none");
                // The bucket policy check above only admits plaintext buckets,
                // so the replacement is plaintext and the Storage API reads it
                // without an envelope.
                model["encryption"] = json!(false);
                model["metadata"] = metadata;
                let response = serde_json::to_string(&model)?;
                let now_ms = Date::now().as_millis().to_string();

                // One transaction: the guarded row update, the old version's
                // cleanup entry, the bucket total and the new version's fence
                // release. Every effect is conditional on the row update, so a
                // lost race leaves the old object and total untouched and the
                // new bytes queued for the collector.
                let replace = self
                    .db
                    .prepare(
                        "UPDATE platform_storage_files
                         SET object_key = ?6, response = ?7, revision = revision + 1, reserved_until_ms = CAST(?8 AS INTEGER)
                         WHERE project_id = ?1 AND bucket_id = ?2 AND bucket_generation = ?3 AND id = ?4
                           AND object_key = ?5 AND state = 'ready'
                         RETURNING id",
                    )
                    .bind_refs(
                        [
                            self.project.as_str(),
                            bucket_id,
                            &bucket.generation,
                            &file.id,
                            &prior,
                            &object_key,
                            &response,
                            &now_ms,
                        ]
                        .map(D1Type::Text)
                        .iter(),
                    )?;
                let reclaim = self
                    .db
                    .prepare(
                        "INSERT INTO platform_storage_gc (object_key, remove_after_ms)
                         SELECT ?1, 0 WHERE EXISTS (
                             SELECT 1 FROM platform_storage_files
                             WHERE project_id = ?2 AND bucket_id = ?3 AND id = ?4 AND object_key = ?5 AND state = 'ready')",
                    )
                    .bind_refs(
                        [prior.as_str(), self.project.as_str(), bucket_id, &file.id, &object_key]
                            .map(D1Type::Text)
                            .iter(),
                    )?;
                let total = self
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
                            self.project.as_str(),
                            bucket_id,
                            &bucket.generation,
                            &file.id,
                            &object_key,
                            &prior_size.to_string(),
                            &size.to_string(),
                        ]
                        .map(D1Type::Text)
                        .iter(),
                    )?;
                let release = self
                    .db
                    .prepare(
                        "DELETE FROM platform_storage_gc WHERE object_key = ?1 AND EXISTS (
                             SELECT 1 FROM platform_storage_files
                             WHERE project_id = ?2 AND bucket_id = ?3 AND id = ?4 AND object_key = ?1 AND state = 'ready')",
                    )
                    .bind_refs([object_key.as_str(), self.project.as_str(), bucket_id, &file.id].map(D1Type::Text).iter())?;
                let results = self.db.batch(vec![replace, reclaim, total, release]).await?;
                let updated = match results.first() {
                    Some(result) => result.results::<IdRow>()?,
                    None => Vec::new(),
                };
                if updated.is_empty() {
                    // The guarded update lost a race. The fence stays until the
                    // collector removes the unreferenced bytes.
                    return Err(internal_error().into());
                }
                Ok(ObjectRow { id: file.id, object_key, model })
            }
            None => {
                let id = identifiers::unique()?;
                let model = json!({
                    "$id": id,
                    "bucketId": bucket_id,
                    "$createdAt": now,
                    "$updatedAt": now,
                    "$permissions": [],
                    "name": name,
                    "folder": folder,
                    "key": format!("{folder}{name}"),
                    "signature": signature,
                    "mimeType": content_type,
                    "sizeOriginal": size,
                    "sizeActual": size,
                    "chunksTotal": 1,
                    "chunksUploaded": 1,
                    "compression": "none",
                    // Keep the model honest: the object has no R2 envelope, so
                    // the Storage API serves the same bytes S3 stored.
                    "encryption": false,
                    "metadata": metadata,
                });
                let response = serde_json::to_string(&model)?;
                let expires = (Date::now().as_millis() + RESERVATION_MS).to_string();
                let inserted = self
                    .db
                    .prepare(
                        "INSERT INTO platform_storage_files
                         (project_id, bucket_id, bucket_generation, id, object_key, state, reserved_until_ms, actor_id, response)
                         VALUES (?1, ?2, ?3, ?4, ?5, 'uploading', CAST(?6 AS INTEGER), '', ?7)
                         RETURNING id",
                    )
                    .bind_refs(
                        [
                            self.project.as_str(),
                            bucket_id,
                            &bucket.generation,
                            &id,
                            &object_key,
                            &expires,
                            &response,
                        ]
                        .map(D1Type::Text)
                        .iter(),
                    )?
                    .first::<String>(Some("id"))
                    .await?;
                if inserted.is_none() {
                    r2.delete(&object_key).await.ok();
                    return Err(internal_error().into());
                }
                // The `uploading` reservation already fences R2: a crash here
                // is collected after `reserved_until_ms`. Making the row ready
                // fires the total/event trigger in the same transaction that
                // releases the fence.
                let ready = self
                    .db
                    .prepare(
                        "UPDATE platform_storage_files SET state = 'ready'
                         WHERE project_id = ?1 AND bucket_id = ?2 AND id = ?3 AND object_key = ?4 AND state = 'uploading'
                         RETURNING response",
                    )
                    .bind_refs([self.project.as_str(), bucket_id, &id, &object_key].map(D1Type::Text).iter())?;
                let release = self
                    .db
                    .prepare(
                        "DELETE FROM platform_storage_gc WHERE object_key = ?1 AND EXISTS (
                             SELECT 1 FROM platform_storage_files
                             WHERE project_id = ?2 AND bucket_id = ?3 AND id = ?4 AND object_key = ?1 AND state = 'ready')",
                    )
                    .bind_refs([object_key.as_str(), self.project.as_str(), bucket_id, &id].map(D1Type::Text).iter())?;
                let results = self.db.batch(vec![ready, release]).await?;
                let ready = match results.first() {
                    Some(result) => result.results::<ReadyRow>()?,
                    None => Vec::new(),
                };
                let Some(ready) = ready.into_iter().next() else {
                    self.abandon(bucket_id, &id, &object_key).await;
                    return Err(internal_error().into());
                };
                let model: Value = serde_json::from_str(&ready.response)?;
                Ok(ObjectRow { id, object_key, model })
            }
        }
    }

    async fn abandon(&self, bucket_id: &str, id: &str, object_key: &str) {
        let deletion = self
            .db
            .prepare("DELETE FROM platform_storage_files WHERE project_id = ?1 AND bucket_id = ?2 AND id = ?3 AND object_key = ?4")
            .bind_refs([self.project.as_str(), bucket_id, id, object_key].map(D1Type::Text).iter());
        if let Ok(deletion) = deletion {
            deletion.run().await.ok();
        }
        if let Ok(bucket) = self.env.bucket("FILES") {
            bucket.delete(object_key).await.ok();
        }
    }

    async fn remove_object(&self, bucket_id: &str, file: &ObjectRow) -> Outcome<()> {
        let target = "project_id = ?1 AND bucket_id = ?2 AND id = ?3 AND object_key = ?4 AND state = 'ready'";
        let event = self
            .db
            .prepare(format!(
                "INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
                 SELECT ?1, '', 'buckets.' || ?2 || '.files.' || ?3 || '.delete', 'file.delete', 'file/' || ?3,
                        response, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                 FROM platform_storage_files WHERE {target} RETURNING payload"
            ))
            .bind_refs([self.project.as_str(), bucket_id, &file.id, &file.object_key].map(D1Type::Text).iter())?;
        let deletion = self
            .db
            .prepare(format!("DELETE FROM platform_storage_files WHERE {target}"))
            .bind_refs([self.project.as_str(), bucket_id, &file.id, &file.object_key].map(D1Type::Text).iter())?;
        self.db.batch(vec![event, deletion]).await?;
        Ok(())
    }
}

struct Bucket {
    generation: String,
    policy: Value,
}

#[derive(Deserialize)]
struct BucketRow {
    generation: String,
    response: String,
}

#[derive(Deserialize)]
struct IdRow {
    #[allow(dead_code)]
    id: String,
}

#[derive(Deserialize)]
struct ReadyRow {
    response: String,
}

#[derive(Deserialize)]
struct RawObject {
    id: String,
    object_key: String,
    response: String,
}

#[derive(Deserialize)]
struct ResponseRow {
    response: String,
}

struct ObjectRow {
    id: String,
    object_key: String,
    model: Value,
}

impl ObjectRow {
    fn parse(raw: RawObject) -> Outcome<Self> {
        Ok(Self { id: raw.id, object_key: raw.object_key, model: serde_json::from_str(&raw.response)? })
    }

    fn folder(&self) -> &str {
        self.model["folder"].as_str().unwrap_or("")
    }

    fn name(&self) -> &str {
        self.model["name"].as_str().unwrap_or(&self.id)
    }

    fn signature(&self) -> &str {
        self.model["signature"].as_str().unwrap_or("")
    }

    fn mime_type(&self) -> &str {
        self.model["mimeType"].as_str().unwrap_or("application/octet-stream")
    }

    fn size(&self) -> u64 {
        self.model["sizeOriginal"].as_u64().unwrap_or(0)
    }

    fn updated_at(&self) -> &str {
        self.model["$updatedAt"].as_str().or_else(|| self.model["$createdAt"].as_str()).unwrap_or("")
    }

    fn metadata(&self) -> &Value {
        self.model.get("metadata").unwrap_or(&Value::Null)
    }
}

// ---------------------------------------------------------------------------
// Routing helpers
// ---------------------------------------------------------------------------

/// PHP `parse_str`: `+` is a space and duplicate scalars keep the last value.
pub(crate) fn query_pairs(raw: &str) -> Vec<(String, String)> {
    if raw.is_empty() {
        return Vec::new();
    }
    raw.split('&')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let (name, value) = part.split_once('=').unwrap_or((part, ""));
            (raw_decode(name), raw_decode(value))
        })
        .collect()
}

fn form_decode(value: &str) -> String {
    percent_decode_str(&value.replace('+', " ")).decode_utf8_lossy().into_owned()
}

fn query_value(raw: &str, key: &str, default: &str) -> String {
    let mut found = None;
    for part in raw.split('&').filter(|part| !part.is_empty()) {
        let (name, value) = part.split_once('=').unwrap_or((part, ""));
        if form_decode(name) == key {
            found = Some(form_decode(value));
        }
    }
    found.unwrap_or_else(|| default.to_owned())
}

fn has_query(raw: &str, key: &str) -> bool {
    raw.split('&').filter(|part| !part.is_empty()).any(|part| {
        let (name, _) = part.split_once('=').unwrap_or((part, ""));
        form_decode(name) == key
    })
}

fn raw_decode(value: &str) -> String {
    percent_decode_str(value).decode_utf8_lossy().into_owned()
}

fn parts(path: &str) -> (String, String) {
    let path = raw_decode(path);
    if path == PREFIX {
        return (String::new(), String::new());
    }
    let tail = path.strip_prefix(PREFIX).unwrap_or_default().trim_start_matches('/');
    match tail.split_once('/') {
        Some((bucket, key)) => (bucket.to_owned(), key.to_owned()),
        None => (tail.to_owned(), String::new()),
    }
}

/// Query keys the reference accepts. Anything else is an S3 feature Appwrite
/// Storage does not implement and is refused before it can write or delete.
fn unsupported_subresource(raw: &str) -> bool {
    const ALLOWED: [&str; 30] = [
        "X-Amz-Algorithm",
        "X-Amz-Content-Sha256",
        "X-Amz-Credential",
        "X-Amz-Date",
        "X-Amz-Expires",
        "X-Amz-Signature",
        "X-Amz-SignedHeaders",
        "acl",
        "continuation-token",
        "delete",
        "delimiter",
        "encoding-type",
        "fetch-owner",
        "list-type",
        "location",
        "marker",
        "max-keys",
        "partNumber",
        "prefix",
        "response-cache-control",
        "response-content-disposition",
        "response-content-encoding",
        "response-content-language",
        "response-content-type",
        "response-expires",
        "start-after",
        "uploadId",
        "uploads",
        "versionId",
        "x-id",
    ];
    raw.split('&').filter(|part| !part.is_empty()).any(|part| {
        let (name, _) = part.split_once('=').unwrap_or((part, ""));
        !ALLOWED.contains(&form_decode(name).as_str())
    })
}

async fn selected_project(request: &Request, query: &str, db: &D1Database) -> Result<String> {
    let mut id = request.headers().get("x-appwrite-project")?.unwrap_or_default();
    if id.is_empty() {
        id = query_value(query, "project", "");
    }
    if id.is_empty() {
        id = auth::credential_project(request, query);
    }
    if id.is_empty() || id == "console" {
        return Ok("console".to_owned());
    }
    let present = db
        .prepare("SELECT 1 AS present FROM platform_projects WHERE id = ?1")
        .bind_refs([&D1Type::Text(&id)])?
        .first::<u8>(Some("present"))
        .await?;
    Ok(if present == Some(1) { id } else { String::new() })
}

// ---------------------------------------------------------------------------
// GET / HEAD
// ---------------------------------------------------------------------------

async fn get(session: &Session<'_>, request: &Request, path: &str, query: &str, head: bool) -> Outcome<Response> {
    let (bucket_id, key) = parts(path);
    let is_head = head || matches!(query_value(query, "x-id", "").as_str(), "HeadObject" | "HeadBucket");

    if bucket_id.is_empty() {
        if is_head {
            return empty(200);
        }
        return list_buckets(&session).await;
    }

    if key.is_empty() {
        let bucket = session.bucket(&bucket_id).await?;
        if is_head {
            return empty(200);
        }
        if has_query(query, "acl") {
            return xml_response(xml::access_control_policy(), 200);
        }
        if has_query(query, "location") {
            return xml_response(xml::bucket_location("us-east-1"), 200);
        }
        if unsupported_subresource(query) {
            return Err(not_implemented(NOT_SUPPORTED).into());
        }
        if has_query(query, "uploads") {
            return multipart::list_uploads(session, &bucket_id, &bucket).await;
        }
        return list_objects(&session, &bucket_id, &bucket).await;
    }

    let bucket = session.bucket(&bucket_id).await?;
    if !query_value(query, "uploadId", "").is_empty() {
        return multipart::list_parts(session, &bucket_id, &bucket, &key, query).await;
    }
    let object = session.get_object(&bucket_id, &bucket, &key).await?;
    if has_query(query, "acl") {
        return xml_response(xml::access_control_policy(), 200);
    }
    if unsupported_subresource(query) {
        return Err(not_implemented(NOT_SUPPORTED).into());
    }
    serve_object(session.env, request, query, &object, is_head).await
}

async fn list_buckets(session: &Session<'_>) -> Outcome<Response> {
    let rows = session
        .db
        .prepare("SELECT id, response FROM platform_storage_buckets WHERE project_id = ?1 ORDER BY rowid LIMIT 1000")
        .bind_refs([&D1Type::Text(&session.project)])?
        .all()
        .await?
        .results::<BucketListRow>()?;
    let buckets = rows
        .into_iter()
        .map(|row| {
            let created = serde_json::from_str::<Value>(&row.response)
                .ok()
                .and_then(|model| model["$createdAt"].as_str().map(str::to_owned))
                .unwrap_or_default();
            (row.id, created)
        })
        .collect::<Vec<_>>();
    xml_response(xml::list_buckets(&buckets), 200)
}

#[derive(Deserialize)]
struct BucketListRow {
    id: String,
    response: String,
}

async fn list_objects(session: &Session<'_>, bucket_id: &str, bucket: &Bucket) -> Outcome<Response> {
    let rows = session
        .db
        .prepare(format!(
            "SELECT response FROM platform_storage_files
             WHERE project_id = ?1 AND bucket_id = ?2 AND bucket_generation = ?3 AND state = 'ready'
             ORDER BY rowid LIMIT {LIST_LIMIT}"
        ))
        .bind_refs([session.project.as_str(), bucket_id, &bucket.generation].map(D1Type::Text).iter())?
        .all()
        .await?
        .results::<ResponseRow>()?;
    let mut seen = HashSet::new();
    let mut objects = Vec::new();
    for row in rows {
        let model: Value = serde_json::from_str(&row.response)?;
        let key = format!("{}{}", model["folder"].as_str().unwrap_or(""), model["name"].as_str().unwrap_or(""));
        // Storage allows duplicate names; a listing keeps the oldest file per key.
        if !seen.insert(key.clone()) {
            continue;
        }
        objects.push(xml::Object {
            key,
            last_modified: model["$updatedAt"]
                .as_str()
                .or_else(|| model["$createdAt"].as_str())
                .unwrap_or("")
                .to_owned(),
            etag: model["signature"].as_str().unwrap_or("").to_owned(),
            size: model["sizeOriginal"].as_u64().unwrap_or(0),
        });
    }
    let prefix = query_value(session.query, "prefix", "");
    let delimiter = query_value(session.query, "delimiter", "");
    let max_keys = parse_int(&query_value(session.query, "max-keys", "1000"));
    if query_value(session.query, "list-type", "") == "2" {
        return xml_response(
            xml::list_objects_v2(
                bucket_id,
                &objects,
                &prefix,
                &delimiter,
                max_keys,
                &query_value(session.query, "continuation-token", ""),
                &query_value(session.query, "start-after", ""),
            ),
            200,
        );
    }
    xml_response(
        xml::list_objects(
            bucket_id,
            &objects,
            &prefix,
            &delimiter,
            max_keys,
            &query_value(session.query, "marker", ""),
        ),
        200,
    )
}

async fn serve_object(
    env: &Env,
    request: &Request,
    query: &str,
    object: &ObjectRow,
    is_head: bool,
) -> Outcome<Response> {
    let size = object.size();
    let etag = format!("\"{}\"", object.signature());
    let if_none_match = request.headers().get("if-none-match")?.unwrap_or_default();
    let if_match = request.headers().get("if-match")?.unwrap_or_default();
    let range = parse_range(&request.headers().get("range")?.unwrap_or_default(), size);

    if if_none_match == etag {
        let mut response = Response::empty()?.with_status(304);
        apply_content_headers(response.headers_mut(), query, object)?;
        response.headers_mut().set("ETag", &etag)?;
        return Ok(response);
    }
    if !if_match.is_empty() && if_match != etag {
        return Err(Failure::new(
            "PreconditionFailed",
            "At least one of the pre-conditions you specified did not hold.",
            412,
        )
        .into());
    }
    let range = match range {
        ParsedRange::None => None,
        ParsedRange::Range(start, end) => Some((start, end)),
        ParsedRange::Unsatisfiable => {
            let resource = request_resource(request, query);
            let body = xml::error(
                "InvalidRange",
                "The requested range is not satisfiable.",
                &resource,
                &identifiers::random_hex::<8>()?,
            );
            let mut response = xml_response(body, 416)?;
            response.headers_mut().set("Content-Range", &format!("bytes */{size}"))?;
            return Ok(response);
        }
    };

    let (mut response, buffered) = if is_head || size == 0 && range.is_none() {
        (Response::empty()?, true)
    } else {
        let r2 = env.bucket("FILES")?;
        let envelope = object_envelope(env, &r2, &object.object_key).await?;
        match (envelope, range) {
            // Segmented objects are addressed through the encrypted envelope:
            // read the segments the range falls in, decrypt, then slice the
            // plaintext. `sizeOriginal` and the Range headers stay plaintext.
            (Some(envelope), Some((start, end))) => {
                let first = start / encryption::SEGMENT;
                let last = end / encryption::SEGMENT;
                let length = encryption::offset(last - first + 1);
                let Some(stored) = r2
                    .get(object.object_key.clone())
                    .range(Range::OffsetWithLength { offset: encryption::offset(first), length })
                    .execute()
                    .await?
                else {
                    return Err(internal_error().into());
                };
                let Some(body) = stored.body() else {
                    return Err(internal_error().into());
                };
                let stored = body.bytes().await?;
                let last_segment = last == encryption::segments(size) - 1;
                let plaintext =
                    envelope.decrypt(&stored, first, last_segment).await.map_err(|_| decryption_failed())?;
                let from = usize::try_from(start - first * encryption::SEGMENT).map_err(|_| decryption_failed())?;
                let to =
                    usize::try_from(end - start).map(|length| from + length + 1).map_err(|_| decryption_failed())?;
                let slice = plaintext.get(from..to).ok_or_else(decryption_failed)?;
                (Response::from_bytes(slice.to_vec())?, true)
            }
            (Some(envelope), None) => {
                let Some(stored) = r2.get(object.object_key.clone()).execute().await? else {
                    return Err(internal_error().into());
                };
                let Some(body) = stored.body() else {
                    return Err(internal_error().into());
                };
                let plaintext = envelope.decrypt_all(&body.bytes().await?).await.map_err(|_| decryption_failed())?;
                if plaintext.len() as u64 != size {
                    return Err(internal_error().into());
                }
                (Response::from_bytes(plaintext)?, true)
            }
            (None, _) => {
                let length = range.map_or(size, |(start, end)| end - start + 1);
                let mut get = r2.get(object.object_key.clone());
                if let Some((start, end)) = range {
                    get = get.range(Range::OffsetWithLength { offset: start, length: end - start + 1 });
                }
                let Some(stored) = get.execute().await? else {
                    return Err(internal_error().into());
                };
                let Some(body) = stored.body() else {
                    return Err(internal_error().into());
                };
                if length <= READ_BUFFER {
                    let bytes = body.bytes().await?;
                    if bytes.len() as u64 != length {
                        return Err(internal_error().into());
                    }
                    (Response::from_bytes(bytes)?, true)
                } else {
                    (Response::from_stream(body.stream()?)?, false)
                }
            }
        }
    };
    response = response.with_status(if range.is_some() { 206 } else { 200 });
    apply_content_headers(response.headers_mut(), query, object)?;
    let headers = response.headers_mut();
    headers.set("ETag", &etag)?;
    headers.set("Accept-Ranges", "bytes")?;
    if let Some(last_modified) = http_date(object.updated_at()) {
        headers.set("Last-Modified", &last_modified)?;
    }
    apply_metadata_headers(headers, query, object)?;
    match range {
        Some((start, end)) => {
            headers.set("Content-Range", &format!("bytes {start}-{end}/{size}"))?;
            if buffered {
                headers.set("Content-Length", &(end - start + 1).to_string())?;
            }
        }
        None => {
            if buffered {
                headers.set("Content-Length", &size.to_string())?;
            }
        }
    }
    Ok(response)
}

fn apply_content_headers(headers: &mut worker::Headers, query: &str, object: &ObjectRow) -> Result<()> {
    let stored = object.mime_type();
    let override_type = query_value(query, "response-content-type", "");
    let content_type = if override_type.is_empty() { stored.to_owned() } else { override_type };
    let stored_disposition = object.metadata()["contentDisposition"].as_str().unwrap_or("").to_owned();
    let override_disposition = query_value(query, "response-content-disposition", "");
    let disposition = if override_disposition.is_empty() { stored_disposition } else { override_disposition };

    headers.set("Content-Type", &content_type)?;
    headers.set("Content-Security-Policy", "script-src 'none';")?;
    headers.set("X-Content-Type-Options", "nosniff")?;
    if requires_attachment(&[stored, content_type.as_str()]) {
        headers.set("Content-Disposition", &attachment_disposition(object.name()))?;
    } else if !disposition.is_empty() {
        headers.set("Content-Disposition", &disposition)?;
    }
    Ok(())
}

fn apply_metadata_headers(headers: &mut worker::Headers, query: &str, object: &ObjectRow) -> Result<()> {
    if let Some(user) = object.metadata()["userMetadata"].as_object() {
        for (name, value) in user {
            if let Some(value) = value.as_str() {
                headers.set(&format!("x-amz-meta-{name}"), value).ok();
            }
        }
    }
    for (attribute, header) in [
        ("cacheControl", "Cache-Control"),
        ("contentEncoding", "Content-Encoding"),
        ("contentLanguage", "Content-Language"),
        ("expires", "Expires"),
    ] {
        if let Some(value) = object.metadata()[attribute].as_str().filter(|value| !value.is_empty()) {
            headers.set(header, value)?;
        }
    }
    for (parameter, header) in [
        ("response-cache-control", "Cache-Control"),
        ("response-content-encoding", "Content-Encoding"),
        ("response-content-language", "Content-Language"),
        ("response-expires", "Expires"),
    ] {
        let value = query_value(query, parameter, "");
        if !value.is_empty() {
            headers.set(header, &value)?;
        }
    }
    Ok(())
}

/// `Get.php` forces a download for anything outside the inline MIME list and
/// for SVG, whatever the stored or overridden type says.
fn requires_attachment(content_types: &[&str]) -> bool {
    let mimes = INLINE_MIMES.lines().filter_map(|line| line.split('"').nth(1)).collect::<Vec<_>>();
    for content_type in content_types {
        let normalized = content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        if normalized.is_empty() || normalized == "image/svg+xml" || !mimes.iter().any(|mime| *mime == normalized) {
            return true;
        }
    }
    false
}

fn attachment_disposition(name: &str) -> String {
    let safe = name
        .chars()
        .map(|character| {
            if character.is_ascii_graphic() && !matches!(character, '\\' | '"') || character == ' ' {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    let encoded = utf8_percent_encode(name, NON_ALPHANUMERIC);
    format!("attachment; filename=\"{safe}\"; filename*=UTF-8''{encoded}")
}

fn http_date(value: &str) -> Option<String> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|date| date.with_timezone(&Utc).format("%a, %d %b %Y %H:%M:%S GMT").to_string())
}

// ---------------------------------------------------------------------------
// PUT / POST
// ---------------------------------------------------------------------------

async fn put(
    session: &Session<'_>,
    request: &Request,
    path: &str,
    query: &str,
    method: &Method,
    body: &[u8],
) -> Outcome<Response> {
    let (bucket_id, key) = parts(path);
    if bucket_id.is_empty() {
        return Err(invalid_request("Bucket is required.").into());
    }

    if unsupported_subresource(query) {
        return Err(not_implemented(NOT_SUPPORTED).into());
    }

    if has_query(query, "acl") {
        let bucket = session.bucket(&bucket_id).await?;
        if !key.is_empty() {
            session.get_object(&bucket_id, &bucket, &key).await?;
        }
        return empty(200);
    }

    if matches!(method, Method::Post) && key.is_empty() && has_query(query, "delete") {
        let bucket = session.bucket(&bucket_id).await?;
        return delete_objects(&session, request, &bucket_id, &bucket, body).await;
    }

    if matches!(method, Method::Post) && !key.is_empty() && has_query(query, "uploads") {
        let bucket = session.bucket(&bucket_id).await?;
        return multipart::initiate(session, request, &bucket_id, &bucket, &key).await;
    }

    if matches!(method, Method::Put)
        && !key.is_empty()
        && !query_value(query, "uploadId", "").is_empty()
        && !query_value(query, "partNumber", "").is_empty()
    {
        let bucket = session.bucket(&bucket_id).await?;
        return multipart::upload_part(session, request, &bucket_id, &bucket, &key, query, body).await;
    }

    if matches!(method, Method::Post) && !key.is_empty() && !query_value(query, "uploadId", "").is_empty() {
        let bucket = session.bucket(&bucket_id).await?;
        return multipart::complete(session, request, &bucket_id, &bucket, &key, query, body).await;
    }

    if key.is_empty() {
        return create_bucket(&session, &bucket_id).await;
    }

    let bucket = session.bucket(&bucket_id).await?;

    if key.ends_with('/') {
        if !request.headers().get("x-amz-copy-source")?.unwrap_or_default().is_empty() {
            return Err(not_implemented("Copying to an S3 folder marker is not supported.").into());
        }
        object_path(&format!("{key}.folder"))?;
        return empty(200);
    }

    let copy_source = request.headers().get("x-amz-copy-source")?.unwrap_or_default();
    if copy_source.is_empty() {
        let payload = request_body(request, body)?;
        let header = request.headers().get("content-type")?.unwrap_or_default();
        let file = session.put_object(&bucket_id, &bucket, &key, &payload, &header, request_metadata(request)?).await?;
        let mut response = empty(200)?;
        response.headers_mut().set("ETag", &format!("\"{}\"", file.signature()))?;
        Ok(response)
    } else {
        copy_object(&session, &bucket_id, &bucket, &key, &copy_source, request).await
    }
}

async fn create_bucket(session: &Session<'_>, bucket_id: &str) -> Outcome<Response> {
    if !valid_id(bucket_id) {
        return Err(invalid_request(
            "Value must be a valid UID. A valid UID must be at most 36 characters, start with a letter or number, and contain only letters, numbers, or the following characters: . - _",
        )
        .into());
    }
    let now = time();
    let response = serde_json::to_string(&json!({
        "$id": bucket_id,
        "$createdAt": now,
        "$updatedAt": now,
        "$permissions": [],
        "name": bucket_id,
        "maximumFileSize": DEFAULT_BUCKET_LIMIT,
        "allowedFileExtensions": [],
        "fileSecurity": false,
        "enabled": true,
        "compression": "none",
        "encryption": false,
        "antivirus": false,
        "transformations": true,
        "stripMetadata": false,
        "totalSize": 0,
    }))?;
    let generation = identifiers::mutation_token()?;
    let created = session
        .db
        .prepare(
            "INSERT INTO platform_storage_buckets (project_id, id, generation, response, policy_revision)
             VALUES (?1, ?2, ?3, ?4, 1)
             ON CONFLICT (project_id, id) DO NOTHING
             RETURNING id",
        )
        .bind_refs([session.project.as_str(), bucket_id, &generation, &response].map(D1Type::Text).iter())?
        .first::<String>(Some("id"))
        .await?;
    if created.is_none() {
        return Err(Failure::new(
            "BucketAlreadyOwnedByYou",
            "A storage bucket with the requested ID already exists. Try again with a different ID or use ID.unique() to generate a unique ID.",
            409,
        )
        .into());
    }
    empty(200)
}

async fn copy_object(
    session: &Session<'_>,
    bucket_id: &str,
    bucket: &Bucket,
    key: &str,
    copy_source: &str,
    request: &Request,
) -> Outcome<Response> {
    // Copy reads the source bytes, so the key must also hold files.read.
    let source = raw_decode(copy_source.trim_start_matches('/'));
    let (source_bucket_id, source_key) = source.split_once('/').unwrap_or((source.as_str(), ""));
    let source_bucket = session.bucket(source_bucket_id).await?;
    let source_file = session.get_object(source_bucket_id, &source_bucket, source_key).await?;
    let maximum = bucket.policy["maximumFileSize"].as_u64().unwrap_or(0);
    if maximum > 0 && source_file.size() > maximum {
        return Err(Failure::new("InvalidRequest", "Copied file size not allowed", 400).into());
    }
    let metadata =
        if request.headers().get("x-amz-metadata-directive")?.unwrap_or_default().to_ascii_uppercase() == "REPLACE" {
            request_metadata(request)?
        } else {
            source_file.metadata().clone()
        };
    let bytes = read_object(session.env, &source_file).await?;
    let file = session.put_object(bucket_id, bucket, key, &bytes, source_file.mime_type(), metadata).await?;
    xml_response(xml::copy_object(file.signature(), file.updated_at()), 200)
}

async fn delete_objects(
    session: &Session<'_>,
    request: &Request,
    bucket_id: &str,
    bucket: &Bucket,
    body: &[u8],
) -> Outcome<Response> {
    let payload = request_body(request, body)?;
    let payload = String::from_utf8_lossy(&payload);
    let keys = delete_object_keys(&payload);
    let quiet = delete_quiet(&payload);
    let mut deleted = Vec::new();
    for key in keys {
        if let Some(file) = session.find_object(bucket_id, bucket, &key).await? {
            session.remove_object(bucket_id, &file).await?;
        }
        deleted.push(key);
    }
    xml_response(xml::delete_objects(&deleted, quiet), 200)
}

async fn read_object(env: &Env, object: &ObjectRow) -> Outcome<Vec<u8>> {
    let r2 = env.bucket("FILES")?;
    let envelope = object_envelope(env, &r2, &object.object_key).await?;
    let Some(stored) = r2.get(object.object_key.clone()).execute().await? else {
        return Err(internal_error().into());
    };
    let Some(body) = stored.body() else {
        return Err(internal_error().into());
    };
    let bytes = body.bytes().await?;
    let bytes = match envelope {
        Some(envelope) => envelope.decrypt_all(&bytes).await.map_err(|_| decryption_failed())?,
        None => bytes,
    };
    if bytes.len() as u64 != object.size() {
        return Err(internal_error().into());
    }
    Ok(bytes)
}

/// The encryption envelope stored beside an object, if it has one. The
/// Storage API records the envelope in R2 custom metadata, so a bucket policy
/// change never changes how an older object is read.
async fn object_envelope(env: &Env, r2: &worker::Bucket, object_key: &str) -> Outcome<Option<encryption::Envelope>> {
    let Some(head) = r2.head(object_key.to_owned()).await? else {
        return Err(internal_error().into());
    };
    match encryption::Envelope::open(env, &head.custom_metadata()?).await {
        Ok(envelope) => Ok(envelope),
        Err(_) => Err(decryption_failed().into()),
    }
}

fn decryption_failed() -> Failure {
    Failure::new("InternalError", "Failed to decrypt the stored file.", 500)
}

// ---------------------------------------------------------------------------
// DELETE
// ---------------------------------------------------------------------------

async fn delete(session: &Session<'_>, path: &str, query: &str) -> Outcome<Response> {
    let (bucket_id, key) = parts(path);
    if bucket_id.is_empty() {
        return Err(invalid_request("Bucket is required.").into());
    }

    if unsupported_subresource(query) {
        return Err(not_implemented(NOT_SUPPORTED).into());
    }

    if key.is_empty() {
        let bucket = session.bucket(&bucket_id).await?;
        let present = session
            .db
            .prepare(
                "SELECT 1 AS present FROM platform_storage_files
                 WHERE project_id = ?1 AND bucket_id = ?2 AND bucket_generation = ?3 LIMIT 1",
            )
            .bind_refs([session.project.as_str(), &bucket_id, &bucket.generation].map(D1Type::Text).iter())?
            .first::<u8>(Some("present"))
            .await?;
        if present == Some(1) {
            return Err(Failure::new("BucketNotEmpty", "The bucket you tried to delete is not empty.", 409).into());
        }
        let event = session
            .db
            .prepare(
                "INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
                 SELECT project_id, '', 'buckets.' || id || '.delete', 'bucket.delete', 'bucket/' || id,
                        response, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                 FROM platform_storage_buckets WHERE project_id = ?1 AND id = ?2 AND generation = ?3
                 RETURNING payload",
            )
            .bind_refs([session.project.as_str(), &bucket_id, &bucket.generation].map(D1Type::Text).iter())?;
        let deletion = session
            .db
            .prepare("DELETE FROM platform_storage_buckets WHERE project_id = ?1 AND id = ?2 AND generation = ?3")
            .bind_refs([session.project.as_str(), &bucket_id, &bucket.generation].map(D1Type::Text).iter())?;
        session.db.batch(vec![event, deletion]).await?;
        return empty(204);
    }

    let bucket = session.bucket(&bucket_id).await?;
    if key.ends_with('/') {
        return empty(204);
    }
    if !query_value(query, "uploadId", "").is_empty() {
        multipart::abort(session, &bucket_id, &bucket, &key, query).await?;
        return empty(204);
    }
    if let Some(file) = session.find_object(&bucket_id, &bucket, &key).await? {
        session.remove_object(&bucket_id, &file).await?;
    }
    empty(204)
}

// ---------------------------------------------------------------------------
// Storage mapping
// ---------------------------------------------------------------------------

fn object_path(key: &str) -> std::result::Result<(String, String), Failure> {
    let (folder, name) = match key.rfind('/') {
        Some(position) => (&key[..=position], &key[position + 1..]),
        None => ("", key),
    };
    if name.is_empty() || !valid_folder(folder) {
        return Err(invalid_request(FOLDER_DESCRIPTION));
    }
    Ok((normalize_folder(folder), name.to_owned()))
}

/// Only new objects are validated, so earlier names stay readable and
/// deletable.
fn new_object_path(key: &str) -> std::result::Result<(String, String), Failure> {
    let (folder, name) = object_path(key)?;
    if name.len() > NAME_MAX_LEN || name.bytes().any(|byte| byte < 32 || byte == 127) {
        return Err(invalid_request(format!(
            "File name must be at most {NAME_MAX_LEN} bytes and must not contain control characters."
        )));
    }
    Ok((folder, name))
}

fn valid_folder(folder: &str) -> bool {
    if folder.is_empty() {
        return true;
    }
    if normalize_folder(folder).len() > FOLDER_MAX_LEN {
        return false;
    }
    if folder.bytes().any(|byte| byte < 32 || byte == 127) {
        return false;
    }
    let trimmed = folder.strip_suffix('/').unwrap_or(folder);
    if trimmed.is_empty() {
        return false;
    }
    trimmed.split('/').all(|segment| !matches!(segment, "" | "." | ".."))
}

fn normalize_folder(folder: &str) -> String {
    if folder.is_empty() {
        String::new()
    } else if folder.ends_with('/') {
        folder.to_owned()
    } else {
        format!("{folder}/")
    }
}

fn validate_file_constraints(policy: &Value, name: &str, size: u64) -> std::result::Result<(), Failure> {
    let maximum_file_size = policy["maximumFileSize"].as_u64().unwrap_or(0);
    if maximum_file_size > 0 && size > maximum_file_size {
        return Err(invalid_file_size());
    }
    let allowed = policy["allowedFileExtensions"].as_array().map(Vec::as_slice).unwrap_or_default();
    if !allowed.is_empty() {
        let extension = name.rsplit_once('.').map(|(_, extension)| extension.to_ascii_lowercase()).unwrap_or_default();
        let permitted = !extension.is_empty()
            && allowed
                .iter()
                .filter_map(Value::as_str)
                .any(|value| value.trim_start_matches('.').eq_ignore_ascii_case(&extension));
        if !permitted {
            return Err(invalid_request("File extension not allowed"));
        }
    }
    Ok(())
}

/// The upload path only sniffs the content of extensions whose container is
/// unambiguous (`signature_matches` in `storage/files/upload.rs`). A signed
/// extension with a different payload is refused, so an S3 client cannot park
/// an executable or a renamed image behind a trusted extension.
fn validate_content_signature(policy: &Value, name: &str, mime_type: &str) -> std::result::Result<(), Failure> {
    let allowed = policy["allowedFileExtensions"].as_array().map(Vec::as_slice).unwrap_or_default();
    if allowed.is_empty() {
        return Ok(());
    }
    if !signature_matches(name, mime_type) {
        return Err(invalid_request("File extension not allowed"));
    }
    Ok(())
}

fn signature_matches(name: &str, mime_type: &str) -> bool {
    let extension = name.rsplit_once('.').map(|(_, extension)| extension.to_ascii_lowercase()).unwrap_or_default();
    match extension.as_str() {
        "png" => mime_type == "image/png",
        "jpg" | "jpeg" => mime_type == "image/jpeg",
        "gif" => mime_type == "image/gif",
        "webp" => mime_type == "image/webp",
        "pdf" => mime_type == "application/pdf",
        "svg" => mime_type == "image/svg+xml",
        "zip" => mime_type == "application/zip",
        "mp4" => mime_type == "video/mp4",
        _ => true,
    }
}

fn validate_antivirus(env: &Env, policy: &Value, size: u64) -> std::result::Result<(), Failure> {
    let scanning = env.var("APP_STORAGE_ANTIVIRUS").ok().is_some_and(|value| value.to_string() == "enabled");
    if scanning && policy["antivirus"].as_bool().unwrap_or(true) && size <= ANTIVIRUS_LIMIT {
        return Err(invalid_request("S3 writes require a bucket with antivirus disabled."));
    }
    Ok(())
}

fn content_type(name: &str, header: &str, body: &[u8]) -> String {
    let normalized = header.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let normalized =
        if normalized == "binary/octet-stream" { "application/octet-stream".to_owned() } else { normalized };
    let extension = name.rsplit_once('.').map(|(_, extension)| extension.to_ascii_lowercase()).unwrap_or_default();
    let format = FORMATS.iter().find(|(candidate, _)| *candidate == extension).map(|(_, mime)| *mime);

    if !normalized.is_empty() && normalized != "application/octet-stream" {
        return if is_ambiguous(&normalized) { format.unwrap_or(normalized.as_str()).to_owned() } else { normalized };
    }
    if let Some(mime) = BY_EXTENSION.iter().find(|(candidate, _)| *candidate == extension).map(|(_, mime)| *mime) {
        return mime.to_owned();
    }
    if let Some(detected) = sniff(body) {
        return if is_ambiguous(detected) { format.unwrap_or(detected).to_owned() } else { detected.to_owned() };
    }
    format.unwrap_or("application/octet-stream").to_owned()
}

fn is_ambiguous(mime_type: &str) -> bool {
    AMBIGUOUS.contains(&mime_type)
}

fn sniff(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if bytes.starts_with(b"\xff\xd8\xff") {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        return Some("image/webp");
    }
    if bytes.starts_with(b"%PDF-") {
        return Some("application/pdf");
    }
    if bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06") {
        return Some("application/zip");
    }
    if bytes.starts_with(b"\x1f\x8b") {
        return Some("application/gzip");
    }
    if bytes.starts_with(b"\0asm") {
        return Some("application/wasm");
    }
    if bytes.get(4..8) == Some(b"ftyp") {
        return Some(match bytes.get(8..12) {
            Some(b"avif" | b"avis") => "image/avif",
            Some(b"heic" | b"heix") => "image/heic",
            _ => "video/mp4",
        });
    }
    if std::str::from_utf8(bytes).is_ok() && !bytes.contains(&0) {
        let text = String::from_utf8_lossy(bytes);
        let prefix = text.get(..text.floor_char_boundary(text.len().min(2048))).unwrap_or_default();
        if prefix.to_ascii_lowercase().contains("<svg") {
            return Some("image/svg+xml");
        }
        if serde_json::from_str::<Value>(&text).is_ok() {
            return Some("application/json");
        }
        return Some("text/plain");
    }
    None
}

fn request_metadata(request: &Request) -> Result<Value> {
    let headers = request.headers();
    let mut user = Map::new();
    for (name, value) in headers.entries() {
        if let Some(name) = name.to_lowercase().strip_prefix("x-amz-meta-") {
            user.insert(name.to_owned(), Value::from(value));
        }
    }
    let mut metadata = Map::new();
    metadata.insert("userMetadata".to_owned(), Value::Object(user));
    for (header, attribute) in [
        ("cache-control", "cacheControl"),
        ("content-disposition", "contentDisposition"),
        ("content-language", "contentLanguage"),
        ("expires", "expires"),
    ] {
        if let Some(value) = headers.get(header)?.filter(|value| !value.is_empty()) {
            metadata.insert(attribute.to_owned(), Value::from(value));
        }
    }
    let encodings = headers.get("content-encoding")?.unwrap_or_default();
    let encodings = encodings
        .split(',')
        .map(str::trim)
        .filter(|encoding| !encoding.is_empty() && !encoding.eq_ignore_ascii_case("aws-chunked"))
        .collect::<Vec<_>>();
    if !encodings.is_empty() {
        metadata.insert("contentEncoding".to_owned(), Value::from(encodings.join(", ")));
    }
    Ok(Value::Object(metadata))
}

fn delete_object_keys(body: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let mut rest = body;
    while let Some(start) = rest.find("<Key>") {
        rest = &rest[start + "<Key>".len()..];
        let Some(end) = rest.find("</Key>") else {
            break;
        };
        let key = decode_entities(rest[..end].trim());
        if !key.is_empty() {
            keys.push(key);
        }
        rest = &rest[end + "</Key>".len()..];
    }
    keys
}

fn delete_quiet(body: &str) -> bool {
    let Some(start) = body.find("<Quiet>") else {
        return false;
    };
    let rest = &body[start + "<Quiet>".len()..];
    let Some(end) = rest.find("</Quiet>") else {
        return false;
    };
    rest[..end].trim().eq_ignore_ascii_case("true")
}

fn decode_entities(raw: &str) -> String {
    let mut decoded = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find('&') {
        decoded.push_str(&rest[..start]);
        let tail = &rest[start..];
        let Some(end) = tail.find(';') else {
            decoded.push_str(tail);
            return decoded;
        };
        let entity = &tail[1..end];
        match entity {
            "amp" => decoded.push('&'),
            "lt" => decoded.push('<'),
            "gt" => decoded.push('>'),
            "quot" => decoded.push('"'),
            "apos" => decoded.push('\''),
            _ => {
                let character = entity
                    .strip_prefix("#x")
                    .or_else(|| entity.strip_prefix("#X"))
                    .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                    .or_else(|| entity.strip_prefix('#').and_then(|decimal| decimal.parse().ok()))
                    .and_then(char::from_u32);
                match character {
                    Some(character) => decoded.push(character),
                    None => decoded.push_str(&tail[..=end]),
                }
            }
        }
        rest = &tail[end + 1..];
    }
    decoded.push_str(rest);
    decoded
}

/// Register an object version in the cleanup ledger. A non-zero deadline gives
/// callers a fence: the collector leaves the object alone until the deadline,
/// and the successful D1 batch removes the entry.
fn gc_at(db: &D1Database, object_key: &str, remove_after_ms: &str) -> Result<D1PreparedStatement> {
    db.prepare(
        "INSERT INTO platform_storage_gc (object_key, remove_after_ms) VALUES (?1, CAST(?2 AS INTEGER))
         ON CONFLICT (object_key) DO UPDATE SET remove_after_ms = max(platform_storage_gc.remove_after_ms, excluded.remove_after_ms)",
    )
    .bind_refs([&D1Type::Text(object_key), &D1Type::Text(remove_after_ms)])
}

// ---------------------------------------------------------------------------
// Request payloads
// ---------------------------------------------------------------------------

fn request_body(request: &Request, body: &[u8]) -> Outcome<Vec<u8>> {
    let content_sha = request.headers().get("x-amz-content-sha256")?.unwrap_or_default().trim().to_ascii_uppercase();
    if content_sha.starts_with("STREAMING-AWS4-HMAC-SHA256-") {
        return Err(invalid_request("Signed aws-chunked payloads are not supported.").into());
    }
    let encoding = request.headers().get("content-encoding")?.unwrap_or_default();
    let chunked = content_sha.starts_with("STREAMING-")
        || encoding.split(',').any(|encoding| encoding.trim().eq_ignore_ascii_case("aws-chunked"));
    if !chunked {
        return Ok(body.to_vec());
    }
    let declared = request
        .headers()
        .get("x-amz-decoded-content-length")?
        .filter(|value| !value.is_empty())
        .and_then(|value| value.parse::<usize>().ok());
    aws_chunked(body, declared).map_err(Into::into)
}

/// Decoder for unsigned `aws-chunked` payloads, mirroring `AwsChunked`.
fn aws_chunked(payload: &[u8], declared: Option<usize>) -> std::result::Result<Vec<u8>, Failure> {
    let mut decoded = Vec::new();
    let mut offset = 0;
    loop {
        if offset >= payload.len() {
            return Err(malformed("Missing final zero-size chunk."));
        }
        let Some(line_end) = find_crlf(payload, offset) else {
            return Err(malformed("Chunk header is not CRLF-terminated."));
        };
        let size_hex = payload[offset..line_end].split(|byte| *byte == b';').next().unwrap_or_default();
        if size_hex.is_empty() || size_hex.len() > 8 || !size_hex.iter().all(u8::is_ascii_hexdigit) {
            return Err(malformed("Chunk size is not hexadecimal."));
        }
        let size = std::str::from_utf8(size_hex)
            .ok()
            .and_then(|hex| usize::from_str_radix(hex, 16).ok())
            .ok_or_else(|| malformed("Chunk size is not hexadecimal."))?;
        offset = line_end + 2;
        if size == 0 {
            verify_trailers(&payload[offset..], &decoded)?;
            break;
        }
        if offset + size > payload.len() {
            return Err(malformed("Chunk data is truncated."));
        }
        decoded.extend_from_slice(&payload[offset..offset + size]);
        offset += size;
        if payload.get(offset..offset + 2) != Some(b"\r\n") {
            return Err(malformed("Chunk data is not CRLF-terminated."));
        }
        offset += 2;
    }
    if let Some(declared) = declared
        && decoded.len() != declared
    {
        return Err(malformed("Decoded length does not match x-amz-decoded-content-length."));
    }
    Ok(decoded)
}

fn verify_trailers(payload: &[u8], decoded: &[u8]) -> std::result::Result<(), Failure> {
    let mut offset = 0;
    while offset < payload.len() {
        let (line, next) = match payload[offset..].windows(2).position(|window| window == b"\r\n") {
            Some(position) => (&payload[offset..offset + position], offset + position + 2),
            None => (&payload[offset..], payload.len()),
        };
        offset = next;
        let line = String::from_utf8_lossy(line).trim().to_owned();
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("x-amz-checksum-crc32") {
            let mut hasher = crc32fast::Hasher::new();
            hasher.update(decoded);
            if BASE64.encode(hasher.finalize().to_be_bytes()) != value.trim() {
                return Err(malformed("CRC32 trailer checksum does not match the decoded payload."));
            }
        }
    }
    Ok(())
}

fn find_crlf(bytes: &[u8], start: usize) -> Option<usize> {
    bytes.get(start..)?.windows(2).position(|window| window == b"\r\n").map(|position| start + position)
}

// ---------------------------------------------------------------------------
// Ranges, numbers and responses
// ---------------------------------------------------------------------------

enum ParsedRange {
    None,
    Range(u64, u64),
    Unsatisfiable,
}

/// `Get.php::range`: one `bytes=` range, no multiple ranges, clamped to size.
fn parse_range(header: &str, size: u64) -> ParsedRange {
    let header = header.trim();
    if header.is_empty() {
        return ParsedRange::None;
    }
    let Some(rest) = header.strip_prefix("bytes=") else {
        return ParsedRange::Unsatisfiable;
    };
    let Some((start, end)) = rest.split_once('-') else {
        return ParsedRange::Unsatisfiable;
    };
    if start.contains('-') || end.contains('-') || size == 0 {
        return ParsedRange::Unsatisfiable;
    }
    if start.is_empty() && end.is_empty() {
        return ParsedRange::Unsatisfiable;
    }
    if start.is_empty() {
        let Ok(suffix) = end.parse::<u64>() else {
            return ParsedRange::Unsatisfiable;
        };
        if suffix == 0 {
            return ParsedRange::Unsatisfiable;
        }
        return ParsedRange::Range(size.saturating_sub(suffix), size - 1);
    }
    let Ok(start) = start.parse::<u64>() else {
        return ParsedRange::Unsatisfiable;
    };
    let end = if end.is_empty() {
        size - 1
    } else {
        match end.parse::<u64>() {
            Ok(end) => end,
            Err(_) => return ParsedRange::Unsatisfiable,
        }
    };
    if start >= size || start > end {
        return ParsedRange::Unsatisfiable;
    }
    ParsedRange::Range(start, end.min(size - 1))
}

/// PHP `(int)` cast: leading whitespace, an optional sign, then digits.
fn parse_int(value: &str) -> i64 {
    let trimmed = value.trim_start();
    let mut end = 0;
    for (index, character) in trimmed.char_indices() {
        if index == 0 && (character == '+' || character == '-') {
            end = character.len_utf8();
            continue;
        }
        if character.is_ascii_digit() {
            end = index + 1;
        } else {
            break;
        }
    }
    if end == 0 { 0 } else { trimmed[..end].parse().unwrap_or(0) }
}

fn time() -> String {
    String::from(JsDate::from(Date::now()).to_iso_string())
}

fn empty(status: u16) -> Outcome<Response> {
    Ok(Response::empty()?.with_status(status))
}

fn xml_response(body: String, status: u16) -> Outcome<Response> {
    let mut response = Response::from_bytes(body.into_bytes())?;
    response.headers_mut().set("Content-Type", "application/xml")?;
    Ok(response.with_status(status))
}

fn request_resource(request: &Request, query: &str) -> String {
    if query.is_empty() { request.path() } else { format!("{}?{query}", request.path()) }
}

fn error_response(failure: &Failure, path: &str, query: &str) -> Result<Response> {
    let resource = if query.is_empty() { path.to_owned() } else { format!("{path}?{query}") };
    let request_id = identifiers::random_hex::<8>().unwrap_or_default();
    let body = xml::error(failure.code, &failure.message, &resource, &request_id);
    let mut response = Response::from_bytes(body.into_bytes())?;
    response.headers_mut().set("Content-Type", "application/xml")?;
    Ok(response.with_status(failure.status))
}

#[cfg(test)]
mod tests {
    use super::{ParsedRange, content_type, parse_int, parse_range, parts, query_value};

    #[test]
    fn parts_strip_the_gateway_prefix() {
        assert_eq!(parts("/v1/s3"), (String::new(), String::new()));
        assert_eq!(parts("/v1/s3/"), (String::new(), String::new()));
        assert_eq!(parts("/v1/s3/bucket"), ("bucket".to_owned(), String::new()));
        assert_eq!(parts("/v1/s3/bucket/folder/key.txt"), ("bucket".to_owned(), "folder/key.txt".to_owned()));
        assert_eq!(parts("/v1/s3/bucket/caf%C3%A9.txt"), ("bucket".to_owned(), "café.txt".to_owned()));
    }

    #[test]
    fn query_uses_form_decoding() {
        assert_eq!(query_value("max-keys=12&prefix=a+b", "prefix", ""), "a b");
        assert_eq!(query_value("a=1&a=2", "a", ""), "2");
        assert_eq!(query_value("", "a", "fallback"), "fallback");
    }

    #[test]
    fn ranges_follow_the_reference() {
        assert!(matches!(parse_range("", 10), ParsedRange::None));
        assert!(matches!(parse_range("bytes=0-4", 10), ParsedRange::Range(0, 4)));
        assert!(matches!(parse_range("bytes=4-", 10), ParsedRange::Range(4, 9)));
        assert!(matches!(parse_range("bytes=-3", 10), ParsedRange::Range(7, 9)));
        assert!(matches!(parse_range("bytes=5-4", 10), ParsedRange::Unsatisfiable));
        assert!(matches!(parse_range("bytes=10-10", 10), ParsedRange::Unsatisfiable));
        assert!(matches!(parse_range("bytes=0-100", 10), ParsedRange::Range(0, 9)));
    }

    #[test]
    fn integer_casts_match_php() {
        assert_eq!(parse_int("1000"), 1000);
        assert_eq!(parse_int(" 12abc"), 12);
        assert_eq!(parse_int("abc"), 0);
        assert_eq!(parse_int("-3"), -3);
    }

    #[test]
    fn content_type_prefers_signed_header_then_extension() {
        assert_eq!(content_type("note.txt", "text/plain; charset=utf-8", b"hello"), "text/plain");
        assert_eq!(content_type("photo.png", "", b"\x89PNG\r\n\x1a\nrest"), "image/png");
        assert_eq!(content_type("blob", "binary/octet-stream", b"plain text"), "text/plain");
    }

    /// `app/config/storage/formats.php` and the `$byExtension` table in
    /// `Base.php` are the catalogues the reference maps through. `war` is an
    /// extension (`application/java-archive`), not a scope.
    #[test]
    fn format_catalog_matches_the_reference() {
        let formats = super::FORMATS.iter().map(|(extension, _)| *extension).collect::<Vec<_>>();
        assert_eq!(formats, ["3mf", "aar", "apk", "jar", "kmz", "msix", "otf", "ttf", "usdz", "war", "xpi"]);
        let extensions = super::BY_EXTENSION.iter().map(|(extension, _)| *extension).collect::<Vec<_>>();
        assert_eq!(
            extensions,
            [
                "avif", "bmp", "css", "csv", "gif", "htm", "html", "ico", "jpeg", "jpg", "js", "json", "m4v", "mov",
                "mp3", "mp4", "pdf", "png", "svg", "txt", "wasm", "webm", "webp", "xml", "zip",
            ]
        );
        assert_eq!(
            content_type("app.war", "application/zip", b"PK\x03\x04"),
            "application/java-archive",
            "war maps the ambiguous zip container back to the archive type"
        );
        assert_eq!(content_type("app.war", "application/java-archive", b"PK\x03\x04"), "application/java-archive");
        assert_eq!(content_type("doc.xml", "", b"<root/>"), "application/xml");
        assert_eq!(content_type("archive.zip", "", b"PK\x03\x04"), "application/zip");
    }
}
