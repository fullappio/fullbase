//! `/v1/vcs` — VCS providers, installations, repository browsing and webhooks.
//!
//! One module serves every provider the reference registers (`github`, `gitlab`,
//! `gitea`, `bitbucket`, `origin`, `entire`). Installations and repository links
//! live per project in D1; provider tokens are sealed with the project-scoped
//! secret helper; webhook deliveries are verified before any D1 write and then
//! fanned out to durable jobs.

mod jobs;

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use futures_util::StreamExt;
use hmac::{Hmac, KeyInit, Mac};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sha2_11::Sha256 as HmacSha256;
use worker::{
    Date, Env, Fetch, Headers, Method, Request, RequestInit, RequestRedirect, Response, Result, Url,
    d1::{D1Database, D1Type},
    js_sys::{Array, JSON, Object, Reflect, Uint8Array, global},
    wasm_bindgen::{JsCast, JsValue},
    wasm_bindgen_futures::JsFuture,
};

use crate::{
    access::{self, Denial},
    account::{input, invalid_parameter, iso},
    auth_secrets, http, identifiers, origin,
    project::{self, GRANTED},
    session,
};

const MAX_WEBHOOK_BYTES: usize = 1_048_576;
const MAX_PROVIDER_BODY_BYTES: usize = 2_097_152;
const STATE_TTL_SECONDS: i64 = 3600;
const STATE_MAX_BYTES: usize = 4096;
const TOKEN_PURPOSE: &str = "vcs-installation";
const DEFAULT_LIST: usize = 25;
const DEFAULT_REPOSITORIES: usize = 4;
const DEFAULT_NAMESPACES: usize = 20;
const MAX_PROVIDER_PAGES: usize = 50;
const PROVIDER_TIMEOUT_MS: u32 = 15_000;

pub fn matches(path: &str) -> bool {
    path.starts_with("/v1/vcs/")
}

pub async fn respond(request: &mut Request, env: &Env) -> Result<Response> {
    let path = request.path();
    let method = request.method();
    match Route::lookup(&method, &path) {
        Some(route) => route.respond(request, env).await,
        None => http::route_not_found(),
    }
}

// ---------------------------------------------------------------------------
// Providers
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Provider {
    GitHub,
    GitLab,
    Gitea,
    Bitbucket,
    Entire,
    Origin,
}

impl Provider {
    const ALL: [Self; 6] = [Self::GitHub, Self::GitLab, Self::Gitea, Self::Bitbucket, Self::Entire, Self::Origin];

    fn key(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::GitLab => "gitlab",
            Self::Gitea => "gitea",
            Self::Bitbucket => "bitbucket",
            Self::Entire => "entire",
            Self::Origin => "origin",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::GitHub => "GitHub",
            Self::GitLab => "GitLab",
            Self::Gitea => "Gitea",
            Self::Bitbucket => "Bitbucket",
            Self::Entire => "Entire",
            Self::Origin => "Origin",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|provider| provider.key() == value)
    }

    fn has_oauth(self) -> bool {
        matches!(self, Self::GitHub | Self::GitLab | Self::Gitea | Self::Bitbucket)
    }

    fn configured(self, env: &Env) -> bool {
        match self {
            Self::GitHub => [
                "_APP_VCS_GITHUB_APP_NAME",
                "_APP_VCS_GITHUB_PRIVATE_KEY",
                "_APP_VCS_GITHUB_APP_ID",
                "_APP_VCS_GITHUB_CLIENT_ID",
                "_APP_VCS_GITHUB_CLIENT_SECRET",
                "_APP_VCS_GITHUB_WEBHOOK_SECRET",
            ]
            .iter()
            .all(|name| variable(env, name).is_some()),
            Self::GitLab => {
                ["_APP_VCS_GITLAB_CLIENT_ID", "_APP_VCS_GITLAB_CLIENT_SECRET", "_APP_VCS_GITLAB_WEBHOOK_SECRET"]
                    .iter()
                    .all(|name| variable(env, name).is_some())
            }
            Self::Gitea => [
                "_APP_VCS_GITEA_ENDPOINT",
                "_APP_VCS_GITEA_CLIENT_ID",
                "_APP_VCS_GITEA_CLIENT_SECRET",
                "_APP_VCS_GITEA_WEBHOOK_SECRET",
            ]
            .iter()
            .all(|name| variable(env, name).is_some()),
            Self::Bitbucket => [
                "_APP_VCS_BITBUCKET_CLIENT_ID",
                "_APP_VCS_BITBUCKET_CLIENT_SECRET",
                "_APP_VCS_BITBUCKET_WEBHOOK_SECRET",
            ]
            .iter()
            .all(|name| variable(env, name).is_some()),
            Self::Origin => {
                variable(env, "_APP_VCS_ORIGIN_CLIENT_ID").is_some()
                    && variable(env, "_APP_VCS_ORIGIN_PRIVATE_KEY").is_some()
            }
            Self::Entire => {
                variable(env, "_APP_VCS_ENTIRE_PLUGIN").is_some()
                    && variable(env, "_APP_VCS_ENTIRE_PRIVATE_KEY").is_some()
                    && variable(env, "_APP_VCS_ENTIRE_ISSUER").is_some()
            }
        }
    }

    fn configuration_error(self) -> Result<Response> {
        let message = if matches!(self, Self::Entire | Self::Origin) {
            "This endpoint is not implemented on this server. Please configure VCS (Version Control System) variables in .env file."
        } else {
            return http::error(
                500,
                "general_server_error",
                &format!(
                    "{} provider is not configured. Please configure VCS (Version Control System) variables in .env file.",
                    self.name()
                ),
            );
        };
        http::error(500, "general_server_error", message)
    }

    fn api_base(self, env: &Env) -> String {
        match self {
            Self::GitHub => "https://api.github.com".to_owned(),
            Self::GitLab => format!("{}/api/v4", self.endpoint(env)),
            Self::Gitea => format!("{}/api/v1", self.endpoint(env)),
            Self::Bitbucket => "https://api.bitbucket.org/2.0".to_owned(),
            Self::Entire => format!("{}/api/v1", self.endpoint(env)),
            Self::Origin => "https://api.cursor.com/v1/origin".to_owned(),
        }
    }

    fn endpoint(self, env: &Env) -> String {
        match self {
            Self::GitLab => {
                variable(env, "_APP_VCS_GITLAB_ENDPOINT").unwrap_or_else(|| "https://gitlab.com".to_owned())
            }
            Self::Gitea => variable(env, "_APP_VCS_GITEA_ENDPOINT").unwrap_or_default(),
            Self::Entire => {
                variable(env, "_APP_VCS_ENTIRE_ENDPOINT").unwrap_or_else(|| "https://us.auth.entire.io".to_owned())
            }
            Self::Origin => "https://api.cursor.com/v1/origin".to_owned(),
            Self::GitHub => "https://api.github.com".to_owned(),
            Self::Bitbucket => "https://api.bitbucket.org/2.0".to_owned(),
        }
    }

    fn browser_endpoint(self, env: &Env) -> String {
        match self {
            Self::Gitea => variable(env, "_APP_VCS_GITEA_BROWSER_ENDPOINT").unwrap_or_else(|| self.endpoint(env)),
            _ => self.endpoint(env),
        }
    }

    fn webhook_secret(self, env: &Env) -> Option<String> {
        match self {
            Self::GitHub => variable(env, "_APP_VCS_GITHUB_WEBHOOK_SECRET"),
            Self::GitLab => variable(env, "_APP_VCS_GITLAB_WEBHOOK_SECRET"),
            Self::Gitea => variable(env, "_APP_VCS_GITEA_WEBHOOK_SECRET"),
            Self::Bitbucket => variable(env, "_APP_VCS_BITBUCKET_WEBHOOK_SECRET"),
            Self::Entire | Self::Origin => None,
        }
    }

    fn organization_url(self, env: &Env, organization: &str) -> String {
        if organization.is_empty() {
            return String::new();
        }
        match self {
            Self::GitHub => format!("https://github.com/{organization}"),
            Self::GitLab => format!("{}/{}", self.endpoint(env), organization),
            Self::Gitea => format!("{}/{}", self.browser_endpoint(env), organization),
            Self::Bitbucket => format!("https://bitbucket.org/{organization}"),
            Self::Entire | Self::Origin => String::new(),
        }
    }
}

