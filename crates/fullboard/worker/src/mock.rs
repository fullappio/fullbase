//! Mock routes that are not OAuth2/OIDC provider stand-ins.
//!
//! These endpoints exist for the e2e suites only and follow
//! `src/Appwrite/Platform/Modules/Mock`:
//!
//! * `POST /v1/mock/api-key-unprefixed` creates a development-only key whose
//!   secret has no `standard_` prefix (the legacy key format the SDK suites
//!   still exercise).
//! * `GET /v1/mock/github/callback` creates the VCS installation the reviews,
//!   VCS and functions suites connect through.
//! * `GET /v1/mock/tests/locale` answers the `mock` translation key.
//! * `GET /v1/mock/tests/avatars/*` serves the deliberately broken favicon
//!   fixtures the avatar suite decodes.
//!
//! The two mutating routes are gated on `_APP_ENV=development`, exactly like
//! the reference, and return `general_not_implemented` (405) otherwise.

use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{account::iso, auth_secrets, http, identifiers};

/// The published project scopes, compiled from `app/config/scopes/project.php`
/// by the same build step the Console catalogue uses.
const PROJECT_SCOPES: &str = include_str!(concat!(env!("OUT_DIR"), "/console-project-scopes.json"));
/// The language codes the reference accepts, from `app/config/locale/codes.php`.
const LOCALE_CATALOG: &str = include_str!("../data/locale.json");
/// Must match `project::keys`' purpose, or a key created here cannot be read
/// back by the regular key endpoints.
const KEY_PURPOSE: &str = "project-api-key";
const KEY_NAME: &str = "Outdated key";
const UID_DESCRIPTION: &str = "UID must contain at most 36 chars. Valid chars are a-z, A-Z, 0-9, period, hyphen, and underscore. Can't start with a leading period, hyphen, or underscore";
const BAD_ICON: &str = "<html><body>error page</body></html>";
const TRUNCATED_ICON: &[u8] = b"\x89PNG\r\n\x1A\n\x00\x00\x00\rIHDR";
const FAVICON_PAGE: &str = "<!DOCTYPE html>\n<html>\n<head>\n<link rel=\"icon\" href=\"/v1/mock/tests/avatars/bad-icon.png\" sizes=\"64x64\">\n</head>\n<body>favicon test page</body>\n</html>";
const FAVICON_PAGE_TRUNCATED: &str = "<!DOCTYPE html>\n<html>\n<head>\n<link rel=\"icon\" href=\"/v1/mock/tests/avatars/truncated-icon.png\" sizes=\"64x64\">\n</head>\n<body>truncated favicon test page</body>\n</html>";

pub fn matches(path: &str) -> bool {
    path == "/v1/mock" || path.starts_with("/v1/mock/")
}

#[derive(Clone, Copy)]
enum Route {
    CreateApiKey,
    GitHubCallback,
    Locale,
    BadIcon,
    TruncatedIcon,
    FaviconPage,
    FaviconPageTruncated,
}

impl Route {
    fn lookup(method: &Method, path: &str) -> Option<Self> {
        match method {
            Method::Post if path == "/v1/mock/api-key-unprefixed" => Some(Self::CreateApiKey),
            Method::Get => match path {
                "/v1/mock/github/callback" => Some(Self::GitHubCallback),
                "/v1/mock/tests/locale" => Some(Self::Locale),
                "/v1/mock/tests/avatars/bad-icon.png" => Some(Self::BadIcon),
                "/v1/mock/tests/avatars/truncated-icon.png" => Some(Self::TruncatedIcon),
                "/v1/mock/tests/avatars/favicon-page" => Some(Self::FaviconPage),
                "/v1/mock/tests/avatars/favicon-page-truncated" => Some(Self::FaviconPageTruncated),
                _ => None,
            },
            _ => None,
        }
    }
}

pub async fn respond(request: &mut Request, env: &Env) -> Result<Response> {
    let Some(route) = Route::lookup(&request.method(), request.path().as_str()) else {
        return http::route_not_found();
    };
    match route {
        Route::CreateApiKey => create_api_key(request, env).await,
        Route::GitHubCallback => github_callback(request, env).await,
        Route::Locale => locale(request, env),
        Route::BadIcon => body(BAD_ICON.as_bytes(), "text/html"),
        Route::TruncatedIcon => body(TRUNCATED_ICON, "image/png"),
        Route::FaviconPage => body(FAVICON_PAGE.as_bytes(), "text/html"),
        Route::FaviconPageTruncated => body(FAVICON_PAGE_TRUNCATED.as_bytes(), "text/html"),
    }
}

fn body(bytes: &[u8], content_type: &str) -> Result<Response> {
    let mut response = Response::from_bytes(bytes.to_vec())?;
    response.headers_mut().set("Content-Type", content_type)?;
    Ok(response)
}

fn development(env: &Env) -> bool {
    env.var("_APP_ENV").is_ok_and(|value| value.to_string() == "development")
}

fn not_implemented() -> Result<Response> {
    http::error(
        405,
        "general_not_implemented",
        "This method was not fully implemented yet. If you believe this is a mistake, please upgrade your Appwrite server version.",
    )
}

