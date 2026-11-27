mod refresh;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{
    abuse::{Kind, Reservation},
    input, invalid_parameter, iso, policy,
};
use crate::{
    access::{Denial, Scope},
    auth_secrets,
    collections::decode_id,
    http, locale,
    session::{self, ACTIVE_ACCOUNT, SessionUser},
};

const SESSIONS: &str = "/v1/account/sessions";
const SESSION_TARGET: &str = "project_id = ?1 AND user_id = ?2 AND id = ?7";
const PROVIDER_PURPOSE: &str = "session-provider";
const PROVIDER_CREDENTIALS: &[&str] = &["providerAccessToken", "providerRefreshToken"];
const SESSION_FIELDS: &[&str] = &[
    "provider",
    "providerUid",
    "providerAccessToken",
    "providerAccessTokenExpiry",
    "providerRefreshToken",
    "ip",
    "osCode",
    "osName",
    "osVersion",
    "clientType",
    "clientCode",
    "clientName",
    "clientVersion",
    "clientEngine",
    "clientEngineVersion",
    "deviceName",
    "deviceBrand",
    "deviceModel",
    "countryCode",
    "mfaUpdatedAt",
];

#[derive(Deserialize)]
pub(super) struct StoredSession {
    id: String,
    created_at_ms: i64,
    pub(super) expires_at_ms: i64,
    response: String,
    provider_credentials: Option<String>,
    user_name: String,
    device_id: Option<String>,
    /// The stored session secret digest, selected only where the reference's
    /// `sensitive` `secret` rule is visible (an API key, `Response.php:669-677`).
    #[serde(default)]
    pub(super) secret_digest: Option<String>,
}

pub(super) fn matches(method: &Method, path: &str) -> bool {
    (matches!(method, Method::Get | Method::Delete) && path == SESSIONS)
        || (matches!(method, Method::Get | Method::Delete | Method::Patch)
            && path.strip_prefix("/v1/account/sessions/").is_some_and(|tail| !tail.is_empty() && !tail.contains('/')))
}

pub(super) async fn respond(request: &mut Request, env: &Env, user: &SessionUser, path: &str) -> Result<Response> {
    let id = path.strip_prefix("/v1/account/sessions/");
    let id = match id {
        None => None,
        Some("current") if user.has_session() => Some(user.session_id.as_str().into()),
        Some("current") => return missing(),
        Some(id) => match decode_id(id) {
            Some(id) => Some(id),
            None => return invalid_parameter("sessionId", "Value is not a valid identifier"),
        },
    };
    let db = env.d1("PLATFORM")?;
    if request.method() == Method::Delete {
        return delete(request, &db, user, id.as_deref()).await;
    }
    if request.method() == Method::Patch {
        let ip = policy::client_ip(request)?;
        let reservation = match Reservation::acquire(
            env,
            &db,
            &user.project_id,
            &ip,
            Kind::SessionRenewal(path),
            false,
            Date::now().as_millis() as i64,
        )
        .await?
        {
            Ok(reservation) => reservation,
            Err(response) => return Ok(response),
        };
        let mut response = renew(request, env, &db, user, id.as_deref().unwrap_or_default()).await?;
        reservation.headers(&mut response)?;
        return Ok(response);
    }
    let include_total = if id.is_none() { query_boolean(request, "total")? } else { Ok(None) };
    let total = match include_total {
        Ok(total) => total.unwrap_or(true),
        Err(response) => return Ok(response),
    };
    read(request, env, &db, user, id.as_deref(), total).await
}

