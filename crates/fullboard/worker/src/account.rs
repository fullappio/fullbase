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
    access::{self, Access, Denial, Scope},
    http,
    session::{self, ACTIVE_ACCOUNT, SessionUser},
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
pub(crate) mod password;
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

/// One entry per account route. [`Route::lookup`] is the only route table:
/// `matches_route` and [`respond`] both read it, so a path can neither be
/// admitted without a handler nor handled without being admitted.
enum Route<'a> {
    /// A module that runs its own `access::require`, for a scope that depends on
    /// the route and, for MFA, on the variant. None of these consume the user
    /// the core router resolves.
    Module(ModuleRoute<'a>),
    /// A route the core router authenticates and dispatches with the resolved
    /// account user.
    User(UserRoute<'a>),
}

enum ModuleRoute<'a> {
    Authenticate(authenticate::Operation),
    EmailToken(email_tokens::Route),
    Phone(phone::Route),
    Device(devices::Route<'a>),
    Passkey(passkeys::Route<'a>),
    LoginToken(authenticate::login_tokens::Route),
    Ldap,
    NativeOidc,
    OAuth2Callback(oauth2::Callback<'a>),
    OAuth2Start(oauth2::start::Start<'a>),
    OAuth2Return(oauth2::complete::Return<'a>),
}

enum UserRoute<'a> {
    Mfa(mfa::Route<'a>),
    Jwt,
    Sessions,
    Read,
    Preferences(Preferences),
    Delete,
    Name,
    Email,
    Phone,
    Password,
    Status,
}

#[derive(Clone, Copy)]
enum Preferences {
    Read,
    Update,
}

/// The reference `impersonation` label matrix (`app/controllers/shared/api.php`,
/// access-control steps 7-9). While a target is substituted:
/// - a read is allowed and shows the target's data, unless the route is `deny`;
/// - an account write is read-only, unless the route is `allow`;
/// - `allow` writes act on the impersonator's own credential, never the target.
#[derive(Clone, Copy, PartialEq)]
enum Impersonation {
    /// The target's account data: reads are allowed, writes are refused.
    Target,
    /// The impersonator's own JWT, MFA challenge or session.
    OwnCredential,
    /// The target's recovery codes stay closed even on GET.
    Deny,
}

impl<'a> Route<'a> {
    fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        // A CORS preflight is answered before dispatch (`cors::Cors::preflight`)
        // and must never resolve an account route: it carries no credential.
        if *method == Method::Options {
            return None;
        }
        // Modules authenticate themselves, in the order their paths overlap.
        if let Some(operation) = authenticate::Operation::lookup(method, path) {
            return Some(Self::Module(ModuleRoute::Authenticate(operation)));
        }
        if let Some(route) = email_tokens::Route::lookup(method, path) {
            return Some(Self::Module(ModuleRoute::EmailToken(route)));
        }
        if let Some(route) = phone::lookup(method, path) {
            return Some(Self::Module(ModuleRoute::Phone(route)));
        }
        if let Some(route) = devices::Route::lookup(method, path) {
            return Some(Self::Module(ModuleRoute::Device(route)));
        }
        if let Some(route) = passkeys::Route::lookup(method, path) {
            return Some(Self::Module(ModuleRoute::Passkey(route)));
        }
        if let Some(route) = authenticate::login_tokens::Route::lookup(method, path) {
            return Some(Self::Module(ModuleRoute::LoginToken(route)));
        }
        if ldap::matches(method, path) {
            return Some(Self::Module(ModuleRoute::Ldap));
        }
        if authenticate::native_oidc::matches(method, path) {
            return Some(Self::Module(ModuleRoute::NativeOidc));
        }
        // The OAuth2 callback carries its project in the path and is public.
        if let Some(route) = oauth2::Callback::lookup(method, path) {
            return Some(Self::Module(ModuleRoute::OAuth2Callback(route)));
        }
        if let Some(route) = oauth2::start::Start::lookup(method, path) {
            return Some(Self::Module(ModuleRoute::OAuth2Start(route)));
        }
        if let Some(route) = oauth2::complete::Return::lookup(method, path) {
            return Some(Self::Module(ModuleRoute::OAuth2Return(route)));
        }

        // Core account routes, authenticated here with `Scope::Account` except
        // for the MFA challenge/factor routes that use `Scope::AccountMfa`.
        if let Some(route) = mfa::Route::lookup(method, path) {
            return Some(Self::User(UserRoute::Mfa(route)));
        }
        if jwts::account_route(method, path) {
            return Some(Self::User(UserRoute::Jwt));
        }
        if sessions::matches(method, path) {
            return Some(Self::User(UserRoute::Sessions));
        }
        match (method, path) {
            (Method::Get, "/v1/account") => Some(Self::User(UserRoute::Read)),
            (Method::Get, "/v1/account/prefs") => Some(Self::User(UserRoute::Preferences(Preferences::Read))),
            (Method::Patch, "/v1/account/prefs") => Some(Self::User(UserRoute::Preferences(Preferences::Update))),
            (Method::Patch, "/v1/account/name") => Some(Self::User(UserRoute::Name)),
            (Method::Patch, "/v1/account/email") => Some(Self::User(UserRoute::Email)),
            (Method::Patch, "/v1/account/phone") => Some(Self::User(UserRoute::Phone)),
            (Method::Patch, "/v1/account/password") => Some(Self::User(UserRoute::Password)),
            (Method::Patch, "/v1/account/status") => Some(Self::User(UserRoute::Status)),
            (Method::Delete, "/v1/account") => Some(Self::User(UserRoute::Delete)),
            _ => None,
        }
    }
}

impl<'a> ModuleRoute<'a> {
    async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        match self {
            Self::Authenticate(route) => route.respond(request, env).await,
            Self::EmailToken(route) => route.respond(request, env).await,
            Self::Phone(route) => route.respond(request, env).await,
            Self::Device(route) => route.respond(request, env).await,
            Self::Passkey(route) => route.respond(request, env).await,
            Self::LoginToken(route) => route.respond(request, env).await,
            Self::Ldap => ldap::respond(request, env).await,
            Self::NativeOidc => authenticate::native_oidc::respond(request, env).await,
            Self::OAuth2Callback(route) => route.respond(request, env).await,
            Self::OAuth2Start(route) => route.respond(request, env).await,
            Self::OAuth2Return(route) => route.respond(request, env).await,
        }
    }
}

impl UserRoute<'_> {
    /// The routes whose reference response model is `MODEL_ACCOUNT`.
    fn returns_account(&self) -> bool {
        match self {
            Self::Mfa(route) => matches!(route, mfa::Route::Enable | mfa::Route::VerifyAuthenticator(_)),
            Self::Read
            | Self::Preferences(Preferences::Update)
            | Self::Name
            | Self::Email
            | Self::Phone
            | Self::Password
            | Self::Status => true,
            Self::Jwt | Self::Sessions | Self::Preferences(Preferences::Read) | Self::Delete => false,
        }
    }

    fn scope(&self) -> Scope {
        match self {
            Self::Mfa(route) => route.scope(),
            _ => Scope::Account,
        }
    }

    fn impersonation(&self, method: &Method, path: &str) -> Impersonation {
        match self {
            Self::Mfa(mfa::Route::ReadRecovery) => Impersonation::Deny,
            Self::Mfa(mfa::Route::CreateChallenge | mfa::Route::ConfirmChallenge) => Impersonation::OwnCredential,
            // `POST /v1/account/jwts` mints the impersonator's own token.
            Self::Jwt => Impersonation::OwnCredential,
            // Only the single-session delete is `impersonation: allow`; the bulk
            // delete of every session is not.
            Self::Sessions if *method == Method::Delete && path != "/v1/account/sessions" => {
                Impersonation::OwnCredential
            }
            _ => Impersonation::Target,
        }
    }

    async fn respond(self, request: &mut Request, env: &Env, user: &SessionUser, path: &str) -> Result<Response> {
        match self {
            Self::Mfa(route) => route.respond(request, env, user).await,
            Self::Jwt => jwts::account_create(request, env, user, path).await,
            Self::Sessions => sessions::respond(request, env, user, path).await,
            Self::Read => {
                let actor = user.impersonated_by.as_deref();
                private_json(&account_model(serde_json::from_str::<Value>(&user.account_profile)?, actor))
            }
            Self::Preferences(Preferences::Read) => private_json(&serde_json::from_str::<Value>(&user.prefs)?),
            Self::Preferences(Preferences::Update) => update_preferences(request, env, user).await,
            Self::Delete => lifecycle::delete(request, env, user).await,
            Self::Name => contact::rename(request, env, user).await,
            Self::Email => contact::update(request, env, user, contact::Field::Email).await,
            Self::Phone => contact::update(request, env, user, contact::Field::Phone).await,
            Self::Password => password_change::update(request, env, user).await,
            Self::Status => lifecycle::block(request, env, user).await,
        }
    }
}

pub fn matches_route(method: Method, path: &str) -> bool {
    Route::lookup(&method, path).is_some()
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

/// Personal account data must not be stored by a browser, proxy or CDN. The
/// CORS pass adds `Vary: Origin` to every routed response.
fn private_json(data: &Value) -> Result<Response> {
    let mut response = http::json_response(data)?;
    response.headers_mut().set("Cache-Control", "private, no-store")?;
    Ok(response)
}

pub async fn respond(request: &mut Request, env: &Env, path: &str) -> Result<Response> {
    let Some(route) = Route::lookup(&request.method(), path) else {
        return http::route_not_found();
    };
    match route {
        Route::Module(route) => route.respond(request, env).await,
        Route::User(route) => {
            let account_model = route.returns_account();
            let response = user_respond(route, request, env, path).await?;
            if account_model { shape_account(request, env, response).await } else { Ok(response) }
        }
    }
}

/// Applies the `X-Appwrite-Response-Format` filters to a `MODEL_ACCOUNT` body,
/// as the reference response does for every route that returns it (`V21`
/// removes `impersonator`/`impersonatorUserId` below 1.9.0). Status, cookies and
/// the other headers are kept as the handler set them.
async fn shape_account(request: &Request, env: &Env, mut response: Response) -> Result<Response> {
    let selection = http::format_plan(request, env)?.selection();
    if !selection.shapes_response() || !(200..300).contains(&response.status_code()) {
        return Ok(response);
    }
    let status = response.status_code();
    let headers = response.headers().clone();
    let bytes = response.bytes().await?;
    let body = match serde_json::from_slice::<Value>(&bytes) {
        Ok(mut value) => {
            crate::compat::shape_response_selected(
                selection,
                "account",
                &mut value,
                &crate::compat::Context::default(),
            );
            serde_json::to_vec(&value)?
        }
        Err(_) => bytes,
    };
    Ok(Response::from_bytes(body)?.with_status(status).with_headers(headers))
}

async fn user_respond(route: UserRoute<'_>, request: &mut Request, env: &Env, path: &str) -> Result<Response> {
    let scope = route.scope();
    let user = match access::require(request, env, scope).await? {
        // The account routes are tenant-scoped: the credential must resolve in
        // the requested project to the user it names. A mismatched project or
        // an empty actor (an organization grant) is never a user account.
        Access::Granted { project, session: Some(user), .. }
            if project == user.project_id && !user.user_id.is_empty() =>
        {
            user
        }
        Access::Granted { session: Some(_), .. } | Access::Granted { session: None, .. } => {
            // A project or organization key is a server credential, not an
            // account session. Never turn this refusal into a 500.
            return Denial::Scope { names: scope.names(), role: "applications" }.response();
        }
        Access::Denied(denial) => return denial.response(),
    };
    // `access::require` already enforces the blocked, password-reset and MFA
    // factor state for the resolved credential, including an impersonated
    // target. Re-check the JWT lifetime at dispatch: it may have expired while
    // the request was being resolved.
    if user.credential_expired(Date::now().as_millis()) {
        return Denial::JwtInvalid.response();
    }

    if user.impersonated_by.is_some() {
        let impersonation = route.impersonation(&request.method(), path);
        if impersonation == Impersonation::Deny
            || (impersonation == Impersonation::Target && request.method() != Method::Get)
        {
            return lifecycle::read_only();
        }
        if impersonation == Impersonation::OwnCredential {
            // The target substitution replaced the actor. `impersonation: allow`
            // routes act on the impersonator's own credential, so recover it
            // from the session the request authenticated with. A JWT-only
            // caller has no session credential left to recover; refuse rather
            // than act on the target.
            let db = env.d1("PLATFORM")?;
            return match session::resolve(request, &db, &user.project_id).await? {
                Some(actor) => route.respond(request, env, &actor, path).await,
                None => Denial::Unauthorized.response(),
            };
        }
    }
    route.respond(request, env, &user, path).await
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
    // A framing mismatch can make the runtime refuse the stream or a chunk; the
    // reference answers 400 for a body it cannot read, never a 500.
    let mut body = match request.stream() {
        Ok(body) => body,
        Err(_) => {
            return Ok(Err(http::error(400, "general_argument_invalid", "The request body could not be read")?));
        }
    };
    let mut data = Vec::new();
    while let Some(chunk) = body.next().await {
        let Ok(chunk) = chunk else {
            return Ok(Err(http::error(400, "general_argument_invalid", "The request body could not be read")?));
        };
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
        .map(|date| date.to_rfc3339_opts(chrono::SecondsFormat::Millis, false))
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
        return Denial::Unauthorized.response();
    };
    private_json(&serde_json::from_str::<Value>(&profile)?)
}

fn invalid_preferences() -> Result<Response> {
    http::error(
        400,
        "general_argument_invalid",
        "Invalid `prefs` param: Expected a key-value object within the allowed size",
    )
}
