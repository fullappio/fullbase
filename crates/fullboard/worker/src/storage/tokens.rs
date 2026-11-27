mod jwt;

use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
    js_sys::Date as JsDate,
};

use super::{caller, file_missing, invalid_parameter};
use crate::jwt::Keys;
use crate::{
    access::{Denial, Scope},
    catalog_page::{self, Page},
    collections::decode_id,
    database_queries::Catalog,
    databases::valid_id,
    http, identifiers,
};
use jwt::Claims;

pub(crate) enum Route<'a> {
    List(&'a str, &'a str),
    Create(&'a str, &'a str),
    Get(&'a str),
    Update(&'a str),
    Delete(&'a str),
}

const TOKEN_MODEL: &str = "response";
const FILE_TARGET: &str = "SELECT f.object_key FROM platform_storage_files f
    WHERE f.project_id = ?1 AND f.bucket_id = ?2 AND f.id = ?3 AND (f.state = 'ready' OR f.multipart = 1)";
const CHECK_WRITE_KEY: &str = "(SELECT 1 FROM platform_project_keys k JOIN json_each(k.scopes) s
    WHERE k.project_id = ?1 AND k.secret_digest = ?4 AND s.value = 'tokens.write'
      AND (k.expires_at_ms IS NULL OR k.expires_at_ms >= CAST(?5 AS INTEGER)))";

impl<'a> Route<'a> {
    pub(crate) fn lookup(path: &'a str, method: Method) -> Option<Self> {
        let path = path.strip_prefix("/v1/tokens/")?;
        let parts = path.split('/').collect::<Vec<_>>();
        match (method, parts.as_slice()) {
            (Method::Get, ["buckets", bucket, "files", file]) => Some(Self::List(bucket, file)),
            (Method::Post, ["buckets", bucket, "files", file]) => Some(Self::Create(bucket, file)),
            (Method::Get, [token]) if !token.is_empty() => Some(Self::Get(token)),
            (Method::Patch, [token]) if !token.is_empty() => Some(Self::Update(token)),
            (Method::Delete, [token]) if !token.is_empty() => Some(Self::Delete(token)),
            _ => None,
        }
    }

    pub(crate) async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        let scope = match self {
            Self::List(..) | Self::Get(_) => Scope::TokensRead,
            _ => Scope::TokensWrite,
        };
        let actor = match caller(request, env, scope).await? {
            Ok(actor) => actor,
            Err(denial) => return denial.response(),
        };
        // The reference accepts a console session in admin mode (`AuthType::ADMIN`)
        // and a project key (`AuthType::KEY`). An admin session reaches its
        // project with authorization disabled, like a project key, so both
        // bypass bucket and file ACLs here. An organization key has no project
        // session and stays refused.
        let admin = actor.session.as_ref().is_some_and(|session| session.has_session() && actor.key.is_none());
        if actor.key.is_none() && !admin {
            return Denial::Unauthorized.response();
        }
        let key = actor.key.as_deref().unwrap_or_default();
        let db = env.d1("PLATFORM")?;
        match self {
            Self::List(bucket, file) | Self::Create(bucket, file) => {
                let Some(bucket) = decode_id(bucket) else { return invalid_parameter("bucketId") };
                let Some(file) = decode_id(file) else { return invalid_parameter("fileId") };
                if matches!(self, Self::List(..)) {
                    list(request, env, &db, &actor.project, &bucket, &file).await
                } else {
                    create(request, env, &db, [&actor.project, &bucket, &file, key], admin).await
                }
            }
            Self::Get(id) | Self::Update(id) | Self::Delete(id) => {
                let Some(id) = decode_id(id) else { return invalid_parameter("tokenId") };
                if matches!(self, Self::Get(_)) {
                    get(env, &db, &actor.project, &id).await
                } else {
                    change(request, env, &db, &actor.project, &id, key, admin, matches!(self, Self::Delete(_))).await
                }
            }
        }
    }
}