fn variable(env: &Env, name: &str) -> Option<String> {
    env.var(name)
        .ok()
        .map(|value| value.to_string())
        .or_else(|| env.secret(name).ok().map(|value| value.to_string()))
        .filter(|value| !value.is_empty())
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

enum Route<'a> {
    Installations,
    Installation(&'a str),
    Namespaces(&'a str),
    Jobs,
    Job(&'a str),
    Authorize(Provider),
    Callback(Provider),
    Events(Provider),
    Repositories(&'a str),
    Repository(&'a str, &'a str),
    Branches(&'a str, &'a str),
    Contents(&'a str, &'a str),
    Detections(&'a str, Option<&'a str>),
    CreateRepository(&'a str),
    ExternalDeployment(&'a str, &'a str),
}

impl<'a> Route<'a> {
    fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        let tail = path.strip_prefix("/v1/vcs/")?;
        if tail == "installations" {
            return (*method == Method::Get).then_some(Self::Installations);
        }
        if tail == "jobs" {
            return (*method == Method::Get).then_some(Self::Jobs);
        }
        if let Some(id) = tail.strip_prefix("jobs/") {
            return (*method == Method::Get && !id.is_empty() && !id.contains('/')).then_some(Self::Job(id));
        }
        if let Some(rest) = tail.strip_prefix("installations/") {
            let (installation, action) = rest.split_once('/').unwrap_or((rest, ""));
            if installation.is_empty() {
                return None;
            }
            return match (method, action) {
                (Method::Get, "") => Some(Self::Installation(installation)),
                (Method::Delete, "") => Some(Self::Installation(installation)),
                (Method::Get, "namespaces") => Some(Self::Namespaces(installation)),
                _ => None,
            };
        }
        let (provider, rest) = tail.split_once('/')?;
        let provider = Provider::parse(provider)?;
        match (method, rest) {
            (Method::Get, "authorize") => return Some(Self::Authorize(provider)),
            (Method::Get, "callback") => return Some(Self::Callback(provider)),
            (Method::Post, "events") => return Some(Self::Events(provider)),
            _ => (),
        }
        if matches!(provider, Provider::Entire | Provider::Origin) {
            return None;
        }
        let rest = rest.strip_prefix("installations/")?;
        let (installation, action) = rest.split_once('/')?;
        if installation.is_empty() {
            return None;
        }
        match (method, action) {
            (Method::Get, "providerRepositories") => Some(Self::Repositories(installation)),
            (Method::Post, "providerRepositories") => Some(Self::CreateRepository(installation)),
            (Method::Post, "detections") => Some(Self::Detections(installation, None)),
            (Method::Patch, action) if action.starts_with("repositories/") => {
                let repository = action.strip_prefix("repositories/")?;
                (!repository.is_empty() && !repository.contains('/'))
                    .then_some(Self::ExternalDeployment(installation, repository))
            }
            _ => {
                let action = action.strip_prefix("providerRepositories/")?;
                let (repository, operation) = action.split_once('/').unwrap_or((action, ""));
                if repository.is_empty() {
                    return None;
                }
                match (method, operation) {
                    (Method::Get, "") => Some(Self::Repository(installation, repository)),
                    (Method::Get, "branches") => Some(Self::Branches(installation, repository)),
                    (Method::Get, "contents") => Some(Self::Contents(installation, repository)),
                    (Method::Post, "detection") => Some(Self::Detections(installation, Some(repository))),
                    _ => None,
                }
            }
        }
    }

    async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        let write = match &self {
            Self::Installation(_) => request.method() == Method::Delete,
            Self::Authorize(_) | Self::CreateRepository(_) | Self::Detections(..) | Self::ExternalDeployment(..) => {
                true
            }
            _ => false,
        };
        let provider = match self {
            Self::Authorize(provider) | Self::Callback(provider) | Self::Events(provider) => Some(provider),
            _ => None,
        };
        // Callbacks and webhook deliveries are public: the reference labels the
        // callback `public` and the event routes `public`. Provider redirects
        // carry no project session, and deliveries carry a signature.
        if matches!(self, Self::Callback(_) | Self::Events(_)) {
            return match self {
                Self::Callback(provider) => callback(request, env, provider).await,
                Self::Events(provider) => events(request, env, provider).await,
                _ => unreachable!("public VCS routes are callback and events"),
            };
        }
        let caller = match authorize(request, env, write).await? {
            Ok(caller) => caller,
            Err(response) => return Ok(response),
        };
        if let Some(provider) = provider {
            if !provider.configured(env) {
                return provider.configuration_error();
            }
            return authorize_redirect(request, env, provider, &caller).await;
        }
        let db = env.d1("PLATFORM")?;
        match self {
            Self::Installations => list_installations(request, env, &db, &caller).await,
            Self::Installation(id) => {
                if request.method() == Method::Delete {
                    delete_installation(&db, &caller, id).await
                } else {
                    get_installation(env, &db, &caller, id).await
                }
            }
            Self::Namespaces(id) => list_namespaces(request, env, &db, &caller, id).await,
            Self::Repositories(id) => list_repositories(request, env, &db, &caller, id).await,
            Self::Repository(id, repository) => get_repository(request, env, &db, &caller, id, repository).await,
            Self::Branches(id, repository) => list_branches(request, env, &db, &caller, id, repository).await,
            Self::Contents(id, repository) => repository_contents(request, env, &db, &caller, id, repository).await,
            Self::Detections(id, repository) => detect(request, env, &db, &caller, id, repository).await,
            Self::CreateRepository(id) => create_repository(request, env, &db, &caller, id).await,
            Self::ExternalDeployment(id, repository) => {
                update_external_deployment(request, env, &db, &caller, id, repository).await
            }
            Self::Authorize(_) | Self::Callback(_) | Self::Events(_) => {
                unreachable!("provider routes are handled before authorization")
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Caller authorization
// ---------------------------------------------------------------------------

struct Caller {
    project: String,
    actor: String,
}

#[derive(Deserialize)]
struct ProjectSettings {
    rest_enabled: u8,
    services: String,
}

async fn authorize(request: &Request, env: &Env, write: bool) -> Result<std::result::Result<Caller, Response>> {
    let project = access::request_project(request)?;
    let db = env.d1("PLATFORM")?;
    let scope = if write { "vcs.write" } else { "vcs.read" };
    let Some(settings) = db
        .prepare("SELECT rest_enabled, services FROM platform_projects WHERE id = ?1")
        .bind_refs([&D1Type::Text(&project)])?
        .first::<ProjectSettings>(None)
        .await?
    else {
        return Ok(Err(Denial::ProjectNotFound.response()?));
    };
    // A project key is bound to this project by its digest; it never needs a
    // console proof, and mode=admin must not extend it to another project.
    if let Some(digest) = request
        .headers()
        .get("x-appwrite-key")?
        .filter(|key| !key.is_empty())
        .map(|key| format!("{:x}", Sha256::digest(key.as_bytes())))
    {
        #[derive(Deserialize)]
        struct Key {
            scopes: String,
            expires_at_ms: Option<i64>,
            ephemeral: u8,
        }
        let key = db
            .prepare(
                "SELECT scopes, expires_at_ms, ephemeral FROM platform_project_keys
                 WHERE project_id = ?1 AND secret_digest = ?2",
            )
            .bind_refs([project.as_str(), digest.as_str()].map(D1Type::Text).iter())?
            .first::<Key>(None)
            .await?;
        let Some(key) = key.filter(|key| key.ephemeral == 0) else {
            return Ok(Err(Denial::Unauthorized.response()?));
        };
        if key.expires_at_ms.is_some_and(|expiry| expiry < now_ms()) {
            return Ok(Err(Denial::KeyExpired.response()?));
        }
        let scopes: Vec<String> = serde_json::from_str(&key.scopes).unwrap_or_default();
        if !scopes.iter().any(|name| name == scope) {
            return Ok(Err(Denial::Scope { names: scope_names(write), role: "applications" }.response()?));
        }
        if let Some(response) = disabled_response(&settings)? {
            return Ok(Err(response));
        }
        return Ok(Ok(Caller { project, actor: String::new() }));
    }
    if access::admin_mode(request, &project)? {
        // The console proof only authenticates the console session. Membership,
        // the project `$permissions` grant and the required VCS scope are
        // checked in the same predicate project settings use, so a console
        // account cannot reach another tenant's VCS data.
        let (proof, actor) = match project::console_proof(request, &db).await? {
            Ok(proof) => proof,
            Err(denial) => return Ok(Err(denial.response()?)),
        };
        let scopes = scope_names(write);
        let scopes_json = serde_json::to_string(scopes)?;
        let granted = db
            .prepare(format!("SELECT rest_enabled, services FROM platform_projects WHERE id = ?1 AND {GRANTED}"))
            .bind_refs([project.as_str(), proof.as_str(), scopes_json.as_str()].map(D1Type::Text).iter())?
            .first::<ProjectSettings>(None)
            .await?;
        let Some(granted) = granted else {
            // Foreign console accounts get the same answer as an absent
            // project, so the endpoint never confirms that it exists.
            return Ok(Err(Denial::ProjectNotFound.response()?));
        };
        if let Some(response) = disabled_response(&granted)? {
            return Ok(Err(response));
        }
        return Ok(Ok(Caller { project, actor }));
    }
    let Some(user) = session::resolve(request, &db, &project).await? else {
        return Ok(Err(Denial::Unauthorized.response()?));
    };
    if user.enabled == 0 {
        return Ok(Err(Denial::Blocked.response()?));
    }
    if user.password_reset_required != 0 {
        return Ok(Err(Denial::PasswordResetRequired.response()?));
    }
    if user.has_session() && user.factors < u32::from(user.minimum_factors) {
        return Ok(Err(Denial::MoreFactorsRequired.response()?));
    }
    #[derive(Deserialize)]
    struct SessionGrant {
        rest_enabled: u8,
        services: String,
        granted: u8,
    }
    // The role alone is not enough: the target project's `$permissions` may
    // restrict which team roles can read it, exactly as project::GRANTED does.
    let grant = db
        .prepare(
            "SELECT p.rest_enabled, p.services,
               EXISTS (
                 SELECT 1 FROM platform_memberships m JOIN json_each(m.roles) role
                 WHERE m.project_id = p.id AND m.user_id = ?2 AND m.confirmed = 1
                   AND role.value IN ('owner','admin','developer',
                       'project-' || p.id || '-owner', 'project-' || p.id || '-admin',
                       'project-' || p.id || '-developer')
                   AND (
                     (json_type(p.project_metadata, '$.\"$permissions\"') IS NULL
                       AND role.value IN ('owner','developer',
                         'project-' || p.id || '-owner', 'project-' || p.id || '-developer'))
                     OR EXISTS (
                       SELECT 1 FROM json_each(p.project_metadata, '$.\"$permissions\"') perm
                       WHERE perm.value = 'read(\"team:' || m.team_id || '/' || role.value || '\")'
                     )
                   )
               ) AS granted
             FROM platform_projects p WHERE p.id = ?1",
        )
        .bind_refs([project.as_str(), user.user_id.as_str()].map(D1Type::Text).iter())?
        .first::<SessionGrant>(None)
        .await?;
    let Some(grant) = grant else {
        return Ok(Err(Denial::ProjectNotFound.response()?));
    };
    if grant.granted == 0 {
        return Ok(Err(Denial::Scope { names: scope_names(write), role: "users" }.response()?));
    }
    let settings = ProjectSettings { rest_enabled: grant.rest_enabled, services: grant.services };
    if let Some(response) = disabled_response(&settings)? {
        return Ok(Err(response));
    }
    Ok(Ok(Caller { project, actor: user.user_id }))
}

fn scope_names(write: bool) -> &'static [&'static str] {
    if write { &["vcs.write"] } else { &["vcs.read"] }
}

fn disabled_response(settings: &ProjectSettings) -> Result<Option<Response>> {
    if serde_json::from_str::<Value>(&settings.services).is_ok_and(|services| services["vcs"] == false) {
        return Ok(Some(Denial::ServiceDisabled.response()?));
    }
    if settings.rest_enabled == 0 {
        return Ok(Some(Denial::ApiDisabled.response()?));
    }
    Ok(None)
}

// ---------------------------------------------------------------------------
// Installations
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Installation {
    project_id: String,
    id: String,
    provider: String,
    provider_installation_id: String,
    organization: String,
    personal: u8,
    access_token: String,
    refresh_token: String,
    access_token_expiry_ms: Option<i64>,
    review_new_repositories: u8,
    created_at: String,
    updated_at: String,
}

const INSTALLATION_COLUMNS: &str =
    "project_id, id, provider, provider_installation_id, organization, personal, access_token,
    refresh_token, access_token_expiry_ms, review_new_repositories, created_at, updated_at";

fn installation_model(env: &Env, row: &Installation) -> Value {
    let provider = Provider::parse(&row.provider);
    let organization_url = provider
        .filter(|provider| provider.configured(env))
        .map_or_else(String::new, |provider| provider.organization_url(env, &row.organization));
    json!({
        "$id": row.id,
        "$createdAt": row.created_at,
        "$updatedAt": row.updated_at,
        "provider": row.provider,
        "organization": row.organization,
        "providerInstallationId": row.provider_installation_id,
        "organizationUrl": organization_url,
        "reviewNewRepositories": row.review_new_repositories != 0
    })
}

async fn installation_row(db: &D1Database, project: &str, id: &str) -> Result<Option<Installation>> {
    db.prepare(format!(
        "SELECT {INSTALLATION_COLUMNS} FROM platform_vcs_installations WHERE project_id = ?1 AND id = ?2"
    ))
    .bind_refs([project, id].map(D1Type::Text).iter())?
    .first::<Installation>(None)
    .await
}

async fn installation_for_project(
    db: &D1Database,
    caller: &Caller,
    id: &str,
) -> Result<std::result::Result<Installation, Response>> {
    match installation_row(db, &caller.project, id).await? {
        Some(installation) => Ok(Ok(installation)),
        None => Ok(Err(installation_not_found()?)),
    }
}

fn installation_not_found() -> Result<Response> {
    http::error(
        404,
        "installation_not_found",
        "Installation with the requested ID could not be found. Check to see if the ID is correct, or create the installation.",
    )
}

fn provider_repository_not_found() -> Result<Response> {
    http::error(
        404,
        "provider_repository_not_found",
        "VCS (Version Control System) repository with the requested ID could not be found. Check to see if the ID is correct, and if the installation you provided still has access to it.",
    )
}

fn provider_failure(detail: &str) -> Result<Response> {
    http::error(
        400,
        "general_provider_failure",
        &format!("VCS (Version Control System) provider failed to process the request. {detail}"),
    )
}

async fn get_installation(env: &Env, db: &D1Database, caller: &Caller, id: &str) -> Result<Response> {
    let installation = match installation_for_project(db, caller, id).await? {
        Ok(installation) => installation,
        Err(response) => return Ok(response),
    };
    private_json(&installation_model(env, &installation))
}

async fn delete_installation(db: &D1Database, caller: &Caller, id: &str) -> Result<Response> {
    let stamp = stamp()?;
    let deleted = db
        .prepare("DELETE FROM platform_vcs_installations WHERE project_id = ?1 AND id = ?2 RETURNING id")
        .bind_refs([caller.project.as_str(), id].map(D1Type::Text).iter())?
        .first::<String>(Some("id"))
        .await?;
    let Some(_) = deleted else {
        return installation_not_found();
    };
    let event = format!("vcs.installations.{id}.delete");
    let audit = "installation.delete";
    let resource = format!("installation/{id}");
    let _ = db
        .prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7)",
        )
        .bind_refs(
            [
                caller.project.as_str(),
                caller.actor.as_str(),
                event.as_str(),
                audit,
                resource.as_str(),
                "{}",
                stamp.as_str(),
            ]
            .map(D1Type::Text)
            .iter(),
        )?
        .run()
        .await;
    Ok(Response::empty()?.with_status(204))
}

#[derive(Debug, Deserialize)]
struct WireQuery {
    method: String,
    #[serde(default)]
    attribute: String,
    #[serde(default)]
    values: Vec<Value>,
}

struct InstallPage {
    limit: usize,
    offset: usize,
    total: bool,
    search: String,
    provider: Option<String>,
    organization: Option<String>,
    order: &'static str,
    descending: bool,
    cursor: Option<(String, bool)>,
}

fn wire_queries(request: &Request) -> Result<std::result::Result<Vec<WireQuery>, Response>> {
    let mut queries = Vec::new();
    let mut count = 0;
    for (key, value) in request.url()?.query_pairs() {
        if key == "queries" || (key.starts_with("queries[") && key.ends_with(']')) {
            count += 1;
            if count > 100 || value.len() > 4096 {
                return Ok(Err(http::error(400, "general_query_invalid", "Invalid query")?));
            }
            match serde_json::from_str::<WireQuery>(&value) {
                Ok(query) => queries.push(query),
                Err(_) => return Ok(Err(http::error(400, "general_query_invalid", "Invalid query")?)),
            }
        }
    }
    Ok(Ok(queries))
}

fn query_total(request: &Request) -> Result<std::result::Result<bool, Response>> {
    let total =
        request.url()?.query_pairs().filter(|(key, _)| key == "total").last().map(|(_, value)| value.into_owned());
    Ok(match total.as_deref() {
        None | Some("true" | "1") => Ok(true),
        Some("false" | "0") => Ok(false),
        Some(_) => Err(invalid_parameter("total", "Value must be a valid boolean")?),
    })
}

fn query_search(request: &Request) -> Result<std::result::Result<String, Response>> {
    let search = request
        .url()?
        .query_pairs()
        .filter(|(key, _)| key == "search")
        .last()
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default();
    if search.chars().count() > 256 {
        return Ok(Err(invalid_parameter("search", "Value must be at most 256 characters")?));
    }
    Ok(Ok(search))
}

fn install_page(request: &Request) -> Result<std::result::Result<InstallPage, Response>> {
    let queries = match wire_queries(request)? {
        Ok(queries) => queries,
        Err(response) => return Ok(Err(response)),
    };
    let mut page = InstallPage {
        limit: DEFAULT_LIST,
        offset: 0,
        total: true,
        search: String::new(),
        provider: None,
        organization: None,
        order: "created_at",
        descending: false,
        cursor: None,
    };
    let mut limit_set = false;
    let mut offset_set = false;
    let mut cursor_set = false;
    let mut order_set = false;
    for query in queries {
        match query.method.as_str() {
            "limit" => {
                let Some(limit) = query.values.first().and_then(Value::as_u64) else {
                    return Ok(Err(http::error(400, "general_query_invalid", "Invalid query")?));
                };
                if !(1..=5000).contains(&limit) {
                    return Ok(Err(http::error(400, "general_query_invalid", "Invalid query")?));
                }
                if !limit_set {
                    page.limit = limit as usize;
                    limit_set = true;
                }
            }
            "offset" => {
                let Some(offset) = query.values.first().and_then(Value::as_u64) else {
                    return Ok(Err(http::error(400, "general_query_invalid", "Invalid query")?));
                };
                if !offset_set {
                    page.offset = offset as usize;
                    offset_set = true;
                }
            }
            "orderAsc" | "orderDesc" => {
                let column = match query.attribute.as_str() {
                    "" | "$createdAt" => "created_at",
                    "$updatedAt" => "updated_at",
                    "provider" => "provider",
                    "organization" => "organization",
                    _ => return Ok(Err(http::error(400, "general_query_invalid", "Invalid query")?)),
                };
                if !order_set {
                    page.order = column;
                    page.descending = query.method == "orderDesc";
                    order_set = true;
                }
            }
            "cursorAfter" | "cursorBefore" => {
                let [Value::String(cursor)] = query.values.as_slice() else {
                    return Ok(Err(http::error(400, "general_query_invalid", "Invalid query")?));
                };
                if !cursor_set {
                    page.cursor = Some((cursor.clone(), query.method == "cursorBefore"));
                    cursor_set = true;
                }
            }
            "equal" => {
                let Some(value) = query.values.first().and_then(Value::as_str) else {
                    return Ok(Err(http::error(400, "general_query_invalid", "Invalid query")?));
                };
                match query.attribute.as_str() {
                    "provider" => page.provider = Some(value.to_owned()),
                    "organization" => page.organization = Some(value.to_owned()),
                    _ => return Ok(Err(http::error(400, "general_query_invalid", "Invalid query")?)),
                }
            }
            "select" => (),
            _ => return Ok(Err(http::error(400, "general_query_invalid", "Invalid query")?)),
        }
    }
    match query_total(request)? {
        Ok(total) => page.total = total,
        Err(response) => return Ok(Err(response)),
    }
    match query_search(request)? {
        Ok(search) => page.search = search,
        Err(response) => return Ok(Err(response)),
    }
    Ok(Ok(page))
}

async fn list_installations(request: &Request, env: &Env, db: &D1Database, caller: &Caller) -> Result<Response> {
    let page = match install_page(request)? {
        Ok(page) => page,
        Err(response) => return Ok(response),
    };
    let mut where_clause = String::from("project_id = ?1");
    let mut args = vec![caller.project.clone()];
    if let Some(provider) = &page.provider {
        args.push(provider.clone());
        where_clause.push_str(&format!(" AND provider = ?{}", args.len()));
    }
    if let Some(organization) = &page.organization {
        args.push(organization.clone());
        where_clause.push_str(&format!(" AND organization = ?{}", args.len()));
    }
    if !page.search.is_empty() {
        args.push(page.search.clone());
        where_clause.push_str(&format!(
            " AND (instr(lower(provider), lower(?{0})) > 0 OR instr(lower(organization), lower(?{0})) > 0)",
            args.len()
        ));
    }
    let filter_args = args.clone();
    let count_where = where_clause.clone();
    let mut page_where = where_clause;
    let mut cursor_values = None;
    if let Some((cursor, before)) = &page.cursor {
        let value = db
            .prepare(format!(
                "SELECT {} AS value FROM platform_vcs_installations WHERE project_id = ?1 AND id = ?2",
                page.order
            ))
            .bind_refs([caller.project.as_str(), cursor.as_str()].map(D1Type::Text).iter())?
            .first::<String>(Some("value"))
            .await?;
        let Some(value) = value else {
            return http::error(
                400,
                "general_cursor_not_found",
                &format!("Installation '{cursor}' for the 'cursor' value not found."),
            );
        };
        let direction = if *before { "<" } else { ">" };
        let first = args.len() + 1;
        let second = args.len() + 2;
        page_where.push_str(&format!(
            " AND ({order} {direction} ?{first} OR ({order} = ?{first} AND id {direction} ?{second}))",
            order = page.order
        ));
        args.push(value);
        args.push(cursor.clone());
        cursor_values = Some(*before);
    }
    let total = if page.total {
        db.prepare(format!("SELECT count(*) AS total FROM platform_vcs_installations WHERE {count_where}"))
            .bind_refs(filter_args.iter().map(|value| D1Type::Text(value)).collect::<Vec<_>>().iter())?
            .first::<u32>(Some("total"))
            .await?
            .unwrap_or(0)
    } else {
        0
    };
    let direction = if page.descending != cursor_values.unwrap_or(false) { "DESC" } else { "ASC" };
    let limit_parameter = args.len() + 1;
    let offset_parameter = args.len() + 2;
    let sql = format!(
        "SELECT {INSTALLATION_COLUMNS} FROM platform_vcs_installations WHERE {page_where}
         ORDER BY {order} {direction}, id {direction} LIMIT ?{limit_parameter} OFFSET ?{offset_parameter}",
        order = page.order
    );
    let mut bindings: Vec<D1Type<'_>> = args.iter().map(|value| D1Type::Text(value)).collect();
    bindings.push(D1Type::Integer(page.limit as i32));
    bindings.push(D1Type::Integer(page.offset as i32));
    let mut rows = db.prepare(sql).bind_refs(bindings.iter())?.all().await?.results::<Installation>()?;
    if cursor_values == Some(true) {
        rows.reverse();
    }
    let installations = rows.iter().map(|row| installation_model(env, row)).collect::<Vec<_>>();
    private_json(&json!({"total": total, "installations": installations}))
}

fn stamp() -> Result<String> {
    iso(now_ms())
}

fn now_ms() -> i64 {
    Date::now().as_millis() as i64
}

fn private_json(body: &impl Serialize) -> Result<Response> {
    let mut response = http::json_response(body)?;
    response.headers_mut().set("Cache-Control", "private, no-store")?;
    Ok(response)
}

fn private_json_status(body: &impl Serialize, status: u16) -> Result<Response> {
    let mut response = http::json_response(body)?.with_status(status);
    response.headers_mut().set("Cache-Control", "private, no-store")?;
    Ok(response)
}

// ---------------------------------------------------------------------------
// Tokens
// ---------------------------------------------------------------------------

struct Tokens {
    access_token: String,
    refresh_token: String,
    expires_in: i64,
}

fn seal(env: &Env, project: &str, installation: &str, value: &str) -> Result<String> {
    if value.is_empty() {
        return Ok(String::new());
    }
    auth_secrets::seal(env, project, "", TOKEN_PURPOSE, installation, value)
}

fn open_sealed(env: &Env, project: &str, installation: &str, value: &str) -> Result<String> {
    if value.is_empty() {
        return Ok(String::new());
    }
    auth_secrets::open(env, project, "", TOKEN_PURPOSE, installation, value)
}

/// A provider token Compute can use without reading VCS tables itself.
///
/// `access_token` is the opened GitHub App token or the sealed OAuth token
/// after a refresh; it is never logged and must not be persisted outside this
/// module.
pub struct InstallationAccess {
    pub provider: String,
    pub provider_installation_id: String,
    pub access_token: String,
}

/// Resolve an installation token for a project and installation id.
///
/// Returns `Ok(None)` when the installation does not belong to the project,
/// names an unknown provider, has no stored token, or an expired token could
/// not be refreshed. This is the public entry point for Compute deployments:
/// it opens the sealed token and refreshes it when the stored expiry has
/// passed and the provider supports a refresh grant. A foreign or missing
/// installation is indistinguishable from an unusable one, so a caller cannot
/// probe another project's installation ids.
pub async fn installation_token(env: &Env, project: &str, installation_id: &str) -> Result<Option<String>> {
    Ok(installation_access(env, project, installation_id).await?.map(|access| access.access_token))
}

/// Resolve the installation, its provider and a usable token in one pass.
///
/// Compute needs the provider key and provider installation id to build an
/// archive URL; returning them here keeps provider tables inside the VCS
/// module.
pub async fn installation_access(
    env: &Env,
    project: &str,
    installation_id: &str,
) -> Result<Option<InstallationAccess>> {
    if installation_id.is_empty() {
        return Ok(None);
    }
    let db = env.d1("PLATFORM")?;
    let Some(installation) = installation_row(&db, project, installation_id).await? else {
        return Ok(None);
    };
    let Some(token) = valid_token(env, &db, project, &installation).await? else {
        return Ok(None);
    };
    Ok(Some(InstallationAccess {
        provider: installation.provider,
        provider_installation_id: installation.provider_installation_id,
        access_token: token,
    }))
}

/// Endpoint-facing wrapper: every existing VCS route needs the provider error
/// response, while the public helpers only distinguish "usable" from "not".
async fn installation_access_token(
    env: &Env,
    db: &D1Database,
    project: &str,
    installation: &Installation,
) -> Result<std::result::Result<String, Response>> {
    match valid_token(env, db, project, installation).await? {
        Some(token) => Ok(Ok(token)),
        None => Ok(Err(provider_failure(&format!(
            "The {} installation token is unavailable. Reconnect the installation and try again.",
            Provider::parse(&installation.provider).map_or("VCS", Provider::name)
        ))?)),
    }
}

/// Open and, when needed, refresh the provider token. `None` means the caller
/// must reinstall: the row has no sealed token, the provider is unknown, the
/// stored token is expired with no refresh token, or the refresh failed.
async fn valid_token(env: &Env, db: &D1Database, project: &str, installation: &Installation) -> Result<Option<String>> {
    let Some(provider) = Provider::parse(&installation.provider) else {
        return Ok(None);
    };
    if provider == Provider::GitHub && installation.personal == 0 {
        return Ok(github_app_token(env, &installation.provider_installation_id)
            .await
            .ok()
            .filter(|token| !token.is_empty()));
    }
    let mut token = open_sealed(env, project, &installation.id, &installation.access_token)?;
    if token.is_empty() {
        return Ok(None);
    }
    let expiring = installation.access_token_expiry_ms.is_some_and(|expiry| expiry > 0 && expiry <= now_ms() + 60_000);
    if !expiring {
        return Ok(Some(token));
    }
    if installation.refresh_token.is_empty() {
        return Ok(None);
    }
    let refresh = open_sealed(env, project, &installation.id, &installation.refresh_token)?;
    if refresh.is_empty() {
        return Ok(None);
    }
    let Ok(tokens) = refresh_token(env, provider, &refresh).await else {
        return Ok(None);
    };
    token = tokens.access_token;
    let sealed_access = seal(env, project, &installation.id, &tokens.access_token)?;
    let sealed_refresh = seal(env, project, &installation.id, &tokens.refresh_token)?;
    let expiry = (tokens.expires_in > 0).then_some(now_ms() + tokens.expires_in * 1000);
    let _ = db
        .prepare(
            "UPDATE platform_vcs_installations SET access_token=?3, refresh_token=?4,
             access_token_expiry_ms=?5, updated_at=?6 WHERE project_id=?1 AND id=?2",
        )
        .bind_refs(
            [
                D1Type::Text(project),
                D1Type::Text(&installation.id),
                D1Type::Text(&sealed_access),
                D1Type::Text(&sealed_refresh),
                expiry.map_or(D1Type::Null, |value| D1Type::Real(value as f64)),
                D1Type::Text(&stamp()?),
            ]
            .iter(),
        )?
        .run()
        .await;
    Ok((!token.is_empty()).then_some(token))
}

// ---------------------------------------------------------------------------
// Provider HTTP
// ---------------------------------------------------------------------------

enum ProviderFailure {
    Status(u16),
    Transport,
    Invalid,
}

async fn send(
    method: Method,
    url: &str,
    headers: &[(&str, String)],
    body: Option<String>,
) -> std::result::Result<(u16, String), ProviderFailure> {
    let headers_map = Headers::new();
    headers_map.set("content-type", "application/json").map_err(|_| ProviderFailure::Transport)?;
    for (name, value) in headers {
        headers_map.set(name, value).map_err(|_| ProviderFailure::Transport)?;
    }
    let mut init = RequestInit::new();
    // Provider requests carry bearer tokens; a redirect to another origin must
    // fail closed instead of forwarding the credential.
    init.with_method(method).with_headers(headers_map).with_redirect(RequestRedirect::Manual);
    if let Some(body) = body {
        init.with_body(Some(JsValue::from_str(&body)));
    }
    let request = Request::new_with_init(url, &init).map_err(|_| ProviderFailure::Transport)?;
    let signal: worker::AbortSignal = web_sys::AbortSignal::timeout_with_u32(PROVIDER_TIMEOUT_MS).into();
    let mut response =
        Fetch::Request(request).send_with_signal(&signal).await.map_err(|_| ProviderFailure::Transport)?;
    let status = response.status_code();
    // Manual mode never follows the Location, so a bearer token is not sent to
    // a redirect target; a redirect is a provider failure.
    if (300..400).contains(&status) {
        return Err(ProviderFailure::Status(status));
    }
    let bytes = response.bytes().await.map_err(|_| ProviderFailure::Transport)?;
    if bytes.len() > MAX_PROVIDER_BODY_BYTES {
        return Err(ProviderFailure::Invalid);
    }
    let body = String::from_utf8(bytes).map_err(|_| ProviderFailure::Invalid)?;
    Ok((status, body))
}

fn provider_headers(provider: Provider, token: &str) -> Vec<(&'static str, String)> {
    match provider {
        Provider::GitHub => vec![
            ("accept", "application/vnd.github+json".to_owned()),
            ("authorization", format!("Bearer {token}")),
            ("user-agent", "Appwrite".to_owned()),
        ],
        Provider::GitLab => vec![("authorization", format!("Bearer {token}"))],
        Provider::Gitea => vec![("authorization", format!("token {token}"))],
        Provider::Bitbucket => vec![("authorization", format!("Bearer {token}"))],
        Provider::Entire | Provider::Origin => vec![("authorization", format!("Bearer {token}"))],
    }
}

async fn provider_json(
    provider: Provider,
    method: Method,
    url: &str,
    token: &str,
    body: Option<Value>,
) -> std::result::Result<(u16, Value), ProviderFailure> {
    let body = body.map(|body| body.to_string());
    let (status, text) = send(method, url, &provider_headers(provider, token), body).await?;
    let value = if text.trim().is_empty() {
        Value::Null
    } else {
        match serde_json::from_str(&text) {
            Ok(value) => value,
            // A provider error page is not JSON; keep the status so the caller
            // can map 404/redirects without turning them into parse failures.
            Err(_) if status >= 400 => Value::Null,
            Err(_) => return Err(ProviderFailure::Invalid),
        }
    };
    Ok((status, value))
}

fn provider_status_error(status: u16) -> ProviderFailure {
    ProviderFailure::Status(status)
}

fn provider_error_response(error: ProviderFailure) -> Result<Response> {
    match error {
        ProviderFailure::Status(404 | 422) => provider_repository_not_found(),
        ProviderFailure::Status(status) => provider_failure(&format!("The provider answered with HTTP {status}.")),
        ProviderFailure::Transport => provider_failure("The provider could not be reached."),
        ProviderFailure::Invalid => provider_failure("The provider returned an unexpected response."),
    }
}

fn encode(value: &str) -> String {
    utf8_percent_encode(value, NON_ALPHANUMERIC).to_string()
}

fn query_string(pairs: &[(&str, String)]) -> String {
    let mut serializer = worker::url::form_urlencoded::Serializer::new(String::new());
    for (name, value) in pairs {
        serializer.append_pair(name, value);
    }
    serializer.finish()
}

async fn github_app_token(env: &Env, provider_installation_id: &str) -> std::result::Result<String, String> {
    let jwt = github_app_jwt(env).await?;
    let url = format!("https://api.github.com/app/installations/{}/access_tokens", encode(provider_installation_id));
    let (status, body) = send(
        Method::Post,
        &url,
        &[
            ("accept", "application/vnd.github+json".to_owned()),
            ("authorization", format!("Bearer {jwt}")),
            ("user-agent", "Appwrite".to_owned()),
        ],
        Some("{}".to_owned()),
    )
    .await
    .map_err(|_| "GitHub could not issue an installation token.".to_owned())?;
    if !(200..300).contains(&status) {
        return Err(format!("GitHub refused to issue an installation token (HTTP {status})."));
    }
    let body: Value =
        serde_json::from_str(&body).map_err(|_| "GitHub returned an invalid token response.".to_owned())?;
    body["token"]
        .as_str()
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| "GitHub did not return an installation token.".to_owned())
}

async fn github_app_jwt(env: &Env) -> std::result::Result<String, String> {
    let app_id =
        variable(env, "_APP_VCS_GITHUB_APP_ID").ok_or_else(|| "GitHub App id is not configured.".to_owned())?;
    let key =
        variable(env, "_APP_VCS_GITHUB_PRIVATE_KEY").ok_or_else(|| "GitHub App key is not configured.".to_owned())?;
    let der = pem(&key).ok_or_else(|| "GitHub App key is not a valid PEM key.".to_owned())?;
    let now = now_ms() / 1000;
    let header = json!({"alg": "RS256", "typ": "JWT"});
    let claims = json!({"iat": now - 60, "exp": now + 600, "iss": app_id});
    let message =
        format!("{}.{}", URL_SAFE_NO_PAD.encode(header.to_string()), URL_SAFE_NO_PAD.encode(claims.to_string()));
    let signature = sign_rs256(&der, message.as_bytes())
        .await
        .ok_or_else(|| "GitHub App key could not sign the app token.".to_owned())?;
    Ok(format!("{message}.{}", URL_SAFE_NO_PAD.encode(signature)))
}

fn pem(value: &str) -> Option<Vec<u8>> {
    let normalized = value.replace("\\n", "\n");
    let body = normalized.trim();
    let body = body
        .strip_prefix("-----BEGIN PRIVATE KEY-----")
        .or_else(|| body.strip_prefix("-----BEGIN RSA PRIVATE KEY-----"))?;
    let body = body
        .strip_suffix("-----END PRIVATE KEY-----")
        .or_else(|| body.strip_suffix("-----END RSA PRIVATE KEY-----"))?;
    let data: String = body.chars().filter(|character| !character.is_ascii_whitespace()).collect();
    STANDARD.decode(data).ok()
}

async fn sign_rs256(key: &[u8], message: &[u8]) -> Option<Vec<u8>> {
    let subtle = subtle()?;
    let algorithm: Object = JSON::parse(r#"{"name":"RSASSA-PKCS1-v1_5","hash":"SHA-256"}"#).ok()?.dyn_into().ok()?;
    let key: Object = Uint8Array::from(key).unchecked_into();
    let usages = Array::of1(&JsValue::from_str("sign"));
    let promise = subtle.import_key_with_object("pkcs8", &key, &algorithm, false, &usages).ok()?;
    let key: web_sys::CryptoKey = JsFuture::from(promise).await.ok()?.unchecked_into();
    let signature = subtle.sign_with_str_and_js_u8_array("RSASSA-PKCS1-v1_5", &key, &Uint8Array::from(message)).ok()?;
    Some(Uint8Array::new(&JsFuture::from(signature).await.ok()?).to_vec())
}

fn subtle() -> Option<web_sys::SubtleCrypto> {
    let crypto = Reflect::get(&global(), &JsValue::from_str("crypto")).ok()?;
    if !crypto.is_object() {
        return None;
    }
    let crypto: web_sys::Crypto = crypto.unchecked_into();
    Some(crypto.subtle())
}

// ---------------------------------------------------------------------------
// Signed state
// ---------------------------------------------------------------------------

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct State {
    project_id: String,
    user_id: String,
    provider: String,
    success: String,
    failure: String,
    expire: i64,
    nonce: String,
    signature: String,
}

impl State {
    fn create(project: &str, user: &str, provider: &str, success: &str, failure: &str) -> Result<Self> {
        Ok(Self {
            project_id: project.to_owned(),
            user_id: user.to_owned(),
            provider: provider.to_owned(),
            success: success.to_owned(),
            failure: failure.to_owned(),
            expire: now_ms() / 1000 + STATE_TTL_SECONDS,
            nonce: identifiers::random_hex::<16>()?,
            signature: String::new(),
        })
    }

    fn signed(mut self, env: &Env) -> Result<Self> {
        self.signature = self.signature(env)?;
        Ok(self)
    }

    fn payload(&self) -> String {
        json!([self.project_id, self.user_id, self.provider, self.success, self.failure, self.expire, self.nonce])
            .to_string()
    }

    fn signature(&self, env: &Env) -> Result<String> {
        let key = current_instance_key(env)?;
        Ok(hmac_hex(&key, self.payload().as_bytes()))
    }

    fn verify(raw: &str, env: &Env) -> Option<Self> {
        let decoded = decode_state(raw);
        let mut state: Self = serde_json::from_str(&decoded).ok()?;
        let signature = state.signature.clone();
        let keys = accepted_instance_keys(env);
        if keys.is_empty()
            || !keys.iter().any(|key| constant_time_eq(&hmac_hex(key, state.payload().as_bytes()), &signature))
        {
            return None;
        }
        state.signature = signature;
        Some(state)
    }

    fn expired(&self) -> bool {
        self.expire < now_ms() / 1000
    }

    fn encode(&self) -> String {
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(self).unwrap_or_default())
    }
}

fn decode_state(raw: &str) -> String {
    let decoded = URL_SAFE_NO_PAD.decode(raw.as_bytes()).ok();
    match decoded {
        Some(bytes) if bytes.starts_with(b"{") => String::from_utf8(bytes).unwrap_or_else(|_| raw.to_owned()),
        _ => raw.to_owned(),
    }
}

fn current_instance_key(env: &Env) -> Result<String> {
    let version = variable(env, "_APP_OPENSSL_KEY_CURRENT").unwrap_or_else(|| "1".to_owned());
    instance_key(env, &version)
}

fn accepted_instance_keys(env: &Env) -> Vec<String> {
    let mut keys = Vec::new();
    if let Ok(key) = current_instance_key(env) {
        keys.push(key);
    }
    let oldest = variable(env, "_APP_OPENSSL_KEY_OLDEST").and_then(|value| value.parse::<u32>().ok()).unwrap_or(1);
    let current = variable(env, "_APP_OPENSSL_KEY_CURRENT").and_then(|value| value.parse::<u32>().ok()).unwrap_or(1);
    for version in oldest..=current {
        if let Ok(key) = instance_key(env, &version.to_string())
            && !keys.contains(&key)
        {
            keys.push(key);
        }
    }
    keys
}

fn instance_key(env: &Env, version: &str) -> Result<String> {
    variable(env, &format!("_APP_OPENSSL_KEY_V{version}"))
        .filter(|key| key != "your-secret-key")
        .ok_or_else(|| worker::Error::RustError("signing key is not configured".into()))
}

fn hmac_hex(key: &str, message: &[u8]) -> String {
    let mut hmac = Hmac::<HmacSha256>::new_from_slice(key.as_bytes()).expect("HMAC accepts keys of any size");
    hmac.update(message);
    let digest = hmac.finalize().into_bytes();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

fn constant_time_eq(left: &str, right: &str) -> bool {
    let (left, right) = (left.as_bytes(), right.as_bytes());
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (a, b) in left.iter().zip(right) {
        difference |= a ^ b;
    }
    difference == 0
}

// ---------------------------------------------------------------------------
// Authorize / callback
// ---------------------------------------------------------------------------

fn callback_url(request: &Request, env: &Env, provider: Provider) -> Result<String> {
    let mut url = request.url()?;
    let scheme =
        if variable(env, "_APP_OPTIONS_FORCE_HTTPS").as_deref() == Some("disabled") { "http" } else { "https" };
    url.set_scheme(scheme).map_err(|()| worker::Error::RustError("invalid VCS callback scheme".into()))?;
    url.set_path(&format!("/v1/vcs/{}/callback", provider.key()));
    url.set_query(None);
    url.set_fragment(None);
    Ok(url.into())
}

fn redirect(location: &str, status: u16) -> Result<Response> {
    let mut response = Response::empty()?.with_status(status);
    let headers = response.headers_mut();
    headers.set("Location", location)?;
    headers.set("Cache-Control", "no-store, no-cache, must-revalidate, max-age=0")?;
    headers.set("Pragma", "no-cache")?;
    Ok(response)
}

fn failure_redirect(location: &str, message: &str) -> Result<Response> {
    if location.is_empty() {
        return http::error(400, "general_argument_invalid", message);
    }
    let separator = if location.contains('?') { '&' } else { '?' };
    redirect(&format!("{location}{separator}{}", query_string(&[("error", message.to_owned())])), 301)
}

fn registered_redirect(
    request: &Request,
    env: &Env,
    value: &str,
    field: &str,
) -> Result<std::result::Result<(), Response>> {
    if value.is_empty() {
        return Ok(Ok(()));
    }
    let hosts = origin::deployment_hosts(env, &request.url()?);
    if http::registered_redirect(value, &hosts).is_none() {
        return Ok(Err(invalid_parameter(field, "Value must be a URL on this Appwrite deployment")?));
    }
    Ok(Ok(()))
}

fn pkce_enabled(provider: Provider) -> bool {
    matches!(provider, Provider::GitLab | Provider::Gitea)
}

fn pkce_pair() -> Result<(String, String)> {
    let verifier = identifiers::random_hex::<32>()?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    Ok((verifier, challenge))
}

async fn store_pkce(db: &D1Database, state: &State, provider: Provider, verifier: &str) -> Result<()> {
    let created = stamp()?;
    db.prepare(
        "INSERT INTO platform_vcs_pkce(project_id,nonce,provider,verifier,created_at,expires_at_ms)
         VALUES(?1,?2,?3,?4,?5,?6)",
    )
    .bind_refs(
        [
            D1Type::Text(&state.project_id),
            D1Type::Text(&state.nonce),
            D1Type::Text(provider.key()),
            D1Type::Text(verifier),
            D1Type::Text(&created),
            D1Type::Real((now_ms() + 15 * 60 * 1000) as f64),
        ]
        .iter(),
    )?
    .run()
    .await?;
    Ok(())
}

async fn peek_pkce(db: &D1Database, state: &State, provider: Provider) -> Result<Option<String>> {
    db.prepare(
        "SELECT verifier FROM platform_vcs_pkce
         WHERE project_id=?1 AND nonce=?2 AND provider=?3",
    )
    .bind_refs([state.project_id.as_str(), state.nonce.as_str(), provider.key()].map(D1Type::Text).iter())?
    .first::<String>(Some("verifier"))
    .await
}

async fn authorize_redirect(request: &Request, env: &Env, provider: Provider, caller: &Caller) -> Result<Response> {
    if !provider.configured(env) {
        return provider.configuration_error();
    }
    if caller.actor.is_empty() {
        // A project key has no console account to bind the callback to; the
        // reference authorize endpoints are browser flows.
        return Denial::Unauthorized.response();
    }
    let signing_key = current_instance_key(env)?;
    if signing_key.is_empty() {
        return http::error(
            500,
            "general_server_error",
            "Signing key is not configured. Please configure _APP_OPENSSL_KEY_V1 in .env file.",
        );
    }
    let success = request_param(request, "success");
    let failure = request_param(request, "failure");
    match registered_redirect(request, env, &success, "success")? {
        Ok(()) => (),
        Err(response) => return Ok(response),
    }
    match registered_redirect(request, env, &failure, "failure")? {
        Ok(()) => (),
        Err(response) => return Ok(response),
    }
    let state = State::create(&caller.project, &caller.actor, provider.key(), &success, &failure)?.signed(env)?;
    let db = env.d1("PLATFORM")?;
    let pkce = if pkce_enabled(provider) {
        let (verifier, challenge) = pkce_pair()?;
        store_pkce(&db, &state, provider, &verifier).await?;
        Some(challenge)
    } else {
        None
    };
    let callback = callback_url(request, env, provider)?;
    let state_value =
        if matches!(provider, Provider::Entire) { state.encode() } else { serde_json::to_string(&state)? };
    if state_value.len() > STATE_MAX_BYTES {
        return http::error(
            400,
            "general_argument_invalid",
            "Redirect URLs are too long to complete the installation. Please use shorter success and failure URLs.",
        );
    }
    let location = match provider {
        Provider::GitHub => {
            let app = variable(env, "_APP_VCS_GITHUB_APP_NAME").unwrap_or_default();
            format!(
                "https://github.com/apps/{}/installations/new?{}",
                encode(&app),
                query_string(&[("state", state_value), ("redirect_uri", callback)])
            )
        }
        Provider::GitLab => format!(
            "{}/oauth/authorize?{}",
            provider.endpoint(env).trim_end_matches('/'),
            query_string(&[
                ("client_id", variable(env, "_APP_VCS_GITLAB_CLIENT_ID").unwrap_or_default()),
                ("redirect_uri", callback),
                ("scope", "read_user api".to_owned()),
                ("state", state_value),
                ("response_type", "code".to_owned()),
                ("code_challenge", pkce.clone().unwrap_or_default()),
                ("code_challenge_method", "S256".to_owned()),
            ])
        ),
        Provider::Gitea => format!(
            "{}/login/oauth/authorize?{}",
            provider.browser_endpoint(env).trim_end_matches('/'),
            query_string(&[
                ("client_id", variable(env, "_APP_VCS_GITEA_CLIENT_ID").unwrap_or_default()),
                ("redirect_uri", callback),
                ("response_type", "code".to_owned()),
                ("scope", "read:repository write:repository read:organization read:issue write:issue".to_owned()),
                ("state", state_value),
                ("code_challenge", pkce.clone().unwrap_or_default()),
                ("code_challenge_method", "S256".to_owned()),
            ])
        ),
        Provider::Bitbucket => format!(
            "https://bitbucket.org/site/oauth2/authorize?{}",
            query_string(&[
                ("response_type", "code".to_owned()),
                ("client_id", variable(env, "_APP_VCS_BITBUCKET_CLIENT_ID").unwrap_or_default()),
                ("scope", "account repository:write pullrequest:write webhook".to_owned()),
                ("state", state_value),
            ])
        ),
        Provider::Origin => format!(
            "https://cursor.com/codebase/apps/install?{}",
            query_string(&[
                ("client_id", variable(env, "_APP_VCS_ORIGIN_CLIENT_ID").unwrap_or_default()),
                (
                    "scope",
                    "repository:contents:read repository:metadata:read repository:contents:write \
                     repository:pull_requests:read repository:pull_requests:write \
                     repository:pull_requests:reviews:read repository:pull_requests:reviews:write \
                     repository:checks:read repository:checks:write"
                        .to_owned()
                ),
                ("redirect_uri", callback),
                ("state", serde_json::to_string(&state)?),
            ])
        ),
        Provider::Entire => {
            let plugin = variable(env, "_APP_VCS_ENTIRE_PLUGIN").unwrap_or_default();
            format!(
                "https://entire.com/plugins/{}/install?{}",
                encode(&plugin),
                query_string(&[("redirect_uri", callback), ("state", state.encode())])
            )
        }
    };
    redirect(&location, 301)
}

fn request_param(request: &Request, name: &str) -> String {
    request
        .url()
        .ok()
        .and_then(|url| url.query_pairs().filter(|(key, _)| key == name).last().map(|(_, value)| value.into_owned()))
        .unwrap_or_default()
}

async fn callback(request: &mut Request, env: &Env, provider: Provider) -> Result<Response> {
    if !provider.configured(env) {
        return provider.configuration_error();
    }
    let db = env.d1("PLATFORM")?;
    let code = request_param(request, "code");
    let raw_state = request_param(request, "state");
    let provider_error = request_param(request, "error");
    let error_description = request_param(request, "error_description");
    if raw_state.is_empty() {
        return http::error(
            400,
            "general_argument_invalid",
            "Missing state parameter. Please restart the installation from the Appwrite Console.",
        );
    }
    let Some(state) = State::verify(&raw_state, env) else {
        return http::error(
            400,
            "general_argument_invalid",
            "Invalid state parameter. Please restart the installation from the Appwrite Console.",
        );
    };
    if state.provider != provider.key() {
        return http::error(
            400,
            "general_argument_invalid",
            "Invalid state parameter. Please restart the installation from the Appwrite Console.",
        );
    }
    // Redirect targets are signed, but validate them again before a public
    // callback uses them as a Location, so an old or forged state can never
    // turn the endpoint into an open redirect.
    for (value, field) in [(&state.success, "success"), (&state.failure, "failure")] {
        match registered_redirect(request, env, value, field)? {
            Ok(()) => (),
            Err(response) => return Ok(response),
        }
    }
    let settings = format!(
        "{}/projects/{}/settings",
        origin::variable(env, "_APP_CONSOLE_URL").unwrap_or_else(|| origin::default_console_url(env)),
        state.project_id
    );
    let redirect_success = if state.success.is_empty() { settings.clone() } else { state.success.clone() };
    let redirect_failure = if state.failure.is_empty() { settings } else { state.failure.clone() };
    if state.expired() {
        return failure_redirect(
            &redirect_failure,
            "The installation request has expired. Please restart the installation from the Appwrite Console.",
        );
    }
    let Some(user) = session::resolve(request, &db, "console").await? else {
        return failure_redirect(
            &redirect_failure,
            "The installation was started by a different Appwrite account. Please sign in with that account, or restart the installation from the Appwrite Console.",
        );
    };
    if user.user_id != state.user_id {
        return failure_redirect(
            &redirect_failure,
            "The installation was started by a different Appwrite account. Please sign in with that account, or restart the installation from the Appwrite Console.",
        );
    }
    let project_exists = db
        .prepare("SELECT 1 AS present FROM platform_projects WHERE id = ?1")
        .bind_refs([&D1Type::Text(&state.project_id)])?
        .first::<u8>(Some("present"))
        .await?
        .is_some();
    if !project_exists {
        return failure_redirect(&redirect_failure, "Project with the ID from state could not be found.");
    }
    if !provider_error.is_empty() {
        let message = if error_description.is_empty() {
            format!("The installation was not approved on {}.", provider.name())
        } else {
            format!("{} refused the installation: {}", provider.name(), error_description)
        };
        return failure_redirect(&redirect_failure, &message);
    }
    let code_verifier = peek_pkce(&db, &state, provider).await?;
    if pkce_enabled(provider) && code_verifier.is_none() {
        return failure_redirect(
            &redirect_failure,
            "Invalid state parameter. Please restart the installation from the Appwrite Console.",
        );
    }
    match provider {
        Provider::GitHub => {
            github_callback(request, env, &db, &state, &redirect_failure, &redirect_success, &code).await
        }
        Provider::Origin | Provider::Entire => {
            entire_origin_callback(request, env, &db, provider, &state, &redirect_failure, &redirect_success).await
        }
        _ => {
            oauth_callback(
                request,
                env,
                &db,
                provider,
                &state,
                &redirect_failure,
                &redirect_success,
                &code,
                code_verifier.as_deref(),
            )
            .await
        }
    }
}

async fn github_callback(
    request: &Request,
    env: &Env,
    db: &D1Database,
    state: &State,
    redirect_failure: &str,
    redirect_success: &str,
    code: &str,
) -> Result<Response> {
    let installation_id = request_param(request, "installation_id");
    let setup_action = request_param(request, "setup_action");
    if installation_id.is_empty() {
        let message = match setup_action.as_str() {
            "request" => {
                "Your request was sent to the organization owners. An owner must complete the installation from the Appwrite Console; approving the request on GitHub is not enough."
            }
            "install" | "update" | "" => {
                "Installation of the Appwrite GitHub App on organization accounts is restricted to organization owners. As a member of the organization, you do not have the necessary permissions to install this GitHub App. Please contact the organization owner to create the installation from the Appwrite Console."
            }
            other => {
                return failure_redirect(
                    redirect_failure,
                    &format!(
                        "Unexpected setup action \"{other}\" received from GitHub. Please restart the installation from the Appwrite Console."
                    ),
                );
            }
        };
        return failure_redirect(redirect_failure, message);
    }
    if code.is_empty() {
        return failure_redirect(
            redirect_failure,
            "GitHub did not return an authorization code, so the installation could not be verified. Please restart the installation from the Appwrite Console.",
        );
    }
    let callback = callback_url(request, env, Provider::GitHub)?;
    let tokens = match exchange_code(env, Provider::GitHub, &callback, code, None).await {
        Ok(tokens) => tokens,
        Err(_) => {
            return failure_redirect(
                redirect_failure,
                "Failed to exchange the GitHub authorization code. Please restart the installation from the Appwrite Console.",
            );
        }
    };
    if !github_installation_visible(env, &tokens.access_token, &installation_id).await {
        return failure_redirect(
            redirect_failure,
            "Your GitHub account does not have access to this installation. Please restart the installation from the Appwrite Console.",
        );
    }
    let owner = match github_owner(env, &installation_id).await {
        Ok(owner) => owner,
        Err(_) => {
            return failure_redirect(
                redirect_failure,
                "Failed to read the installation details from GitHub. Please restart the installation from the Appwrite Console.",
            );
        }
    };
    let slug = match identity(env, Provider::GitHub, &tokens.access_token).await {
        Ok((_, slug)) => slug,
        Err(_) => String::new(),
    };
    let personal = !slug.is_empty() && slug.eq_ignore_ascii_case(&owner);
    match persist_installation(
        env,
        db,
        &state.project_id,
        Provider::GitHub,
        &installation_id,
        &owner,
        personal,
        Some(&tokens),
        state,
        None,
    )
    .await?
    {
        Ok(_) => redirect(redirect_success, 301),
        Err(()) => failure_redirect(
            redirect_failure,
            "This installation request was already used. Please restart the installation from the Appwrite Console.",
        ),
    }
}

async fn oauth_callback(
    request: &Request,
    env: &Env,
    db: &D1Database,
    provider: Provider,
    state: &State,
    redirect_failure: &str,
    redirect_success: &str,
    code: &str,
    code_verifier: Option<&str>,
) -> Result<Response> {
    if code.is_empty() {
        return failure_redirect(redirect_failure, "OAuth2 authorization code is missing.");
    }
    let callback = callback_url(request, env, provider)?;
    let tokens = match exchange_code(env, provider, &callback, code, code_verifier).await {
        Ok(tokens) => tokens,
        Err(_) => {
            return failure_redirect(
                redirect_failure,
                &format!("Failed to exchange the {} authorization code for an access token.", provider.name()),
            );
        }
    };
    let (provider_installation_id, owner) = match identity(env, provider, &tokens.access_token).await {
        Ok(identity) => identity,
        Err(_) => {
            return failure_redirect(
                redirect_failure,
                &format!("Failed to get user information from {}.", provider.name()),
            );
        }
    };
    if provider_installation_id.is_empty() || owner.is_empty() {
        return failure_redirect(
            redirect_failure,
            &format!("Failed to get user information from {}.", provider.name()),
        );
    }
    match persist_installation(
        env,
        db,
        &state.project_id,
        provider,
        &provider_installation_id,
        &owner,
        true,
        Some(&tokens),
        state,
        None,
    )
    .await?
    {
        Ok(_) => redirect(redirect_success, 301),
        Err(()) => failure_redirect(
            redirect_failure,
            "This installation request was already used. Please restart the installation from the Appwrite Console.",
        ),
    }
}

async fn entire_origin_callback(
    request: &Request,
    env: &Env,
    db: &D1Database,
    provider: Provider,
    state: &State,
    redirect_failure: &str,
    redirect_success: &str,
) -> Result<Response> {
    let receipt = if provider == Provider::Origin {
        request_param(request, "installation_receipt")
    } else {
        request_param(request, "receipt")
    };
    if receipt.is_empty() {
        let message = if provider == Provider::Origin {
            "Missing installation receipt. Please restart the installation from the Appwrite Console."
        } else {
            "Missing installation receipt. Please restart the installation from the Appwrite Console."
        };
        return http::error(400, "general_argument_invalid", message);
    }
    let claims = match verify_receipt(env, provider, &receipt).await {
        Ok(claims) => claims,
        Err(_) => {
            return http::error(
                400,
                "general_argument_invalid",
                &format!(
                    "Could not verify the {} installation receipt. Please restart the installation from the Appwrite Console.",
                    provider.name()
                ),
            );
        }
    };
    let (installation_id, organization) = if provider == Provider::Origin {
        (
            claims["sub"].as_str().unwrap_or_default().to_owned(),
            claims["namespace_id"].as_str().unwrap_or_default().to_owned(),
        )
    } else {
        (
            claims["installation_id"].as_str().unwrap_or_default().to_owned(),
            claims["project"].as_str().unwrap_or_default().to_owned(),
        )
    };
    let receipt_state = claims["state"].as_str().unwrap_or_default();
    if !receipt_state.is_empty() {
        if !state.signature.is_empty() && !constant_time_eq(receipt_state, &request_param(request, "state")) {
            return http::error(400, "general_argument_invalid", "Receipt state does not match the state parameter.");
        }
        if let Some(receipt_verified) = State::verify(receipt_state, env)
            && receipt_verified.project_id != state.project_id
        {
            return http::error(400, "general_argument_invalid", "Receipt state does not match the state parameter.");
        }
    }
    if installation_id.is_empty() {
        return failure_redirect(redirect_failure, "The installation receipt is missing its installation ID.");
    }
    let receipt_id = claims["jti"].as_str().filter(|value| !value.is_empty()).map_or_else(
        || format!("token:{}", receipt.split('.').take(2).collect::<Vec<_>>().join(".")),
        |value| format!("jti:{value}"),
    );
    let organization = if organization.is_empty() {
        installation_owner(env, db, provider, &state.project_id, &installation_id).await.unwrap_or_default()
    } else {
        organization
    };
    match persist_installation(
        env,
        db,
        &state.project_id,
        provider,
        &installation_id,
        &organization,
        false,
        None,
        state,
        Some(&receipt_id),
    )
    .await?
    {
        Ok(_) => redirect(redirect_success, 301),
        Err(()) => http::error(
            400,
            "general_argument_invalid",
            "This installation request was already used. Please restart the installation from the Appwrite Console.",
        ),
    }
}

fn sha256_hex(value: &[u8]) -> String {
    format!("{:x}", Sha256::digest(value))
}

/// Claim the callback state (and optional provider receipt) and write the
/// installation and its outbox row in one D1 batch. D1 rolls the whole batch
/// back on an error, so a transient failure leaves the state/receipt
/// unclaimed and the same callback can be retried. A replayed callback sees
/// no claim row and therefore no installation write.
#[allow(clippy::too_many_arguments)]
async fn persist_installation(
    env: &Env,
    db: &D1Database,
    project: &str,
    provider: Provider,
    provider_installation_id: &str,
    organization: &str,
    personal: bool,
    tokens: Option<&Tokens>,
    state: &State,
    receipt: Option<&str>,
) -> Result<std::result::Result<Installation, ()>> {
    let stamp = stamp()?;
    let existing = db
        .prepare(
            "SELECT id FROM platform_vcs_installations
             WHERE project_id = ?1 AND provider = ?2 AND provider_installation_id = ?3",
        )
        .bind_refs([project, provider.key(), provider_installation_id].map(D1Type::Text).iter())?
        .first::<String>(Some("id"))
        .await?;
    let id = existing.unwrap_or(identifiers::unique()?);
    let (access, refresh, expiry) = match tokens {
        Some(tokens) => (
            seal(env, project, &id, &tokens.access_token)?,
            seal(env, project, &id, &tokens.refresh_token)?,
            (tokens.expires_in > 0).then_some(now_ms() + tokens.expires_in * 1000),
        ),
        None => (String::new(), String::new(), None),
    };
    let state_key = format!("state-{}", sha256_hex(state.nonce.as_bytes()));
    let state_claim = identifiers::random_hex::<16>()?;
    let receipt_key = receipt.map(|receipt| format!("receipt-{}", sha256_hex(receipt.as_bytes())));
    let receipt_claim = identifiers::random_hex::<16>()?;
    let receipt_key_value = receipt_key.as_deref().unwrap_or_default();
    let receipt_claim_value = if receipt_key.is_some() { receipt_claim.as_str() } else { "" };

    let mut statements = Vec::new();
    let mut receipt_index = None;
    if receipt_key.is_some() {
        statements.push(
            db.prepare(
                "INSERT INTO platform_vcs_state_locks(project_id,lock_key,claim,created_at,expires_at_ms)
                 VALUES(?1,?2,?3,?4,?5)
                 ON CONFLICT DO NOTHING RETURNING lock_key",
            )
            .bind_refs(
                [
                    D1Type::Text(project),
                    D1Type::Text(receipt_key_value),
                    D1Type::Text(receipt_claim_value),
                    D1Type::Text(&stamp),
                    D1Type::Real((now_ms() + 86_400_000) as f64),
                ]
                .iter(),
            )?,
        );
        receipt_index = Some(0);
    }
    let state_statement = db
        .prepare(
            "INSERT INTO platform_vcs_state_locks(project_id,lock_key,claim,created_at,expires_at_ms)
             SELECT ?1,?2,?3,?4,?5
             WHERE ?6='' OR EXISTS (
               SELECT 1 FROM platform_vcs_state_locks
               WHERE project_id=?1 AND lock_key=?6 AND claim=?7
             )
             ON CONFLICT DO NOTHING RETURNING lock_key",
        )
        .bind_refs(
            [
                D1Type::Text(project),
                D1Type::Text(&state_key),
                D1Type::Text(&state_claim),
                D1Type::Text(&stamp),
                D1Type::Real((now_ms() + 3_600_000) as f64),
                D1Type::Text(receipt_key_value),
                D1Type::Text(receipt_claim_value),
            ]
            .iter(),
        )?;
    let state_index = statements.len();
    statements.push(state_statement);

    let installation = if let Some(tokens) = tokens {
        db.prepare(
            "INSERT INTO platform_vcs_installations(project_id,id,provider,provider_installation_id,organization,
                personal,access_token,refresh_token,access_token_expiry_ms,created_at,updated_at)
             SELECT ?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?10
             WHERE EXISTS (
               SELECT 1 FROM platform_vcs_state_locks
               WHERE project_id=?1 AND lock_key=?11 AND claim=?12
             ) AND (?13='' OR EXISTS (
               SELECT 1 FROM platform_vcs_state_locks
               WHERE project_id=?1 AND lock_key=?13 AND claim=?14
             ))
             ON CONFLICT(project_id,id) DO UPDATE SET organization=excluded.organization,
                personal=excluded.personal, access_token=excluded.access_token,
                refresh_token=excluded.refresh_token, access_token_expiry_ms=excluded.access_token_expiry_ms,
                updated_at=excluded.updated_at",
        )
        .bind_refs(
            [
                D1Type::Text(project),
                D1Type::Text(&id),
                D1Type::Text(provider.key()),
                D1Type::Text(provider_installation_id),
                D1Type::Text(organization),
                D1Type::Integer(i32::from(personal)),
                D1Type::Text(&access),
                D1Type::Text(&refresh),
                expiry.map_or(D1Type::Null, |value| D1Type::Real(value as f64)),
                D1Type::Text(&stamp),
                D1Type::Text(&state_key),
                D1Type::Text(&state_claim),
                D1Type::Text(receipt_key_value),
                D1Type::Text(receipt_claim_value),
            ]
            .iter(),
        )?
    } else {
        db.prepare(
            "INSERT INTO platform_vcs_installations(project_id,id,provider,provider_installation_id,organization,
                personal,created_at,updated_at)
             SELECT ?1,?2,?3,?4,?5,?6,?7,?7
             WHERE EXISTS (
               SELECT 1 FROM platform_vcs_state_locks
               WHERE project_id=?1 AND lock_key=?8 AND claim=?9
             ) AND (?10='' OR EXISTS (
               SELECT 1 FROM platform_vcs_state_locks
               WHERE project_id=?1 AND lock_key=?10 AND claim=?11
             ))
             ON CONFLICT(project_id,id) DO UPDATE SET organization=excluded.organization,
                personal=excluded.personal, updated_at=excluded.updated_at",
        )
        .bind_refs(
            [
                D1Type::Text(project),
                D1Type::Text(&id),
                D1Type::Text(provider.key()),
                D1Type::Text(provider_installation_id),
                D1Type::Text(organization),
                D1Type::Integer(i32::from(personal)),
                D1Type::Text(&stamp),
                D1Type::Text(&state_key),
                D1Type::Text(&state_claim),
                D1Type::Text(receipt_key_value),
                D1Type::Text(receipt_claim_value),
            ]
            .iter(),
        )?
    };
    statements.push(installation);

    let event = format!("vcs.installations.{id}.create");
    let resource = format!("installation/{id}");
    let payload = json!({"$id": id, "provider": provider.key()}).to_string();
    statements.push(
        db.prepare("DELETE FROM platform_vcs_pkce WHERE project_id=?1 AND nonce=?2 AND provider=?3")
            .bind_refs([D1Type::Text(project), D1Type::Text(&state.nonce), D1Type::Text(provider.key())].iter())?,
    );
    statements.push(
        db.prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT ?1,?2,?3,?4,?5,?6,?7
             WHERE EXISTS (
               SELECT 1 FROM platform_vcs_state_locks
               WHERE project_id=?1 AND lock_key=?8 AND claim=?9
             ) AND (?10='' OR EXISTS (
               SELECT 1 FROM platform_vcs_state_locks
               WHERE project_id=?1 AND lock_key=?10 AND claim=?11
             ))
             AND EXISTS (
               SELECT 1 FROM platform_vcs_installations WHERE project_id=?1 AND id=?12
             )",
        )
        .bind_refs(
            [
                D1Type::Text(project),
                D1Type::Text(&state.user_id),
                D1Type::Text(&event),
                D1Type::Text("installation.create"),
                D1Type::Text(&resource),
                D1Type::Text(&payload),
                D1Type::Text(&stamp),
                D1Type::Text(&state_key),
                D1Type::Text(&state_claim),
                D1Type::Text(receipt_key_value),
                D1Type::Text(receipt_claim_value),
                D1Type::Text(&id),
            ]
            .iter(),
        )?,
    );

    let result = db.batch(statements).await?;
    let receipt_claimed = match receipt_index {
        Some(index) => !result[index].results::<Value>()?.is_empty(),
        None => true,
    };
    let state_claimed = !result[state_index].results::<Value>()?.is_empty();
    if !state_claimed || !receipt_claimed {
        let _ = db
            .prepare(
                "DELETE FROM platform_vcs_state_locks
                 WHERE project_id=?1 AND ((lock_key=?2 AND claim=?3)
                   OR (?4<>'' AND lock_key=?4 AND claim=?5))",
            )
            .bind_refs(
                [
                    D1Type::Text(project),
                    D1Type::Text(&state_key),
                    D1Type::Text(&state_claim),
                    D1Type::Text(receipt_key_value),
                    D1Type::Text(receipt_claim_value),
                ]
                .iter(),
            )?
            .run()
            .await;
        return Ok(Err(()));
    }
    let installation = installation_row(db, project, &id)
        .await?
        .ok_or_else(|| worker::Error::RustError("the installation disappeared after it was stored".into()))?;
    Ok(Ok(installation))
}

// ---------------------------------------------------------------------------
// OAuth exchanges
// ---------------------------------------------------------------------------

fn parse_tokens(value: &Value) -> Option<Tokens> {
    let access_token = value["access_token"].as_str().filter(|token| !token.is_empty())?.to_owned();
    let refresh_token = value["refresh_token"].as_str().unwrap_or_default().to_owned();
    let expires_in =
        value["expires_in"].as_i64().or_else(|| value["expires_in"].as_str().and_then(|v| v.parse().ok())).unwrap_or(0);
    Some(Tokens { access_token, refresh_token, expires_in })
}

fn parse_form_tokens(text: &str) -> Option<Tokens> {
    let mut access = String::new();
    let mut refresh = String::new();
    let mut expires = 0i64;
    for (key, value) in worker::url::form_urlencoded::parse(text.as_bytes()) {
        match key.as_ref() {
            "access_token" => access = value.into_owned(),
            "refresh_token" => refresh = value.into_owned(),
            "expires_in" => expires = value.parse().unwrap_or(0),
            _ => (),
        }
    }
    (!access.is_empty()).then_some(Tokens { access_token: access, refresh_token: refresh, expires_in: expires })
}

async fn exchange_code(
    env: &Env,
    provider: Provider,
    callback: &str,
    code: &str,
    code_verifier: Option<&str>,
) -> std::result::Result<Tokens, ProviderFailure> {
    match provider {
        Provider::GitHub => {
            let form = query_string(&[
                ("client_id", variable(env, "_APP_VCS_GITHUB_CLIENT_ID").unwrap_or_default()),
                ("client_secret", variable(env, "_APP_VCS_GITHUB_CLIENT_SECRET").unwrap_or_default()),
                ("redirect_uri", callback.to_owned()),
                ("code", code.to_owned()),
            ]);
            let (status, text) = send(
                Method::Post,
                "https://github.com/login/oauth/access_token",
                &[
                    ("accept", "application/json".to_owned()),
                    ("content-type", "application/x-www-form-urlencoded".to_owned()),
                    ("user-agent", "Appwrite".to_owned()),
                ],
                Some(form),
            )
            .await?;
            if !(200..300).contains(&status) {
                return Err(provider_status_error(status));
            }
            if let Ok(value) = serde_json::from_str::<Value>(&text)
                && let Some(tokens) = parse_tokens(&value)
            {
                return Ok(tokens);
            }
            parse_form_tokens(&text).ok_or(ProviderFailure::Invalid)
        }
        Provider::GitLab => {
            let url = format!(
                "{}/oauth/token?{}",
                provider.endpoint(env).trim_end_matches('/'),
                query_string(&[
                    ("code", code.to_owned()),
                    ("client_id", variable(env, "_APP_VCS_GITLAB_CLIENT_ID").unwrap_or_default()),
                    ("client_secret", variable(env, "_APP_VCS_GITLAB_CLIENT_SECRET").unwrap_or_default()),
                    ("redirect_uri", callback.to_owned()),
                    ("grant_type", "authorization_code".to_owned()),
                    ("code_verifier", code_verifier.unwrap_or_default().to_owned()),
                ])
            );
            let (status, text) = send(Method::Post, &url, &[], None).await?;
            if !(200..300).contains(&status) {
                return Err(provider_status_error(status));
            }
            let value: Value = serde_json::from_str(&text).map_err(|_| ProviderFailure::Invalid)?;
            parse_tokens(&value).ok_or(ProviderFailure::Invalid)
        }
        Provider::Gitea => {
            let url = format!("{}/login/oauth/access_token", provider.endpoint(env).trim_end_matches('/'));
            let body = json!({
                "client_id": variable(env, "_APP_VCS_GITEA_CLIENT_ID").unwrap_or_default(),
                "client_secret": variable(env, "_APP_VCS_GITEA_CLIENT_SECRET").unwrap_or_default(),
                "grant_type": "authorization_code",
                "redirect_uri": callback,
                "code": code,
                "code_verifier": code_verifier.unwrap_or_default()
            })
            .to_string();
            let (status, text) = send(Method::Post, &url, &[], Some(body)).await?;
            if !(200..300).contains(&status) {
                return Err(provider_status_error(status));
            }
            let value: Value = serde_json::from_str(&text).map_err(|_| ProviderFailure::Invalid)?;
            parse_tokens(&value).ok_or(ProviderFailure::Invalid)
        }
        Provider::Bitbucket => {
            let form = query_string(&[("code", code.to_owned()), ("grant_type", "authorization_code".to_owned())]);
            let client = format!(
                "{}:{}",
                variable(env, "_APP_VCS_BITBUCKET_CLIENT_ID").unwrap_or_default(),
                variable(env, "_APP_VCS_BITBUCKET_CLIENT_SECRET").unwrap_or_default()
            );
            let (status, text) = send(
                Method::Post,
                "https://bitbucket.org/site/oauth2/access_token",
                &[
                    ("authorization", format!("Basic {}", STANDARD.encode(client))),
                    ("content-type", "application/x-www-form-urlencoded".to_owned()),
                ],
                Some(form),
            )
            .await?;
            if !(200..300).contains(&status) {
                return Err(provider_status_error(status));
            }
            let value: Value = serde_json::from_str(&text).map_err(|_| ProviderFailure::Invalid)?;
            parse_tokens(&value).ok_or(ProviderFailure::Invalid)
        }
        Provider::Entire | Provider::Origin => Err(ProviderFailure::Invalid),
    }
}

async fn refresh_token(env: &Env, provider: Provider, refresh: &str) -> std::result::Result<Tokens, ProviderFailure> {
    match provider {
        Provider::GitHub => {
            let form = query_string(&[
                ("client_id", variable(env, "_APP_VCS_GITHUB_CLIENT_ID").unwrap_or_default()),
                ("client_secret", variable(env, "_APP_VCS_GITHUB_CLIENT_SECRET").unwrap_or_default()),
                ("grant_type", "refresh_token".to_owned()),
                ("refresh_token", refresh.to_owned()),
            ]);
            let (status, text) = send(
                Method::Post,
                "https://github.com/login/oauth/access_token",
                &[
                    ("accept", "application/json".to_owned()),
                    ("content-type", "application/x-www-form-urlencoded".to_owned()),
                    ("user-agent", "Appwrite".to_owned()),
                ],
                Some(form),
            )
            .await?;
            if !(200..300).contains(&status) {
                return Err(provider_status_error(status));
            }
            if let Ok(value) = serde_json::from_str::<Value>(&text) {
                return parse_tokens(&value).ok_or(ProviderFailure::Invalid);
            }
            parse_form_tokens(&text).ok_or(ProviderFailure::Invalid)
        }
        Provider::GitLab => {
            let url = format!(
                "{}/oauth/token?{}",
                provider.endpoint(env).trim_end_matches('/'),
                query_string(&[
                    ("refresh_token", refresh.to_owned()),
                    ("client_id", variable(env, "_APP_VCS_GITLAB_CLIENT_ID").unwrap_or_default()),
                    ("client_secret", variable(env, "_APP_VCS_GITLAB_CLIENT_SECRET").unwrap_or_default()),
                    ("grant_type", "refresh_token".to_owned()),
                ])
            );
            let (status, text) = send(Method::Post, &url, &[], None).await?;
            if !(200..300).contains(&status) {
                return Err(provider_status_error(status));
            }
            let value: Value = serde_json::from_str(&text).map_err(|_| ProviderFailure::Invalid)?;
            parse_tokens(&value).ok_or(ProviderFailure::Invalid)
        }
        Provider::Gitea => {
            let url = format!("{}/login/oauth/access_token", provider.endpoint(env).trim_end_matches('/'));
            let body = json!({
                "client_id": variable(env, "_APP_VCS_GITEA_CLIENT_ID").unwrap_or_default(),
                "client_secret": variable(env, "_APP_VCS_GITEA_CLIENT_SECRET").unwrap_or_default(),
                "grant_type": "refresh_token",
                "refresh_token": refresh
            })
            .to_string();
            let (status, text) = send(Method::Post, &url, &[], Some(body)).await?;
            if !(200..300).contains(&status) {
                return Err(provider_status_error(status));
            }
            let value: Value = serde_json::from_str(&text).map_err(|_| ProviderFailure::Invalid)?;
            parse_tokens(&value).ok_or(ProviderFailure::Invalid)
        }
        Provider::Bitbucket => {
            let form =
                query_string(&[("grant_type", "refresh_token".to_owned()), ("refresh_token", refresh.to_owned())]);
            let client = format!(
                "{}:{}",
                variable(env, "_APP_VCS_BITBUCKET_CLIENT_ID").unwrap_or_default(),
                variable(env, "_APP_VCS_BITBUCKET_CLIENT_SECRET").unwrap_or_default()
            );
            let (status, text) = send(
                Method::Post,
                "https://bitbucket.org/site/oauth2/access_token",
                &[
                    ("authorization", format!("Basic {}", STANDARD.encode(client))),
                    ("content-type", "application/x-www-form-urlencoded".to_owned()),
                ],
                Some(form),
            )
            .await?;
            if !(200..300).contains(&status) {
                return Err(provider_status_error(status));
            }
            let value: Value = serde_json::from_str(&text).map_err(|_| ProviderFailure::Invalid)?;
            parse_tokens(&value).ok_or(ProviderFailure::Invalid)
        }
        Provider::Entire | Provider::Origin => Err(ProviderFailure::Invalid),
    }
}

async fn identity(
    env: &Env,
    provider: Provider,
    token: &str,
) -> std::result::Result<(String, String), ProviderFailure> {
    match provider {
        Provider::GitHub => {
            let (status, value) =
                provider_json(provider, Method::Get, "https://api.github.com/user", token, None).await?;
            if !(200..300).contains(&status) {
                return Err(provider_status_error(status));
            }
            let id = value["id"].as_i64().map_or_else(String::new, |id| id.to_string());
            let slug = value["login"].as_str().unwrap_or_default().to_owned();
            Ok((id, slug))
        }
        Provider::GitLab => {
            let url = format!("{}/oauth/userinfo", provider.endpoint(env).trim_end_matches('/'));
            let (status, value) = provider_json(provider, Method::Get, &url, token, None).await?;
            let value = if (200..300).contains(&status) {
                value
            } else {
                let url = format!(
                    "{}/api/v4/user?{}",
                    provider.endpoint(env).trim_end_matches('/'),
                    query_string(&[("access_token", token.to_owned())])
                );
                let (status, value) = provider_json(provider, Method::Get, &url, "", None).await?;
                if !(200..300).contains(&status) {
                    return Err(provider_status_error(status));
                }
                value
            };
            let id = value["sub"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| value["id"].as_i64().map(|id| id.to_string()))
                .unwrap_or_default();
            let slug = value["preferred_username"]
                .as_str()
                .or_else(|| value["nickname"].as_str())
                .or_else(|| value["username"].as_str())
                .unwrap_or_default()
                .to_owned();
            Ok((id, slug))
        }
        Provider::Gitea => {
            let url = format!("{}/user", provider.api_base(env));
            let (status, value) = provider_json(provider, Method::Get, &url, token, None).await?;
            if !(200..300).contains(&status) {
                return Err(provider_status_error(status));
            }
            let id = value["id"].as_i64().map_or_else(String::new, |id| id.to_string());
            let slug = value["login"].as_str().unwrap_or_default().to_owned();
            Ok((id, slug))
        }
        Provider::Bitbucket => {
            let (status, value) =
                provider_json(provider, Method::Get, "https://api.bitbucket.org/2.0/user", token, None).await?;
            if !(200..300).contains(&status) {
                return Err(provider_status_error(status));
            }
            let id = value["uuid"].as_str().unwrap_or_default().to_owned();
            let (status, workspaces) =
                provider_json(provider, Method::Get, "https://api.bitbucket.org/2.0/user/workspaces", token, None)
                    .await?;
            let slug = if (200..300).contains(&status) {
                workspaces["values"]
                    .as_array()
                    .and_then(|values| values.first())
                    .and_then(|entry| entry["slug"].as_str().or_else(|| entry["workspace"]["slug"].as_str()))
                    .unwrap_or_default()
                    .to_owned()
            } else {
                String::new()
            };
            Ok((id, slug))
        }
        Provider::Entire | Provider::Origin => Ok((String::new(), String::new())),
    }
}

async fn github_installation_visible(_env: &Env, token: &str, installation_id: &str) -> bool {
    for page in 1..=MAX_PROVIDER_PAGES {
        let url = format!(
            "https://api.github.com/user/installations?{}",
            query_string(&[("per_page", "100".to_owned()), ("page", page.to_string())])
        );
        let Ok((status, value)) = provider_json(Provider::GitHub, Method::Get, &url, token, None).await else {
            return false;
        };
        if !(200..300).contains(&status) {
            return false;
        }
        let Some(installations) = value["installations"].as_array() else { return false };
        if installations.iter().any(|installation| {
            installation["id"].as_i64().map(|id| id.to_string()).as_deref() == Some(installation_id)
        }) {
            return true;
        }
        if installations.len() < 100 {
            return false;
        }
    }
    false
}

async fn github_owner(env: &Env, installation_id: &str) -> std::result::Result<String, ProviderFailure> {
    let jwt = github_app_jwt(env).await.map_err(|_| ProviderFailure::Invalid)?;
    let url = format!("https://api.github.com/app/installations/{}", encode(installation_id));
    let (status, value) = provider_json(Provider::GitHub, Method::Get, &url, &jwt, None).await?;
    if !(200..300).contains(&status) {
        return Err(provider_status_error(status));
    }
    value["account"]["login"].as_str().map(str::to_owned).ok_or(ProviderFailure::Invalid)
}

// ---------------------------------------------------------------------------
// Origin / Entire receipts
// ---------------------------------------------------------------------------

async fn verify_receipt(env: &Env, provider: Provider, receipt: &str) -> std::result::Result<Value, ()> {
    let segments: Vec<&str> = receipt.split('.').collect();
    if segments.len() != 3 {
        return Err(());
    }
    let header: Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(segments[0]).map_err(|_| ())?).map_err(|_| ())?;
    let claims: Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(segments[1]).map_err(|_| ())?).map_err(|_| ())?;
    let signature = URL_SAFE_NO_PAD.decode(segments[2]).map_err(|_| ())?;
    if header["alg"].as_str() != Some("EdDSA") || signature.len() != 64 {
        return Err(());
    }
    let kid = header["kid"].as_str().unwrap_or_default();
    let keys = if provider == Provider::Origin {
        let base = provider.api_base(env);
        fetch_jwks(&format!("{base}/keys")).await
    } else {
        let issuer = claims["iss"].as_str().unwrap_or_default();
        let core = provider.endpoint(env);
        if issuer.is_empty() || trusted_issuer(issuer, &core) {
            let issuer = if issuer.is_empty() { &core } else { issuer };
            fetch_jwks(&format!("{}/.well-known/jwks.json", issuer.trim_end_matches('/'))).await
        } else {
            Vec::new()
        }
    };
    let signing_input = format!("{}.{}", segments[0], segments[1]);
    let mut verified = false;
    for (key_id, key) in &keys {
        if !(kid.is_empty() || key_id.is_empty() || key_id == kid) {
            continue;
        }
        if ed25519_verify(key, signing_input.as_bytes(), &signature).await {
            verified = true;
            break;
        }
    }
    if !verified {
        return Err(());
    }
    let now = now_ms() / 1000;
    let Some(exp) = claims["exp"].as_i64() else { return Err(()) };
    let Some(iat) = claims["iat"].as_i64() else { return Err(()) };
    if now >= exp + 300 || exp <= iat || exp.saturating_sub(iat) > 3600 {
        return Err(());
    }
    if now < iat - 300 {
        return Err(());
    }
    if claims["nbf"].as_i64().is_some_and(|nbf| now < nbf - 300) {
        return Err(());
    }
    if provider == Provider::Entire {
        let plugin = variable(env, "_APP_VCS_ENTIRE_PLUGIN").unwrap_or_default();
        let audience = claims["aud"].as_array().cloned().unwrap_or_else(|| vec![claims["aud"].clone()]);
        if plugin.is_empty() || !audience.iter().any(|value| value.as_str() == Some(&plugin)) {
            return Err(());
        }
        if claims["installation_id"].as_str().is_none_or(str::is_empty) {
            return Err(());
        }
    } else if claims["sub"].as_str().is_none_or(str::is_empty) {
        return Err(());
    }
    Ok(claims)
}

