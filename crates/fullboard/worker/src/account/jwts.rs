//! `POST /v1/account/jwts` and `POST /v1/users/:userId/jwts`.
//!
//! Both minters write the reference payload: `projectId`, `userId`,
//! `sessionId` and `exp`. The dependency appends only `exp` when the caller
//! supplies no `iat`/`exp`, so the claim set is exactly those four fields. A
//! user JWT may be sessionless (`sessionId: ""`); the account route always
//! binds the session that authenticated the request.
//!
//! A JWT cannot mint another JWT: that would let a token outlive its own
//! expiry by chaining a fresh one. The project's `auths.JWT` policy gates the
//! account route, and `X-Appwrite-JWT` is refused on both minters before any
//! credential is resolved.

use percent_encoding::percent_decode_str;
use serde::Serialize;
use serde_json::{Map, Value, json};
use worker::{Date, Env, Method, Request, Response, Result, d1::D1Type};

use super::{
    abuse::{Kind, Reservation},
    input, invalid_parameter, sessions,
};
use crate::{
    access::{self, Access, Scope},
    collections::decode_id,
    databases::valid_id,
    http,
    jwt::Keys,
    session::{ACTIVE_ACCOUNT, SessionUser},
};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Claims<'a> {
    project_id: &'a str,
    user_id: &'a str,
    session_id: &'a str,
    exp: u64,
}

pub(super) fn account_route(method: &Method, path: &str) -> bool {
    *method == Method::Post && matches!(path, "/v1/account/jwts" | "/v1/account/jwt")
}

pub(crate) fn user_route<'a>(method: &Method, path: &'a str) -> Option<&'a str> {
    if *method != Method::Post {
        return None;
    }
    path.strip_prefix("/v1/users/")?.strip_suffix("/jwts").filter(|id| !id.is_empty() && !id.contains('/'))
}

pub(super) async fn account_create(
    request: &mut Request,
    env: &Env,
    user: &SessionUser,
    path: &str,
) -> Result<Response> {
    let db = env.d1("PLATFORM")?;
    let enabled = db
        .prepare("SELECT coalesce(json_extract(auth_policy, '$.JWT'), 1) AS jwt_enabled FROM platform_projects WHERE id = ?1")
        .bind_refs([&D1Type::Text(&user.project_id)])?
        .first::<u8>(Some("jwt_enabled"))
        .await?;
    if enabled == Some(0) {
        return http::error(501, "user_auth_method_unsupported", "JWT authentication is disabled for this project");
    }
    if has_jwt(request)? {
        return mint_denied();
    }
    let body = match parameters(request).await? {
        Ok(data) => data,
        Err(response) => return Ok(response),
    };
    let duration = match duration(&body) {
        Some(value) => value,
        None => return invalid_parameter("duration", "Value must be between 0 and 3600"),
    };
    let namespace = if path == "/v1/account/jwt" { "account-jwt-alias" } else { "account-jwt" };
    let limits = match Reservation::acquire(
        env,
        &db,
        &user.project_id,
        "",
        Kind::AccountJwt(namespace, &user.user_id),
        false,
        Date::now().as_millis() as i64,
    )
    .await?
    {
        Ok(limits) => limits,
        Err(response) => return Ok(response),
    };
    let now = Date::now().as_millis();
    let active = db
        .prepare(format!(
            "SELECT 1 AS active FROM platform_projects p WHERE p.id = ?1
               AND coalesce(json_extract(p.auth_policy, '$.JWT'), 1) AND EXISTS ({ACTIVE_ACCOUNT})",
        ))
        .bind_refs(user.active_bindings(now).iter())?
        .first::<u8>(Some("active"))
        .await?;
    let mut response = if active.is_some() {
        mint(env, &user.project_id, &user.user_id, &user.session_id, duration)?
    } else {
        sessions::missing()?
    };
    limits.headers(&mut response)?;
    Ok(response)
}