async fn list(
    request: &Request,
    env: &Env,
    db: &D1Database,
    project: &str,
    bucket: &str,
    file: &str,
) -> Result<Response> {
    let Some(object) = target(db, [project, bucket, file]).await? else {
        return missing_target(db, project, bucket).await;
    };
    let source = format!(
        "SELECT id AS cursor_key, {TOKEN_MODEL} AS response,
                CAST(coalesce(source_sequence, rowid) AS INTEGER) AS sequence, 1 AS eligible
         FROM platform_file_tokens WHERE project_id = ?1 AND bucket_id = ?2 AND file_id = ?3 AND object_key = ?4"
    );
    match catalog_page::read(request, db, Catalog::FileTokens, &source, &[project, bucket, file, &object], "File token")
        .await?
    {
        Page::Rejected(response) => Ok(response),
        Page::Rows { total, mut documents } => {
            if !documents.is_empty() {
                let keys = Keys::current(env)?;
                for token in &mut documents {
                    let Some(id) = token.get("$id").and_then(Value::as_str) else {
                        return token_missing();
                    };
                    let internal = db
                        .prepare(
                            "SELECT resource_internal_id FROM platform_file_tokens WHERE project_id = ?1 AND id = ?2",
                        )
                        .bind_refs([project, id].map(D1Type::Text).iter())?
                        .first::<String>(Some("resource_internal_id"))
                        .await?;
                    let Some(internal) = internal else { return token_missing() };
                    attach_secret(&keys, project, token, &internal)?;
                }
            }
            private_response(&json!({ "total": total, "tokens": documents }), 200)
        }
    }
}

async fn create(request: &mut Request, env: &Env, db: &D1Database, args: [&str; 4], admin: bool) -> Result<Response> {
    let [project, bucket, file, _] = args;
    let (clock, timestamp) = clock();
    let expiry = match expiration(request, clock).await? {
        Ok(expiry) => expiry,
        Err(response) => return Ok(response),
    };
    let Some(object) = target(db, [project, bucket, file]).await? else {
        return missing_target(db, project, bucket).await;
    };
    let keys = Keys::current(env)?;
    let id = identifiers::unique()?;
    let object_id = object.rsplit('/').next().expect("object keys are nonempty");
    let internal = format!("native:{}", object_id.chars().take(32).collect::<String>());
    let mut token = json!({
        "$id": id,
        "$createdAt": timestamp,
        "$updatedAt": timestamp,
        "resourceId": format!("{bucket}:{file}"),
        "resourceType": "files",
        "resourceInternalId": internal,
        "expire": expiry.as_ref().map(Expiry::text),
        "accessedAt": "",
    })
    .as_object()
    .cloned()
    .expect("token model is an object");
    // The reference response model has no internal resource id. Keep it in the
    // column for signing, never in the stored model that events and reads reuse.
    let mut stored = token.clone();
    stored.remove("resourceInternalId");
    let stored = serde_json::to_string(&stored)?;
    attach_secret(&keys, project, &mut token, &internal)?;
    let now = clock.to_string();
    let issued_at = (clock / 1000).to_string();
    let expiry_ms = expiry.as_ref().map(|expiry| expiry.at.timestamp_millis().to_string());
    let inserted = db
        .prepare(format!(
            "INSERT INTO platform_file_tokens
           (project_id, id, bucket_id, file_id, object_key, resource_internal_id, issued_at, expires_at_ms, response)
         SELECT ?1, ?6, ?2, ?3, object_key, ?8, CAST(?9 AS INTEGER), CAST(?10 AS INTEGER), ?11
         FROM ({FILE_TARGET}) WHERE object_key = ?7 AND {} RETURNING id",
            write_gate(admin)
        ))
        .bind_refs(
            args.into_iter()
                .chain([now.as_str(), &id, &object, &internal, &issued_at])
                .map(D1Type::Text)
                .chain([expiry_ms.as_deref().map_or(D1Type::Null, D1Type::Text), D1Type::Text(&stored)])
                .collect::<Vec<_>>()
                .iter(),
        )?
        .first::<String>(Some("id"))
        .await?;
    if inserted.is_none() {
        if target(db, [project, bucket, file]).await?.as_deref() != Some(&object) {
            return missing_target(db, project, bucket).await;
        }
        return Denial::Unauthorized.response();
    }
    private_response(&token, 201)
}