fn trusted_issuer(issuer: &str, core: &str) -> bool {
    let Ok(issuer) = Url::parse(issuer) else { return false };
    let Ok(core) = Url::parse(core) else { return false };
    issuer.scheme() == "https"
        && issuer.path() == "/"
        && issuer.query().is_none()
        && issuer.host_str() == core.host_str()
}

async fn fetch_jwks(url: &str) -> Vec<(String, Vec<u8>)> {
    let Ok((status, value)) = provider_json(Provider::Origin, Method::Get, url, "", None).await else {
        return Vec::new();
    };
    if !(200..300).contains(&status) {
        return Vec::new();
    }
    value["keys"]
        .as_array()
        .map(|keys| {
            keys.iter()
                .filter(|key| key["kty"].as_str() == Some("OKP") && key["crv"].as_str() == Some("Ed25519"))
                .filter_map(|key| {
                    let kid = key["kid"].as_str().unwrap_or_default().to_owned();
                    let x = URL_SAFE_NO_PAD.decode(key["x"].as_str()?).ok()?;
                    (x.len() == 32).then_some((kid, x))
                })
                .collect()
        })
        .unwrap_or_default()
}

async fn ed25519_verify(key: &[u8], message: &[u8], signature: &[u8]) -> bool {
    let Some(subtle) = subtle() else { return false };
    let Ok(algorithm) = JSON::parse(r#"{"name":"Ed25519"}"#).and_then(|value| value.dyn_into::<Object>()) else {
        return false;
    };
    let usages = Array::of1(&JsValue::from_str("verify"));
    let key_data: Object = Uint8Array::from(key).unchecked_into();
    let Ok(promise) = subtle.import_key_with_object("raw", &key_data, &algorithm, false, &usages) else {
        return false;
    };
    let Ok(key) = JsFuture::from(promise).await else { return false };
    let key: web_sys::CryptoKey = key.unchecked_into();
    let Ok(promise) = subtle.verify_with_str_and_js_u8_array_and_js_u8_array(
        "Ed25519",
        &key,
        &Uint8Array::from(signature),
        &Uint8Array::from(message),
    ) else {
        return false;
    };
    JsFuture::from(promise).await.ok().and_then(|value| value.as_bool()) == Some(true)
}