pub(crate) async fn user_create(request: &mut Request, env: &Env, raw_user: &str) -> Result<Response> {
    // Checked before the credential resolution so a JWT caller is refused with
    // the creation error in every mode, including admin mode where the request
    // also carries an operator session.
    if has_jwt(request)? {
        return mint_denied();
    }
    let (project, key) = match access::require(request, env, Scope::UsersWrite).await? {
        Access::Granted { project, key_digest: Some(key), .. } => (project, Some(key)),
        // The reference also authorizes this route with an admin session
        // (`auth: [ADMIN, KEY]`). `admin_access` resolves the operator's console
        // session; a project session never reaches `users.write`, and an
        // organization key has no session.
        Access::Granted { project, key_digest: None, session: Some(session) }
            if session.project_id == "console" && session.has_session() =>
        {
            (project, None)
        }
        Access::Granted { .. } => return access::Denial::Unauthorized.response(),
        Access::Denied(denial) => return denial.response(),
    };
    let Some(user_id) = decode_id(raw_user) else {
        return invalid_parameter("userId", "Value is not a valid identifier");
    };
    let body = match parameters(request).await? {
        Ok(data) => data,
        Err(response) => return Ok(response),
    };
    let duration = match duration(&body) {
        Some(value) => value,
        None => return invalid_parameter("duration", "Value must be between 0 and 3600"),
    };
    let session_id = match body.get("sessionId") {
        None | Some(Value::Null) => "recent()",
        Some(Value::String(id)) if id == "recent()" || valid_id(id) => id,
        _ => return invalid_parameter("sessionId", "Value is not a valid identifier"),
    };
    let newest = session_id == "recent()" || (session_id == "recent" && legacy_recent(request, env)?);
    let authority = key.as_deref().map_or(D1Type::Null, D1Type::Text);
    let result = env
        .d1("PLATFORM")?
        .prepare(
            "SELECT coalesce((
                SELECT s.id FROM platform_sessions s
                WHERE s.project_id = u.project_id AND s.user_id = u.id AND (?3 = 1 OR s.id = ?4)
                ORDER BY s.created_at_ms DESC, s.rowid DESC LIMIT 1
             ), '') AS session_id
             FROM platform_users u WHERE u.project_id = ?1 AND u.id = ?2
               AND (?5 IS NULL OR EXISTS (SELECT 1 FROM platform_project_keys k JOIN json_each(k.scopes) s
                   WHERE k.project_id = ?1 AND k.secret_digest = ?5 AND s.value = 'users.write'
                     AND (k.expires_at_ms IS NULL OR k.expires_at_ms >= ?6)))",
        )
        .bind_refs([
            &D1Type::Text(&project),
            &D1Type::Text(&user_id),
            &D1Type::Integer(i32::from(newest)),
            &D1Type::Text(session_id),
            &authority,
            &D1Type::Real(Date::now().as_millis() as f64),
        ])?
        .first::<String>(Some("session_id"))
        .await?;
    let Some(session_id) = result else {
        return http::error(404, "user_not_found", "User with the requested ID could not be found.");
    };
    mint(env, &project, &user_id, &session_id, duration)
}

async fn parameters(request: &mut Request) -> Result<std::result::Result<Map<String, Value>, Response>> {
    let mut data = Map::new();
    for (name, value) in request.url()?.query_pairs() {
        match name.as_ref() {
            "duration" => {
                data.insert(
                    name.into_owned(),
                    value.parse::<i64>().map(Value::from).unwrap_or_else(|_| value.into_owned().into()),
                );
            }
            "sessionId" => {
                data.insert(name.into_owned(), Value::from(value.into_owned()));
            }
            _ => {}
        }
    }
    if request.inner().body().is_some() && request.headers().get("content-length")?.as_deref() != Some("0") {
        match input::<Value>(request).await? {
            Ok(Value::Object(fields)) => data.extend(fields),
            Ok(Value::Array(fields)) if fields.is_empty() => {}
            Ok(Value::Null) => {}
            Ok(_) => return Ok(Err(http::error(400, "general_argument_invalid", "Invalid JSON object")?)),
            Err(response) => return Ok(Err(response)),
        }
    }
    Ok(Ok(data))
}

fn duration(body: &Map<String, Value>) -> Option<u64> {
    match body.get("duration") {
        None | Some(Value::Null) => Some(900),
        Some(value) => value.as_u64().filter(|seconds| *seconds <= 3600),
    }
}

fn legacy_recent(request: &Request, env: &Env) -> Result<bool> {
    let version = request
        .headers()
        .get("x-appwrite-response-format")?
        .unwrap_or_else(|| env.var("_APP_SYSTEM_RESPONSE_FORMAT").ok().map(|v| v.to_string()).unwrap_or_default());
    let version = percent_decode_str(&version).decode_utf8().ok();
    Ok(version
        .as_deref()
        .and_then(|version| version.split('.').next()?.parse::<u32>().ok())
        .is_some_and(|major| major < 2))
}

fn has_jwt(request: &Request) -> Result<bool> {
    Ok(request.headers().get("x-appwrite-jwt")?.is_some_and(|token| !token.is_empty()))
}

fn mint_denied() -> Result<Response> {
    http::error(
        403,
        "user_jwt_creation_denied",
        "A JWT cannot be created from a request authorized with a JWT. Authenticate with a session cookie or session header instead.",
    )
}

fn mint(env: &Env, project: &str, user: &str, session: &str, duration: u64) -> Result<Response> {
    // `Range(0, 3600)` lets the reference validator pass 0 and its JWT
    // constructor then rejects a non-positive max age, so the reference fails
    // the request rather than minting an already-expired token. Do the same.
    if duration == 0 {
        return Err(worker::Error::RustError("JWT maximum age must be positive".into()));
    }
    let exp = Date::now().as_millis() / 1000 + duration;
    let token = Keys::current(env)?.encode(&Claims { project_id: project, user_id: user, session_id: session, exp })?;
    sessions::private_json(&json!({"jwt": token}), 201)
}