async fn read(
    request: &Request,
    env: &Env,
    db: &D1Database,
    user: &SessionUser,
    id: Option<&str>,
    total: bool,
) -> Result<Response> {
    let sql = format!(
        "SELECT s.id, s.created_at_ms, s.expires_at_ms, s.response, s.provider_credentials,
          coalesce(json_extract(u.account_profile, '$.name'), '') AS user_name
         FROM platform_sessions s JOIN platform_users u ON u.project_id = s.project_id AND u.id = s.user_id
         WHERE s.project_id = ?1 AND s.user_id = ?2 AND (?7 IS NULL OR s.id = ?7) AND EXISTS ({ACTIVE_ACCOUNT})
         ORDER BY s.created_at_ms, s.rowid"
    );
    let args = user.active_bindings(Date::now().as_millis());
    let rows = db
        .prepare(sql)
        .bind_refs(args.iter().chain([&id.map_or(D1Type::Null, D1Type::Text)]))?
        .all()
        .await?
        .results::<StoredSession>()?;
    let default_locale = env.var("APP_LOCALE")?.to_string();
    let model = |record| {
        render_with_provider_credentials(
            request,
            env,
            &default_locale,
            &user.project_id,
            &user.user_id,
            Some(&user.session_id),
            record,
        )
    };
    if id.is_some() {
        return match rows.into_iter().next() {
            Some(row) => private_json(&model(row)?, 200),
            None => missing(),
        };
    }
    if rows.is_empty() && user.impersonated_by.is_none() && !active(db, user).await? {
        return Denial::Unauthorized.response();
    }
    let count = if total { rows.len() } else { 0 };
    let sessions = rows.into_iter().map(model).collect::<Result<Vec<_>>>()?;
    private_json(&json!({"total": count, "sessions": sessions}), 200)
}

async fn active(db: &D1Database, user: &SessionUser) -> Result<bool> {
    Ok(db
        .prepare(format!("SELECT 1 AS present WHERE EXISTS ({ACTIVE_ACCOUNT})"))
        .bind_refs(user.active_bindings(Date::now().as_millis()).iter())?
        .first::<u8>(Some("present"))
        .await?
        .is_some())
}

pub(super) fn render_record(
    request: &Request,
    default_locale: &str,
    user: &str,
    current_session_id: Option<&str>,
    record: StoredSession,
) -> Result<Value> {
    let mut stored: Map<String, Value> = serde_json::from_str(&record.response)?;
    stored.entry("$createdAt").or_insert(Value::from(iso(record.created_at_ms)?));
    stored.entry("expire").or_insert(Value::from(iso(record.expires_at_ms)?));
    let updated_at = stored["$createdAt"].clone();
    stored.entry("$updatedAt").or_insert(updated_at);
    stored.insert("$id".to_owned(), Value::from(record.id.as_str()));
    render(request, default_locale, user, &record.user_name, stored, Some(record.id.as_str()) == current_session_id)
}

pub(super) fn render_with_provider_credentials(
    request: &Request,
    env: &Env,
    default_locale: &str,
    project: &str,
    user: &str,
    current_session_id: Option<&str>,
    mut record: StoredSession,
) -> Result<Value> {
    let sealed = record.provider_credentials.take();
    let mut model = render_record(request, default_locale, user, current_session_id, record)?;
    for header in
        ["x-appwrite-impersonate-user-id", "x-appwrite-impersonate-user-email", "x-appwrite-impersonate-user-phone"]
    {
        if request.headers().get(header)?.is_some_and(|value| !value.is_empty()) {
            return Ok(model);
        }
    }
    if let Some(sealed) = sealed {
        let id = model["$id"].as_str().unwrap_or_default();
        let credentials = provider_credentials(env, project, user, id, &sealed)?;
        for field in PROVIDER_CREDENTIALS {
            model[*field] = json!(credentials[*field].as_str().unwrap_or_default());
        }
    }
    Ok(model)
}

fn provider_credentials(env: &Env, project: &str, user: &str, session: &str, sealed: &str) -> Result<Value> {
    let decoded = auth_secrets::open(env, project, user, PROVIDER_PURPOSE, session, sealed)?;
    Ok(serde_json::from_str(&decoded)?)
}

#[derive(Deserialize)]
struct RenewalSnapshot {
    response: String,
    provider_credentials: Option<String>,
    expires_at_ms: i64,
}