async fn get(env: &Env, db: &D1Database, project: &str, id: &str) -> Result<Response> {
    let row = db
        .prepare(format!(
            "SELECT {TOKEN_MODEL} AS response, resource_internal_id FROM platform_file_tokens
             WHERE project_id = ?1 AND id = ?2"
        ))
        .bind_refs([project, id].map(D1Type::Text).iter())?
        .first::<TokenRow>(None)
        .await?;
    let Some(row) = row else { return token_missing() };
    let mut token = serde_json::from_str(&row.response)?;
    attach_secret(&Keys::current(env)?, project, &mut token, &row.resource_internal_id)?;
    private_response(&token, 200)
}

async fn change(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    project: &str,
    id: &str,
    key: &str,
    admin: bool,
    delete: bool,
) -> Result<Response> {
    let (clock, timestamp) = clock();
    let now = clock.to_string();
    // Keep the write-key bind positions shared with creation.
    let target = format!("project_id = ?1 AND id = ?2 AND {} AND ?3 = ''", write_gate(admin));
    let args = [project, id, "", key, &now].map(D1Type::Text);
    if delete {
        let removed = db
            .prepare(format!("DELETE FROM platform_file_tokens WHERE {target} RETURNING id"))
            .bind_refs(args.iter())?
            .first::<String>(Some("id"))
            .await?;
        return if removed.is_some() { Ok(Response::empty()?.with_status(204)) } else { token_missing() };
    }
    let expiry = match expiration(request, clock).await? {
        Ok(expiry) => expiry,
        Err(response) => return Ok(response),
    };
    let keys = Keys::current(env)?;
    let expiry_string = expiry.as_ref().map(Expiry::text);
    let expiry_ms = expiry.as_ref().map(|expiry| expiry.at.timestamp_millis().to_string());
    let row = db
        .prepare(format!(
            r#"UPDATE platform_file_tokens SET expires_at_ms = CAST(?6 AS INTEGER),
                  response = json_set(response, '$.expire', ?7, '$."$updatedAt"', ?8),
                  revision = revision + 1
           WHERE {target} RETURNING response, resource_internal_id"#,
        ))
        .bind_refs(args.iter().chain([
            &expiry_ms.as_deref().map_or(D1Type::Null, D1Type::Text),
            &expiry_string.as_deref().map_or(D1Type::Null, D1Type::Text),
            &D1Type::Text(&timestamp),
        ]))?
        .first::<TokenRow>(None)
        .await?;
    let Some(row) = row else { return token_missing() };
    let mut token = serde_json::from_str(&row.response)?;
    attach_secret(&keys, project, &mut token, &row.resource_internal_id)?;
    private_response(&token, 200)
}

pub(super) enum ReadGrant {
    Absent,
    OtherFile,
    Unavailable,
    File { response: String, object_key: String, preview_name: Option<String> },
}

#[derive(Deserialize)]
struct TokenRow {
    response: String,
    resource_internal_id: String,
}

#[derive(Deserialize)]
struct TokenAccess {
    response: Option<String>,
    object_key: Option<String>,
    preview_name: Option<String>,
}

