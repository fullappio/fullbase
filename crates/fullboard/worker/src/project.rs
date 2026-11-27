mod compute;
mod controls;
mod deletions;
pub(crate) mod directory;
pub(crate) mod function_executions;
pub(crate) mod keys;
mod ldap;
mod list_query;
mod metadata;
mod mocks;
mod model;
mod oauth2;
mod platforms;
mod policies;
mod providers;
pub(crate) mod proxy;
pub(crate) mod site_logs;
mod smtp;
mod templates;
mod videos;

pub(crate) use compute::descriptors::runtime_size as compute_runtime_size;
pub(crate) use compute::variables::bindings as compute_variables;
pub(crate) use oauth2::update::configure_mock_native;
pub(crate) use oauth2::{OAuthSnapshot, oauth_provider_ids};
pub(crate) use platforms::allows_origin_scheme;

use serde::Deserialize;
use serde_json::{Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{
    access::{self, Access, Denial, Scope},
    account::iso,
    collections::decode_id,
    http,
    session::{self, SessionUser},
};

const COLUMNS: &str =
    "id,display_name,auth_policy,services,project_metadata,rest_enabled,graphql_enabled,account_enabled,locale_enabled";
pub(crate) const GRANTED_ANY: &str = r#"(EXISTS (
    SELECT 1 FROM platform_project_keys k JOIN json_each(k.scopes) s
      WHERE k.project_id=?1 AND k.secret_digest=json_extract(?2,'$.key') AND s.value IN (SELECT value FROM json_each(?3))
        AND (k.expires_at_ms IS NULL OR k.expires_at_ms>=CAST(unixepoch('subsec')*1000 AS INTEGER))
    ) OR EXISTS (
      SELECT 1 FROM platform_sessions s
      JOIN platform_users u ON (u.project_id,u.id)=(s.project_id,s.user_id)
      JOIN platform_projects console ON console.id=s.project_id
      JOIN platform_projects target ON target.id=?1
      JOIN platform_memberships m ON (m.project_id,m.user_id,m.team_id)=
        (s.project_id,s.user_id,json_extract(target.project_metadata,'$.teamId'))
      JOIN platform_teams team ON (team.project_id,team.id)=(m.project_id,m.team_id)
      JOIN json_each(m.roles) role
      WHERE s.project_id='console' AND target.id<>'console' AND s.user_id=json_extract(?2,'$.user')
        AND s.id=json_extract(?2,'$.session') AND s.secret_digest=json_extract(?2,'$.digest')
        AND s.expires_at_ms>=CAST(unixepoch('subsec')*1000 AS INTEGER) AND
        (console.sessions_invalidated_at_ms IS NULL OR s.created_at_ms>console.sessions_invalidated_at_ms)
        AND u.enabled=1 AND u.password_reset_required=0 AND s.factors>=u.minimum_factors AND m.confirmed=1
        AND (coalesce(json_extract(target.project_metadata,'$.teamInternalId'),'')=''
             OR CAST(json_extract(target.project_metadata,'$.teamInternalId') AS TEXT)=CAST(team.source_sequence AS TEXT))
        AND role.value IN ('owner','admin','developer','project-'||target.id||'-owner',
                           'project-'||target.id||'-admin','project-'||target.id||'-developer')
        AND (
          (json_type(target.project_metadata,'$."$permissions"') IS NULL AND
             role.value IN ('owner','developer','project-'||target.id||'-owner','project-'||target.id||'-developer'))
          OR EXISTS (
            SELECT 1 FROM json_each(target.project_metadata,'$."$permissions"') perm
            WHERE perm.value='read("team:'||m.team_id||'/'||role.value||'")'
          )
        )
    ))"#;