async fn renew(request: &Request, env: &Env, db: &D1Database, user: &SessionUser, id: &str) -> Result<Response> {
    let now = Date::now().as_millis();
    let bindings = user.active_bindings(now).into_iter().chain([D1Type::Text(id)]).collect::<Vec<_>>();
    let target = format!("{SESSION_TARGET} AND EXISTS ({ACTIVE_ACCOUNT})");
    let snapshot = db
        .prepare(format!("SELECT response, provider_credentials, expires_at_ms FROM platform_sessions WHERE {target}"))
        .bind_refs(bindings.iter())?
        .first::<RenewalSnapshot>(None)
        .await?;
    let Some(snapshot) = snapshot else {
        return missing();
    };
    if snapshot.expires_at_ms < now as i64 {
        return Denial::Scope { names: Scope::SessionsWrite.names(), role: "guests" }.response();
    }
    let metadata: Value = if let Some(sealed) = &snapshot.provider_credentials {
        match provider_credentials(env, &user.project_id, &user.user_id, id, sealed) {
            Ok(metadata) => metadata,
            Err(error) => {
                worker::console_error!("session provider credentials failed: {error}");
                return Err(error);
            }
        }
    } else {
        serde_json::from_str(&snapshot.response)?
    };
    let previous = metadata["providerRefreshToken"].as_str().filter(|token| !token.is_empty() && *token != "0");
    let Some(previous) = previous else {
        let Some(policy) = policy::policy_document(db, &user.project_id).await? else { return missing() };
        return save_renewal(request, env, db, user, id, &snapshot, &policy, None).await;
    };
    let lease = match refresh::Refresh::reserve(request, env, db, user, id, &snapshot, &metadata).await {
        Ok(Ok(lease)) => lease,
        Ok(Err(response)) => return Ok(response),
        Err(error) => {
            worker::console_error!("session refresh reserve failed: {error}");
            return Err(error);
        }
    };
    let verified = match lease.verify(db, user, id, &snapshot).await {
        Ok(verified) => verified,
        Err(error) => {
            worker::console_error!("session refresh verify failed: {error}");
            return Err(error);
        }
    };
    if !verified {
        if let Ok(release) = lease.release(db, user, id) {
            let _ = release.run().await;
        }
        return refresh::conflict();
    }
    let result = async {
        let renewal = match lease.exchange(env, user, id, previous).await? {
            Ok(renewal) => renewal,
            Err(response) => return Ok(response),
        };
        let response =
            save_renewal(request, env, db, user, id, &snapshot, &lease.config.auth_policy, Some(&renewal)).await?;
        if response.status_code() == 200 {
            // Photo lookup happens after the rotated credentials are safe in D1.
            let _ = renewal.sync_photo(db, user, id).await;
        }
        Ok(response)
    }
    .await;
    if !result.as_ref().is_ok_and(|response| response.status_code() == 200) {
        // An isolate or D1 failure leaves a time-limited reservation.
        if let Ok(release) = lease.release(db, user, id) {
            let _ = release.run().await;
        }
    }
    result
}

