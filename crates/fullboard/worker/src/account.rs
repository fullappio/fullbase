use std::collections::BTreeMap;

use futures_util::StreamExt;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use worker::{
    Date, Env, FormEntry, Headers, Method, Request, RequestInit, Response, Result,
    d1::D1Type,
    js_sys::{Array, Date as JsDate, Uint8Array},
    wasm_bindgen::{JsCast, JsValue},
};

use crate::{
    access::{self, Access, Scope},
    http,
    session::{ACTIVE_ACCOUNT, SessionUser},
};

pub(crate) mod abuse;
pub(crate) mod authenticate;
mod contact;
mod devices;
pub(crate) mod email_tokens;
pub(crate) mod identities;
pub(crate) mod jwts;
mod ldap;
mod lifecycle;
pub(crate) mod mfa;
pub(crate) mod oauth2;
mod passkeys;
mod password;
mod password_change;
mod phone;
pub(crate) mod policy;
mod sessions;
mod tokens;
pub(crate) mod user_sessions;
pub(crate) mod users;

pub use abuse::prune as prune_attempts;
pub(crate) use authenticate::oauth2_proofs::prune as prune_oauth2_proofs;
pub use devices::prune as prune_devices;
pub use passkeys::prune as prune_passkeys;

pub fn matches_route(method: Method, path: &str) -> bool {
    matches!(
        (&method, path),
        (Method::Get, "/v1/account" | "/v1/account/prefs")
            | (Method::Delete, "/v1/account")
            | (
                Method::Patch,
                "/v1/account/prefs"
                    | "/v1/account/password"
                    | "/v1/account/name"
                    | "/v1/account/email"
                    | "/v1/account/phone"
                    | "/v1/account/status"
            )
    ) || authenticate::Operation::lookup(&method, path).is_some()
        || email_tokens::Route::lookup(&method, path).is_some()
        || phone::lookup(&method, path).is_some()
        || devices::Route::lookup(&method, path).is_some()
        || passkeys::Route::lookup(&method, path).is_some()
        || authenticate::login_tokens::Route::lookup(&method, path).is_some()
        || ldap::matches(&method, path)
        || authenticate::native_oidc::matches(&method, path)
        || oauth2::Callback::lookup(&method, path).is_some()
        || oauth2::start::Start::lookup(&method, path).is_some()
        || oauth2::complete::Return::lookup(&method, path).is_some()
        || jwts::account_route(&method, path)
        || mfa::Route::lookup(&method, path).is_some()
        || sessions::matches(&method, path)
}

fn account_write(path: &str, method: &Method) -> bool {
    *method != Method::Get
        && matches!(
            path,
            "/v1/account/name"
                | "/v1/account/email"
                | "/v1/account/phone"
                | "/v1/account/password"
                | "/v1/account/prefs"
                | "/v1/account/status"
                | "/v1/account"
        )
}

fn account_model(mut value: Value, impersonator_user_id: Option<&str>) -> Value {
    if let Value::Object(fields) = &mut value {
        fields.entry("impersonatorUserId".to_owned()).or_insert(Value::Null);
        if let Some(actor) = impersonator_user_id {
            fields.insert("impersonatorUserId".to_owned(), Value::from(actor));
        }
    }
    value
}