async fn installation_owner(
    env: &Env,
    _db: &D1Database,
    provider: Provider,
    _project: &str,
    installation_id: &str,
) -> Option<String> {
    if provider == Provider::GitHub {
        return github_owner(env, installation_id).await.ok();
    }
    None
}

// ---------------------------------------------------------------------------
// Provider repository API
// ---------------------------------------------------------------------------

#[derive(Default, Clone)]
struct Repo {
    id: String,
    name: String,
    organization: String,
    private: bool,
    default_branch: String,
    pushed_at: String,
}

fn text(value: &Value, pointer: &[&str]) -> String {
    pointer.iter().fold(value, |value, key| &value[*key]).as_str().unwrap_or_default().to_owned()
}

fn github_repo(value: &Value) -> Repo {
    Repo {
        id: value["id"].as_i64().map_or_else(String::new, |id| id.to_string()),
        name: value["name"].as_str().unwrap_or_default().to_owned(),
        organization: value["owner"]["login"].as_str().unwrap_or_default().to_owned(),
        private: value["private"].as_bool().unwrap_or(false),
        default_branch: value["default_branch"].as_str().unwrap_or_default().to_owned(),
        pushed_at: value["pushed_at"].as_str().unwrap_or_default().to_owned(),
    }
}

fn gitlab_repo(value: &Value) -> Repo {
    Repo {
        id: value["id"].as_i64().map_or_else(String::new, |id| id.to_string()),
        name: value["name"].as_str().unwrap_or_default().to_owned(),
        organization: value["namespace"]["path"].as_str().unwrap_or_default().to_owned(),
        private: value["visibility"].as_str() == Some("private"),
        default_branch: value["default_branch"].as_str().unwrap_or_default().to_owned(),
        pushed_at: value["last_activity_at"].as_str().unwrap_or_default().to_owned(),
    }
}