pub(crate) const GRANTED: &str = r#"((EXISTS (
    SELECT 1 FROM platform_project_keys k JOIN json_each(k.scopes) s
      WHERE k.project_id=?1 AND k.secret_digest=json_extract(?2,'$.key') AND s.value IN (SELECT value FROM json_each(?3))
        AND (k.expires_at_ms IS NULL OR k.expires_at_ms>=CAST(unixepoch('subsec')*1000 AS INTEGER))
    ) OR EXISTS (
      SELECT 1 FROM platform_sessions s
      JOIN platform_users u ON (u.project_id,u.id)=(s.project_id,s.user_id)
      JOIN platform_projects console ON console.id=s.project_id
      JOIN platform_projects target ON target.id=?1
      JOIN platform_memberships m ON (m.project_id,m.user_id,m.team_id)=
        (s.project_id,s.user_id,json_extract(target.project_metadata,'$.teamId'))
      JOIN platform_teams team ON (team.project_id,team.id)=(m.project_id,m.team_id)
      JOIN json_each(m.roles) role
      WHERE s.project_id='console' AND target.id<>'console' AND s.user_id=json_extract(?2,'$.user')
        AND s.id=json_extract(?2,'$.session') AND s.secret_digest=json_extract(?2,'$.digest')
        AND s.expires_at_ms>=CAST(unixepoch('subsec')*1000 AS INTEGER) AND
        (console.sessions_invalidated_at_ms IS NULL OR s.created_at_ms>console.sessions_invalidated_at_ms)
        AND u.enabled=1 AND u.password_reset_required=0 AND s.factors>=u.minimum_factors AND m.confirmed=1
        AND (coalesce(json_extract(target.project_metadata,'$.teamInternalId'),'')=''
             OR CAST(json_extract(target.project_metadata,'$.teamInternalId') AS TEXT)=CAST(team.source_sequence AS TEXT))
        AND role.value IN ('owner','admin','developer','project-'||target.id||'-owner',
                           'project-'||target.id||'-admin','project-'||target.id||'-developer')
        AND (
          (json_type(target.project_metadata,'$."$permissions"') IS NULL AND
             role.value IN ('owner','developer','project-'||target.id||'-owner','project-'||target.id||'-developer'))
          OR EXISTS (
            SELECT 1 FROM json_each(target.project_metadata,'$."$permissions"') perm
            WHERE perm.value='read("team:'||m.team_id||'/'||role.value||'")'
          )
        )
    ))) AND NOT EXISTS (
    SELECT 1 FROM platform_projects hidden
    WHERE hidden.id=?1 AND coalesce(json_extract(hidden.project_metadata,'$.status'),'active')='deleting'
)"#;
/// `GRANTED` for a statement that numbers its own parameters: `?1` stays the
/// target project, while the credential proof (`{"key": digest}` or the console
/// session proof), the JSON array of accepted scopes and the request clock in
/// milliseconds are SQL expressions at the caller's positions. A console
/// session still passes only through its confirmed organization membership.
pub(crate) struct GrantedAt {
    pub proof: &'static str,
    pub scopes: &'static str,
    pub now: &'static str,
}

impl std::fmt::Display for GrantedAt {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const CLOCK: &str = "CAST(unixepoch('subsec')*1000 AS INTEGER)";
        let sql = GRANTED
            .replace(CLOCK, "\u{0}now")
            .replace("?2", "\u{0}proof")
            .replace("?3", "\u{0}scopes")
            .replace("\u{0}now", &format!("CAST(({}) AS INTEGER)", self.now))
            .replace("\u{0}proof", self.proof)
            .replace("\u{0}scopes", self.scopes);
        write!(formatter, "({sql})")
    }
}

const PASSKEYS_LIVE: &str = "EXISTS (SELECT 1 FROM platform_passkeys
    WHERE project_id=?1 AND (verified=1 OR created_at_ms>CAST(unixepoch('subsec')*1000 AS INTEGER)-300000))";