async fn save_renewal(
    request: &Request,
    env: &Env,
    db: &D1Database,
    user: &SessionUser,
    id: &str,
    snapshot: &RenewalSnapshot,
    policy: &str,
    renewed: Option<&refresh::Applied<'_>>,
) -> Result<Response> {
    let device = super::devices::resolve(request, db, &user.project_id).await?;
    let settings: policy::Policy = serde_json::from_str(policy)?;
    let now = Date::now().as_millis();
    let expires = now as i64 + i64::from(settings.duration()) * 1000;
    let expiry = iso(expires)?;
    let stamp = iso(now as i64)?;
    let provider = refresh::same_provider_config(15, 16);
    let rotating = i32::from(renewed.is_some());
    fn string(value: Option<&str>) -> D1Type<'_> {
        value.map_or(D1Type::Null, D1Type::Text)
    }
    // A successful provider exchange already spent the one-use refresh token, so
    // the rotated credentials must be persisted even when another request
    // extended the session, rewrote an unrelated field, or let the rotation lease
    // expire while the provider was answering. The sealed credential is the
    // single-use guard: only the first successful exchange can still match
    // `provider_credentials IS ?17`, so exactly one rotation wins. The lease only
    // keeps two callers from starting the exchange against the same token.
    let update = db
        .prepare(format!(
            r#"UPDATE platform_sessions SET expires_at_ms = ?8,
                 response = iif(?12 = 0, json_set(response, '$.expire', ?9, '$."$updatedAt"', ?10),
                      json_set(json_remove(response,'$.providerAccessToken','$.providerRefreshToken'),
                          '$.expire',?9,'$."$updatedAt"',?10,'$.providerAccessTokenExpiry',?14)),
                 provider_credentials = iif(?12 = 0, provider_credentials, ?13)
               WHERE {SESSION_TARGET} AND EXISTS ({ACTIVE_ACCOUNT}) AND expires_at_ms >= ?5
                 AND (?12 = 0 OR provider_credentials IS ?17)
                 AND EXISTS (
                   SELECT 1 FROM platform_projects p WHERE p.id = ?1 AND p.auth_policy = ?11
                      AND (?12 = 0 OR ({provider}))
               )
               RETURNING id, created_at_ms, expires_at_ms, response, device_id, provider_credentials,
                 (SELECT coalesce(json_extract(account_profile, '$.name'), '') FROM platform_users
                  WHERE project_id = ?1 AND id = ?2) AS user_name"#,
        ))
        .bind_refs(user.active_bindings(now).iter().chain([
            &D1Type::Text(id),
            &D1Type::Real(expires as f64),
            &D1Type::Text(&expiry),
            &D1Type::Text(&stamp),
            &D1Type::Text(policy),
            &D1Type::Integer(rotating),
            &string(renewed.map(|data| data.sealed.as_str())),
            &string(renewed.map(|data| data.expiry.as_str())),
            &string(renewed.map(|data| data.lease.config.sequence.as_str())),
            &string(renewed.and_then(|data| data.lease.config.sealed_settings.as_deref())),
            &string(snapshot.provider_credentials.as_deref()),
        ]))?;
    // Account/Http/Account/Sessions/Update.php never sets `current`, unlike
    // Get, XList and Delete: the renewed session and its event payload carry
    // the Session model default, false.
    let event = db
        .prepare(
            r#"INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
              SELECT ?1, ?2, 'users.' || ?2 || '.sessions.' || s.id || '.update', 'session.update', 'user/' || ?2,
                 json_set(json_remove(s.response, '$.secret', '$.providerAccessToken', '$.providerRefreshToken'),
                   '$."$id"', s.id, '$.userId', ?2, '$.current', json('false')), ?4
              FROM platform_sessions s WHERE s.project_id = ?1 AND s.user_id = ?2 AND s.id = ?3 AND changes() = 1"#,
        )
        .bind_refs([
            &D1Type::Text(&user.project_id),
            &D1Type::Text(&user.user_id),
            &D1Type::Text(id),
            &D1Type::Text(&stamp),
        ])?;
    let mut statements = vec![update, event];
    if let Some(photo) = renewed.and_then(|data| data.photo.as_deref()) {
        statements.push(
            db.prepare(
                r#"UPDATE platform_identities SET metadata=json_set(metadata,'$.photo',?4),
                      response=json_set(response,'$."$updatedAt"',?5)
               WHERE project_id=?1 AND user_id=?2 AND changes()=1 AND (provider,provider_uid)=(
                   SELECT json_extract(response,'$.provider'),json_extract(response,'$.providerUid')
                   FROM platform_sessions WHERE project_id=?1 AND user_id=?2 AND id=?3)"#,
            )
            .bind_refs([user.project_id.as_str(), user.user_id.as_str(), id, photo, &stamp].map(D1Type::Text).iter())?,
        );
    }
    if let Some(data) = renewed {
        statements.push(data.lease.release(db, user, id)?);
    }
    let results = match db.batch(statements).await {
        Ok(results) => results,
        Err(error) => {
            worker::console_error!("session rotation batch failed: {error}");
            return Err(error);
        }
    };
    let updated =
        results.first().ok_or_else(|| worker::Error::RustError("incomplete session renewal result".into()))?;
    let record = match updated.results::<StoredSession>()?.into_iter().next() {
        Some(record) => record,
        // The row was not updated. Re-read it to separate a deleted or expired
        // session from a concurrent write that changed the rotation state.
        None => {
            let current = db
                .prepare(format!(
                    "SELECT id, created_at_ms, expires_at_ms, response, provider_credentials, device_id,
                       (SELECT coalesce(json_extract(account_profile, '$.name'), '') FROM platform_users
                        WHERE project_id = ?1 AND id = ?2) AS user_name
                     FROM platform_sessions WHERE {SESSION_TARGET} AND EXISTS ({ACTIVE_ACCOUNT})"
                ))
                .bind_refs(user.active_bindings(now).iter().chain([&D1Type::Text(id)]))?
                .first::<StoredSession>(None)
                .await?;
            let Some(current) = current else { return missing() };
            if current.expires_at_ms < Date::now().as_millis() as i64 {
                return Denial::Scope { names: Scope::SessionsWrite.names(), role: "guests" }.response();
            }
            match renewed {
                // A concurrent extension or unrelated session update is harmless:
                // the reference lets the later renewal extend the session too.
                None => current,
                // The exact sealed credential this call produced is already in
                // D1, so the batch committed even though the result was lost.
                Some(data) if current.provider_credentials.as_deref() == Some(data.sealed.as_str()) => current,
                // Another rotation replaced the credentials or the project
                // provider configuration changed under this request.
                Some(_) => return refresh::conflict(),
            }
        }
    };
    let locale = env.var("APP_LOCALE")?.to_string();
    let device = device.filter(|d| record.device_id.as_deref() == Some(d.id.as_str()));
    let expires_at_ms = record.expires_at_ms;
    let mut model =
        render_with_provider_credentials(request, env, &locale, &user.project_id, &user.user_id, None, record)?;
    // Sessions/Update.php renders the stored session without the locale lookup
    // Get and XList perform, so `countryName` keeps the Session model default.
    model["countryName"] = Value::from("");
    let mut response = private_json(&model, 200)?;
    // A renewal extends the stored expiry; the client must receive the same
    // credential again with that new expiry, and the device fallback merge
    // reads the session value from this header.
    if user.has_session()
        && let Some(credential) = session::presented(request, &user.project_id)?
    {
        session::headers(&mut response, request, &user.project_id, Some(&credential), expires_at_ms)?;
    }
    if let Some(device) = device {
        device.refresh(db, request, &mut response, &user.project_id).await?;
    }
    Ok(response)
}