pub async fn respond(request: &mut Request, env: &Env, path: &str) -> Result<Response> {
    if let Some(operation) = authenticate::Operation::lookup(&request.method(), path) {
        return operation.respond(request, env).await;
    }
    if let Some(operation) = email_tokens::Route::lookup(&request.method(), path) {
        return operation.respond(request, env).await;
    }
    if let Some(operation) = phone::lookup(&request.method(), path) {
        return operation.respond(request, env).await;
    }
    if let Some(operation) = devices::Route::lookup(&request.method(), path) {
        return operation.respond(request, env).await;
    }
    if let Some(operation) = passkeys::Route::lookup(&request.method(), path) {
        return operation.respond(request, env).await;
    }
    if let Some(operation) = authenticate::login_tokens::Route::lookup(&request.method(), path) {
        return operation.respond(request, env).await;
    }
    if ldap::matches(&request.method(), path) {
        return ldap::respond(request, env).await;
    }
    if authenticate::native_oidc::matches(&request.method(), path) {
        return authenticate::native_oidc::respond(request, env).await;
    }
    if let Some(callback) = oauth2::Callback::lookup(&request.method(), path) {
        return callback.respond(request, env).await;
    }
    if let Some(start) = oauth2::start::Start::lookup(&request.method(), path) {
        return start.respond(request, env).await;
    }
    if let Some(callback) = oauth2::complete::Return::lookup(&request.method(), path) {
        return callback.respond(request, env).await;
    }
    let mfa = mfa::Route::lookup(&request.method(), path);
    let scope = mfa.as_ref().map_or(Scope::Account, mfa::Route::scope);
    let user = match access::require(request, env, scope).await? {
        Access::Granted { session: Some(user), .. } => user,
        Access::Granted { session: None, .. } => {
            return Err(worker::Error::RustError("account scope requires a session".to_owned()));
        }
        Access::Denied(denial) => return denial.response(),
    };
    if account_write(path, &request.method()) && user.impersonated_by.is_some() {
        return lifecycle::read_only();
    }
    if let Some(route) = mfa {
        return route.respond(request, env, &user).await;
    }
    if jwts::account_route(&request.method(), path) {
        return jwts::account_create(request, env, &user, path).await;
    }
    if sessions::matches(&request.method(), path) {
        return sessions::respond(request, env, &user, path).await;
    }
    if path == "/v1/account" && request.method() == Method::Delete {
        return lifecycle::delete(request, env, &user).await;
    }
    if request.method() == Method::Patch {
        return match path {
            "/v1/account/password" => password_change::update(request, env, &user).await,
            "/v1/account/name" => contact::rename(request, env, &user).await,
            "/v1/account/email" => contact::update(request, env, &user, contact::Field::Email).await,
            "/v1/account/phone" => contact::update(request, env, &user, contact::Field::Phone).await,
            "/v1/account/status" => lifecycle::block(request, env, &user).await,
            _ => update_preferences(request, env, &user).await,
        };
    }
    let actor = user.impersonated_by.as_deref();
    let data = if path == "/v1/account/prefs" {
        serde_json::from_str::<Value>(&user.prefs)?
    } else {
        account_model(serde_json::from_str::<Value>(&user.account_profile)?, actor)
    };
    http::json_response(&data)
}

pub(crate) async fn input<T: DeserializeOwned>(request: &mut Request) -> Result<std::result::Result<T, Response>> {
    input_with_limit(request, 16_384).await
}

pub(crate) async fn input_with_limit<T: DeserializeOwned>(
    request: &mut Request,
    limit: usize,
) -> Result<std::result::Result<T, Response>> {
    let content_type = request.headers().get("Content-Type")?.unwrap_or_default();
    if !content_type.split(';').next().unwrap_or_default().trim().eq_ignore_ascii_case("application/json") {
        return Ok(Err(http::error(400, "general_argument_invalid", "Expected a JSON request body")?));
    }
    let data = match body_bytes(request, limit).await? {
        Ok(data) => data,
        Err(response) => return Ok(Err(response)),
    };
    Ok(match serde_json::from_slice(&data) {
        Ok(value) => Ok(value),
        Err(_) => Err(http::error(400, "general_argument_invalid", "Invalid JSON object")?),
    })
}

async fn input_fields(
    request: &mut Request,
    names: &[&str],
) -> Result<std::result::Result<Map<String, Value>, Response>> {
    input_named_fields(request, names, 16_384).await
}