// ---------------------------------------------------------------------------
// Parameters
// ---------------------------------------------------------------------------

enum Uid {
    Value(String),
    Missing,
    Invalid,
}

fn uid(value: Option<&str>) -> Uid {
    match value {
        None => Uid::Missing,
        Some(value) if valid_uid(value) => Uid::Value(value.to_owned()),
        Some(_) => Uid::Invalid,
    }
}

fn body_uid(params: &Map<String, Value>, name: &str) -> Uid {
    match params.get(name) {
        None => Uid::Missing,
        Some(Value::String(value)) => uid(Some(value)),
        Some(_) => Uid::Invalid,
    }
}

fn valid_uid(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 36
        && value.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

fn uid_or_error(param: Uid, name: &str) -> std::result::Result<String, Result<Response>> {
    match param {
        Uid::Value(value) => Ok(value),
        Uid::Missing => Err(missing_param(name)),
        Uid::Invalid => Err(invalid_uid(name)),
    }
}

fn missing_param(name: &str) -> Result<Response> {
    http::error(400, "general_argument_invalid", &format!("Param \"{name}\" is not optional."))
}

fn invalid_uid(name: &str) -> Result<Response> {
    http::error(400, "general_argument_invalid", &format!("Invalid `{name}` param: {UID_DESCRIPTION}"))
}

/// Query parameters, which is where GET actions read their arguments.
fn query(request: &Request, name: &str) -> Result<Option<String>> {
    let url = request.url()?;
    Ok(url.query_pairs().filter(|(key, _)| key == name).last().map(|(_, value)| value.into_owned()))
}

/// The reference only reads the request payload for POST/PUT/PATCH/DELETE.
/// Invalid JSON decodes to an empty parameter set, so the param then reads as
/// missing rather than malformed.
async fn body_params(request: &mut Request) -> Result<Map<String, Value>> {
    let content_type = request.headers().get("content-type")?.unwrap_or_default();
    let content_type = content_type.split(';').next().unwrap_or_default().trim();
    if !content_type.eq_ignore_ascii_case("application/json") {
        return Ok(Map::new());
    }
    let raw = request.text().await?;
    Ok(match serde_json::from_str::<Value>(&raw) {
        Ok(Value::Object(params)) => params,
        _ => Map::new(),
    })
}

// ---------------------------------------------------------------------------
// API key without the standard prefix
// ---------------------------------------------------------------------------

async fn project_exists(db: &D1Database, id: &str) -> Result<bool> {
    Ok(db
        .prepare("SELECT 1 AS found FROM platform_projects WHERE id=?1")
        .bind_refs([&D1Type::Text(id)])?
        .first::<u8>(Some("found"))
        .await?
        .is_some())
}

static SCOPES: LazyLock<Vec<Value>> = LazyLock::new(|| {
    let catalog: Vec<Value> =
        serde_json::from_str(PROJECT_SCOPES).expect("the build emits the published project scopes");
    catalog.into_iter().map(|scope| scope["$id"].clone()).collect()
});

/// The reference writes `bin2hex(random_bytes(128))` without a prefix and
/// stores the plaintext secret. The port still stores a digest plus a sealed
/// copy so the regular key list can reveal it; authentication is unchanged,
/// because an unprefixed secret is looked up by digest exactly like a
/// `standard_` one. Only this development-gated route mints such a key, so
/// production key creation still always yields a `standard_` secret.
async fn create_api_key(request: &mut Request, env: &Env) -> Result<Response> {
    let params = body_params(request).await?;
    let project_id = match uid_or_error(body_uid(&params, "projectId"), "projectId") {
        Ok(value) => value,
        Err(response) => return response,
    };
    if !development(env) {
        return not_implemented();
    }

    let db = env.d1("PLATFORM")?;
    if !project_exists(&db, &project_id).await? {
        return http::error(
            404,
            "project_not_found",
            "Project with the requested ID could not be found. Please check the value of the X-Appwrite-Project header to ensure the correct project ID is being used.",
        );
    }

    let id = identifiers::unique()?;
    let secret = identifiers::random_hex::<128>()?;
    let digest = format!("{:x}", Sha256::digest(secret.as_bytes()));
    let sealed = auth_secrets::seal(env, &project_id, "", KEY_PURPOSE, &id, &secret)?;
    let stamp = iso(Date::now().as_millis() as i64)?.replace("+00:00", "Z");
    let scopes = SCOPES.as_slice();
    let scopes_json = Value::Array(scopes.to_vec()).to_string();
    let profile = json!({
        "$id": id,
        "$createdAt": stamp,
        "$updatedAt": stamp,
        "name": KEY_NAME,
        "expire": "",
        "description": "",
        "accessedAt": "",
        "sdks": [],
    })
    .to_string();
    db.prepare(
        "INSERT INTO platform_project_keys(project_id,id,secret_digest,scopes,expires_at_ms,profile,sealed_secret,ephemeral)
         VALUES(?1,?2,?3,?4,NULL,?5,?6,0)",
    )
    .bind_refs(
        [
            D1Type::Text(&project_id),
            D1Type::Text(&id),
            D1Type::Text(&digest),
            D1Type::Text(&scopes_json),
            D1Type::Text(&profile),
            D1Type::Text(&sealed),
        ]
        .iter(),
    )?
    .run()
    .await?;

    // Response order follows the published Key model.
    let key = json!({
        "$id": id,
        "$createdAt": stamp,
        "$updatedAt": stamp,
        "name": KEY_NAME,
        "description": "",
        "expire": "",
        "scopes": scopes,
        "secret": secret,
        "accessedAt": "",
        "sdks": [],
    });
    Ok(http::json_response(&key)?.with_status(201))
}

// ---------------------------------------------------------------------------
// GitHub installation callback
// ---------------------------------------------------------------------------

/// The reference creates one `installations` document per call. The port keeps
/// installations in two tables (the VCS module's `platform_vcs_installations`
/// and the reviews module's `platform_review_installations`); both are written
/// so either consumer resolves the installation the callback returned. A row
/// already present for the provider installation is reused, which keeps the
/// callback idempotent instead of tripping the VCS unique constraint.
const INSTALLATION_TABLES: [&str; 2] = ["platform_vcs_installations", "platform_review_installations"];

async fn installation_id(
    db: &D1Database,
    project: &str,
    provider_installation_id: &str,
    stamp: &str,
) -> Result<String> {
    let mut id = None;
    for table in INSTALLATION_TABLES {
        id = db
            .prepare(format!(
                "SELECT id FROM {table} WHERE project_id=?1 AND provider='github' AND provider_installation_id=?2 LIMIT 1"
            ))
            .bind_refs(
                [D1Type::Text(project), D1Type::Text(provider_installation_id)]
                    .iter(),
            )?
            .first::<String>(Some("id"))
            .await?;
        if id.is_some() {
            break;
        }
    }
    let id = match id {
        Some(id) => id,
        None => identifiers::unique()?,
    };
    for table in INSTALLATION_TABLES {
        db.prepare(format!(
            "INSERT INTO {table}(project_id,id,provider,provider_installation_id,organization,personal,
                review_new_repositories,created_at,updated_at)
             VALUES(?1,?2,'github',?3,'',0,0,?4,?4)
             ON CONFLICT(project_id,id) DO UPDATE SET updated_at=excluded.updated_at"
        ))
        .bind_refs(
            [D1Type::Text(project), D1Type::Text(&id), D1Type::Text(provider_installation_id), D1Type::Text(stamp)]
                .iter(),
        )?
        .run()
        .await?;
    }
    Ok(id)
}