pub enum Route<'a> {
    Get(Option<&'a str>),
    DeleteProject(Option<&'a str>),
    ListPolicies,
    GetPolicy(&'a str),
    UpdatePolicy(&'static policies::Policy, Option<&'a str>),
    UpdateControl(controls::Control<'a>, Option<&'a str>),
    GetPreferences,
    OAuth2Read(Option<&'a str>),
    OAuth2Update(&'a str),
    OAuth2Legacy(&'a str),
    Variables(compute::variables::Route<'a>),
    UpdateMetadata(metadata::Field, Option<&'a str>),
    Key(keys::Route<'a>, Option<&'a str>),
    Platform(platforms::Route<'a>, Option<&'a str>),
    MockPhone(mocks::Route<'a>, Option<&'a str>),
    EmailTemplate(templates::Route<'a>, Option<&'a str>),
    Smtp(smtp::Route, Option<&'a str>),
    Ldap(ldap::Route, Option<&'a str>),
    VideoProfile(videos::Route<'a>, Option<&'a str>),
    Proxy(proxy::Route<'a>),
    SiteLogs(site_logs::Route<'a>),
    FunctionExecutions(function_executions::Route<'a>),
    Compute(compute::Route<'a>),
    RuntimeList,
    FrameworkList,
    Revoke(Credentials),
}

pub enum Credentials {
    Sessions,
    Passwords,
}

#[derive(Clone, Deserialize)]
struct Project {
    id: String,
    #[serde(default)]
    display_name: Option<String>,
    // A `select` query keeps only the requested fields in the source row. The
    // list routes rebuild the full project from this struct, so the fields it
    // reads must default instead of failing deserialization; the projection is
    // applied to the final response.
    #[serde(default = "empty_object")]
    auth_policy: String,
    #[serde(default = "empty_object")]
    services: String,
    #[serde(default = "empty_object")]
    project_metadata: String,
    #[serde(default)]
    rest_enabled: u8,
    #[serde(default)]
    graphql_enabled: u8,
    #[serde(default)]
    account_enabled: u8,
    #[serde(default)]
    locale_enabled: u8,
}

fn empty_object() -> String {
    "{}".to_owned()
}

impl<'a> Route<'a> {
    pub fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        match (method, path) {
            (Method::Get, "/v1/project") => return Some(Self::Get(None)),
            (Method::Delete, "/v1/project") => return Some(Self::DeleteProject(None)),
            (Method::Get, "/v1/functions/runtimes") => return Some(Self::RuntimeList),
            (Method::Get, "/v1/sites/frameworks") => return Some(Self::FrameworkList),
            (Method::Get, "/v1/project/policies") => return Some(Self::ListPolicies),
            (Method::Get, "/v1/project/prefs") => return Some(Self::GetPreferences),
            (Method::Get, "/v1/project/oauth2") => return Some(Self::OAuth2Read(None)),
            (Method::Put, "/v1/project/prefs") => {
                return Some(Self::UpdateMetadata(metadata::Field::Preferences, None));
            }
            (Method::Put, "/v1/project/labels") => return Some(Self::UpdateMetadata(metadata::Field::Labels, None)),
            (Method::Delete, "/v1/project/sessions") => return Some(Self::Revoke(Credentials::Sessions)),
            (Method::Delete, "/v1/project/passwords") => return Some(Self::Revoke(Credentials::Passwords)),
            _ => (),
        }
        if let Some(route) = path.strip_prefix("/v1/project/").and_then(|path| mocks::Route::lookup(method, path)) {
            return Some(Self::MockPhone(route, None));
        }
        if let Some(route) = path.strip_prefix("/v1/project/").and_then(|path| templates::Route::lookup(method, path)) {
            return Some(Self::EmailTemplate(route, None));
        }
        if let Some(route) = path.strip_prefix("/v1/project/").and_then(|path| smtp::Route::lookup(method, path)) {
            return Some(Self::Smtp(route, None));
        }
        if let Some(route) = path.strip_prefix("/v1/project/").and_then(|path| ldap::Route::lookup(method, path)) {
            return Some(Self::Ldap(route, None));
        }
        if let Some(route) = path.strip_prefix("/v1/project/").and_then(|path| videos::Route::lookup(method, path)) {
            return Some(Self::VideoProfile(route, None));
        }
        if let Some(id) = path.strip_prefix("/v1/project/oauth2/").filter(|id| !id.is_empty() && !id.contains('/')) {
            match method {
                Method::Get => return Some(Self::OAuth2Read(Some(id))),
                Method::Patch if oauth2::has_provider(id) => return Some(Self::OAuth2Update(id)),
                _ => (),
            }
        }
        if let Some(route) =
            path.strip_prefix("/v1/project/").and_then(|path| compute::variables::Route::lookup(method, path))
        {
            return Some(Self::Variables(route));
        }
        if let Some(route) = proxy::Route::lookup(method, path) {
            return Some(Self::Proxy(route));
        }
        if let Some(route) = site_logs::Route::lookup(method, path) {
            return Some(Self::SiteLogs(route));
        }
        if let Some(route) = function_executions::Route::lookup(method, path) {
            return Some(Self::FunctionExecutions(route));
        }
        if let Some(route) = compute::Route::lookup(method, path) {
            return Some(Self::Compute(route));
        }
        if let Some(tail) =
            path.strip_prefix("/v1/project/policies/").filter(|tail| !tail.is_empty() && !tail.contains('/'))
        {
            return match method {
                Method::Get => Some(Self::GetPolicy(tail)),
                Method::Patch => policies::get(tail)
                    .or_else(|| policies::http_alias(path))
                    .map(|policy| Self::UpdatePolicy(policy, None)),
                _ => None,
            };
        }
        if *method == Method::Patch
            && let Some(policy) = policies::http_alias(path)
        {
            return Some(Self::UpdatePolicy(policy, None));
        }
        if *method == Method::Patch
            && let Some(control) = controls::Control::current(path)
        {
            return Some(Self::UpdateControl(control, None));
        }
        if let Some(route) = path.strip_prefix("/v1/project/").and_then(|path| keys::Route::lookup(method, path, false))
        {
            return Some(Self::Key(route, None));
        }
        if let Some(route) =
            path.strip_prefix("/v1/project/").and_then(|path| platforms::Route::lookup(method, path, false))
        {
            return Some(Self::Platform(route, None));
        }
        let tail = path.strip_prefix("/v1/projects/")?;
        match (method, tail.split_once('/')) {
            (Method::Get, None) if !tail.is_empty() => Some(Self::Get(Some(tail))),
            (Method::Delete, None) if !tail.is_empty() => Some(Self::DeleteProject(Some(tail))),
            (Method::Put, Some((project, "labels"))) if !project.is_empty() => {
                Some(Self::UpdateMetadata(metadata::Field::Labels, Some(project)))
            }
            (Method::Patch, Some((project, "oauth2"))) if !project.is_empty() => Some(Self::OAuth2Legacy(project)),
            (_, Some((project, action))) if !project.is_empty() => {
                // Policies and controls own their legacy `PATCH /v1/projects/:id`
                // aliases, but every other family keeps its alias on the same
                // method as its primary route.
                if *method == Method::Patch {
                    if let Some(policy) = action.strip_prefix("auth/").and_then(policies::legacy) {
                        return Some(Self::UpdatePolicy(policy, Some(project)));
                    }
                    if let Some(control) = controls::Control::legacy(action) {
                        return Some(Self::UpdateControl(control, Some(project)));
                    }
                }
                if let Some(route) = templates::Route::lookup(method, action) {
                    return Some(Self::EmailTemplate(route, Some(project)));
                }
                if let Some(route) = smtp::Route::lookup(method, action) {
                    return Some(Self::Smtp(route, Some(project)));
                }
                if let Some(route) = ldap::Route::lookup(method, action) {
                    return Some(Self::Ldap(route, Some(project)));
                }
                if let Some(route) = videos::Route::lookup(method, action) {
                    return Some(Self::VideoProfile(route, Some(project)));
                }
                keys::Route::lookup(method, action, true).map(|key| Self::Key(key, Some(project))).or_else(|| {
                    platforms::Route::lookup(method, action, true).map(|route| Self::Platform(route, Some(project)))
                })
            }
            _ => None,
        }
    }

    pub async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        // `/v1/jobs/event` is a `public` route in the reference: the jobs
        // service authenticates with `x-signature-256` and `_APP_JOBS_SECRET`,
        // never with a project key. The grant below admits only a key digest
        // (or a console admin), so this route owns the request first; the
        // signed event names its own project and the inbox verifies it.
        if matches!(self, Self::Compute(compute::Route::JobEvent)) {
            return match crate::jobs::respond(request, env).await {
                Ok(response) => Ok(response),
                Err(error) => {
                    worker::console_error!("jobs event failed: {error}");
                    Err(error)
                }
            };
        }
        let (scope, target) = match self {
            Self::Get(target) => (Scope::ProjectRead, target),
            Self::DeleteProject(target) => (Scope::ProjectWrite, target),
            Self::GetPreferences => (Scope::ProjectRead, None),
            Self::OAuth2Read(_) => (Scope::ProjectOAuth2Read, None),
            Self::OAuth2Update(_) => (Scope::ProjectOAuth2Write, None),
            Self::OAuth2Legacy(id) => (Scope::ProjectsWrite, Some(id)),
            Self::Variables(action) => (action.project_scope(), None),
            Self::ListPolicies | Self::GetPolicy(_) => (Scope::PoliciesRead, None),
            Self::UpdatePolicy(_, target) => (Scope::PoliciesWrite, target),
            Self::UpdateControl(_, target) => (Scope::ProjectWrite, target),
            Self::UpdateMetadata(_, target) => (Scope::ProjectWrite, target),
            Self::Key(action, target) => (action.scope(), target),
            Self::Platform(action, target) => (action.scope(), target),
            Self::MockPhone(action, target) => (action.scope(), target),
            Self::EmailTemplate(action, target) => (action.scope(), target),
            Self::Smtp(_, target) => (Scope::ProjectWrite, target),
            Self::Ldap(action, target) => (action.scope(), target),
            Self::VideoProfile(action, target) => (action.scope(), target),
            Self::Proxy(action) => (action.scope(), None),
            Self::SiteLogs(ref action) => (action.scope(), None),
            Self::FunctionExecutions(ref action) => (action.scope(), None),
            Self::Compute(action) => (action.scope(), None),
            Self::RuntimeList | Self::FrameworkList => (Scope::Public, None),
            Self::Revoke(_) => (Scope::UsersWrite, None),
        };
        let target = match target {
            Some(id) => {
                let Some(id) = decode_id(id) else {
                    return Denial::ProjectNotFound.response();
                };
                id.into_owned()
            }
            None => access::request_project(request)?,
        };
        let db = env.d1("PLATFORM")?;
        if let Self::MockPhone(action, _) = &self {
            return action.respond(request, env, &db, &target).await;
        }
        if let Self::EmailTemplate(action, _) = &self {
            return action.respond(request, env, &db, &target).await;
        }
        if let Self::Ldap(action, _) = &self {
            return action.respond(request, env, &db, &target, model::Format::read(request, env)?).await;
        }
        if let Self::VideoProfile(action, _) = &self {
            return action.respond(request, env, &db, &target).await;
        }
        if matches!(self, Self::OAuth2Legacy(_)) && access::request_project(request)? != "console" {
            return http::error(401, "general_access_forbidden", "Access to this API is forbidden.");
        }
        let admin = access::admin_mode(request, &target)?;
        if let Self::FunctionExecutions(action) = self
            && !admin
        {
            return action.respond_project(request, env, &db, &target).await;
        }
        if matches!(self, Self::RuntimeList | Self::FrameworkList) && !admin {
            return match access::require_project(request, env, Scope::Public, &target).await? {
                Access::Denied(denial) => denial.response(),
                Access::Granted { .. } => match self {
                    Self::FrameworkList => compute::descriptors::frameworks(request, env),
                    _ => crate::runtimes::list(request, env),
                },
            };
        }
        let (proof, actor) = if admin {
            match console_proof(request, &db).await? {
                Ok(proof) => proof,
                Err(denial) => return denial.response(),
            }
        } else {
            match access::require_project(request, env, scope, &target).await? {
                Access::Granted { key_digest: Some(key), .. } => (json!({"key": key}).to_string(), String::new()),
                Access::Denied(Denial::Scope { .. } | Denial::ScopeActor { .. })
                    if matches!(self, Self::Compute(compute::Route::Download(..))) =>
                {
                    return Denial::Unauthorized.response();
                }
                Access::Denied(denial) => return denial.response(),
                Access::Granted { .. } => return Denial::Unauthorized.response(),
            }
        };
        let has_jwt = request.headers().get("x-appwrite-jwt")?.is_some_and(|jwt| !jwt.is_empty());
        let grant =
            Grant { project: &target, proof: &proof, actor: &actor, scope, has_jwt, names: None, trusted: false };
        let format = model::Format::read(request, env)?;

        match self {
            Self::Revoke(credentials) => credentials.revoke(&db, &grant).await,
            Self::DeleteProject(_) => delete_project(&db, &grant).await,
            Self::UpdatePolicy(policy, _) => update_policy(request, env, &db, &grant, policy, format).await,
            Self::UpdateControl(control, _) => control.update(request, env, &db, &grant, format).await,
            Self::UpdateMetadata(field, _) => field.update(request, env, &db, &grant, format).await,
            Self::Key(action, _) => action.respond(request, env, &db, &grant, format).await,
            Self::Platform(action, _) => action.respond(request, &db, &grant, format).await,
            Self::Proxy(action) => action.respond(request, env, &db, &grant).await,
            Self::SiteLogs(action) => action.respond(request, &db, &grant).await,
            Self::FunctionExecutions(action) => action.respond_admin(request, env, &db, &grant).await,
            Self::Compute(action) => action.respond(request, env, &db, &grant).await,
            Self::Variables(action) => action.respond_project(request, env, &db, &grant).await,
            Self::OAuth2Read(id) => oauth2::read(request, env, &db, &grant, id, format).await,
            Self::OAuth2Update(id) => oauth2::update::respond(request, env, &db, &grant, id, format).await,
            Self::OAuth2Legacy(_) => oauth2::update::legacy(request, env, &db, &grant, format).await,
            Self::Smtp(action, _) => action.respond(request, env, &db, &grant, format).await,
            action => {
                let Some(project) = grant.read(&db).await? else {
                    return grant.denied(&db).await;
                };
                let auth = serde_json::from_str(&project.auth_policy)?;
                match action {
                    Self::Get(_) => project.response(env, &db, &grant, &auth, format).await,
                    Self::GetPreferences => private_json(&project.preferences()?),
                    Self::RuntimeList | Self::FrameworkList => {
                        let service = if matches!(action, Self::RuntimeList) { "functions" } else { "sites" };
                        if project.rest_enabled == 0 {
                            return Denial::ApiDisabled.response();
                        }
                        if serde_json::from_str::<Value>(&project.services)?[service] == false {
                            return Denial::ServiceDisabled.response();
                        }
                        match action {
                            Self::FrameworkList => compute::descriptors::frameworks(request, env),
                            _ => crate::runtimes::list(request, env),
                        }
                    }
                    Self::ListPolicies => policies::list(request, &db, &project, &auth).await,
                    Self::GetPolicy(id) => {
                        let Some(policy) = decode_id(id).as_deref().and_then(policies::get) else {
                            return policies::invalid_policy();
                        };
                        let registered = if policy.id == "passkey" {
                            platforms::documents(&db, &project.id).await?
                        } else {
                            Vec::new()
                        };
                        private_json(&policy.view(&auth, &registered))
                    }
                    _ => unreachable!("writes are handled before reading the project"),
                }
            }
        }
    }
}

/// Resolves the console session behind an admin-mode or console request.
pub(crate) async fn console_session(
    request: &Request,
    db: &D1Database,
) -> Result<std::result::Result<SessionUser, Denial>> {
    let headers = request.headers();
    for header in [
        "X-Appwrite-Key",
        "X-Appwrite-JWT",
        "Authorization",
        "X-Appwrite-Impersonate-User-Id",
        "X-Appwrite-Impersonate-User-Email",
        "X-Appwrite-Impersonate-User-Phone",
    ] {
        if headers.get(header)?.is_some_and(|value| !value.is_empty()) {
            return Ok(Err(Denial::UnsupportedCredentials));
        }
    }
    let Some(user) = session::resolve(request, db, "console").await? else {
        return Ok(Err(Denial::Unauthorized));
    };
    if user.enabled == 0 {
        return Ok(Err(Denial::Blocked));
    }
    if user.password_reset_required != 0 {
        return Ok(Err(Denial::PasswordResetRequired));
    }
    if user.factors < u32::from(user.minimum_factors) {
        return Ok(Err(Denial::MoreFactorsRequired));
    }
    Ok(Ok(user))
}

/// The credential proof `GRANTED` re-checks for a caller `access::require`
/// already granted: `{"key": digest}` for a project key, the console session
/// proof in admin mode, `None` for any other caller.
pub(crate) fn granted_proof(
    request: &Request,
    project: &str,
    session: Option<&SessionUser>,
    key_digest: Option<&str>,
) -> Result<Option<String>> {
    if let Some(digest) = key_digest {
        return Ok(Some(json!({"key": digest}).to_string()));
    }
    match session {
        Some(user) if user.project_id == "console" && access::admin_mode(request, project)? => {
            Ok(Some(json!({"user": user.user_id, "session": user.session_id, "digest": user.digest}).to_string()))
        }
        _ => Ok(None),
    }
}

pub(crate) async fn console_proof(
    request: &Request,
    db: &D1Database,
) -> Result<std::result::Result<(String, String), Denial>> {
    let user = match console_session(request, db).await? {
        Ok(user) => user,
        Err(denial) => return Ok(Err(denial)),
    };
    let proof = json!({"user": user.user_id, "session": user.session_id, "digest": user.digest}).to_string();
    Ok(Ok((proof, user.user_id)))
}

/// Authorizes a project route whose scope is not a first-class [`Scope`]: console
/// admin mode, or a standard project key holding one of `names`. Sessions other
/// than the console cannot hold these scopes, exactly like the reference.
pub(crate) async fn authorize_named(
    request: &Request,
    env: &Env,
    db: &D1Database,
    target: &str,
    names: &'static [&'static str],
) -> Result<std::result::Result<(String, String), Response>> {
    if access::admin_mode(request, target)? {
        return Ok(match console_proof(request, db).await? {
            Ok(proof) => Ok(proof),
            Err(denial) => Err(denial.response()?),
        });
    }
    match access::require_project(request, env, Scope::Public, target).await? {
        Access::Granted { key_digest: Some(digest), .. } => {
            let scopes = access::key_scopes(db, target, &digest).await?.unwrap_or_default();
            if names.iter().any(|name| scopes.iter().any(|scope| scope == name)) {
                Ok(Ok((json!({"key": digest}).to_string(), String::new())))
            } else {
                Ok(Err(Denial::Scope { names, role: "applications" }.response()?))
            }
        }
        Access::Denied(denial) => Ok(Err(denial.response()?)),
        Access::Granted { .. } => Ok(Err(Denial::Unauthorized.response()?)),
    }
}

async fn delete_project(db: &D1Database, grant: &Grant<'_>) -> Result<Response> {
    let names = grant.scopes()?;
    let enqueued = match deletions::enqueue(db, grant.project, grant.actor, grant.proof, &names).await {
        Ok(enqueued) => enqueued,
        Err(error) => {
            worker::console_error!("project deletion enqueue failed: {error}");
            return Err(error);
        }
    };
    match enqueued {
        deletions::Enqueued::New | deletions::Enqueued::Pending => {
            if let Err(error) = deletions::advance(db, grant.project, 1).await {
                worker::console_error!("project deletion advance failed: {error}");
                return Err(error);
            }
            Ok(Response::empty()?.with_status(204))
        }
        deletions::Enqueued::Missing => grant.denied(db).await,
    }
}

struct Grant<'a> {
    project: &'a str,
    proof: &'a str,
    actor: &'a str,
    scope: Scope,
    has_jwt: bool,
    names: Option<&'static [&'static str]>,
    /// Set only after organization-level authorization established that the
    /// caller owns this project; skips the per-project credential predicate.
    trusted: bool,
}

impl Grant<'_> {
    fn scopes(&self) -> Result<String> {
        Ok(serde_json::to_string(self.names.unwrap_or_else(|| self.scope.names()))?)
    }

    /// The caller's own scopes, as the reference response filters read them
    /// from `$request->getScopes()`: a project key's scopes, or the role
    /// scopes of `app/config/roles.php` for a console member. Every console
    /// role a project grant accepts (`admin`, `developer`, `owner`) holds the
    /// `$admins` set, which includes `keys.write`, the one name the project
    /// model reads. An organization key keeps its secrets hidden here, like
    /// the project directory does.
    async fn caller_scopes(&self, db: &D1Database) -> Result<Vec<String>> {
        let proof: Value = serde_json::from_str(self.proof)?;
        if let Some(digest) = proof["key"].as_str() {
            return Ok(access::key_scopes(db, self.project, digest).await?.unwrap_or_default());
        }
        if self.trusted || self.actor.is_empty() || proof["user"].as_str() != Some(self.actor) {
            return Ok(Vec::new());
        }
        Ok(vec!["keys.write".to_owned()])
    }

    async fn read(&self, db: &D1Database) -> Result<Option<Project>> {
        if self.trusted {
            return db
                .prepare(format!(
                    "SELECT {COLUMNS} FROM platform_projects
                     WHERE id=?1 AND coalesce(json_extract(project_metadata,'$.status'),'active')<>'deleting'"
                ))
                .bind_refs([&D1Type::Text(self.project)])?
                .first(None)
                .await;
        }
        let scopes = self.scopes()?;
        db.prepare(format!("SELECT {COLUMNS} FROM platform_projects WHERE id=?1 AND {GRANTED}"))
            .bind_refs([self.project, self.proof, &scopes].map(D1Type::Text).iter())?
            .first(None)
            .await
    }

    async fn denied(&self, db: &D1Database) -> Result<Response> {
        let exists = db
            .prepare("SELECT 1 AS present FROM platform_projects WHERE id=?1")
            .bind_refs([&D1Type::Text(self.project)])?
            .first::<u8>(Some("present"))
            .await?
            .is_some();
        if !exists {
            return Denial::ProjectNotFound.response();
        }
        if !self.actor.is_empty()
            && db
                .prepare(
                    "SELECT 1 AS member FROM platform_projects p JOIN platform_memberships m
                   ON (m.project_id,m.team_id)=('console',json_extract(p.project_metadata,'$.teamId'))
                 WHERE p.id=?1 AND m.user_id=?2 AND m.confirmed=1 AND json_array_length(m.roles)>0",
                )
                .bind_refs([self.project, self.actor].map(D1Type::Text).iter())?
                .first::<u8>(Some("member"))
                .await?
                .is_some()
        {
            return Denial::ProjectNotFound.response();
        }
        Denial::Unauthorized.response()
    }

    /// The reference's `project` group resolves its project with authorization
    /// skipped and then checks the caller's scope: an existing project the
    /// caller cannot manage is 401. Only the `/v1/projects/:projectId` document
    /// read filters on the grant, so it keeps `denied`'s 404 when the directory
    /// hides the project.
    async fn scope_denied(&self, db: &D1Database) -> Result<Response> {
        let present = db
            .prepare(
                "SELECT 1 AS present FROM platform_projects
                 WHERE id=?1 AND coalesce(json_extract(project_metadata,'$.status'),'active')<>'deleting'",
            )
            .bind_refs([&D1Type::Text(self.project)])?
            .first::<u8>(Some("present"))
            .await?
            .is_some();
        if present {
            return Denial::Scope { names: self.names.unwrap_or(self.scope.names()), role: "users" }.response();
        }
        Denial::ProjectNotFound.response()
    }
}

async fn update_policy(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant<'_>,
    policy: &policies::Policy,
    format: model::Format,
) -> Result<Response> {
    let changes = match policy.changes(request).await? {
        Ok(changes) => changes,
        Err(response) => return Ok(response),
    };
    let scopes = grant.scopes()?;
    for _ in 0..4 {
        let Some(project) = grant.read(db).await? else {
            return grant.denied(db).await;
        };
        let mut auth: Value = serde_json::from_str(&project.auth_policy)?;
        let previous_rp = auth["passkeyRpId"].as_str().unwrap_or_default().to_owned();
        policy.apply(&mut auth, &changes);
        let moving_rp = policy.id == "passkey" && !previous_rp.is_empty() && auth["passkeyRpId"] != previous_rp;
        let encoded = auth.to_string();
        if encoded.chars().count() > 16_384 {
            return http::error(
                400,
                "general_argument_invalid",
                "Invalid document structure: Attribute \"auths\" has invalid type. Value must be a valid string and no longer than 16384 chars",
            );
        }
        let stamp = iso(Date::now().as_millis() as i64)?;
        let args = [grant.project, grant.proof, &scopes, &project.auth_policy, &encoded, &stamp].map(D1Type::Text);
        let update = db.prepare(format!(
            r#"UPDATE platform_projects SET auth_policy=?5,project_metadata=json_set(project_metadata,'$."$updatedAt"',?6)
               WHERE id=?1 AND {GRANTED} AND auth_policy=?4 AND (?7=0 OR NOT ({PASSKEYS_LIVE}))
               RETURNING {COLUMNS}"#
        )).bind_refs(args.iter().chain([&D1Type::Integer(i32::from(moving_rp))]))?;
        let mut model = if policy.id == "password-strength" { policy.view(&auth, &[]) } else { project.view(&auth)? };
        if policy.id != "password-strength" {
            model["$updatedAt"] = json!(stamp);
        }
        let payload = model.to_string();
        let event = format!("projects.{}.policies.{}.update", grant.project, policy.id);
        let outbox = db
            .prepare(
                "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT ?1,?5,?2,?2,'project/'||?1,?3,?4 WHERE changes()=1",
            )
            .bind_refs([grant.project, &event, &payload, &stamp, grant.actor].map(D1Type::Text).iter())?;
        let result = db.batch(vec![update, outbox]).await?;
        let row = result.first().ok_or_else(|| worker::Error::RustError("missing policy mutation result".into()))?;
        if let Some(project) = row.results::<Project>()?.into_iter().next() {
            return if policy.id == "password-strength" {
                private_json(&model)
            } else {
                project.response(env, db, grant, &auth, format).await
            };
        }
        if moving_rp
            && db
                .prepare(format!("SELECT 1 AS blocked WHERE {PASSKEYS_LIVE} AND {GRANTED}"))
                .bind_refs(args[..3].iter())?
                .first::<u8>(Some("blocked"))
                .await?
                .is_some()
        {
            return http::error(
                400,
                "general_argument_invalid",
                "The relying party ID cannot change while users have passkeys registered or being registered.",
            );
        }
    }
    http::error(409, "general_conflict", "The project settings changed concurrently. Retry the request.")
}

impl Credentials {
    async fn revoke(self, db: &D1Database, grant: &Grant<'_>) -> Result<Response> {
        let now = Date::now().as_millis() as i64;
        let stamp = iso(now)?;
        let scopes = grant.scopes()?;
        let (name, modify) = match self {
            Self::Sessions => ("sessions", "sessions_invalidated_at_ms=max(coalesce(sessions_invalidated_at_ms,0),?5)"),
            Self::Passwords => ("passwords",
                "auth_policy=CASE WHEN coalesce(unixepoch(json_extract(auth_policy,'$.passwordsInvalidatedAt'),'subsec')*1000,0)<=?5
                 THEN json_set(auth_policy,'$.passwordsInvalidatedAt',?4) ELSE auth_policy END"),
        };
        let update = db
            .prepare(format!(
                r#"UPDATE platform_projects SET {modify},project_metadata=json_set(project_metadata,'$."$updatedAt"',?4)
               WHERE id=?1 AND {GRANTED} RETURNING id"#
            ))
            .bind_refs([
                &D1Type::Text(grant.project),
                &D1Type::Text(grant.proof),
                &D1Type::Text(&scopes),
                &D1Type::Text(&stamp),
                &D1Type::Real(now as f64),
            ])?;
        let event = format!("projects.{}.{name}.delete", grant.project);
        let audit = format!("project.{name}.delete");
        let outbox = db
            .prepare(
                "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT ?1,?5,?2,?3,'project/'||?1,json_object('$id',?1),?4 WHERE changes()=1",
            )
            .bind_refs([grant.project, &event, &audit, &stamp, grant.actor].map(D1Type::Text).iter())?;
        let results = db.batch(vec![update, outbox]).await?;
        if results
            .first()
            .ok_or_else(|| worker::Error::RustError("missing revocation result".into()))?
            .results::<Value>()?
            .is_empty()
        {
            return grant.denied(db).await;
        }
        Ok(Response::empty()?.with_status(204))
    }
}

pub async fn prune_sessions(env: &Env) -> Result<()> {
    let db = env.d1("PLATFORM")?;
    db.prepare(
        "DELETE FROM platform_sessions WHERE rowid IN (
         SELECT s.rowid FROM platform_projects p JOIN platform_sessions s
           ON s.project_id=p.id AND s.created_at_ms<=p.sessions_invalidated_at_ms
         WHERE p.sessions_invalidated_at_ms IS NOT NULL ORDER BY p.id,s.created_at_ms LIMIT 500)",
    )
    .run()
    .await?;
    deletions::advance_pending(&db, 4, 4).await?;
    directory::transfers::seal_legacy(env, &db, 100).await?;
    Ok(())
}

pub fn event_project(request: &Request) -> Result<String> {
    request_target(request)
}

pub(crate) fn request_target(request: &Request) -> Result<String> {
    // Every `/v1/projects/:projectId/...` alias is project-scoped, including
    // modules outside this one (for example the webhook alias). The path wins
    // over the project header, matching the reference's deprecated-alias rule.
    if let Some(tail) = request.path().strip_prefix("/v1/projects/") {
        let id = tail.split('/').next().unwrap_or_default();
        if !id.is_empty() {
            return Ok(decode_id(id).map(|id| id.into_owned()).unwrap_or_default());
        }
    }
    match Route::lookup(&request.method(), &request.path()) {
        Some(
            Route::Get(Some(target))
            | Route::DeleteProject(Some(target))
            | Route::UpdatePolicy(_, Some(target))
            | Route::UpdateControl(_, Some(target))
            | Route::UpdateMetadata(_, Some(target))
            | Route::Key(_, Some(target))
            | Route::Platform(_, Some(target))
            | Route::EmailTemplate(_, Some(target))
            | Route::Smtp(_, Some(target))
            | Route::Ldap(_, Some(target))
            | Route::VideoProfile(_, Some(target)),
        ) => Ok(decode_id(target).map(|target| target.into_owned()).unwrap_or_default()),
        _ => access::request_project(request),
    }
}

pub(crate) struct PasskeyConfiguration {
    pub policy: String,
    pub metadata: String,
    pub enabled: bool,
    pub rp: String,
    pub name: String,
    pub origins: Vec<String>,
}

pub(crate) async fn passkey_configuration(
    db: &D1Database,
    project: &str,
    localhost: bool,
) -> Result<Option<PasskeyConfiguration>> {
    let project_query = db
        .prepare(format!("SELECT {COLUMNS} FROM platform_projects WHERE id=?1"))
        .bind_refs([&D1Type::Text(project)])?;
    let reads = db.batch(vec![project_query, platforms::snapshot(db, project)?]).await?;
    let [project_rows, platform_rows] = reads.as_slice() else {
        return Err(worker::Error::RustError("invalid passkey configuration result count".into()));
    };
    let Some(row) = project_rows.results::<Project>()?.into_iter().next() else {
        return Ok(None);
    };
    let auth: Value = serde_json::from_str(&row.auth_policy)?;
    let enabled = auth["passkey"].as_bool().unwrap_or(false);
    let mut rp = auth["passkeyRpId"].as_str().unwrap_or_default().to_owned();
    let mut origins = model::passkey_origins(&auth, &platforms::decode_documents(platform_rows)?);
    if auth["passkeyOrigins"].as_array().is_none_or(|origins| origins.is_empty()) {
        if localhost && origins.iter().any(|origin| origin == "http://localhost") {
            rp = "localhost".to_owned();
        }
        origins.retain(|origin| {
            matches!(origin.as_str(), "http://localhost" | "https://localhost") == (rp == "localhost")
        });
    }
    Ok(Some(PasskeyConfiguration {
        policy: row.auth_policy,
        metadata: row.project_metadata,
        rp,
        name: row.display_name.unwrap_or_default(),
        enabled,
        origins,
    }))
}

fn private_json(data: &Value) -> Result<Response> {
    let mut response = http::json_response(data)?;
    response.headers_mut().set("Cache-Control", "private, no-store")?;
    Ok(response)
}