fn gitea_repo(value: &Value) -> Repo {
    Repo {
        id: value["id"].as_i64().map_or_else(String::new, |id| id.to_string()),
        name: value["name"].as_str().unwrap_or_default().to_owned(),
        organization: value["owner"]["login"].as_str().unwrap_or_default().to_owned(),
        private: value["private"].as_bool().unwrap_or(false),
        default_branch: value["default_branch"].as_str().unwrap_or_default().to_owned(),
        pushed_at: value["updated_at"].as_str().or_else(|| value["pushed_at"].as_str()).unwrap_or_default().to_owned(),
    }
}

fn bitbucket_repo(value: &Value) -> Repo {
    let full_name = value["full_name"].as_str().unwrap_or_default();
    let organization = full_name.split_once('/').map_or_else(
        || value["workspace"]["slug"].as_str().unwrap_or_default().to_owned(),
        |(owner, _)| owner.to_owned(),
    );
    Repo {
        id: value["uuid"]
            .as_str()
            .map(|uuid| uuid.trim_matches(['{', '}']).to_owned())
            .or_else(|| value["slug"].as_str().map(|slug| format!("{organization}/{slug}")))
            .unwrap_or_default(),
        name: value["name"].as_str().unwrap_or_default().to_owned(),
        organization,
        private: value["is_private"].as_bool().unwrap_or(false),
        default_branch: value["mainbranch"]["name"].as_str().unwrap_or_default().to_owned(),
        pushed_at: value["updated_on"].as_str().unwrap_or_default().to_owned(),
    }
}

async fn github_all_repositories(env: &Env, installation_id: &str) -> bool {
    let Ok(jwt) = github_app_jwt(env).await else { return false };
    let url = format!("https://api.github.com/app/installations/{}", encode(installation_id));
    let Ok((status, value)) = provider_json(Provider::GitHub, Method::Get, &url, &jwt, None).await else {
        return false;
    };
    (200..300).contains(&status) && value["repository_selection"].as_str() == Some("all")
}