pub(super) async fn file_grant(
    env: &Env,
    db: &D1Database,
    target: [&str; 3],
    token: &str,
    preview: bool,
    bypass: &str,
) -> Result<ReadGrant> {
    let (clock, timestamp) = clock();
    let [project, bucket, file] = target;
    let keys = Keys::accepted(env);
    let Some(payload) = keys.verify(token, 512).filter(|payload| jwt::validate(payload, clock / 1000).is_some()) else {
        return Ok(ReadGrant::Absent);
    };
    let claims: Claims<'_> = serde_json::from_slice(&payload)?;
    if !valid_id(claims.token_id) || claims.resource_type != "files" || claims.project.is_some_and(|id| id != project) {
        return Ok(ReadGrant::Absent);
    }
    let current_time = clock.to_string();
    let issued_at = claims.iat.to_string();
    let identity = "t.project_id = ?1 AND t.id = ?2 AND t.issued_at = CAST(?3 AS INTEGER)
       AND t.resource_internal_id = ?4 AND t.bucket_id || ':' || t.file_id = ?5
       AND (t.expires_at_ms IS NULL OR t.expires_at_ms >= CAST(?6 AS INTEGER)) AND (?7 = '1' OR t.legacy = 1)";
    let args = [
        project,
        claims.token_id,
        &issued_at,
        claims.resource_internal_id,
        claims.resource_id,
        &current_time,
        if claims.project.is_some() { "1" } else { "0" },
        bucket,
        file,
        if preview { "1" } else { "0" },
        bypass,
    ]
    .map(D1Type::Text);
    let available = "t.object_key = f.object_key AND f.project_id = t.project_id AND f.bucket_id = t.bucket_id
       AND f.id = t.file_id AND f.state = 'ready' AND f.bucket_id = ?8 AND f.id = ?9
       AND EXISTS (SELECT 1 FROM platform_storage_buckets b WHERE b.project_id = f.project_id
             AND b.id = f.bucket_id AND b.generation = f.bucket_generation
             AND (?11 = '1' OR (json_extract(b.response, '$.enabled') AND
                (?10 = '0' OR coalesce(json_extract(b.response, '$.transformations'), 1)))))";
    let select = db
        .prepare(format!(
            "SELECT f.response, f.object_key, f.preview_name FROM platform_file_tokens t
         LEFT JOIN platform_storage_files f ON {available}
         WHERE {identity}"
        ))
        .bind_refs(args.iter())?;
    let last_access = db
        .prepare(format!(
            "UPDATE platform_file_tokens AS t SET accessed_at_ms = CAST(?6 AS INTEGER),
                response = json_set(response, '$.accessedAt', ?12)
         WHERE {identity} AND EXISTS (SELECT 1 FROM platform_storage_files f WHERE {available})
           AND (t.accessed_at_ms IS NULL OR t.accessed_at_ms <= CAST(?6 AS INTEGER) - 86400000)",
        ))
        .bind_refs(args.iter().chain([&D1Type::Text(&timestamp)]))?;
    let results = db.batch(vec![select, last_access]).await?;
    let result = results.first().ok_or_else(|| worker::Error::RustError("missing file token read result".into()))?;
    let rows = result.results::<TokenAccess>()?;
    Ok(match rows.into_iter().next() {
        Some(TokenAccess { response: Some(response), object_key: Some(object_key), preview_name }) => {
            ReadGrant::File { response, object_key, preview_name }
        }
        Some(_) if claims.resource_id != format!("{bucket}:{file}") => ReadGrant::OtherFile,
        Some(_) => ReadGrant::Unavailable,
        None => ReadGrant::Absent,
    })
}