async fn delete(request: &mut Request, db: &D1Database, user: &SessionUser, id: Option<&str>) -> Result<Response> {
    #[derive(Deserialize)]
    struct DeleteOptions {
        current: Option<bool>,
    }

    let include_current = if id.is_some() {
        true
    } else if request.inner().body().is_none() || request.headers().get("content-length")?.as_deref() == Some("0") {
        match query_boolean(request, "current")? {
            Ok(value) => value.unwrap_or(true),
            Err(response) => return Ok(response),
        }
    } else {
        match input::<DeleteOptions>(request).await? {
            Ok(options) => options.current.unwrap_or(true),
            Err(response) => return Ok(response),
        }
    };
    if !include_current && !user.has_session() {
        return missing();
    }
    let target = format!(
        "s.project_id = ?1 AND s.user_id = ?2 AND (?7 IS NULL OR s.id = ?7)
                   AND (?8 = 1 OR s.id <> ?3) AND EXISTS ({ACTIVE_ACCOUNT})"
    );
    let args = user
        .active_bindings(Date::now().as_millis())
        .into_iter()
        .chain([id.map_or(D1Type::Null, D1Type::Text), D1Type::Integer(i32::from(include_current))])
        .collect::<Vec<_>>();
    let exists =
        db.prepare(format!("SELECT 1 AS present WHERE EXISTS ({ACTIVE_ACCOUNT})")).bind_refs(args[..6].iter())?;
    let from_session = i32::from(user.jwt_expires_at_ms.is_none());
    let log = db.prepare(format!(
        r#"INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
           SELECT ?1, ?2, 'users.' || ?2 || '.sessions.' || s.id || '.delete', 'session.delete', 'user/' || ?2,
                 json_set(json_remove(s.response, '$.secret', '$.providerAccessToken', '$.providerRefreshToken'),
                   '$."$id"', s.id, '$.userId', ?2, '$.current', json(iif(s.id = ?3, 'true', 'false'))),
                 strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
           FROM platform_sessions s WHERE {target} AND (?7 IS NOT NULL OR (s.id = ?3 AND ?9 = 1))"#,
    )).bind_refs(args.iter().chain([&D1Type::Integer(from_session)]))?;
    let remove = db
        .prepare(format!(
            "WITH selected AS MATERIALIZED (SELECT s.rowid FROM platform_sessions s WHERE {target})
          DELETE FROM platform_sessions WHERE rowid IN (SELECT rowid FROM selected) RETURNING id",
        ))
        .bind_refs(args.iter())?;
    let results = db.batch(vec![exists, log, remove]).await?;
    let [current, _, removed] = results.as_slice() else {
        return Err(worker::Error::RustError("incomplete session deletion result".into()));
    };
    if current.results::<Value>()?.is_empty() {
        return Denial::Unauthorized.response();
    }
    let removed = removed.results::<Value>()?;
    if removed.is_empty() && id.is_some() {
        return missing();
    }
    let mut response = Response::empty()?.with_status(204);
    if from_session == 1 && removed.iter().any(|row| row["id"].as_str() == Some(user.session_id.as_str())) {
        session::headers(&mut response, request, &user.project_id, None, 0)?;
    } else if id.is_none() && include_current && !removed.is_empty() {
        response.headers_mut().set("X-Fallback-Cookies", "[]")?;
    }
    Ok(response)
}