async fn provider_repositories(
    env: &Env,
    provider: Provider,
    token: &str,
    installation: &Installation,
    owner: &str,
    page: usize,
    limit: usize,
    search: &str,
) -> std::result::Result<(Vec<Repo>, u32), ProviderFailure> {
    match provider {
        Provider::GitHub => {
            if github_all_repositories(env, &installation.provider_installation_id).await {
                let url = format!(
                    "https://api.github.com/search/repositories?{}",
                    query_string(&[
                        ("q", format!("{search} user:{owner} fork:true")),
                        ("page", page.to_string()),
                        ("per_page", limit.to_string()),
                        ("sort", "updated".to_owned()),
                    ])
                );
                let (status, value) = provider_json(provider, Method::Get, &url, token, None).await?;
                if (200..300).contains(&status) {
                    let repos = value["items"]
                        .as_array()
                        .map(|items| items.iter().map(github_repo).collect())
                        .unwrap_or_default();
                    let total = value["total_count"].as_u64().unwrap_or(0) as u32;
                    return Ok((repos, total));
                }
                if status != 422 {
                    return Err(provider_status_error(status));
                }
            }
            if search.is_empty() {
                let url = format!(
                    "https://api.github.com/installation/repositories?{}",
                    query_string(&[("page", page.to_string()), ("per_page", limit.to_string())])
                );
                let (status, value) = provider_json(provider, Method::Get, &url, token, None).await?;
                if !(200..300).contains(&status) {
                    return Err(provider_status_error(status));
                }
                let repos = value["repositories"]
                    .as_array()
                    .map(|items| items.iter().map(github_repo).collect())
                    .unwrap_or_default();
                return Ok((repos, value["total_count"].as_u64().unwrap_or(0) as u32));
            }
            let mut matches = Vec::new();
            for current in 1..=MAX_PROVIDER_PAGES {
                let url = format!(
                    "https://api.github.com/installation/repositories?{}",
                    query_string(&[("page", current.to_string()), ("per_page", "100".to_owned())])
                );
                let (status, value) = provider_json(provider, Method::Get, &url, token, None).await?;
                if !(200..300).contains(&status) {
                    return Err(provider_status_error(status));
                }
                let page_items = value["repositories"].as_array().cloned().unwrap_or_default();
                for item in &page_items {
                    let repo = github_repo(item);
                    if repo.name.to_lowercase().contains(&search.to_lowercase()) {
                        matches.push(repo);
                    }
                }
                if page_items.len() < 100 {
                    break;
                }
            }
            let total = matches.len() as u32;
            let offset = (page.saturating_sub(1)) * limit;
            Ok((matches.into_iter().skip(offset).take(limit).collect(), total))
        }
        Provider::GitLab => {
            // Page over the provider and filter before slicing. Filtering a
            // single provider page by namespace would return short pages and a
            // total that only describes that page.
            let mut matches: Vec<Repo> = Vec::new();
            let mut group_endpoint = true;
            let mut current = 1;
            while current <= MAX_PROVIDER_PAGES {
                let url = if group_endpoint {
                    format!(
                        "{}/groups/{}/projects?{}",
                        provider.api_base(env),
                        encode(owner),
                        query_string(&[
                            ("page", current.to_string()),
                            ("per_page", "100".to_owned()),
                            ("search", search.to_owned()),
                        ])
                    )
                } else {
                    format!(
                        "{}/projects?{}",
                        provider.api_base(env),
                        query_string(&[
                            ("membership", "true".to_owned()),
                            ("page", current.to_string()),
                            ("per_page", "100".to_owned()),
                            ("search", search.to_owned()),
                        ])
                    )
                };
                let (status, value) = provider_json(provider, Method::Get, &url, token, None).await?;
                if group_endpoint && status == 404 {
                    group_endpoint = false;
                    continue;
                }
                if !(200..300).contains(&status) {
                    return Ok((Vec::new(), 0));
                }
                let items = value.as_array().cloned().unwrap_or_default();
                for item in &items {
                    if !group_endpoint {
                        let path = item["namespace"]["full_path"]
                            .as_str()
                            .or_else(|| item["namespace"]["path"].as_str())
                            .unwrap_or_default();
                        if !path.eq_ignore_ascii_case(owner) {
                            continue;
                        }
                    }
                    matches.push(gitlab_repo(item));
                }
                if items.len() < 100 {
                    break;
                }
                current += 1;
            }
            let total = matches.len() as u32;
            let offset = (page.saturating_sub(1)) * limit;
            Ok((matches.into_iter().skip(offset).take(limit).collect(), total))
        }
        Provider::Gitea => {
            let mut matches = Vec::new();
            for current in 1..=MAX_PROVIDER_PAGES {
                let url = format!(
                    "{}/repos/search?{}",
                    provider.api_base(env),
                    query_string(&[
                        ("page", current.to_string()),
                        ("limit", "100".to_owned()),
                        ("q", search.to_owned()),
                    ])
                );
                let (status, value) = provider_json(provider, Method::Get, &url, token, None).await?;
                if !(200..300).contains(&status) {
                    return Err(provider_status_error(status));
                }
                let Some(data) = value["data"].as_array() else {
                    return Err(ProviderFailure::Invalid);
                };
                for item in data {
                    let repo = gitea_repo(item);
                    if repo.organization.eq_ignore_ascii_case(owner) {
                        matches.push(repo);
                    }
                }
                if data.len() < 100 {
                    break;
                }
            }
            let total = matches.len() as u32;
            let offset = (page.saturating_sub(1)) * limit;
            Ok((matches.into_iter().skip(offset).take(limit).collect(), total))
        }
        Provider::Bitbucket => {
            let url = format!(
                "{}/repositories/{}?{}",
                provider.api_base(env),
                encode(owner),
                query_string(&[
                    ("page", page.to_string()),
                    ("pagelen", limit.to_string()),
                    ("q", format!(r#"name~"{search}""#)),
                ])
            );
            let (status, value) = provider_json(provider, Method::Get, &url, token, None).await?;
            if !(200..300).contains(&status) {
                return Ok((Vec::new(), 0));
            }
            let repos =
                value["values"].as_array().map(|items| items.iter().map(bitbucket_repo).collect()).unwrap_or_default();
            Ok((repos, value["size"].as_u64().unwrap_or(0) as u32))
        }
        Provider::Entire | Provider::Origin => Err(ProviderFailure::Invalid),
    }
}

async fn provider_repository_by_id(
    env: &Env,
    provider: Provider,
    token: &str,
    repository_id: &str,
) -> std::result::Result<Repo, ProviderFailure> {
    let url = match provider {
        Provider::GitHub => format!("https://api.github.com/repositories/{}", encode(repository_id)),
        Provider::GitLab => format!("{}/projects/{}", provider.api_base(env), encode(repository_id)),
        Provider::Gitea => format!("{}/repositories/{}", provider.api_base(env), encode(repository_id)),
        Provider::Bitbucket => {
            let decoded = repository_id.replace("%2F", "/").replace("%2f", "/");
            format!("{}/repositories/{}", provider.api_base(env), encode(&decoded))
        }
        Provider::Entire | Provider::Origin => return Err(ProviderFailure::Invalid),
    };
    let (status, value) = provider_json(provider, Method::Get, &url, token, None).await?;
    if !(200..300).contains(&status) {
        return Err(provider_status_error(status));
    }
    let repo = match provider {
        Provider::GitHub => github_repo(&value),
        Provider::GitLab => gitlab_repo(&value),
        Provider::Gitea => gitea_repo(&value),
        Provider::Bitbucket => bitbucket_repo(&value),
        Provider::Entire | Provider::Origin => return Err(ProviderFailure::Invalid),
    };
    if repo.name.is_empty() {
        return Err(provider_status_error(404));
    }
    Ok(repo)
}

async fn provider_repository(
    env: &Env,
    provider: Provider,
    token: &str,
    owner: &str,
    name: &str,
) -> std::result::Result<Repo, ProviderFailure> {
    let url = match provider {
        Provider::GitHub => format!("https://api.github.com/repos/{}/{}", encode(owner), encode(name)),
        Provider::GitLab => format!("{}/projects/{}", provider.api_base(env), encode(&format!("{owner}/{name}"))),
        Provider::Gitea => format!("{}/repos/{}/{}", provider.api_base(env), encode(owner), encode(name)),
        Provider::Bitbucket => format!("{}/repositories/{}/{}", provider.api_base(env), encode(owner), encode(name)),
        Provider::Entire | Provider::Origin => return Err(ProviderFailure::Invalid),
    };
    let (status, value) = provider_json(provider, Method::Get, &url, token, None).await?;
    if !(200..300).contains(&status) {
        return Err(provider_status_error(status));
    }
    let repo = match provider {
        Provider::GitHub => github_repo(&value),
        Provider::GitLab => gitlab_repo(&value),
        Provider::Gitea => gitea_repo(&value),
        Provider::Bitbucket => bitbucket_repo(&value),
        Provider::Entire | Provider::Origin => return Err(ProviderFailure::Invalid),
    };
    if repo.name.is_empty() {
        return Err(ProviderFailure::Invalid);
    }
    Ok(repo)
}

async fn provider_branches(
    env: &Env,
    provider: Provider,
    token: &str,
    owner: &str,
    name: &str,
    search: &str,
) -> std::result::Result<Vec<String>, ProviderFailure> {
    let mut branches = Vec::new();
    for page in 1..=MAX_PROVIDER_PAGES {
        let url = match provider {
            Provider::GitHub if !search.is_empty() => format!(
                "https://api.github.com/repos/{}/{}/git/matching-refs/heads/{}",
                encode(owner),
                encode(name),
                encode(search)
            ),
            Provider::GitHub => format!(
                "https://api.github.com/repos/{}/{}/branches?{}",
                encode(owner),
                encode(name),
                query_string(&[("per_page", "100".to_owned()), ("page", page.to_string())])
            ),
            Provider::GitLab => format!(
                "{}/projects/{}/repository/branches?{}",
                provider.api_base(env),
                encode(&format!("{owner}/{name}")),
                query_string(&[("per_page", "100".to_owned()), ("page", page.to_string())])
            ),
            Provider::Gitea => format!(
                "{}/repos/{}/{}/branches?{}",
                provider.api_base(env),
                encode(owner),
                encode(name),
                query_string(&[("limit", "100".to_owned()), ("page", page.to_string())])
            ),
            Provider::Bitbucket => format!(
                "{}/repositories/{}/{}/refs/branches?{}",
                provider.api_base(env),
                encode(owner),
                encode(name),
                query_string(&[("pagelen", "100".to_owned()), ("page", page.to_string())])
            ),
            Provider::Entire | Provider::Origin => return Err(ProviderFailure::Invalid),
        };
        let (status, value) = provider_json(provider, Method::Get, &url, token, None).await?;
        if !(200..300).contains(&status) {
            if page == 1 {
                return Ok(Vec::new());
            }
            break;
        }
        let items = value.as_array().cloned().or_else(|| value["values"].as_array().cloned()).unwrap_or_default();
        for item in &items {
            let branch = if provider == Provider::GitHub && !search.is_empty() {
                item["ref"].as_str().unwrap_or_default().strip_prefix("refs/heads/").unwrap_or_default().to_owned()
            } else {
                item["name"].as_str().unwrap_or_default().to_owned()
            };
            if !branch.is_empty() {
                branches.push(branch);
            }
        }
        if items.len() < 100 {
            break;
        }
    }
    if provider != Provider::GitHub || search.is_empty() {
        if !search.is_empty() {
            branches.retain(|branch| branch.to_lowercase().contains(&search.to_lowercase()));
        }
    }
    Ok(branches)
}

async fn provider_contents(
    env: &Env,
    provider: Provider,
    token: &str,
    owner: &str,
    name: &str,
    path: &str,
    reference: &str,
) -> std::result::Result<Vec<Value>, ProviderFailure> {
    let path = path.trim_matches('/');
    let url = match provider {
        Provider::GitHub => {
            let mut url = format!("https://api.github.com/repos/{}/{}/contents", encode(owner), encode(name));
            if !path.is_empty() {
                url.push('/');
                url.push_str(&encode(path));
            }
            if !reference.is_empty() {
                url.push('?');
                url.push_str(&query_string(&[("ref", reference.to_owned())]));
            }
            url
        }
        Provider::GitLab => format!(
            "{}/projects/{}/repository/tree?{}",
            provider.api_base(env),
            encode(&format!("{owner}/{name}")),
            query_string(&[("path", path.to_owned()), ("ref", reference.to_owned()), ("per_page", "100".to_owned()),])
        ),
        Provider::Gitea => {
            let mut url = format!("{}/repos/{}/{}/contents", provider.api_base(env), encode(owner), encode(name));
            if !path.is_empty() {
                url.push('/');
                url.push_str(&encode(path));
            }
            if !reference.is_empty() {
                url.push('?');
                url.push_str(&query_string(&[("ref", reference.to_owned())]));
            }
            url
        }
        Provider::Bitbucket => format!(
            "{}/repositories/{}/{}/src/{}/{}",
            provider.api_base(env),
            encode(owner),
            encode(name),
            encode(if reference.is_empty() { "HEAD" } else { reference }),
            path
        ),
        Provider::Entire | Provider::Origin => return Err(ProviderFailure::Invalid),
    };
    let (status, value) = provider_json(provider, Method::Get, &url, token, None).await?;
    if !(200..300).contains(&status) {
        if status == 404 {
            return Ok(Vec::new());
        }
        return Err(provider_status_error(status));
    }
    let items = match value {
        Value::Array(items) => items,
        Value::Object(_) => value["values"].as_array().cloned().unwrap_or_else(|| vec![value.clone()]),
        _ => Vec::new(),
    };
    let mut contents = Vec::new();
    for item in items {
        let item_path = item["path"].as_str().unwrap_or_default();
        let name = item["name"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| item_path.rsplit('/').next().unwrap_or_default().to_owned());
        if name.is_empty() {
            continue;
        }
        let is_directory = match provider {
            Provider::GitHub => item["type"].as_str() == Some("dir"),
            Provider::GitLab => item["type"].as_str() == Some("tree"),
            Provider::Gitea => item["type"].as_str() == Some("dir"),
            Provider::Bitbucket => item["type"].as_str() == Some("commit_directory"),
            Provider::Entire | Provider::Origin => false,
        };
        contents.push(json!({
            "isDirectory": is_directory,
            "name": name,
            "size": if is_directory { 0 } else { item["size"].as_u64().unwrap_or(0) }
        }));
    }
    Ok(contents)
}

async fn provider_file(
    env: &Env,
    provider: Provider,
    token: &str,
    owner: &str,
    name: &str,
    path: &str,
    reference: &str,
) -> std::result::Result<String, ProviderFailure> {
    let path = path.trim_matches('/');
    let url = match provider {
        Provider::GitHub => {
            let mut url =
                format!("https://api.github.com/repos/{}/{}/contents/{}", encode(owner), encode(name), encode(path));
            if !reference.is_empty() {
                url.push('?');
                url.push_str(&query_string(&[("ref", reference.to_owned())]));
            }
            url
        }
        Provider::GitLab => format!(
            "{}/projects/{}/repository/files/{}/raw?{}",
            provider.api_base(env),
            encode(&format!("{owner}/{name}")),
            encode(path),
            query_string(&[("ref", reference.to_owned())])
        ),
        Provider::Gitea => format!(
            "{}/repos/{}/{}/contents/{}?{}",
            provider.api_base(env),
            encode(owner),
            encode(name),
            encode(path),
            query_string(&[("ref", reference.to_owned())])
        ),
        Provider::Bitbucket => format!(
            "{}/repositories/{}/{}/src/{}/{}",
            provider.api_base(env),
            encode(owner),
            encode(name),
            encode(if reference.is_empty() { "HEAD" } else { reference }),
            path
        ),
        Provider::Entire | Provider::Origin => return Err(ProviderFailure::Invalid),
    };
    if matches!(provider, Provider::GitLab | Provider::Bitbucket) {
        let (status, text) = send(Method::Get, &url, &provider_headers(provider, token), None).await?;
        if !(200..300).contains(&status) {
            return Err(provider_status_error(status));
        }
        return Ok(text);
    }
    let (status, value) = provider_json(provider, Method::Get, &url, token, None).await?;
    if !(200..300).contains(&status) {
        return Err(provider_status_error(status));
    }
    let content = value["content"].as_str().unwrap_or_default();
    let encoding = value["encoding"].as_str().unwrap_or_default();
    if encoding == "base64" {
        let cleaned: String = content.chars().filter(|character| !character.is_ascii_whitespace()).collect();
        return STANDARD
            .decode(cleaned)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .ok_or(ProviderFailure::Invalid);
    }
    Ok(content.to_owned())
}

async fn provider_languages(env: &Env, provider: Provider, token: &str, owner: &str, name: &str) -> Vec<String> {
    let url = match provider {
        Provider::GitHub => format!("https://api.github.com/repos/{}/{}/languages", encode(owner), encode(name)),
        Provider::GitLab => {
            format!("{}/projects/{}/languages", provider.api_base(env), encode(&format!("{owner}/{name}")))
        }
        Provider::Gitea => format!("{}/repos/{}/{}/languages", provider.api_base(env), encode(owner), encode(name)),
        Provider::Bitbucket | Provider::Entire | Provider::Origin => return Vec::new(),
    };
    let Ok((status, value)) = provider_json(provider, Method::Get, &url, token, None).await else {
        return Vec::new();
    };
    if !(200..300).contains(&status) {
        return Vec::new();
    }
    match value {
        Value::Object(map) => map.keys().cloned().collect(),
        Value::Array(items) => items.iter().filter_map(|item| item.as_str().map(str::to_owned)).collect(),
        _ => Vec::new(),
    }
}

async fn create_provider_repository(
    env: &Env,
    provider: Provider,
    token: &str,
    personal: bool,
    owner: &str,
    name: &str,
    private: bool,
) -> std::result::Result<Repo, ProviderFailure> {
    let (url, body) = match provider {
        Provider::GitHub if personal => {
            ("https://api.github.com/user/repos".to_owned(), json!({"name": name, "private": private}))
        }
        Provider::GitHub => {
            (format!("https://api.github.com/orgs/{}/repos", encode(owner)), json!({"name": name, "private": private}))
        }
        Provider::GitLab => (
            format!("{}/projects", provider.api_base(env)),
            json!({"name": name, "visibility": if private {"private"} else {"public"}}),
        ),
        Provider::Gitea => (
            format!("{}/orgs/{}/repos", provider.api_base(env), encode(owner)),
            json!({"name": name, "private": private}),
        ),
        Provider::Bitbucket => (
            format!("{}/repositories/{}/{}", provider.api_base(env), encode(owner), encode(name)),
            json!({"scm": "git", "name": name, "is_private": private}),
        ),
        Provider::Entire | Provider::Origin => return Err(ProviderFailure::Invalid),
    };
    let (status, value) = provider_json(provider, Method::Post, &url, token, Some(body)).await?;
    if !(200..300).contains(&status) {
        return Err(provider_status_error(status));
    }
    let repo = match provider {
        Provider::GitHub => github_repo(&value),
        Provider::GitLab => gitlab_repo(&value),
        Provider::Gitea => gitea_repo(&value),
        Provider::Bitbucket => bitbucket_repo(&value),
        Provider::Entire | Provider::Origin => return Err(ProviderFailure::Invalid),
    };
    if repo.name.is_empty() {
        return Err(ProviderFailure::Invalid);
    }
    Ok(repo)
}

// ---------------------------------------------------------------------------
// Installations: namespaces and repository browsing
// ---------------------------------------------------------------------------

async fn list_namespaces(request: &Request, env: &Env, db: &D1Database, caller: &Caller, id: &str) -> Result<Response> {
    let installation = match installation_for_project(db, caller, id).await? {
        Ok(installation) => installation,
        Err(response) => return Ok(response),
    };
    let (offset, limit, total) = match crate::database_queries::pagination(request, DEFAULT_NAMESPACES) {
        Ok(page) => page,
        Err(crate::database_queries::QueryError::Invalid) => {
            return http::error(400, "general_query_invalid", "Invalid query");
        }
        Err(crate::database_queries::QueryError::Unsupported) => {
            return http::error(
                501,
                "general_query_unsupported",
                "This catalog query method has not been ported to D1.",
            );
        }
    };
    if limit == 0 {
        return http::error(400, "general_query_invalid", "Invalid query");
    }
    if offset % limit != 0 {
        return invalid_parameter("offset", "offset must be a multiple of the limit");
    }
    let search = match query_search(request)? {
        Ok(search) => search,
        Err(response) => return Ok(response),
    };
    let page = offset / limit + 1;
    let provider = Provider::parse(&installation.provider).unwrap_or(Provider::GitHub);
    let mut namespaces = Vec::new();
    let mut count = 0;
    if matches!(provider, Provider::GitLab | Provider::Bitbucket)
        && let Ok(token) = installation_access_token(env, db, &caller.project, &installation).await?
        && let Ok((items, total)) =
            provider_namespaces(env, provider, &installation, &token, page, limit, &search).await
    {
        namespaces = items;
        count = total;
    }
    if namespaces.is_empty() {
        let owner = installation_owner_name(&installation, env, db).await;
        if search.is_empty() || owner.to_lowercase().contains(&search.to_lowercase()) {
            namespaces = vec![json!({
                "$id": installation.provider_installation_id,
                "name": owner,
                "path": owner,
                "type": if installation.personal != 0 { "user" } else { "organization" },
                "avatarUrl": ""
            })];
            count = 1;
        }
    }
    private_json_status(&json!({"total": if total { count } else { 0 }, "namespaces": namespaces}), 200)
}

async fn provider_namespaces(
    env: &Env,
    provider: Provider,
    installation: &Installation,
    token: &str,
    page: usize,
    limit: usize,
    search: &str,
) -> std::result::Result<(Vec<Value>, u32), ProviderFailure> {
    let url = match provider {
        Provider::GitLab => format!(
            "{}/namespaces?{}",
            provider.api_base(env),
            query_string(
                &[("page", page.to_string()), ("per_page", limit.to_string()), ("search", search.to_owned()),]
            )
        ),
        Provider::Bitbucket => format!(
            "{}/user/workspaces?{}",
            provider.api_base(env),
            query_string(&[
                ("page", page.to_string()),
                ("pagelen", limit.to_string()),
                ("q", format!(r#"slug~"{search}""#)),
            ])
        ),
        _ => return Err(ProviderFailure::Invalid),
    };
    let (status, value) = provider_json(provider, Method::Get, &url, token, None).await?;
    if !(200..300).contains(&status) {
        return Err(provider_status_error(status));
    }
    let items = value["values"].as_array().cloned().or_else(|| value.as_array().cloned()).unwrap_or_default();
    let mut namespaces = Vec::new();
    for entry in items {
        let workspace = if provider == Provider::Bitbucket { &entry["workspace"] } else { &entry };
        let path = workspace["full_path"]
            .as_str()
            .or_else(|| workspace["path"].as_str())
            .or_else(|| workspace["slug"].as_str())
            .unwrap_or_default();
        if path.is_empty() {
            continue;
        }
        let kind = workspace["kind"].as_str().unwrap_or("group");
        namespaces.push(json!({
            "$id": if provider == Provider::Bitbucket {
                workspace["uuid"].as_str().unwrap_or(path).to_owned()
            } else {
                workspace["id"].as_i64().map_or_else(String::new, |id| id.to_string())
            },
            "name": workspace["name"].as_str().unwrap_or(path),
            "path": path,
            "type": if kind == "user" || kind == "personal" { "user" } else { "organization" },
            "avatarUrl": workspace["avatar_url"].as_str().or_else(|| workspace["links"]["avatar"]["href"].as_str()).unwrap_or_default()
        }));
    }
    let total = namespaces.len() as u32;
    let _ = installation;
    Ok((namespaces, total))
}

async fn installation_owner_name(installation: &Installation, env: &Env, _db: &D1Database) -> String {
    if !installation.organization.is_empty() {
        return installation.organization.clone();
    }
    let owner = if installation.provider == "github" {
        github_owner(env, &installation.provider_installation_id).await.unwrap_or_default()
    } else {
        String::new()
    };
    if owner.is_empty() { installation.provider_installation_id.clone() } else { owner }
}

struct RepoPage {
    limit: usize,
    offset: usize,
    total: bool,
    namespace: String,
    search: String,
}

fn repo_page(request: &Request) -> Result<std::result::Result<RepoPage, Response>> {
    let (offset, limit, total) = match crate::database_queries::pagination(request, DEFAULT_REPOSITORIES) {
        Ok(page) => page,
        Err(crate::database_queries::QueryError::Invalid) => {
            return Ok(Err(http::error(400, "general_query_invalid", "Invalid query")?));
        }
        Err(crate::database_queries::QueryError::Unsupported) => {
            return Ok(Err(http::error(
                501,
                "general_query_unsupported",
                "This catalog query method has not been ported to D1.",
            )?));
        }
    };
    if limit == 0 || offset % limit != 0 {
        return Ok(Err(invalid_parameter("offset", "offset must be a multiple of the limit")?));
    }
    let mut namespace = String::new();
    for (key, value) in request.url()?.query_pairs() {
        if key == "queries" || (key.starts_with("queries[") && key.ends_with(']')) {
            let Ok(query) = serde_json::from_str::<WireQuery>(&value) else {
                return Ok(Err(http::error(400, "general_query_invalid", "Invalid query")?));
            };
            if query.method == "equal"
                && query.attribute == "namespace"
                && let Some(value) = query.values.first().and_then(Value::as_str)
            {
                namespace = value.to_owned();
            }
        }
    }
    let search = match query_search(request)? {
        Ok(search) => search,
        Err(response) => return Ok(Err(response)),
    };
    Ok(Ok(RepoPage { limit, offset, total, namespace, search }))
}

async fn list_repositories(
    request: &Request,
    env: &Env,
    db: &D1Database,
    caller: &Caller,
    id: &str,
) -> Result<Response> {
    let installation = match installation_for_project(db, caller, id).await? {
        Ok(installation) => installation,
        Err(response) => return Ok(response),
    };
    let page = match repo_page(request)? {
        Ok(page) => page,
        Err(response) => return Ok(response),
    };
    let kind = request_param(request, "type");
    if kind != "runtime" && kind != "framework" {
        return invalid_parameter("type", "Value must be one of (runtime, framework)");
    }
    let provider = Provider::parse(&installation.provider).unwrap_or(Provider::GitHub);
    let token = match installation_access_token(env, db, &caller.project, &installation).await? {
        Ok(token) => token,
        Err(response) => return Ok(response),
    };
    let owner = if page.namespace.is_empty() {
        installation_owner_name(&installation, env, db).await
    } else {
        page.namespace.clone()
    };
    let provider_page = page.offset / page.limit + 1;
    let (repos, total) = match provider_repositories(
        env,
        provider,
        &token,
        &installation,
        &owner,
        provider_page,
        page.limit,
        &page.search,
    )
    .await
    {
        Ok(repositories) => repositories,
        Err(error) => return provider_error_response(error),
    };
    let mut models = Vec::with_capacity(repos.len());
    for repo in repos {
        let mut model = repo_model(&installation, &repo);
        let detection = match analyze_repository(
            env,
            db,
            &caller.project,
            &installation,
            provider,
            &token,
            &owner,
            &repo.id,
            &repo.name,
            &kind,
            "",
        )
        .await?
        {
            Ok(detection) => detection,
            Err(response) => return Ok(response),
        };
        model["variables"] = detection["variables"].clone();
        model[if kind == "runtime" { "runtime" } else { "framework" }] =
            detection[if kind == "runtime" { "runtime" } else { "framework" }].clone();
        models.push(model);
    }
    let key = if kind == "runtime" { "runtimeProviderRepositories" } else { "frameworkProviderRepositories" };
    private_json_status(&json!({"type": kind, (key): models, "total": if page.total { total } else { 0 }}), 200)
}

fn repo_model(installation: &Installation, repo: &Repo) -> Value {
    json!({
        "id": repo.id,
        "name": repo.name,
        "organization": if repo.organization.is_empty() { installation.organization.clone() } else { repo.organization.clone() },
        "provider": installation.provider,
        "private": repo.private,
        "defaultBranch": repo.default_branch,
        "providerInstallationId": installation.provider_installation_id,
        "pushedAt": repo.pushed_at,
        "authorized": true,
        "variables": []
    })
}

async fn get_repository(
    request: &Request,
    env: &Env,
    db: &D1Database,
    caller: &Caller,
    id: &str,
    provider_repository_id: &str,
) -> Result<Response> {
    let installation = match installation_for_project(db, caller, id).await? {
        Ok(installation) => installation,
        Err(response) => return Ok(response),
    };
    let provider = Provider::parse(&installation.provider).unwrap_or(Provider::GitHub);
    let token = match installation_access_token(env, db, &caller.project, &installation).await? {
        Ok(token) => token,
        Err(response) => return Ok(response),
    };
    let repository = match provider_repository_by_id(env, provider, &token, provider_repository_id).await {
        Ok(repository) => repository,
        Err(ProviderFailure::Status(404 | 422)) => return provider_repository_not_found(),
        Err(error) => return provider_error_response(error),
    };
    let authorized = if provider == Provider::GitHub && installation.personal == 0 {
        github_all_repositories(env, &installation.provider_installation_id).await
            || github_installation_has_repository(env, &token, &repository.name).await
    } else {
        true
    };
    let mut model = repo_model(&installation, &repository);
    model["authorized"] = authorized.into();
    let _ = request;
    private_json_status(&model, 200)
}

async fn github_installation_has_repository(env: &Env, token: &str, name: &str) -> bool {
    for page in 1..=MAX_PROVIDER_PAGES {
        let url = format!(
            "https://api.github.com/installation/repositories?{}",
            query_string(&[("page", page.to_string()), ("per_page", "100".to_owned())])
        );
        let Ok((status, value)) = provider_json(Provider::GitHub, Method::Get, &url, token, None).await else {
            return false;
        };
        if !(200..300).contains(&status) {
            return false;
        }
        let Some(repositories) = value["repositories"].as_array() else { return false };
        if repositories
            .iter()
            .any(|repo| repo["name"].as_str().is_some_and(|candidate| candidate.eq_ignore_ascii_case(name)))
        {
            return true;
        }
        if repositories.len() < 100 {
            return false;
        }
    }
    let _ = env;
    false
}

async fn list_branches(
    request: &Request,
    env: &Env,
    db: &D1Database,
    caller: &Caller,
    id: &str,
    provider_repository_id: &str,
) -> Result<Response> {
    let installation = match installation_for_project(db, caller, id).await? {
        Ok(installation) => installation,
        Err(response) => return Ok(response),
    };
    let provider = Provider::parse(&installation.provider).unwrap_or(Provider::GitHub);
    let token = match installation_access_token(env, db, &caller.project, &installation).await? {
        Ok(token) => token,
        Err(response) => return Ok(response),
    };
    let repository = match provider_repository_by_id(env, provider, &token, provider_repository_id).await {
        Ok(repository) => repository,
        Err(ProviderFailure::Status(404 | 422)) => return provider_repository_not_found(),
        Err(error) => return provider_error_response(error),
    };
    let search = match query_search(request)? {
        Ok(search) => search,
        Err(response) => return Ok(response),
    };
    let mut branches =
        match provider_branches(env, provider, &token, &repository.organization, &repository.name, &search).await {
            Ok(branches) => branches,
            Err(error) => return provider_error_response(error),
        };
    let count = branches.len() as u32;
    let (offset, limit, include_total) = match crate::database_queries::pagination(request, DEFAULT_LIST) {
        Ok(page) => page,
        Err(crate::database_queries::QueryError::Invalid) => {
            return http::error(400, "general_query_invalid", "Invalid query");
        }
        Err(crate::database_queries::QueryError::Unsupported) => {
            return http::error(
                501,
                "general_query_unsupported",
                "This catalog query method has not been ported to D1.",
            );
        }
    };
    if limit == 0 || offset % limit != 0 {
        return invalid_parameter("offset", "offset must be a multiple of the limit");
    }
    let total = if include_total { count } else { 0 };
    if let Some((cursor, before)) = branch_cursor(request)? {
        let Some(index) = branches.iter().position(|branch| branch == &cursor) else {
            return http::error(
                400,
                "general_cursor_not_found",
                &format!("Branch '{cursor}' for the 'cursor' value not found."),
            );
        };
        if before {
            let start = index.saturating_sub(limit);
            branches = branches[start..index].to_vec();
        } else {
            branches = branches.into_iter().skip(index + 1).take(limit).collect();
        }
    } else {
        branches = branches.into_iter().skip(offset).take(limit).collect();
    }
    let branches = branches.into_iter().map(|name| json!({"name": name})).collect::<Vec<_>>();
    private_json_status(&json!({"total": total, "branches": branches}), 200)
}

fn branch_cursor(request: &Request) -> Result<Option<(String, bool)>> {
    let mut cursor = None;
    for (key, value) in request.url()?.query_pairs() {
        if key == "queries" || (key.starts_with("queries[") && key.ends_with(']')) {
            let Ok(query) = serde_json::from_str::<WireQuery>(&value) else {
                return Ok(None);
            };
            if matches!(query.method.as_str(), "cursorAfter" | "cursorBefore")
                && let Some(Value::String(name)) = query.values.first()
            {
                cursor = Some((name.clone(), query.method == "cursorBefore"));
            }
        }
    }
    Ok(cursor)
}

async fn repository_contents(
    request: &Request,
    env: &Env,
    db: &D1Database,
    caller: &Caller,
    id: &str,
    provider_repository_id: &str,
) -> Result<Response> {
    let installation = match installation_for_project(db, caller, id).await? {
        Ok(installation) => installation,
        Err(response) => return Ok(response),
    };
    let provider = Provider::parse(&installation.provider).unwrap_or(Provider::GitHub);
    let token = match installation_access_token(env, db, &caller.project, &installation).await? {
        Ok(token) => token,
        Err(response) => return Ok(response),
    };
    let repository = match provider_repository_by_id(env, provider, &token, provider_repository_id).await {
        Ok(repository) => repository,
        Err(ProviderFailure::Status(404 | 422)) => return provider_repository_not_found(),
        Err(error) => return provider_error_response(error),
    };
    let root = request_param(request, "providerRootDirectory");
    let reference = request_param(request, "providerReference");
    let contents =
        match provider_contents(env, provider, &token, &repository.organization, &repository.name, &root, &reference)
            .await
        {
            Ok(contents) => contents,
            Err(error) => return provider_error_response(error),
        };
    private_json_status(&json!({"contents": contents}), 200)
}

async fn create_repository(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    caller: &Caller,
    id: &str,
) -> Result<Response> {
    #[derive(Deserialize)]
    struct Body {
        name: String,
        #[serde(default, rename = "private")]
        private: bool,
        #[serde(default, rename = "providerNamespace")]
        provider_namespace: String,
    }
    let body = match input::<Body>(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    if body.name.is_empty() || body.name.chars().count() > 256 || body.name.contains('\0') {
        return invalid_parameter("name", "Value must be between 1 and 256 characters");
    }
    let installation = match installation_for_project(db, caller, id).await? {
        Ok(installation) => installation,
        Err(response) => return Ok(response),
    };
    let provider = Provider::parse(&installation.provider).unwrap_or(Provider::GitHub);
    let token = match installation_access_token(env, db, &caller.project, &installation).await? {
        Ok(token) => token,
        Err(response) => return Ok(response),
    };
    let owner = if body.provider_namespace.is_empty() {
        installation_owner_name(&installation, env, db).await
    } else {
        body.provider_namespace
    };
    let repository = match create_provider_repository(
        env,
        provider,
        &token,
        installation.personal != 0,
        &owner,
        &body.name,
        body.private,
    )
    .await
    {
        Ok(repository) => repository,
        Err(error) => return provider_error_response(error),
    };
    let mut model = repo_model(&installation, &repository);
    model["authorized"] = true.into();
    private_json_status(&model, 200)
}

fn repository_not_found() -> Result<Response> {
    http::error(
        404,
        "repository_not_found",
        "Repository with the requested ID could not be found. Check to see if the ID is correct, or create the repository.",
    )
}

async fn update_external_deployment(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    caller: &Caller,
    id: &str,
    repository_id: &str,
) -> Result<Response> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Body {
        #[serde(default)]
        provider_pull_request_id: String,
    }
    let mut body = match input::<Body>(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    if body.provider_pull_request_id.is_empty() {
        body.provider_pull_request_id = request_param(request, "providerPullRequestId");
    }
    if body.provider_pull_request_id.is_empty() || body.provider_pull_request_id.chars().count() > 256 {
        return http::error(400, "general_argument_invalid", "Param \"providerPullRequestId\" is not optional.");
    }
    let installation = match installation_for_project(db, caller, id).await? {
        Ok(installation) => installation,
        Err(response) => return Ok(response),
    };
    let link = db
        .prepare(
            "SELECT provider_repository_id, resource_type, resource_id, provider_pull_request_ids
             FROM platform_vcs_repositories WHERE project_id=?1 AND installation_id=?2 AND id=?3",
        )
        .bind_refs([caller.project.as_str(), installation.id.as_str(), repository_id].map(D1Type::Text).iter())?
        .first::<RepositoryUpdate>(None)
        .await?;
    let Some(link) = link else {
        return repository_not_found();
    };
    let mut pull_requests: Vec<String> = serde_json::from_str(&link.provider_pull_request_ids).unwrap_or_default();
    if pull_requests.iter().any(|value| value == &body.provider_pull_request_id) {
        return http::error(409, "provider_contribution_conflict", "External contribution is already authorized.");
    }
    pull_requests.push(body.provider_pull_request_id.clone());
    let encoded = serde_json::to_string(&pull_requests)?;
    db.prepare(
        "UPDATE platform_vcs_repositories SET provider_pull_request_ids=?4, updated_at=?5
         WHERE project_id=?1 AND installation_id=?2 AND id=?3",
    )
    .bind_refs(
        [
            D1Type::Text(&caller.project),
            D1Type::Text(&installation.id),
            D1Type::Text(repository_id),
            D1Type::Text(&encoded),
            D1Type::Text(&stamp()?),
        ]
        .iter(),
    )?
    .run()
    .await?;
    if link.resource_type == "function" || link.resource_type == "site" {
        let provider = Provider::parse(&installation.provider).unwrap_or(Provider::GitHub);
        let mut details = json!({
            "provider": provider.key(),
            "providerPullRequestId": body.provider_pull_request_id,
            "resourceType": link.resource_type,
            "resourceId": link.resource_id,
            "external": true
        });
        if provider == Provider::GitHub {
            let token = match installation_access_token(env, db, &caller.project, &installation).await? {
                Ok(token) => token,
                Err(_) => String::new(),
            };
            if !token.is_empty()
                && let Ok(repository) =
                    provider_repository_by_id(env, provider, &token, &link.provider_repository_id).await
            {
                details = github_pull_request_payload(
                    env,
                    provider,
                    &token,
                    &repository,
                    &body.provider_pull_request_id,
                    &link,
                )
                .await;
            }
        }
        insert_job(
            db,
            &caller.project,
            provider,
            "build",
            "external_deployment",
            &format!("pull-request:{}", body.provider_pull_request_id),
            &installation.provider_installation_id,
            &link.provider_repository_id,
            &link.resource_type,
            &link.resource_id,
            &details,
        )
        .await?;
    }
    Ok(Response::empty()?.with_status(204))
}

#[derive(Deserialize)]
struct RepositoryUpdate {
    provider_repository_id: String,
    resource_type: String,
    resource_id: String,
    provider_pull_request_ids: String,
}

async fn github_pull_request_payload(
    _env: &Env,
    provider: Provider,
    token: &str,
    repository: &Repo,
    pull_request_id: &str,
    link: &RepositoryUpdate,
) -> Value {
    let mut payload = json!({
        "provider": provider.key(),
        "providerPullRequestId": pull_request_id,
        "resourceType": link.resource_type,
        "resourceId": link.resource_id,
        "repositoryId": link.provider_repository_id,
        "repositoryName": repository.name,
        "repositoryUrl": format!("https://github.com/{}/{}", repository.organization, repository.name),
        "owner": repository.organization,
        "external": true
    });
    let url = format!(
        "https://api.github.com/repos/{}/{}/pulls/{}",
        encode(&repository.organization),
        encode(&repository.name),
        encode(pull_request_id)
    );
    if let Ok((status, value)) = provider_json(provider, Method::Get, &url, token, None).await
        && (200..300).contains(&status)
    {
        let branch = value["head"]["ref"].as_str().unwrap_or_default();
        let commit = value["head"]["sha"].as_str().unwrap_or_default();
        payload["branch"] = branch.into();
        payload["branchUrl"] =
            format!("https://github.com/{}/{}/tree/{branch}", repository.organization, repository.name).into();
        payload["commitHash"] = commit.into();
        payload["pullRequestNumber"] =
            value["number"].as_i64().map_or_else(String::new, |number| number.to_string()).into();
        if let Ok((status, commit_details)) = provider_json(
            provider,
            Method::Get,
            &format!(
                "https://api.github.com/repos/{}/{}/commits/{}",
                encode(&repository.organization),
                encode(&repository.name),
                encode(commit)
            ),
            token,
            None,
        )
        .await
            && (200..300).contains(&status)
        {
            payload["headCommitAuthorName"] =
                commit_details["commit"]["author"]["name"].as_str().unwrap_or_default().into();
            payload["headCommitAuthorEmail"] =
                commit_details["commit"]["author"]["email"].as_str().unwrap_or_default().into();
            payload["headCommitMessage"] = commit_details["commit"]["message"].as_str().unwrap_or_default().into();
            payload["headCommitUrl"] = commit_details["html_url"].as_str().unwrap_or_default().into();
        }
        if let Ok((status, files)) = provider_json(
            provider,
            Method::Get,
            &format!(
                "https://api.github.com/repos/{}/{}/pulls/{}/files?per_page=100",
                encode(&repository.organization),
                encode(&repository.name),
                encode(pull_request_id)
            ),
            token,
            None,
        )
        .await
            && (200..300).contains(&status)
        {
            let affected = files
                .as_array()
                .map(|files| {
                    files
                        .iter()
                        .flat_map(|file| [file["filename"].as_str(), file["previous_filename"].as_str()])
                        .flatten()
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            payload["affectedFiles"] = serde_json::to_value(affected).unwrap_or_default();
        }
    }
    payload
}

// ---------------------------------------------------------------------------
// Detections
// ---------------------------------------------------------------------------

async fn detect(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    caller: &Caller,
    id: &str,
    repository: Option<&str>,
) -> Result<Response> {
    #[derive(Deserialize)]
    struct Body {
        #[serde(default, rename = "providerRepositoryId")]
        provider_repository_id: String,
        #[serde(default, rename = "type")]
        kind: String,
        #[serde(default, rename = "providerRootDirectory")]
        root: String,
    }
    let body = match input::<Body>(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    let kind = if body.kind.is_empty() { request_param(request, "type") } else { body.kind };
    if kind != "runtime" && kind != "framework" {
        return invalid_parameter("type", "Value must be one of (runtime, framework)");
    }
    let repository_id = repository.map(str::to_owned).unwrap_or(body.provider_repository_id);
    if repository_id.is_empty() {
        return invalid_parameter("providerRepositoryId", "Value is not optional");
    }
    let installation = match installation_for_project(db, caller, id).await? {
        Ok(installation) => installation,
        Err(response) => return Ok(response),
    };
    let provider = Provider::parse(&installation.provider).unwrap_or(Provider::GitHub);
    let token = match installation_access_token(env, db, &caller.project, &installation).await? {
        Ok(token) => token,
        Err(response) => return Ok(response),
    };
    let repo = match provider_repository_by_id(env, provider, &token, &repository_id).await {
        Ok(repo) => repo,
        Err(ProviderFailure::Status(404 | 422)) => return provider_repository_not_found(),
        Err(error) => return provider_error_response(error),
    };
    let owner = if repo.organization.is_empty() {
        installation_owner_name(&installation, env, db).await
    } else {
        repo.organization.clone()
    };
    let detection = match analyze_repository(
        env,
        db,
        &caller.project,
        &installation,
        provider,
        &token,
        &owner,
        &repository_id,
        &repo.name,
        &kind,
        &body.root,
    )
    .await?
    {
        Ok(detection) => detection,
        Err(response) => return Ok(response),
    };
    private_json_status(&detection, 200)
}

async fn analyze_repository(
    env: &Env,
    db: &D1Database,
    project: &str,
    installation: &Installation,
    provider: Provider,
    token: &str,
    owner: &str,
    repository_id: &str,
    repository_name: &str,
    kind: &str,
    root: &str,
) -> Result<std::result::Result<Value, Response>> {
    let cached = db
        .prepare(
            "SELECT response FROM platform_vcs_detections
             WHERE project_id=?1 AND installation_id=?2 AND provider_repository_id=?3 AND type=?4 AND root_directory=?5",
        )
        .bind_refs(
            [
                project,
                installation.id.as_str(),
                repository_id,
                kind,
                root,
            ]
            .map(D1Type::Text)
            .iter(),
        )?
        .first::<String>(Some("response"))
        .await?;
    if let Some(cached) = cached {
        return Ok(Ok(serde_json::from_str(&cached)?));
    }
    let contents = match provider_contents(env, provider, token, owner, repository_name, root, "").await {
        Ok(contents) => contents,
        Err(error) => return Ok(Err(provider_error_response(error)?)),
    };
    let files: Vec<String> = contents
        .iter()
        .filter_map(|entry| entry["name"].as_str().map(str::to_owned))
        .filter(|name| !name.is_empty())
        .collect();
    let variables = env_variables(env, provider, token, owner, repository_name, root, &files).await?;
    let response = if kind == "runtime" {
        let languages = provider_languages(env, provider, token, owner, repository_name).await;
        let Some(runtime) = detect_runtime(&files, &languages) else {
            return Ok(Err(http::error(
                400,
                "function_runtime_not_detected",
                "Function runtime could not be detected.",
            )?));
        };
        json!({
            "type": "runtime",
            "runtime": runtime.0,
            "entrypoint": runtime.1,
            "commands": runtime.2,
            "variables": variables
        })
    } else {
        let package = provider_file(
            env,
            provider,
            token,
            owner,
            repository_name,
            &format!("{}/package.json", root.trim_matches('/')),
            "",
        )
        .await
        .ok();
        let framework = detect_framework(&files, package.as_deref());
        let commands = framework_commands(framework);
        json!({
            "type": "framework",
            "framework": framework,
            "installCommand": commands.0,
            "buildCommand": commands.1,
            "outputDirectory": commands.2,
            "variables": variables
        })
    };
    let stamp = stamp()?;
    let stored = response.to_string();
    db.prepare(
        "INSERT INTO platform_vcs_detections(project_id,installation_id,provider_repository_id,type,root_directory,
            response,created_at,updated_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?7)
         ON CONFLICT(project_id,installation_id,provider_repository_id,type,root_directory)
         DO UPDATE SET response=excluded.response, updated_at=excluded.updated_at",
    )
    .bind_refs(
        [
            D1Type::Text(project),
            D1Type::Text(&installation.id),
            D1Type::Text(repository_id),
            D1Type::Text(kind),
            D1Type::Text(root),
            D1Type::Text(&stored),
            D1Type::Text(&stamp),
        ]
        .iter(),
    )?
    .run()
    .await?;
    Ok(Ok(response))
}

async fn env_variables(
    env: &Env,
    provider: Provider,
    token: &str,
    owner: &str,
    repository: &str,
    root: &str,
    files: &[String],
) -> Result<Vec<Value>> {
    let mut variables = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for file in files.iter().filter(|file| file.starts_with(".env")).take(10) {
        let path = if root.trim_matches('/').is_empty() {
            file.clone()
        } else {
            format!("{}/{}", root.trim_matches('/'), file)
        };
        let Ok(content) = provider_file(env, provider, token, owner, repository, &path, "").await else {
            continue;
        };
        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let line = line.strip_prefix("export ").unwrap_or(line);
            let Some((name, value)) = line.split_once('=') else { continue };
            let name = name.trim();
            if name.is_empty() || !name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') {
                continue;
            }
            let mut value = value.trim().to_owned();
            if (value.starts_with('"') && value.ends_with('"')) || (value.starts_with('\'') && value.ends_with('\'')) {
                value = value[1..value.len().saturating_sub(1)].to_owned();
            }
            if seen.insert(name.to_owned()) {
                variables.push(json!({"name": name, "value": value}));
            }
        }
    }
    Ok(variables)
}

fn detect_runtime(files: &[String], languages: &[String]) -> Option<(String, String, String)> {
    let lower: Vec<String> = files.iter().map(|file| file.to_lowercase()).collect();
    let has = |name: &str| lower.iter().any(|file| file == name);
    let language = |name: &str| languages.iter().any(|language| language.eq_ignore_ascii_case(name));
    let runtime =
        |id: &str, entrypoint: &str, commands: &str| Some((id.to_owned(), entrypoint.to_owned(), commands.to_owned()));
    if has("deno.json") || has("deno.jsonc") || has("deno.lock") {
        return runtime("deno-2.9", "main.ts", "deno cache main.ts");
    }
    if has("bun.lockb") || has("bun.lock") || has("bunfig.toml") {
        return runtime("bun-1.4", "main.ts", "bun install && bun build");
    }
    if has("package.json") || language("JavaScript") || language("TypeScript") {
        return runtime("node-26", "index.js", "npm install");
    }
    if has("composer.json") || language("PHP") {
        return runtime("php-8.4", "index.php", "composer install && composer run build");
    }
    if has("requirements.txt") || has("pyproject.toml") || has("pipfile") || language("Python") {
        return runtime("python-3.15", "main.py", "pip install");
    }
    if has("gemfile") || language("Ruby") {
        return runtime("ruby-4.0", "main.rb", "bundle install && bundle exec rake build");
    }
    if has("pubspec.yaml") || language("Dart") {
        return runtime("dart-3.13", "main.dart", "dart pub get");
    }
    if has("go.mod") || language("Go") {
        return runtime("go-1.27", "main.go", "go build");
    }
    if has("cargo.toml") || language("Rust") {
        return runtime("rust-1.99", "src/main.rs", "cargo build");
    }
    if has("pom.xml") || has("build.gradle") || has("build.gradle.kts") || language("Java") {
        return runtime("java-25", "Main.java", "mvn install && mvn package");
    }
    if lower.iter().any(|file| file.ends_with(".csproj")) || language("C#") {
        return runtime("dotnet-10", "Program.cs", "dotnet restore && dotnet build");
    }
    if has("package.swift") || language("Swift") {
        return runtime("swift-6.2", "main.swift", "swift build");
    }
    if has("cmakelists.txt") || has("makefile") || language("C++") {
        return runtime("cpp-20", "", "g++ -o main.cpp && ./output");
    }
    if lower.iter().any(|file| file.ends_with(".kt")) || language("Kotlin") {
        return runtime("kotlin-2.3", "Main.kt", "gradle build");
    }
    None
}

fn detect_framework(files: &[String], package: Option<&str>) -> &'static str {
    let lower: Vec<String> = files.iter().map(|file| file.to_lowercase()).collect();
    let has = |name: &str| lower.iter().any(|file| file == name);
    let has_prefix = |prefix: &str| lower.iter().any(|file| file.starts_with(prefix));
    let packages = package.map(|package| {
        serde_json::from_str::<Value>(package)
            .ok()
            .map(|value| {
                let mut names = Vec::new();
                for key in ["dependencies", "devDependencies"] {
                    if let Some(dependencies) = value[key].as_object() {
                        names.extend(dependencies.keys().cloned());
                    }
                }
                names
            })
            .unwrap_or_default()
    });
    let dependency =
        |name: &str| packages.as_ref().is_some_and(|packages| packages.iter().any(|package| package == name));
    let has_dependency = |prefix: &str| {
        packages.as_ref().is_some_and(|packages| packages.iter().any(|package| package.starts_with(prefix)))
    };
    if has_prefix("next.config.") || dependency("next") {
        "nextjs"
    } else if has_prefix("nuxt.config.") || dependency("nuxt") {
        "nuxt"
    } else if has("angular.json") || dependency("@angular/core") {
        "angular"
    } else if has_prefix("astro.config.") || dependency("astro") {
        "astro"
    } else if has_prefix("svelte.config.") || dependency("@sveltejs/kit") {
        "sveltekit"
    } else if has_prefix("remix.config.") || has_dependency("@remix-run/") {
        "remix"
    } else if has_prefix("tanstack.config.") || has_dependency("@tanstack/") && has_dependency("-start") {
        "tanstack-start"
    } else if has_prefix("analog.config.") || dependency("@analogjs/platform") {
        "analog"
    } else if has("pubspec.yaml") {
        "flutter"
    } else if has_prefix("lynx.config.") {
        "lynx"
    } else if dependency("react-native") {
        "react-native"
    } else if dependency("vue") {
        "vue"
    } else if dependency("react") {
        "react"
    } else if has_prefix("vite.config.") {
        "vite"
    } else {
        "other"
    }
}

fn framework_commands(framework: &str) -> (String, String, String) {
    let (install, build, output): (&str, &str, &str) = match framework {
        "nextjs" => ("npm install", "npm run build", "./.next"),
        "nuxt" => ("npm install", "npm run build", "./.output"),
        "angular" => ("npm install", "npm run build", "./dist/angular"),
        "astro" => ("npm install", "npm run build", "./dist"),
        "sveltekit" => ("npm install", "npm run build", "./build"),
        "remix" => ("npm install", "npm run build", "./build"),
        "tanstack-start" => ("npm install", "npm run build", "./.output"),
        "analog" => ("npm install", "npm run build", "./dist/analog"),
        "flutter" => ("", "flutter build web", "./build/web"),
        "lynx" => ("npm install", "npm run build", "./dist"),
        "react-native" => ("npm install", "npm run build", "./dist"),
        "vue" => ("npm install", "npm run build", "./dist"),
        "react" => ("npm install", "npm run build", "./dist"),
        "vite" => ("npm install", "npm run build", "./dist"),
        _ => ("", "", ""),
    };
    (install.to_owned(), build.to_owned(), output.to_owned())
}

// ---------------------------------------------------------------------------
// Webhooks
// ---------------------------------------------------------------------------

#[derive(Default, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct WebhookEvent {
    branch_created: bool,
    branch_deleted: bool,
    branch: String,
    branch_url: String,
    repository_id: String,
    repository_name: String,
    repository_url: String,
    installation_id: String,
    commit_hash: String,
    owner: String,
    author_url: String,
    head_commit_author_name: String,
    head_commit_author_email: String,
    head_commit_message: String,
    head_commit_url: String,
    external: bool,
    pull_request_number: String,
    action: String,
    affected_files: Vec<String>,
}

enum ParsedEvent {
    Push(WebhookEvent),
    PullRequest(WebhookEvent),
    InstallationDeleted(String),
    Other,
}

async fn events(request: &mut Request, env: &Env, provider: Provider) -> Result<Response> {
    if !provider.configured(env) {
        return provider.configuration_error();
    }
    let event_name = match provider {
        Provider::GitHub => request.headers().get("x-github-event")?.unwrap_or_default(),
        Provider::GitLab => request.headers().get("x-gitlab-event")?.unwrap_or_default(),
        Provider::Gitea => request.headers().get("x-gitea-event")?.unwrap_or_default(),
        Provider::Bitbucket => request.headers().get("x-event-key")?.unwrap_or_default(),
        Provider::Origin => request.headers().get("webhook-event-type")?.unwrap_or_default(),
        Provider::Entire => String::new(),
    };
    let delivery_id = match provider {
        Provider::GitHub => request.headers().get("x-github-delivery")?.unwrap_or_default(),
        Provider::GitLab => request.headers().get("x-gitlab-event-uuid")?.unwrap_or_default(),
        Provider::Gitea => request.headers().get("x-gitea-delivery")?.unwrap_or_default(),
        Provider::Bitbucket => request.headers().get("x-request-uuid")?.unwrap_or_default(),
        Provider::Origin => request.headers().get("webhook-id")?.unwrap_or_default(),
        Provider::Entire => request.headers().get("x-entire-delivery")?.unwrap_or_default(),
    };
    let body = match read_limited_body(request, MAX_WEBHOOK_BYTES).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    if !verify_webhook(request, env, provider, &body, &delivery_id).await {
        return http::error(
            401,
            "general_access_forbidden",
            &format!(
                "Invalid webhook payload signature. Please make sure the webhook secret has same value in your {} settings and in the _APP_VCS_{}_WEBHOOK_SECRET environment variable",
                provider.name(),
                provider.key().to_uppercase()
            ),
        );
    }
    // A provider or proxy may omit its delivery header. Derive a stable key
    // from the signed body and event name so a redelivery still deduplicates.
    let delivery_id =
        if delivery_id.is_empty() { format!("sha256:{}:{}", sha256_hex(&body), event_name) } else { delivery_id };
    let text = String::from_utf8(body).map_err(|_| worker::Error::RustError("webhook payload is not UTF-8".into()))?;
    let payload: Value =
        serde_json::from_str(&text).map_err(|_| worker::Error::RustError("invalid webhook payload".into()))?;
    let parsed = parse_events(provider, &event_name, &payload);
    let db = env.d1("PLATFORM")?;
    for event in &parsed {
        fan_out(&db, provider, &event_name, &delivery_id, event, &payload).await?;
    }
    let serialized = parsed
        .iter()
        .filter_map(|event| match event {
            ParsedEvent::Push(event) | ParsedEvent::PullRequest(event) => serde_json::to_value(event).ok(),
            ParsedEvent::InstallationDeleted(id) => Some(json!({"installationId": id, "action": "deleted"})),
            ParsedEvent::Other => None,
        })
        .collect::<Vec<_>>();
    // Fallback consumer for deployments that have not wired the scheduled
    // hook yet; it is idempotent and bounded.
    if let Err(error) = scheduled(env).await {
        worker::console_error!("Failed to consume or prune VCS jobs: {error}");
    }
    private_json_status(&json!({"events": serialized}), 200)
}

async fn read_limited_body(request: &mut Request, limit: usize) -> Result<std::result::Result<Vec<u8>, Response>> {
    if let Some(length) = request.headers().get("content-length")?
        && let Ok(length) = length.parse::<usize>()
        && length > limit
    {
        return Ok(Err(http::error(413, "general_payload_too_large", "The request body exceeds the allowed size")?));
    }
    let mut stream = request.stream()?;
    let mut body = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if chunk.len() > limit.saturating_sub(body.len()) {
            return Ok(Err(http::error(
                413,
                "general_payload_too_large",
                "The request body exceeds the allowed size",
            )?));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Ok(body))
}

async fn verify_webhook(request: &Request, env: &Env, provider: Provider, body: &[u8], delivery_id: &str) -> bool {
    let headers = request.headers();
    match provider {
        Provider::GitHub => {
            let Some(secret) = provider.webhook_secret(env) else { return false };
            let signature = headers.get("x-hub-signature-256").ok().flatten().unwrap_or_default();
            constant_time_eq(&format!("sha256={}", hmac_hex(&secret, body)), &signature)
        }
        Provider::GitLab => {
            let Some(secret) = provider.webhook_secret(env) else { return false };
            let token = headers.get("x-gitlab-token").ok().flatten().unwrap_or_default();
            constant_time_eq(&secret, &token)
        }
        Provider::Gitea => {
            let Some(secret) = provider.webhook_secret(env) else { return false };
            let signature = headers.get("x-gitea-signature").ok().flatten().unwrap_or_default();
            constant_time_eq(&hmac_hex(&secret, body), &signature)
        }
        Provider::Bitbucket => {
            let Some(secret) = provider.webhook_secret(env) else { return false };
            let signature = headers.get("x-hub-signature").ok().flatten().unwrap_or_default();
            constant_time_eq(&format!("sha256={}", hmac_hex(&secret, body)), &signature)
        }
        Provider::Origin => {
            let signature = headers.get("webhook-signature").ok().flatten().unwrap_or_default();
            let timestamp = headers.get("webhook-timestamp").ok().flatten().unwrap_or_default();
            if delivery_id.is_empty() || timestamp.parse::<i64>().is_err() {
                return false;
            }
            let Ok(timestamp) = timestamp.parse::<i64>() else { return false };
            if (now_ms() / 1000 - timestamp).abs() > 300 {
                return false;
            }
            let content = format!("{delivery_id}.{timestamp}.");
            let mut signed = content.into_bytes();
            signed.extend_from_slice(body);
            let digest = Sha256::digest(&signed);
            let keys = fetch_jwks("https://api.cursor.com/v1/origin/keys").await;
            for candidate in signature.split_whitespace() {
                let Some(encoded) = candidate.strip_prefix("v1ed,") else { continue };
                let Some(signature) = decode_signature(encoded) else { continue };
                for (_, key) in &keys {
                    if ed25519_verify(key, &digest, &signature).await {
                        return true;
                    }
                }
            }
            false
        }
        Provider::Entire => {
            let token = headers.get("authorization").ok().flatten().unwrap_or_default();
            let token = token.strip_prefix("Bearer ").unwrap_or(&token);
            verify_entire_token(env, token).await
        }
    }
}

fn decode_signature(value: &str) -> Option<Vec<u8>> {
    STANDARD.decode(value).ok().or_else(|| {
        let mut padded = value.to_owned();
        while padded.len() % 4 != 0 {
            padded.push('=');
        }
        STANDARD.decode(padded).ok()
    })
}

async fn verify_entire_token(env: &Env, token: &str) -> bool {
    let segments: Vec<&str> = token.split('.').collect();
    if segments.len() != 3 {
        return false;
    }
    let Ok(header_bytes) = URL_SAFE_NO_PAD.decode(segments[0]) else { return false };
    let Ok(header) = serde_json::from_slice::<Value>(&header_bytes) else { return false };
    let Ok(claims_bytes) = URL_SAFE_NO_PAD.decode(segments[1]) else { return false };
    let Ok(claims) = serde_json::from_slice::<Value>(&claims_bytes) else { return false };
    let Ok(signature) = URL_SAFE_NO_PAD.decode(segments[2]) else { return false };
    if header["alg"].as_str() != Some("EdDSA") || signature.len() != 64 {
        return false;
    }
    let issuer = claims["iss"].as_str().unwrap_or_default();
    let core = Provider::Entire.endpoint(env);
    if !trusted_issuer(issuer, &core) {
        return false;
    }
    let plugin = variable(env, "_APP_VCS_ENTIRE_PLUGIN").unwrap_or_default();
    let audience = claims["aud"].as_array().cloned().unwrap_or_else(|| vec![claims["aud"].clone()]);
    if plugin.is_empty() || !audience.iter().any(|value| value.as_str() == Some(&plugin)) {
        return false;
    }
    let now = now_ms() / 1000;
    let Some(exp) = claims["exp"].as_i64() else { return false };
    let Some(iat) = claims["iat"].as_i64() else { return false };
    if now >= exp + 300 || exp <= iat || exp.saturating_sub(iat) > 3600 || now < iat - 300 {
        return false;
    }
    if claims["nbf"].as_i64().is_some_and(|nbf| now < nbf - 300) {
        return false;
    }
    let keys = fetch_jwks(&format!("{}/.well-known/jwks.json", issuer.trim_end_matches('/'))).await;
    let signing_input = format!("{}.{}", segments[0], segments[1]);
    for (_, key) in &keys {
        if ed25519_verify(key, signing_input.as_bytes(), &signature).await {
            return true;
        }
    }
    false
}

fn parse_events(provider: Provider, event: &str, payload: &Value) -> Vec<ParsedEvent> {
    match provider {
        Provider::GitHub | Provider::Gitea => parse_github_like(provider, event, payload),
        Provider::GitLab => parse_gitlab(event, payload),
        Provider::Bitbucket => parse_bitbucket(event, payload),
        Provider::Entire => parse_entire(payload),
        Provider::Origin => parse_origin(event, payload),
    }
}

fn parse_github_like(provider: Provider, event: &str, payload: &Value) -> Vec<ParsedEvent> {
    if event == "installation" && payload["action"].as_str() == Some("deleted") {
        return vec![ParsedEvent::InstallationDeleted(
            payload["installation"]["id"].as_i64().map_or_else(String::new, |id| id.to_string()),
        )];
    }
    match event {
        "push" => {
            let repository = &payload["repository"];
            let owner = if provider == Provider::Gitea {
                repository["owner"]["login"]
                    .as_str()
                    .or_else(|| repository["owner"]["username"].as_str())
                    .unwrap_or_default()
            } else {
                repository["owner"]["name"]
                    .as_str()
                    .or_else(|| repository["owner"]["login"].as_str())
                    .unwrap_or_default()
            };
            let reference = payload["ref"].as_str().unwrap_or_default();
            let branch = reference.strip_prefix("refs/heads/").unwrap_or(reference);
            let repository_url = repository["html_url"].as_str().unwrap_or_default();
            let head = &payload["head_commit"];
            let installation_id = payload["installation"]["id"].as_i64().map_or_else(String::new, |id| id.to_string());
            let mut affected = std::collections::BTreeSet::new();
            for commit in payload["commits"].as_array().into_iter().flatten() {
                for key in ["added", "removed", "modified"] {
                    for file in commit[key].as_array().into_iter().flatten() {
                        if let Some(file) = file.as_str() {
                            affected.insert(file.to_owned());
                        }
                    }
                }
            }
            vec![ParsedEvent::Push(WebhookEvent {
                branch_created: payload["created"].as_bool().unwrap_or(false),
                branch_deleted: payload["deleted"].as_bool().unwrap_or(false),
                branch: branch.to_owned(),
                branch_url: if repository_url.is_empty() || branch.is_empty() {
                    String::new()
                } else if provider == Provider::Gitea {
                    format!("{repository_url}/src/branch/{branch}")
                } else {
                    format!("{repository_url}/tree/{branch}")
                },
                repository_id: repository["id"].as_i64().map_or_else(String::new, |id| id.to_string()),
                repository_name: repository["name"].as_str().unwrap_or_default().to_owned(),
                repository_url: repository_url.to_owned(),
                installation_id,
                commit_hash: payload["after"].as_str().unwrap_or_default().to_owned(),
                owner: owner.to_owned(),
                author_url: payload["sender"]["html_url"].as_str().unwrap_or_default().to_owned(),
                head_commit_author_name: head["author"]["name"].as_str().unwrap_or_default().to_owned(),
                head_commit_author_email: head["author"]["email"].as_str().unwrap_or_default().to_owned(),
                head_commit_message: head["message"].as_str().unwrap_or_default().to_owned(),
                head_commit_url: head["url"].as_str().unwrap_or_default().to_owned(),
                external: false,
                pull_request_number: String::new(),
                action: String::new(),
                affected_files: affected.into_iter().collect(),
            })]
        }
        "pull_request" => {
            let repository = &payload["repository"];
            let pull = &payload["pull_request"];
            let branch = pull["head"]["ref"].as_str().unwrap_or_default();
            let repository_url = repository["html_url"].as_str().unwrap_or_default();
            let owner = repository["owner"]["login"]
                .as_str()
                .or_else(|| repository["owner"]["name"].as_str())
                .unwrap_or_default();
            let head_login = pull["head"]["user"]["login"].as_str().unwrap_or_default();
            let base_login = pull["base"]["user"]["login"].as_str().unwrap_or_default();
            let external = if provider == Provider::Gitea {
                let head_repo = pull["head"]["repo"]["full_name"].as_str().unwrap_or_default();
                let base_repo = repository["full_name"].as_str().unwrap_or_default();
                !head_repo.is_empty() && !base_repo.is_empty() && head_repo != base_repo
            } else {
                head_login != base_login
            };
            let commit_hash = pull["head"]["sha"].as_str().unwrap_or_default();
            vec![ParsedEvent::PullRequest(WebhookEvent {
                branch: branch.to_owned(),
                branch_url: if repository_url.is_empty() || branch.is_empty() {
                    String::new()
                } else if provider == Provider::Gitea {
                    format!("{repository_url}/src/branch/{branch}")
                } else {
                    format!("{repository_url}/tree/{branch}")
                },
                repository_id: repository["id"].as_i64().map_or_else(String::new, |id| id.to_string()),
                repository_name: repository["name"].as_str().unwrap_or_default().to_owned(),
                repository_url: repository_url.to_owned(),
                installation_id: payload["installation"]["id"].as_i64().map_or_else(String::new, |id| id.to_string()),
                commit_hash: commit_hash.to_owned(),
                owner: owner.to_owned(),
                author_url: payload["sender"]["html_url"].as_str().unwrap_or_default().to_owned(),
                head_commit_url: if repository_url.is_empty() || commit_hash.is_empty() {
                    String::new()
                } else if provider == Provider::Gitea {
                    format!("{repository_url}/commit/{commit_hash}")
                } else {
                    format!("{repository_url}/commits/{commit_hash}")
                },
                external,
                pull_request_number: payload["number"].as_i64().map_or_else(String::new, |id| id.to_string()),
                action: payload["action"].as_str().unwrap_or_default().to_owned(),
                ..WebhookEvent::default()
            })]
        }
        _ => Vec::new(),
    }
}

fn parse_gitlab(event: &str, payload: &Value) -> Vec<ParsedEvent> {
    let project = &payload["project"];
    let owner = project["namespace"].as_str().unwrap_or_default();
    let repository_url = project["web_url"].as_str().unwrap_or_default();
    match event {
        "Push Hook" => {
            let reference = payload["ref"].as_str().unwrap_or_default();
            let branch = reference.strip_prefix("refs/heads/").unwrap_or(reference);
            let zero = "0000000000000000000000000000000000000000";
            let checkout = payload["checkout_sha"].as_str().unwrap_or_default();
            let latest = payload["commits"]
                .as_array()
                .and_then(|commits| commits.iter().find(|commit| commit["id"].as_str() == Some(checkout)))
                .or_else(|| payload["commits"].as_array().and_then(|commits| commits.last()));
            let mut affected = std::collections::BTreeSet::new();
            for commit in payload["commits"].as_array().into_iter().flatten() {
                for key in ["added", "modified", "removed"] {
                    for file in commit[key].as_array().into_iter().flatten() {
                        if let Some(file) = file.as_str() {
                            affected.insert(file.to_owned());
                        }
                    }
                }
            }
            vec![ParsedEvent::Push(WebhookEvent {
                branch_created: payload["before"].as_str() == Some(zero),
                branch_deleted: payload["after"].as_str() == Some(zero),
                branch: branch.to_owned(),
                branch_url: if repository_url.is_empty() || branch.is_empty() {
                    String::new()
                } else {
                    format!("{repository_url}/-/tree/{branch}")
                },
                repository_id: project["id"].as_i64().map_or_else(String::new, |id| id.to_string()),
                repository_name: project["name"].as_str().unwrap_or_default().to_owned(),
                repository_url: repository_url.to_owned(),
                installation_id: String::new(),
                commit_hash: checkout.to_owned(),
                owner: owner.to_owned(),
                head_commit_author_name: latest
                    .and_then(|commit| commit["author"]["name"].as_str())
                    .unwrap_or_default()
                    .to_owned(),
                head_commit_author_email: latest
                    .and_then(|commit| commit["author"]["email"].as_str())
                    .unwrap_or_default()
                    .to_owned(),
                head_commit_message: latest
                    .and_then(|commit| commit["message"].as_str())
                    .unwrap_or_default()
                    .to_owned(),
                head_commit_url: latest.and_then(|commit| commit["url"].as_str()).unwrap_or_default().to_owned(),
                external: false,
                affected_files: affected.into_iter().collect(),
                ..WebhookEvent::default()
            })]
        }
        "Merge Request Hook" => {
            let attributes = &payload["object_attributes"];
            let branch = attributes["source_branch"].as_str().unwrap_or_default();
            let action = match attributes["action"].as_str().unwrap_or_default() {
                "open" => "opened",
                "reopen" => "reopened",
                "update" => "synchronize",
                "merge" | "close" => "closed",
                other => other,
            };
            let external = attributes["source_project_id"].as_i64() != attributes["target_project_id"].as_i64();
            vec![ParsedEvent::PullRequest(WebhookEvent {
                branch: branch.to_owned(),
                branch_url: if repository_url.is_empty() || branch.is_empty() {
                    String::new()
                } else {
                    format!("{repository_url}/-/tree/{branch}")
                },
                repository_id: project["id"].as_i64().map_or_else(String::new, |id| id.to_string()),
                repository_name: project["name"].as_str().unwrap_or_default().to_owned(),
                repository_url: repository_url.to_owned(),
                commit_hash: attributes["last_commit"]["id"].as_str().unwrap_or_default().to_owned(),
                owner: owner.to_owned(),
                external,
                pull_request_number: attributes["iid"].as_i64().map_or_else(String::new, |id| id.to_string()),
                action: action.to_owned(),
                ..WebhookEvent::default()
            })]
        }
        _ => Vec::new(),
    }
}

fn parse_bitbucket(event: &str, payload: &Value) -> Vec<ParsedEvent> {
    let repository = &payload["repository"];
    let owner = repository["full_name"]
        .as_str()
        .unwrap_or_default()
        .split_once('/')
        .map_or_else(String::new, |(owner, _)| owner.to_owned());
    let repository_url = repository["links"]["html"]["href"].as_str().unwrap_or_default();
    match event {
        "repo:push" => {
            let mut events = Vec::new();
            for change in payload["push"]["changes"].as_array().into_iter().flatten() {
                let kind =
                    change["new"]["type"].as_str().or_else(|| change["old"]["type"].as_str()).unwrap_or("branch");
                if kind != "branch" && kind != "named_branch" {
                    continue;
                }
                let new = &change["new"];
                let old = &change["old"];
                let branch = new["name"].as_str().or_else(|| old["name"].as_str()).unwrap_or_default();
                events.push(ParsedEvent::Push(WebhookEvent {
                    branch_created: change["created"].as_bool().unwrap_or(false),
                    branch_deleted: change["closed"].as_bool().unwrap_or(false),
                    branch: branch.to_owned(),
                    branch_url: if repository_url.is_empty() || branch.is_empty() {
                        String::new()
                    } else {
                        format!("{repository_url}/branch/{branch}")
                    },
                    repository_id: repository["full_name"].as_str().unwrap_or_default().to_owned(),
                    repository_name: repository["name"].as_str().unwrap_or_default().to_owned(),
                    repository_url: repository_url.to_owned(),
                    commit_hash: new["target"]["hash"].as_str().unwrap_or_default().to_owned(),
                    owner: owner.clone(),
                    head_commit_message: new["target"]["message"].as_str().unwrap_or_default().to_owned(),
                    head_commit_url: new["target"]["links"]["html"]["href"].as_str().unwrap_or_default().to_owned(),
                    head_commit_author_name: new["target"]["author"]["user"]["display_name"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    external: false,
                    ..WebhookEvent::default()
                }));
            }
            events
        }
        "pullrequest:created" | "pullrequest:updated" | "pullrequest:fulfilled" | "pullrequest:rejected" => {
            let pull = &payload["pullrequest"];
            let action = match event {
                "pullrequest:created" => "opened",
                "pullrequest:fulfilled" | "pullrequest:rejected" => "closed",
                _ => "synchronize",
            };
            let branch = pull["source"]["branch"]["name"].as_str().unwrap_or_default();
            vec![ParsedEvent::PullRequest(WebhookEvent {
                branch: branch.to_owned(),
                branch_url: if repository_url.is_empty() || branch.is_empty() {
                    String::new()
                } else {
                    format!("{repository_url}/branch/{branch}")
                },
                repository_id: repository["full_name"].as_str().unwrap_or_default().to_owned(),
                repository_name: repository["name"].as_str().unwrap_or_default().to_owned(),
                repository_url: repository_url.to_owned(),
                commit_hash: pull["source"]["commit"]["hash"].as_str().unwrap_or_default().to_owned(),
                owner,
                external: pull["source"]["repository"]["full_name"].as_str()
                    != pull["destination"]["repository"]["full_name"].as_str(),
                pull_request_number: pull["id"].as_i64().map_or_else(String::new, |id| id.to_string()),
                action: action.to_owned(),
                ..WebhookEvent::default()
            })]
        }
        _ => Vec::new(),
    }
}

fn parse_entire(payload: &Value) -> Vec<ParsedEvent> {
    let envelope = &payload["event"];
    let kind = envelope["type"].as_str().unwrap_or_default();
    if !kind.starts_with("ref.") {
        return Vec::new();
    }
    let event = &envelope["payload"];
    let reference = event["ref"].as_str().unwrap_or_default();
    let branch = reference.strip_prefix("refs/heads/").unwrap_or(reference);
    let repository = &event["repository"];
    let path = repository["path"].as_str().unwrap_or_default();
    let (owner, name) = path.split_once('/').unwrap_or(("", path));
    vec![ParsedEvent::Push(WebhookEvent {
        branch_created: kind == "ref.created",
        branch_deleted: kind == "ref.deleted",
        branch: branch.to_owned(),
        repository_id: repository["id"].as_str().unwrap_or_default().to_owned(),
        repository_name: name.to_owned(),
        installation_id: payload["installation_id"].as_str().unwrap_or_default().to_owned(),
        commit_hash: if kind == "ref.deleted" {
            String::new()
        } else {
            event["after"].as_str().unwrap_or_default().to_owned()
        },
        owner: owner.to_owned(),
        external: false,
        ..WebhookEvent::default()
    })]
}

fn parse_origin(event: &str, payload: &Value) -> Vec<ParsedEvent> {
    let envelope = payload["event"].as_object();
    let event_type = envelope.and_then(|envelope| envelope.get("type")).and_then(Value::as_str).unwrap_or(event);
    let event_payload = envelope.and_then(|envelope| envelope.get("payload")).unwrap_or(payload);
    let repository = &event_payload["repository"];
    let owner = repository["owner"]["slug"].as_str().unwrap_or_default();
    let name = repository["name"].as_str().unwrap_or_default();
    let installation_id = payload["installationId"].as_str().unwrap_or_default();
    if event_type == "push" {
        let mut events = Vec::new();
        for update in event_payload["refUpdates"].as_array().into_iter().flatten() {
            let reference = update["ref"].as_str().unwrap_or_default();
            let branch = reference.strip_prefix("refs/heads/").unwrap_or(reference);
            events.push(ParsedEvent::Push(WebhookEvent {
                branch: branch.to_owned(),
                repository_id: repository["id"].as_str().unwrap_or_default().to_owned(),
                repository_name: name.to_owned(),
                installation_id: installation_id.to_owned(),
                commit_hash: update["after"].as_str().unwrap_or_default().to_owned(),
                owner: owner.to_owned(),
                external: false,
                ..WebhookEvent::default()
            }));
        }
        return events;
    }
    Vec::new()
}

async fn fan_out(
    db: &D1Database,
    provider: Provider,
    event_name: &str,
    delivery_id: &str,
    event: &ParsedEvent,
    raw: &Value,
) -> Result<()> {
    match event {
        ParsedEvent::InstallationDeleted(provider_installation_id) => {
            if provider_installation_id.is_empty() {
                return Ok(());
            }
            let installations = db
                .prepare(
                    "SELECT project_id, id FROM platform_vcs_installations
                     WHERE provider=?1 AND provider_installation_id=?2",
                )
                .bind_refs([provider.key(), provider_installation_id].map(D1Type::Text).iter())?
                .all()
                .await?
                .results::<InstallationRef>()?;
            for installation in installations {
                db.prepare("DELETE FROM platform_vcs_installations WHERE project_id=?1 AND id=?2")
                    .bind_refs([installation.project_id.as_str(), installation.id.as_str()].map(D1Type::Text).iter())?
                    .run()
                    .await?;
            }
            Ok(())
        }
        ParsedEvent::Push(payload) | ParsedEvent::PullRequest(payload) => {
            let installations = matching_installations(db, provider, payload).await?;
            if installations.is_empty() {
                worker::console_warn!(
                    "VCS webhook {} for {} repository {} matched no installation",
                    event_name,
                    provider.key(),
                    payload.repository_id
                );
                return Ok(());
            }
            for installation in installations {
                sync_repository_links(db, &installation).await?;
                let event_delivery = if payload.branch.is_empty() {
                    delivery_id.to_owned()
                } else {
                    format!("{delivery_id}:{}", payload.branch)
                };
                insert_job(
                    db,
                    &installation.project_id,
                    provider,
                    "webhook",
                    event_name,
                    &event_delivery,
                    &installation.provider_installation_id,
                    &payload.repository_id,
                    "",
                    "",
                    raw,
                )
                .await?;
                let links = db
                    .prepare(
                        "SELECT resource_type, resource_id FROM platform_vcs_repositories
                         WHERE project_id=?1 AND installation_id=?2 AND provider_repository_id=?3",
                    )
                    .bind_refs(
                        [installation.project_id.as_str(), installation.id.as_str(), payload.repository_id.as_str()]
                            .map(D1Type::Text)
                            .iter(),
                    )?
                    .all()
                    .await?
                    .results::<RepositoryLink>()?;
                for link in links {
                    if link.resource_type != "function" && link.resource_type != "site" {
                        continue;
                    }
                    let job = json!({
                        "provider": provider.key(),
                        "event": event_name,
                        "deliveryId": &event_delivery,
                        "installationId": installation.provider_installation_id,
                        "resourceType": link.resource_type,
                        "resourceId": link.resource_id,
                        "branch": payload.branch,
                        "branchUrl": payload.branch_url,
                        "repositoryId": payload.repository_id,
                        "repositoryName": payload.repository_name,
                        "repositoryUrl": payload.repository_url,
                        "commitHash": payload.commit_hash,
                        "owner": payload.owner,
                        "authorUrl": payload.author_url,
                        "headCommitAuthorName": payload.head_commit_author_name,
                        "headCommitAuthorEmail": payload.head_commit_author_email,
                        "headCommitMessage": payload.head_commit_message,
                        "headCommitUrl": payload.head_commit_url,
                        "affectedFiles": payload.affected_files,
                        "external": payload.external,
                        "pullRequestNumber": payload.pull_request_number,
                        "action": payload.action
                    });
                    insert_job(
                        db,
                        &installation.project_id,
                        provider,
                        "build",
                        event_name,
                        &event_delivery,
                        &installation.provider_installation_id,
                        &payload.repository_id,
                        &link.resource_type,
                        &link.resource_id,
                        &job,
                    )
                    .await?;
                }
            }
            Ok(())
        }
        ParsedEvent::Other => Ok(()),
    }
}

#[derive(Deserialize)]
struct InstallationRef {
    project_id: String,
    id: String,
}

#[derive(Deserialize)]
struct RepositoryLink {
    resource_type: String,
    resource_id: String,
}

async fn matching_installations(
    db: &D1Database,
    provider: Provider,
    event: &WebhookEvent,
) -> Result<Vec<Installation>> {
    let installs = if !event.installation_id.is_empty() {
        db.prepare(format!(
            "SELECT {INSTALLATION_COLUMNS} FROM platform_vcs_installations
             WHERE provider=?1 AND provider_installation_id=?2"
        ))
        .bind_refs([provider.key(), event.installation_id.as_str()].map(D1Type::Text).iter())?
        .all()
        .await?
        .results::<Installation>()?
    } else {
        db.prepare(format!(
            "SELECT DISTINCT {columns} FROM platform_vcs_installations i
             JOIN platform_vcs_repositories r ON (r.project_id,r.installation_id)=(i.project_id,i.id)
             WHERE i.provider=?1 AND r.provider_repository_id=?2",
            columns =
                INSTALLATION_COLUMNS.split(", ").map(|column| format!("i.{column}")).collect::<Vec<_>>().join(", ")
        ))
        .bind_refs([provider.key(), event.repository_id.as_str()].map(D1Type::Text).iter())?
        .all()
        .await?
        .results::<Installation>()?
    };
    if !installs.is_empty() {
        return Ok(installs);
    }
    if event.owner.is_empty() {
        return Ok(Vec::new());
    }
    db.prepare(format!(
        "SELECT {INSTALLATION_COLUMNS} FROM platform_vcs_installations
         WHERE provider=?1 AND lower(organization)=lower(?2)"
    ))
    .bind_refs([provider.key(), event.owner.as_str()].map(D1Type::Text).iter())?
    .all()
    .await?
    .results::<Installation>()
}

async fn sync_repository_links(db: &D1Database, installation: &Installation) -> Result<()> {
    let stamp = stamp()?;
    let _ = db
        .prepare(
            "INSERT OR IGNORE INTO platform_vcs_repositories(project_id,id,installation_id,provider_repository_id,
                resource_type,resource_id,provider_pull_request_ids,strength,created_at,updated_at)
             SELECT r.project_id, 'vcs-' || r.kind || '-' || r.id, ?2, json_extract(r.document,'$.providerRepositoryId'),
                    r.kind, r.id, '[]', 'normal', ?3, ?3
             FROM platform_compute_resources r
             WHERE r.project_id=?1 AND json_extract(r.document,'$.installationId')=?2
               AND coalesce(json_extract(r.document,'$.providerRepositoryId'),'')<>''",
        )
        .bind_refs(
            [installation.project_id.as_str(), installation.id.as_str(), stamp.as_str()].map(D1Type::Text).iter(),
        )?
        .run()
        .await;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn insert_job(
    db: &D1Database,
    project: &str,
    provider: Provider,
    kind: &str,
    event: &str,
    delivery_id: &str,
    installation_id: &str,
    repository_id: &str,
    resource_type: &str,
    resource_id: &str,
    payload: &Value,
) -> Result<()> {
    let stamp = stamp()?;
    let id = identifiers::unique()?;
    let _ = db
        .prepare(
            "INSERT OR IGNORE INTO platform_vcs_jobs(project_id,id,provider,kind,event,delivery_id,installation_id,
                provider_repository_id,resource_type,resource_id,payload,status,attempts,available_at_ms,
                created_at_ms,created_at,updated_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,'pending',0,?12,?12,?13,?13)",
        )
        .bind_refs(
            [
                D1Type::Text(project),
                D1Type::Text(&id),
                D1Type::Text(provider.key()),
                D1Type::Text(kind),
                D1Type::Text(event),
                D1Type::Text(delivery_id),
                D1Type::Text(installation_id),
                D1Type::Text(repository_id),
                D1Type::Text(resource_type),
                D1Type::Text(resource_id),
                D1Type::Text(&payload.to_string()),
                D1Type::Real(now_ms() as f64),
                D1Type::Text(&stamp),
            ]
            .iter(),
        )?
        .run()
        .await;
    Ok(())
}

// ---------------------------------------------------------------------------
// Job consumer and retention
// ---------------------------------------------------------------------------

const VCS_JOB_BATCH: usize = 50;
const VCS_JOB_LEASE_MS: i64 = 120_000;
const VCS_BUILD_TTL_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const VCS_TERMINAL_RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const VCS_PRUNE_BATCH: usize = 500;

/// Consume a bounded batch of VCS jobs and prune expired terminal rows. The
/// scheduler should call this every minute; webhook deliveries also call it as
/// a fallback so a low-traffic deployment still makes progress.
pub(crate) async fn scheduled(env: &Env) -> Result<()> {
    let db = env.d1("PLATFORM")?;
    process_jobs(&db).await?;
    prune_jobs(&db).await
}

#[derive(Deserialize)]
struct ClaimedJob {
    project_id: String,
    id: String,
    kind: String,
    attempts: u32,
    created_at_ms: i64,
}

async fn process_jobs(db: &D1Database) -> Result<()> {
    let now = now_ms();
    let lease = identifiers::random_hex::<16>()?;
    let lease_until = now + VCS_JOB_LEASE_MS;
    let claimed = db
        .prepare(
            "UPDATE platform_vcs_jobs
             SET status='processing', lease=?1, lease_until_ms=?2, attempts=attempts+1, updated_at=?3
             WHERE (project_id,id) IN (
               SELECT project_id,id FROM platform_vcs_jobs
               WHERE (status='pending' AND available_at_ms<=?4)
                  OR (status='processing' AND lease_until_ms<?4)
               ORDER BY available_at_ms, created_at_ms, project_id, id
               LIMIT ?5
             )
             RETURNING project_id,id,kind,attempts,created_at_ms",
        )
        .bind_refs(
            [
                D1Type::Text(&lease),
                D1Type::Real(lease_until as f64),
                D1Type::Text(&stamp()?),
                D1Type::Real(now as f64),
                D1Type::Integer(VCS_JOB_BATCH as i32),
            ]
            .iter(),
        )?
        .all()
        .await?
        .results::<ClaimedJob>()?;
    for job in claimed {
        let (status, error, available, finished) = match job.kind.as_str() {
            "webhook" | "installation" => ("done", "", 0, Some(now)),
            "build" if job.attempts >= 10 || now.saturating_sub(job.created_at_ms) > VCS_BUILD_TTL_MS => {
                worker::console_warn!(
                    "VCS build job {} for project {} expired without a compute consumer",
                    job.id,
                    job.project_id
                );
                ("failed", "No compute consumer is configured for VCS builds.", 0, Some(now))
            }
            "build" => ("pending", "", now + 60_000 * i64::from(job.attempts.max(1)), None),
            _ => ("failed", "Unknown VCS job kind.", 0, Some(now)),
        };
        db.prepare(
            "UPDATE platform_vcs_jobs
             SET status=?3, last_error=?4, available_at_ms=?5, finished_at_ms=?6,
                 lease='', lease_until_ms=0, updated_at=?7
             WHERE project_id=?1 AND id=?2 AND lease=?8",
        )
        .bind_refs(
            [
                D1Type::Text(&job.project_id),
                D1Type::Text(&job.id),
                D1Type::Text(status),
                D1Type::Text(error),
                D1Type::Real(available as f64),
                finished.map_or(D1Type::Null, |value| D1Type::Real(value as f64)),
                D1Type::Text(&stamp()?),
                D1Type::Text(&lease),
            ]
            .iter(),
        )?
        .run()
        .await?;
    }
    Ok(())
}

async fn prune_jobs(db: &D1Database) -> Result<()> {
    let now = now_ms();
    db.batch(vec![
        db.prepare(
            "DELETE FROM platform_vcs_jobs WHERE rowid IN (
               SELECT rowid FROM platform_vcs_jobs
               WHERE status IN ('done','failed') AND finished_at_ms IS NOT NULL AND finished_at_ms < ?1
               ORDER BY finished_at_ms LIMIT ?2
             )",
        )
        .bind_refs(
            [D1Type::Real((now - VCS_TERMINAL_RETENTION_MS) as f64), D1Type::Integer(VCS_PRUNE_BATCH as i32)].iter(),
        )?,
        db.prepare(
            "DELETE FROM platform_vcs_pkce WHERE rowid IN (
               SELECT rowid FROM platform_vcs_pkce WHERE expires_at_ms < ?1 ORDER BY expires_at_ms LIMIT ?2
             )",
        )
        .bind_refs([D1Type::Real(now as f64), D1Type::Integer(VCS_PRUNE_BATCH as i32)].iter())?,
        db.prepare(
            "DELETE FROM platform_vcs_state_locks WHERE rowid IN (
               SELECT rowid FROM platform_vcs_state_locks WHERE expires_at_ms < ?1 ORDER BY expires_at_ms LIMIT ?2
             )",
        )
        .bind_refs([D1Type::Real(now as f64), D1Type::Integer(VCS_PRUNE_BATCH as i32)].iter())?,
    ])
    .await?;
    Ok(())
}