fn attach_secret(keys: &Keys, project: &str, token: &mut Map<String, Value>, resource_internal_id: &str) -> Result<()> {
    let string = |key: &str| {
        token
            .get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| worker::Error::RustError(format!("incomplete file token metadata: {key}")))
    };
    let iat = string("$createdAt").ok().and_then(parse_date).and_then(|date| date.timestamp().try_into().ok());
    let iat = iat.ok_or_else(|| worker::Error::RustError("invalid file token creation time".into()))?;
    let exp = token.get("expire").and_then(Value::as_str).and_then(parse_date).map(|date| date.timestamp());
    let signed = keys.encode(&Claims {
        token_id: string("$id")?,
        resource_id: string("resourceId")?,
        resource_internal_id,
        resource_type: "files",
        project: Some(project),
        iat,
        exp: exp.and_then(|exp| exp.try_into().ok()),
        nbf: None,
    })?;
    token.remove("resourceInternalId");
    token.remove("$updatedAt");
    // `ResourceToken` rules are required with an empty default, and the
    // reference's `Document::isSet()` treats a null as unset: a token without
    // an expiry answers `""`, not null.
    for key in ["accessedAt", "expire"] {
        if token.get(key).is_none_or(Value::is_null) {
            token.insert(key.to_owned(), Value::String(String::new()));
        }
    }
    token.insert("secret".to_owned(), Value::String(signed));
    Ok(())
}

fn clock() -> (u64, String) {
    let now = Date::now();
    (now.as_millis(), String::from(JsDate::from(now).to_iso_string()))
}

fn parse_date(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|date| date.to_utc())
        .or_else(|| NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.f").ok().map(|date| date.and_utc()))
        .or_else(|| NaiveDate::parse_from_str(value, "%Y-%m-%d").ok()?.and_hms_opt(0, 0, 0).map(|date| date.and_utc()))
}

/// A validated expiration keeps both the parsed instant used for enforcement
/// and the caller's own string, which the reference stores and returns as sent.
struct Expiry {
    at: DateTime<Utc>,
    text: String,
}

impl Expiry {
    fn text(&self) -> String {
        self.text.clone()
    }
}

async fn expiration(request: &mut Request, now: u64) -> Result<std::result::Result<Option<Expiry>, Response>> {
    if request.inner().body().is_none() || request.headers().get("content-length")?.as_deref() == Some("0") {
        return Ok(Ok(None));
    }
    let Ok(data) = request.json::<Map<String, Value>>().await else {
        return Ok(Err(http::error(400, "general_argument_invalid", "Invalid JSON object")?));
    };
    let Some(value) = data.get("expire").filter(|value| !value.is_null()) else { return Ok(Ok(None)) };
    let date = value
        .as_str()
        .and_then(|text| parse_date(text).map(|date| (date, text)))
        .filter(|(date, _)| date.timestamp_millis() > now as i64);
    match date {
        Some((at, text)) => Ok(Ok(Some(Expiry { at, text: text.to_owned() }))),
        None => Ok(Err(http::error(
            400,
            "general_argument_invalid",
            // `Nullable(Datetime(requireDateInFuture: true))` with the
            // validator's default bounds, as the reference words it.
            "Invalid `expire` param: Value must be valid date in the future and between 0000-01-01 00:00:00 and 9999-12-31 00:00:00. or null",
        )?)),
    }
}

/// The reference accepts a project key with `tokens.write` or a console session
/// in admin mode for every token mutation; an admin session has no key digest.
fn write_gate(admin: bool) -> &'static str {
    if admin { "1=1" } else { CHECK_WRITE_KEY }
}

async fn target(db: &D1Database, args: [&str; 3]) -> Result<Option<String>> {
    db.prepare(FILE_TARGET).bind_refs(args.map(D1Type::Text).iter())?.first(Some("object_key")).await
}

async fn missing_target(db: &D1Database, project: &str, bucket: &str) -> Result<Response> {
    if super::buckets::policy(db, project, bucket, "[]").await?.is_none() {
        return super::bucket_missing();
    }
    file_missing()
}

fn token_missing() -> Result<Response> {
    http::error(404, "token_not_found", "The requested file token could not be found.")
}

fn private_response(body: &impl serde::Serialize, status: u16) -> Result<Response> {
    let mut response = http::json_response(body)?.with_status(status);
    response.headers_mut().set("Cache-Control", "private, no-store")?;
    Ok(response)
}