pub(crate) async fn input_named_fields(
    request: &mut Request,
    names: &[&str],
    limit: usize,
) -> Result<std::result::Result<Map<String, Value>, Response>> {
    if request.inner().body().is_none() || request.headers().get("content-length")?.as_deref() == Some("0") {
        return Ok(Ok(Map::new()));
    }
    let content_type = request.headers().get("Content-Type")?.unwrap_or_default();
    let media = content_type.split(';').next().unwrap_or_default().trim();
    if !(media.eq_ignore_ascii_case("application/x-www-form-urlencoded")
        || media.eq_ignore_ascii_case("multipart/form-data"))
    {
        return Ok(match input_with_limit::<Value>(request, limit).await? {
            Ok(Value::Object(fields)) => Ok(fields),
            Ok(Value::Array(items)) if items.is_empty() => Ok(Map::new()),
            Ok(_) => Err(http::error(400, "general_argument_invalid", "Invalid JSON object")?),
            Err(response) => Err(response),
        });
    }
    let bytes = match body_bytes(request, limit).await? {
        Ok(bytes) => bytes,
        Err(response) => return Ok(Err(response)),
    };
    let headers = Headers::new();
    headers.set("Content-Type", &content_type)?;
    let mut init = RequestInit::new();
    init.with_method(Method::Post).with_headers(headers).with_body(Some(Uint8Array::from(bytes.as_slice()).into()));
    let mut parser = Request::new_with_init(request.url()?.as_str(), &init)?;
    let form = match parser.form_data().await {
        Ok(form) => form,
        Err(_) => return Ok(Err(http::error(400, "general_argument_invalid", "Invalid form data")?)),
    };
    let field = |name| match form.get_all(name)?.into_iter().last()? {
        FormEntry::Field(text) => Some(Value::String(text)),
        FormEntry::File(_) => None,
    };
    let mut fields = Map::new();
    let mut arrays = BTreeMap::new();
    for &name in names {
        let field_name = if let Some(array) = name.strip_suffix("[]") {
            arrays.insert(array, (BTreeMap::<u32, usize>::new(), Vec::new()));
            array
        } else {
            name
        };
        if let Some(value) = field(field_name) {
            fields.insert(field_name.to_owned(), value);
        }
    }
    if !arrays.is_empty() {
        let raw: JsValue = form.into();
        let raw: web_sys::FormData = raw.unchecked_into();
        for entry in raw.entries() {
            let entry: Array = entry?.unchecked_into();
            let Some(key) = entry.get(0).as_string() else { continue };
            let value = entry.get(1).as_string().map_or(Value::Null, Value::String);
            if let Some((indices, items)) = arrays.get_mut(key.as_str()) {
                indices.clear();
                items.clear();
                fields.insert(key, value);
                continue;
            }
            let Some((name, index)) = key.strip_suffix(']').and_then(|key| key.split_once('[')) else {
                continue;
            };
            let Some((indices, items)) = arrays.get_mut(name) else { continue };
            let position = if index.is_empty() {
                indices.last_key_value().map_or(Some(0_u32), |(largest, _)| largest.checked_add(1))
            } else {
                index.parse().ok()
            };
            let Some(position) = position else {
                fields.insert(name.to_owned(), Value::Object(Map::new()));
                arrays.remove(name);
                continue;
            };
            if let Some(&index) = indices.get(&position) {
                items[index] = value;
            } else {
                indices.insert(position, items.len());
                items.push(value);
            }
        }
        for (name, (_, items)) in arrays {
            if !items.is_empty() {
                fields.insert(name.to_owned(), Value::Array(items));
            }
        }
    }
    Ok(Ok(fields))
}

async fn body_bytes(request: &mut Request, limit: usize) -> Result<std::result::Result<Vec<u8>, Response>> {
    let mut body = request.stream()?;
    let mut data = Vec::new();
    while let Some(chunk) = body.next().await {
        let chunk = chunk?;
        if chunk.len() > limit - data.len() {
            return Ok(Err(http::error(
                413,
                "general_payload_too_large",
                "The request body exceeds the allowed size",
            )?));
        }
        data.extend_from_slice(&chunk);
    }
    Ok(Ok(data))
}

pub(crate) fn iso(ms: i64) -> Result<String> {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|date| date.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .ok_or_else(|| worker::Error::RustError("invalid identity timestamp".into()))
}

pub(crate) fn invalid_parameter(field: &str, description: &str) -> Result<Response> {
    http::error(400, "general_argument_invalid", &format!("Invalid `{field}` param: {description}"))
}

async fn update_preferences(request: &mut Request, env: &Env, user: &SessionUser) -> Result<Response> {
    let body = if request.headers().get("content-length")?.as_deref() == Some("0") || request.inner().body().is_none() {
        Value::Object(Map::new())
    } else {
        match request.json::<Value>().await {
            Ok(body @ Value::Object(_)) => body,
            _ => return invalid_preferences(),
        }
    };
    let prefs = match body.get("prefs") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(data)) => data.clone(),
        Some(Value::Array(items)) if items.is_empty() => Map::new(),
        _ => return invalid_preferences(),
    };
    let prefs = serde_json::to_string(&prefs)?;
    if prefs.len() > 65_535 {
        return invalid_preferences();
    }

    let time = Date::now();
    let now = time.as_millis();
    let timestamp = String::from(JsDate::from(time).to_iso_string());
    let db = env.d1("PLATFORM")?;
    // Recheck the credential and membership while updating. The SQL trigger records the
    // event only after a matching row changes, in the same transaction.
    let profile = db
        .prepare(format!(
            "UPDATE platform_users AS u
            SET prefs = ?7,
                account_profile = json_set(account_profile, '$.prefs', json(?7), '$.\"$updatedAt\"', ?8),
                prefs_revision = prefs_revision + 1
          WHERE u.project_id = ?1 AND u.id = ?2 AND EXISTS ({ACTIVE_ACCOUNT})
          RETURNING account_profile",
        ))
        .bind_refs(user.active_bindings(now).iter().chain([&D1Type::Text(&prefs), &D1Type::Text(&timestamp)]))?
        .first::<String>(Some("account_profile"))
        .await?;
    let Some(profile) = profile else {
        return access::Denial::Unauthorized.response();
    };
    http::json_response(&serde_json::from_str::<Value>(&profile)?)
}

fn invalid_preferences() -> Result<Response> {
    http::error(
        400,
        "general_argument_invalid",
        "Invalid `prefs` param: Expected a key-value object within the allowed size",
    )
}