/// The reference action answers `200` with `{"installationId": ...}`
/// (`$response->json`); it does not redirect.
async fn github_callback(request: &Request, env: &Env) -> Result<Response> {
    let installation = query(request, "providerInstallationId")?;
    let installation = match uid_or_error(uid(installation.as_deref()), "providerInstallationId") {
        Ok(value) => value,
        Err(response) => return response,
    };
    let project = query(request, "projectId")?;
    let project = match uid_or_error(uid(project.as_deref()), "projectId") {
        Ok(value) => value,
        Err(response) => return response,
    };
    if !development(env) {
        return not_implemented();
    }

    let db = env.d1("PLATFORM")?;
    if !project_exists(&db, &project).await? {
        return http::error(404, "project_not_found", "Project with the ID from state could not be found.");
    }

    let stamp = iso(Date::now().as_millis() as i64)?.replace("+00:00", "Z");
    let id = installation_id(&db, &project, &installation, &stamp).await?;
    http::json_response(&json!({"installationId": id}))
}

// ---------------------------------------------------------------------------
// Locale
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct LocaleCatalog {
    codes: Vec<LocaleCode>,
}

#[derive(Deserialize)]
struct LocaleCode {
    code: String,
}

static LOCALE_CODES: LazyLock<Vec<String>> = LazyLock::new(|| {
    serde_json::from_str::<LocaleCatalog>(LOCALE_CATALOG)
        .expect("the compiled locale catalogue")
        .codes
        .into_iter()
        .map(|code| code.code)
        .collect()
});

/// The `mock` key of `app/config/locale/translations`; every other language
/// falls back to English, as the reference `Locale` fallback does.
fn translation(code: &str) -> &'static str {
    match code {
        "de" => "Eine Beispielübersetzung für Testzwecke.",
        "fr" => "Une traduction factice à des fins de test.",
        _ => "A mock translation for testing purposes.",
    }
}

/// The reference action never sets a content type: Swoole then sends its
/// default `text/html` (no charset), which is what the suite reads.
fn locale(request: &Request, env: &Env) -> Result<Response> {
    let requested = match query(request, "locale")? {
        Some(locale) => Some(locale),
        None => request.headers().get("x-appwrite-locale")?,
    };
    let code = match requested {
        Some(code) if LOCALE_CODES.iter().any(|known| known == &code) => code,
        _ => env.var("APP_LOCALE").map(|value| value.to_string()).unwrap_or_else(|_| "en".to_owned()),
    };
    body(translation(&code).as_bytes(), "text/html")
}