pub(super) fn render(
    request: &Request,
    default_locale: &str,
    user: &str,
    name: &str,
    mut data: Map<String, Value>,
    current: bool,
) -> Result<Value> {
    for field in SESSION_FIELDS {
        data.entry(*field).or_insert(Value::String(String::new()));
    }
    data.entry("factors").or_insert(json!([]));
    let country_code = data["countryCode"].as_str().unwrap_or_default();
    let country_name = locale::country_name(request, default_locale, country_code)?;
    data.insert("countryName".to_owned(), Value::from(country_name));
    data.insert("userId".to_owned(), Value::from(user));
    data.insert("userName".to_owned(), Value::from(name));
    data.insert("current".to_owned(), Value::Bool(current));
    data.insert("secret".to_owned(), Value::String(String::new()));
    Ok(Value::Object(data))
}

pub(super) fn private_json(body: &Value, status: u16) -> Result<Response> {
    let mut response = http::json_response(body)?.with_status(status);
    response.headers_mut().set("Cache-Control", "private, no-store")?;
    Ok(response)
}

pub(super) fn missing() -> Result<Response> {
    http::error(404, "user_session_not_found", "The current user session could not be found.")
}

pub(super) fn query_boolean(request: &Request, field: &str) -> Result<std::result::Result<Option<bool>, Response>> {
    let url = request.url()?;
    let value = url.query_pairs().filter(|(key, _)| key == field).last().map(|(_, value)| value);
    let value = match value.as_deref() {
        None => None,
        Some("true" | "1") => Some(true),
        Some("false" | "0") => Some(false),
        _ => return Ok(Err(invalid_parameter(field, "Value must be a valid boolean")?)),
    };
    Ok(Ok(value))
}
