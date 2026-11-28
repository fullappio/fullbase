use serde::Deserialize;
use sha2::{Digest, Sha256};
use worker::{
    Date, Env, Headers, Request, Result,
    d1::{D1Database, D1Type},
};

use crate::{
    account::abuse::{RateLimit, Reservation},
    http,
    jwt::Keys,
    session::{self, SessionUser},
};

/// The longest life the platform ever mints into a JWT, in seconds.
const JWT_MAX_AGE: u64 = 3600;
/// A token dated slightly ahead of this instance is not forged, just early.
const JWT_CLOCK_SKEW: u64 = 60;
/// A key without an expiry satisfies `ACTIVE_ACCOUNT` with a deadline that never arrives.
const NO_EXPIRY_MS: u64 = 253_402_300_799_000;

#[derive(Clone, Copy)]
pub enum Scope {
    Public,
    Graphql,
    LocaleRead,
    HealthRead,
    Account,
    AccountMfa,
    SessionsWrite,
    ProjectRead,
    ProjectWrite,
    ProjectsRead,
    ProjectsWrite,
    ProjectOAuth2Read,
    ProjectOAuth2Write,
    KeysRead,
    KeysWrite,
    PlatformsRead,
    PlatformsWrite,
    RulesRead,
    RulesWrite,
    FunctionsRead,
    FunctionsWrite,
    SitesRead,
    SitesWrite,
    SiteLogsRead,
    SiteLogsWrite,
    ExecutionsRead,
    ExecutionsWrite,
    PoliciesRead,
    PoliciesWrite,
    UsersRead,
    UserDiscovery,
    UsersWrite,
    TeamsRead,
    TeamsWrite,
    MessagesRead,
    MessagesWrite,
    ProvidersRead,
    ProvidersWrite,
    TopicsRead,
    TopicsWrite,
    SubscribersRead,
    SubscribersWrite,
    TargetsWrite,
    PresencesRead,
    PresencesWrite,
    UserSessionsRead,
    UserSessionsWrite,
    DatabasesRead,
    DatabasesWrite,
    DocumentsDbRead,
    DocumentsDbWrite,
    DocumentsDbCollectionsRead,
    DocumentsDbCollectionsWrite,
    DocumentsDbIndexesRead,
    /// `documentsdb.indexes.write`: create, update and delete document
    /// database collection indexes.
    DocumentsDbIndexesWrite,
    DocumentsDbDocumentsRead,
    DocumentsDbDocumentsWrite,
    VectorsDbRead,
    VectorsDbWrite,
    VectorsDbCollectionsRead,
    VectorsDbCollectionsWrite,
    VectorsDbIndexesRead,
    /// `vectorsdb.indexes.write`: create, update and delete vector database
    /// collection indexes.
    VectorsDbIndexesWrite,
    VectorsDbDocumentsRead,
    VectorsDbDocumentsWrite,
    CollectionsRead,
    CollectionsWrite,
    TablesRead,
    TablesWrite,
    ColumnsRead,
    ColumnsWrite,
    IndexesRead,
    IndexesWrite,
    DocumentsRead,
    RowsRead,
    DocumentsWrite,
    RowsWrite,
    BucketsRead,
    BucketsWrite,
    FilesRead,
    FilesWrite,
    TokensRead,
    TokensWrite,
}

impl Scope {
    pub fn names(self) -> &'static [&'static str] {
        match self {
            Self::Public => &["public"],
            Self::Graphql => &["graphql"],
            Self::LocaleRead => &["locale.read"],
            Self::HealthRead => &["health.read"],
            Self::Account | Self::AccountMfa => &["account"],
            Self::SessionsWrite => &["sessions.write"],
            Self::ProjectRead => &["project.read"],
            Self::ProjectWrite => &["project.write"],
            Self::ProjectsRead => &["projects.read"],
            Self::ProjectsWrite => &["projects.write"],
            Self::ProjectOAuth2Read => &["project.oauth2.read"],
            Self::ProjectOAuth2Write => &["project.oauth2.write"],
            Self::KeysRead => &["keys.read"],
            Self::KeysWrite => &["keys.write"],
            Self::PlatformsRead => &["platforms.read"],
            Self::PlatformsWrite => &["platforms.write"],
            Self::RulesRead => &["rules.read"],
            Self::RulesWrite => &["rules.write"],
            Self::FunctionsRead => &["functions.read"],
            Self::FunctionsWrite => &["functions.write"],
            Self::SitesRead => &["sites.read"],
            Self::SitesWrite => &["sites.write"],
            Self::SiteLogsRead => &["log.read"],
            Self::SiteLogsWrite => &["log.write"],
            Self::ExecutionsRead => &["executions.read", "execution.read"],
            Self::ExecutionsWrite => &["executions.write", "execution.write"],
            Self::PoliciesRead => &["policies.read", "project.policies.read"],
            Self::PoliciesWrite => &["policies.write", "project.policies.write"],
            Self::UsersRead | Self::UserDiscovery => &["users.read"],
            Self::UsersWrite => &["users.write"],
            Self::TeamsRead => &["teams.read"],
            Self::TeamsWrite => &["teams.write"],
            Self::MessagesRead => &["messages.read"],
            Self::MessagesWrite => &["messages.write"],
            Self::ProvidersRead => &["providers.read"],
            Self::ProvidersWrite => &["providers.write"],
            Self::TopicsRead => &["topics.read"],
            Self::TopicsWrite => &["topics.write"],
            Self::SubscribersRead => &["subscribers.read"],
            Self::SubscribersWrite => &["subscribers.write"],
            Self::TargetsWrite => &["targets.write"],
            Self::PresencesRead => &["presences.read"],
            Self::PresencesWrite => &["presences.write"],
            Self::UserSessionsRead => &["users.read", "sessions.read"],
            Self::UserSessionsWrite => &["users.write", "sessions.write"],
            Self::DatabasesRead => &["databases.read"],
            Self::DatabasesWrite => &["databases.write"],
            Self::DocumentsDbRead => &["documentsdb.read"],
            Self::DocumentsDbWrite => &["documentsdb.write"],
            Self::DocumentsDbCollectionsRead => &["documentsdb.collections.read"],
            Self::DocumentsDbCollectionsWrite => &["documentsdb.collections.write"],
            Self::DocumentsDbIndexesRead => &["documentsdb.indexes.read"],
            Self::DocumentsDbIndexesWrite => &["documentsdb.indexes.write"],
            Self::DocumentsDbDocumentsRead => &["documentsdb.documents.read"],
            Self::DocumentsDbDocumentsWrite => &["documentsdb.documents.write"],
            Self::VectorsDbRead => &["vectorsdb.read"],
            Self::VectorsDbWrite => &["vectorsdb.write"],
            Self::VectorsDbCollectionsRead => &["vectorsdb.collections.read"],
            Self::VectorsDbCollectionsWrite => &["vectorsdb.collections.write"],
            Self::VectorsDbIndexesRead => &["vectorsdb.indexes.read"],
            Self::VectorsDbIndexesWrite => &["vectorsdb.indexes.write"],
            Self::VectorsDbDocumentsRead => &["vectorsdb.documents.read"],
            Self::VectorsDbDocumentsWrite => &["vectorsdb.documents.write"],
            Self::CollectionsRead => &["collections.read"],
            Self::CollectionsWrite => &["collections.write"],
            Self::TablesRead => &["tables.read", "collections.read"],
            Self::TablesWrite => &["tables.write", "collections.write"],
            Self::ColumnsRead => &["tables.read", "collections.read", "columns.read", "attributes.read"],
            Self::ColumnsWrite => &["tables.write", "collections.write", "columns.write", "attributes.write"],
            Self::IndexesRead => &["tables.read", "collections.read", "indexes.read"],
            Self::IndexesWrite => &["tables.write", "collections.write", "indexes.write"],
            Self::DocumentsRead => &["documents.read"],
            Self::RowsRead => &["rows.read", "documents.read"],
            Self::DocumentsWrite => &["documents.write"],
            Self::RowsWrite => &["rows.write", "documents.write"],
            Self::BucketsRead => &["buckets.read"],
            Self::BucketsWrite => &["buckets.write"],
            Self::FilesRead => &["files.read"],
            Self::FilesWrite => &["files.write"],
            Self::TokensRead => &["tokens.read"],
            Self::TokensWrite => &["tokens.write"],
        }
    }
}

#[derive(Clone, Deserialize)]
struct Project {
    rest_enabled: u8,
    graphql_enabled: u8,
    locale_enabled: u8,
    account_enabled: u8,
    services: String,
}

#[derive(Clone, Deserialize)]
struct ProjectKey {
    scopes: String,
    expires_at_ms: Option<i64>,
    track: u8,
}

pub(crate) fn session_actor(session: &SessionUser) -> String {
    serde_json::from_str::<serde_json::Value>(&session.account_profile)
        .ok()
        .and_then(|profile| profile["email"].as_str().map(str::to_owned))
        .filter(|email| !email.is_empty())
        .unwrap_or_else(|| "User".to_owned())
}

pub enum Access {
    Granted { project: String, session: Option<SessionUser>, key_digest: Option<String> },
    Denied(Denial),
}

pub enum Denial {
    ProjectNotFound,
    Unauthorized,
    UnsupportedCredentials,
    JwtInvalid,
    JwtAndSession,
    KeyExpired,
    AccountKeyExpired,
    ProjectHeaderRequired,
    ApiDisabled,
    ServiceDisabled,
    Blocked,
    PasswordResetRequired,
    MoreFactorsRequired,
    Scope {
        names: &'static [&'static str],
        role: &'static str,
    },
    /// A scope refusal where the reference names the credential's email (or the
    /// synthetic key identity) before the role, instead of the generic "User".
    ScopeActor {
        names: &'static [&'static str],
        role: &'static str,
        actor: String,
    },
    /// An organization key was presented without its organization header.
    OrganizationIdMissing,
    /// The shared route throughput counter refused this request.
    RateLimited(RateLimit),
}

impl Denial {
    /// A project key without one of `names`. The reference names the key's
    /// service account, `app.<project>@service.<host>`, in the message
    /// (app/controllers/shared/api.php:560).
    pub(crate) fn key_scope(request: &Request, project: &str, names: &'static [&'static str]) -> Self {
        let host = request.url().ok().and_then(|url| url.host_str().map(str::to_owned)).unwrap_or_default();
        Self::ScopeActor { names, role: "applications", actor: format!("app.{project}@service.{host}") }
    }

    pub fn response(self) -> Result<worker::Response> {
        match self {
            Self::ProjectNotFound => http::error(
                404,
                "project_not_found",
                "Project with the requested ID could not be found. Please check the value of the X-Appwrite-Project header to ensure the correct project ID is being used.",
            ),
            Self::Unauthorized => http::error(
                401,
                "user_unauthorized",
                "The current user is not authorized to perform the requested action.",
            ),
            Self::UnsupportedCredentials => http::error(
                501,
                "user_auth_method_unsupported",
                "The requested authentication method is either disabled or unsupported. Please check the supported authentication methods in the Appwrite console.",
            ),
            Self::JwtInvalid => http::error(
                401,
                "user_jwt_invalid",
                "The JWT token is invalid. Please check the value of the X-Appwrite-JWT header to ensure the correct token is being used.",
            ),
            Self::JwtAndSession => http::error(
                403,
                "user_jwt_and_cookie_set",
                "JWT and cookie used in the same request. Use either `setJWT` or `setCookie`. Learn about which authentication method to use in the SSR docs: https://appwrite.io/docs/products/auth/server-side-rendering",
            ),
            Self::KeyExpired => http::error(
                401,
                "project_key_expired",
                "The project key has expired. Please generate a new key using the Appwrite console.",
            ),
            Self::AccountKeyExpired => http::error(
                401,
                "account_key_expired",
                "The account API key has expired. Please generate a new key using the Appwrite console.",
            ),
            Self::ProjectHeaderRequired => http::error(
                403,
                "project_id_missing",
                "When using project API key, make sure to pass x-appwrite-project header with your project ID.",
            ),
            Self::ApiDisabled => http::error(
                403,
                "general_api_disabled",
                "The requested API is disabled. You can enable the API from the Appwrite console.",
            ),
            Self::ServiceDisabled => http::error(
                403,
                "general_service_disabled",
                "The requested service is disabled. You can enable the service from the Appwrite console.",
            ),
            Self::Blocked => http::error(403, "user_blocked", "The current user has been blocked."),
            Self::PasswordResetRequired => {
                http::error(412, "user_password_reset_required", "The current user requires a password reset.")
            }
            Self::MoreFactorsRequired => http::error(
                401,
                "user_more_factors_required",
                "More factors are required to complete the sign in process.",
            ),
            Self::Scope { names, role } => http::error(
                401,
                "general_unauthorized_scope",
                &format!("User (role: {role}) missing scopes ({})", serde_json::to_string(names)?),
            ),
            Self::ScopeActor { names, role, actor } => http::error(
                401,
                "general_unauthorized_scope",
                &format!("{actor} (role: {role}) missing scopes ({})", serde_json::to_string(names)?),
            ),
            Self::OrganizationIdMissing => http::error(
                403,
                "organization_id_missing",
                "When using an organization API key, make sure to pass x-appwrite-organization header with your organization ID.",
            ),
            Self::RateLimited(limit) => limit.response(),
        }
    }
}

pub fn request_project(request: &Request) -> Result<String> {
    Ok(named_project(request)?.unwrap_or_else(|| "console".to_owned()))
}

fn named_project(request: &Request) -> Result<Option<String>> {
    let url = request.url()?;
    let project = match url.query_pairs().filter(|(key, _)| key == "project").last() {
        Some((_, value)) => value.into_owned(),
        None => request.headers().get("x-appwrite-project")?.unwrap_or_default(),
    };
    Ok((!project.is_empty()).then_some(project))
}

pub(crate) fn admin_mode(request: &Request, project: &str) -> Result<bool> {
    let url = request.url()?;
    let requested = url.query_pairs().filter(|(name, _)| name == "mode").last().map(|(_, value)| value.into_owned());
    let mode = match requested {
        Some(mode) => Some(mode),
        None => request.headers().get("x-appwrite-mode")?,
    };
    Ok(mode.as_deref() == Some("admin") || named_project(request)?.is_some_and(|named| named != project))
}

pub async fn require(request: &Request, env: &Env, scope: Scope) -> Result<Access> {
    require_project(request, env, scope, &request_project(request)?).await
}

/// A console session in admin mode manages a project through its confirmed
/// organization membership. The `GRANTED` predicate verifies that membership
/// and the project's own read permission; this helper then admits the project
/// scopes an owner/admin/developer role holds. Account scopes stay on the
/// console project, where the admin's own account lives.
async fn admin_access(request: &Request, db: &D1Database, scope: Scope, project: &str) -> Result<Access> {
    if matches!(scope, Scope::Account | Scope::AccountMfa) {
        return Ok(Access::Denied(Denial::Scope { names: scope.names(), role: "admin" }));
    }
    let proof = match crate::project::console_proof(request, db).await? {
        Ok((proof, _)) => proof,
        Err(denial) => return Ok(Access::Denied(denial)),
    };
    let granted = db
        .prepare(format!("SELECT 1 AS ok FROM platform_projects WHERE id=?1 AND {}", crate::project::GRANTED))
        .bind_refs([project, proof.as_str(), "[]"].map(D1Type::Text).iter())?
        .first::<u8>(Some("ok"))
        .await?;
    if granted.is_none() {
        return Ok(Access::Denied(Denial::Unauthorized));
    }
    let Some(mut user) = session::resolve(request, db, "console").await? else {
        return Ok(Access::Denied(Denial::Unauthorized));
    };
    // Admin mode records the console user's activity on the platform users.
    user.record_access(db).await?;
    Ok(Access::Granted { project: project.to_owned(), session: Some(user), key_digest: None })
}

enum Selector {
    Id(String),
    Email(String),
    Phone(String),
}

fn impersonation_selector(request: &Request) -> Result<Option<Selector>> {
    let headers = request.headers();
    for (name, selector) in [
        ("x-appwrite-impersonate-user-id", 0),
        ("x-appwrite-impersonate-user-email", 1),
        ("x-appwrite-impersonate-user-phone", 2),
    ] {
        if let Some(value) = headers.get(name)?.filter(|value| !value.is_empty()) {
            return Ok(Some(match selector {
                0 => Selector::Id(value),
                1 => Selector::Email(value.to_ascii_lowercase()),
                _ => Selector::Phone(value),
            }));
        }
    }
    for (name, value) in request.url()?.query_pairs() {
        let selector = match name.as_ref() {
            "impersonateUserId" | "impersonateuserid" => Selector::Id(value.into_owned()),
            "impersonateEmail" | "impersonateemail" => Selector::Email(value.to_ascii_lowercase()),
            "impersonatePhone" | "impersonatephone" => Selector::Phone(value.into_owned()),
            _ => continue,
        };
        return Ok(Some(selector));
    }
    Ok(None)
}

/// Substitutes the impersonation target for the actor. Only an enabled actor
/// carrying the `impersonator` flag can do this, and only for a user in the
/// same project; an unknown target leaves the actor in place, like the
/// reference. The actor's own MFA stays the gate, not the target's.
async fn impersonate_target(
    request: &Request,
    db: &D1Database,
    project: &str,
    actor: SessionUser,
    scope: Scope,
) -> Result<Option<SessionUser>> {
    if matches!(scope, Scope::AccountMfa) || actor.enabled == 0 {
        return Ok(Some(actor));
    }
    let profile: serde_json::Value = serde_json::from_str(&actor.account_profile)?;
    if profile["impersonator"] != true {
        return Ok(Some(actor));
    }
    if actor.has_session() && actor.factors < u32::from(actor.minimum_factors) {
        return Ok(Some(actor));
    }
    let Some(selector) = impersonation_selector(request)? else { return Ok(Some(actor)) };
    let target = match selector {
        Selector::Id(id) => session::resolve_user(db, project, &id).await?,
        Selector::Email(email) => {
            let id = db
                .prepare("SELECT id FROM platform_users WHERE project_id=?1 AND email=?2")
                .bind_refs([D1Type::Text(project), D1Type::Text(&email)].iter())?
                .first::<String>(Some("id"))
                .await?;
            match id {
                Some(id) => session::resolve_user(db, project, &id).await?,
                None => None,
            }
        }
        Selector::Phone(phone) => {
            let id = db
                .prepare(
                    "SELECT id FROM platform_users WHERE project_id=?1 AND json_extract(account_profile,'$.phone')=?2",
                )
                .bind_refs([D1Type::Text(project), D1Type::Text(&phone)].iter())?
                .first::<String>(Some("id"))
                .await?;
            match id {
                Some(id) => session::resolve_user(db, project, &id).await?,
                None => None,
            }
        }
    };
    let Some(mut target) = target else { return Ok(Some(actor)) };
    target.impersonated_by = Some(actor.user_id.clone());
    Ok(Some(target))
}

#[derive(Deserialize)]
struct OrganizationKeyRow {
    profile: String,
    scopes: String,
}

/// An organization key is a console-project key whose profile names the
/// organization team. It authenticates only when the request carries that
/// team in `x-appwrite-organization`, and reaches a project only when that
/// project belongs to the team. The grant carries the team roles, not a
/// project-key bypass, matching the reference.
async fn organization_access(
    request: &Request,
    db: &D1Database,
    scope: Scope,
    project: &str,
    secret: &str,
) -> Result<Access> {
    let digest = format!("{:x}", Sha256::digest(secret.as_bytes()));
    let row = db
        .prepare(
            "SELECT profile,scopes FROM platform_project_keys
             WHERE project_id='console' AND secret_digest=?1 AND ephemeral=0
               AND (expires_at_ms IS NULL OR expires_at_ms>=CAST(unixepoch('subsec')*1000 AS INTEGER))",
        )
        .bind_refs([&D1Type::Text(&digest)].into_iter())?
        .first::<OrganizationKeyRow>(None)
        .await?;
    let Some(row) = row else { return Ok(Access::Denied(Denial::Unauthorized)) };
    let profile: serde_json::Value = serde_json::from_str(&row.profile)?;
    let team = profile["teamId"].as_str().or_else(|| profile["team"].as_str()).unwrap_or_default();
    if team.is_empty() {
        return Ok(Access::Denied(Denial::Unauthorized));
    }
    let header = request.headers().get("x-appwrite-organization")?.unwrap_or_default();
    if header != team {
        return Ok(Access::Denied(Denial::OrganizationIdMissing));
    }
    let project_team = db
        .prepare("SELECT json_extract(project_metadata,'$.teamId') AS team FROM platform_projects WHERE id=?1")
        .bind_refs([&D1Type::Text(project)].into_iter())?
        .first::<Option<String>>(Some("team"))
        .await?
        .flatten();
    if project_team.as_deref() != Some(team) {
        return Ok(Access::Denied(Denial::Unauthorized));
    }
    let scopes: Vec<String> = serde_json::from_str(&row.scopes)?;
    let permitted = match scope {
        Scope::Public => true,
        _ => scopes.iter().any(|name| scope.names().contains(&name.as_str())),
    };
    if !permitted {
        return Ok(Access::Denied(Denial::Scope { names: scope.names(), role: "applications" }));
    }
    Ok(Access::Granted {
        project: project.to_owned(),
        session: Some(organization_session(project, team)),
        key_digest: None,
    })
}

fn organization_session(project: &str, team: &str) -> SessionUser {
    SessionUser {
        project_id: project.to_owned(),
        user_id: String::new(),
        session_id: String::new(),
        digest: String::new(),
        enabled: 1,
        password_reset_required: 0,
        minimum_factors: 0,
        factors: 0,
        prefs: serde_json::json!({"team": team}).to_string(),
        membership_roles: serde_json::json!([format!("team:{team}"), format!("team:{team}/owner")]).to_string(),
        account_profile: serde_json::json!({"$organizationKey": true}).to_string(),
        jwt_expires_at_ms: None,
        impersonated_by: None,
    }
}

#[derive(Deserialize)]
struct AccountKeyRow {
    user_id: String,
    scopes: String,
    expires_at_ms: Option<i64>,
    enabled: u8,
    password_reset_required: u8,
    minimum_factors: u8,
    prefs: String,
    account_profile: String,
    membership_roles: String,
}

/// An account key is a user credential stored for one project. It resolves to
/// the key's owner, so the account routes run as that user, but it is limited
/// to the account API: `keys.read`/`keys.write` must not become a way to manage
/// project keys, and no account scope reaches another project's data. The
/// reference additionally binds the key with `X-Appwrite-User`; when that
/// header is present it must name the key's owner.
async fn account_access(
    request: &Request,
    db: &D1Database,
    settings: &Project,
    scope: Scope,
    project: &str,
    service: &str,
    secret: &str,
) -> Result<Access> {
    if service != "account" {
        return Ok(Access::Denied(Denial::Unauthorized));
    }
    let digest = format!("{:x}", Sha256::digest(secret.as_bytes()));
    let row = db
        .prepare(
            "SELECT k.user_id,k.scopes,k.expires_at_ms,u.enabled,u.password_reset_required,u.minimum_factors,
                    u.prefs,u.account_profile,
                    (SELECT json_group_array(role) FROM platform_team_role_grants g
                     WHERE (g.project_id, g.user_id) = (u.project_id, u.id)) AS membership_roles
             FROM platform_account_keys k
             JOIN platform_users u ON u.project_id = k.project_id AND u.id = k.user_id
             WHERE k.project_id = ?1 AND k.secret_digest = ?2",
        )
        .bind_refs([&D1Type::Text(project), &D1Type::Text(&digest)].into_iter())?
        .first::<AccountKeyRow>(None)
        .await?;
    let Some(row) = row else { return Ok(Access::Denied(Denial::Unauthorized)) };
    if let Some(expected) = request.headers().get("x-appwrite-user")?.filter(|value| !value.is_empty())
        && expected != row.user_id
    {
        return Ok(Access::Denied(Denial::Unauthorized));
    }
    if row.expires_at_ms.is_some_and(|expiry| expiry < Date::now().as_millis() as i64) {
        return Ok(Access::Denied(Denial::AccountKeyExpired));
    }
    if let Some(denial) = project_enabled(settings, scope, service)? {
        return Ok(Access::Denied(denial));
    }
    let scopes: Vec<String> = serde_json::from_str(&row.scopes)?;
    let permitted = match scope {
        Scope::Account => scopes.iter().any(|name| name == "account"),
        Scope::KeysRead => scopes.iter().any(|name| name == "keys.read"),
        Scope::KeysWrite => scopes.iter().any(|name| name == "keys.write"),
        _ => false,
    };
    if !permitted {
        return Ok(Access::Denied(Denial::Scope { names: scope.names(), role: "users" }));
    }
    if row.enabled == 0 {
        return Ok(Access::Denied(Denial::Blocked));
    }
    if row.password_reset_required != 0 {
        return Ok(Access::Denied(Denial::PasswordResetRequired));
    }
    let expiry = row.expires_at_ms.map_or(NO_EXPIRY_MS, |expiry| expiry.saturating_add(1) as u64);
    Ok(Access::Granted {
        project: project.to_owned(),
        session: Some(SessionUser {
            project_id: project.to_owned(),
            user_id: row.user_id,
            session_id: String::new(),
            digest: digest.clone(),
            enabled: row.enabled,
            password_reset_required: row.password_reset_required,
            minimum_factors: row.minimum_factors,
            // An API key is not a sign-in and never carries MFA factors; it
            // already satisfies the account's minimum on its own.
            factors: u32::from(row.minimum_factors),
            prefs: row.prefs,
            membership_roles: row.membership_roles,
            account_profile: row.account_profile,
            // `ACTIVE_ACCOUNT` admits a sessionless grant only while this
            // deadline is in the future. The key's own expiry is checked above
            // with the reference's `< now` rule, so keep the dispatch deadline
            // one millisecond later.
            jwt_expires_at_ms: Some(expiry),
            impersonated_by: None,
        }),
        key_digest: Some(digest),
    })
}

pub async fn require_project(request: &Request, env: &Env, scope: Scope, project: &str) -> Result<Access> {
    let headers = request.headers();
    let db = env.d1("PLATFORM")?;
    let settings = match cache::project(project) {
        Some(settings) => Some(settings),
        None => {
            let settings = db
                .prepare("SELECT rest_enabled, graphql_enabled, locale_enabled, account_enabled, services FROM platform_projects WHERE id = ?1")
                .bind_refs([&D1Type::Text(project)])?
                .first::<Project>(None)
                .await?;
            if let Some(settings) = &settings {
                cache::remember_project(project, settings);
            }
            settings
        }
    };
    let Some(settings) = settings else {
        return Ok(Access::Denied(Denial::ProjectNotFound));
    };
    let path = request.path();
    let service = path.split('/').nth(2).unwrap_or_default();

    if let Some(authorization) = headers.get("authorization")?.filter(|value| !value.is_empty()) {
        // An account key is a bearer credential as well as an
        // `x-appwrite-key`. Other bearer tokens and every other authorization
        // scheme stay unsupported, as before.
        if let Some(token) = authorization
            .split_once(' ')
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
            .map(|(_, token)| token.trim())
            .filter(|token| token.starts_with("account_"))
        {
            return account_access(request, &db, &settings, scope, project, service, token).await;
        }
        return Ok(Access::Denied(Denial::UnsupportedCredentials));
    }
    // Account keys are resolved before admin mode: they are user credentials,
    // not the console session admin mode expects.
    if let Some(secret) = headers.get("x-appwrite-key")?.filter(|key| key.starts_with("account_")) {
        return account_access(request, &db, &settings, scope, project, service, &secret).await;
    }
    if admin_mode(request, project)? {
        // Admin mode is a console session acting on the project; a project key
        // or JWT in admin mode is still refused here, as before.
        if headers.get("x-appwrite-key")?.is_some_and(|value| !value.is_empty())
            || headers.get("x-appwrite-jwt")?.is_some_and(|value| !value.is_empty())
        {
            return Ok(Access::Denied(Denial::UnsupportedCredentials));
        }
        return admin_access(request, &db, scope, project).await;
    }

    let jwt_user = match headers.get("x-appwrite-jwt")?.filter(|token| !token.is_empty()) {
        Some(token) => {
            if session::resolve(request, &db, project).await?.is_some() {
                return Ok(Access::Denied(Denial::JwtAndSession));
            }
            let Some(claims) = jwt_claims(env, &token) else {
                return Ok(Access::Denied(Denial::JwtInvalid));
            };
            Some(match claims.binding(project) {
                Some((user, session, legacy, expires_at_ms)) => {
                    session::resolve_jwt(&db, project, user, session, legacy, expires_at_ms).await?
                }
                None => None,
            })
        }
        None => None,
    };

    if let Some(secret) = headers.get("x-appwrite-key")?.filter(|key| !key.is_empty()) {
        if let Some(("organization", token)) = secret.split_once('_') {
            if token.is_empty() {
                return Ok(Access::Denied(Denial::Unauthorized));
            }
            return organization_access(request, &db, scope, project, &secret).await;
        }
        let sdk = crate::project::keys::sdk(headers.get("x-sdk-name")?.unwrap_or_default());
        let (digest, key) = match resolve_key(env, &db, headers, project, &secret, &sdk).await? {
            Ok(key) => key,
            Err(denial) => return Ok(Access::Denied(denial)),
        };
        if key.track == 1 {
            crate::project::keys::record_access(&db, project, &digest, &sdk).await?;
        }

        // A project key passes a disabled service or protocol, like the reference:
        // its service (step 8) and REST (step 8b) gates both exempt
        // `isKey($roles)` (`app/controllers/shared/api.php:538-555`), and GraphQL's
        // protocol gate does the same (`Modules/GraphQL/Http/Init.php:39-44`).
        // Sessions and guests stay blocked below; owner decision 1 in
        // `docs/product-decisions.md`.

        let scopes: Vec<String> = serde_json::from_str(&key.scopes)?;
        let permitted = match scope {
            Scope::Account | Scope::AccountMfa | Scope::TargetsWrite => false,
            Scope::Public | Scope::HealthRead | Scope::Graphql => true,
            _ => scopes.iter().any(|name| scope.names().contains(&name.as_str())),
        };
        return Ok(if permitted {
            Access::Granted { project: project.to_owned(), session: None, key_digest: Some(digest) }
        } else {
            Access::Denied(Denial::key_scope(request, project, scope.names()))
        });
    }

    let session = match jwt_user {
        Some(user) => user,
        None => session::resolve(request, &db, project).await?,
    };
    let mut session = match session {
        Some(user) => impersonate_target(request, &db, project, user, scope).await?,
        None => None,
    };
    // The reference records the user's activity (step 6) before the service,
    // protocol, scope, status and factor checks (steps 7-13).
    if let Some(user) = session.as_mut() {
        user.record_access(&db).await?;
    }
    if let Some(denial) = project_enabled(&settings, scope, service)? {
        return Ok(Access::Denied(denial));
    }
    let role = if session.is_some() { "users" } else { "guests" };
    let permitted = match scope {
        Scope::Public
        | Scope::Graphql
        | Scope::LocaleRead
        | Scope::SessionsWrite
        | Scope::DocumentsRead
        | Scope::RowsRead
        | Scope::DocumentsWrite
        | Scope::RowsWrite
        | Scope::DocumentsDbDocumentsRead
        | Scope::DocumentsDbDocumentsWrite
        | Scope::VectorsDbDocumentsRead
        | Scope::VectorsDbDocumentsWrite
        | Scope::ExecutionsWrite
        | Scope::FilesRead
        | Scope::FilesWrite => true,
        Scope::Account
        | Scope::AccountMfa
        | Scope::TeamsRead
        | Scope::TeamsWrite
        | Scope::SubscribersRead
        | Scope::SubscribersWrite
        | Scope::TargetsWrite
        | Scope::PresencesRead
        | Scope::PresencesWrite
        | Scope::ExecutionsRead => session.is_some(),
        // Account keys are managed through the account API. A session may
        // always manage its own keys; the account-key credential path enforces
        // `keys.read`/`keys.write` itself. A project session must not reach the
        // same names on `/v1/project/keys`, which is why the path is checked.
        Scope::KeysRead | Scope::KeysWrite => session.is_some() && service == "account",
        Scope::UserDiscovery => session.as_ref().is_some_and(|user| {
            user.impersonated_by.is_some()
                || serde_json::from_str::<serde_json::Value>(&user.account_profile)
                    .is_ok_and(|profile| profile["impersonator"] == true)
        }),
        _ => false,
    };
    if !permitted {
        let actor = session.as_ref().map_or_else(|| "User".to_owned(), session_actor);
        return Ok(Access::Denied(Denial::ScopeActor { names: scope.names(), role, actor }));
    }
    if let Some(user) = &session {
        if user.enabled == 0 {
            return Ok(Access::Denied(Denial::Blocked));
        }
        if user.password_reset_required != 0 {
            return Ok(Access::Denied(Denial::PasswordResetRequired));
        }
        if user.has_session() && user.factors < u32::from(user.minimum_factors) && !matches!(scope, Scope::AccountMfa) {
            return Ok(Access::Denied(Denial::MoreFactorsRequired));
        }
    }
    // The shared write counter. Standard keys returned above and stay trusted
    // with throughput, like the reference; sessions and guests are paced per
    // project, user and IP. Modules that own a route can still call the same
    // helper with their own class and apply its success headers.
    if let Some((class, limit, seconds)) = write_class(&path, request.method()) {
        let ip = crate::account::policy::client_ip(request)?;
        let actor = session.as_ref().map_or("", |user| user.user_id.as_str());
        match Reservation::route(
            env,
            &db,
            project,
            &ip,
            actor,
            "",
            class,
            request.method().as_ref(),
            limit,
            seconds,
            false,
        )
        .await?
        {
            Ok(_) => (),
            Err(limit) => return Ok(Access::Denied(Denial::RateLimited(limit))),
        }
    }
    Ok(Access::Granted { project: project.to_owned(), session, key_digest: None })
}

/// The write classes the shared counter guards, with the reference's defaults:
/// database creates and updates are 120/min, deletes 60/min, storage file and
/// token writes 60/min. Teams memberships already use `Kind::TeamInvitation`.
fn write_class(path: &str, method: worker::Method) -> Option<(&'static str, u32, u32)> {
    use worker::Method;
    let namespace = path.strip_prefix("/v1/")?.split('/').next()?;
    match (namespace, method) {
        ("databases" | "tablesdb" | "documentsdb" | "vectorsdb", Method::Post | Method::Put | Method::Patch) => {
            Some(("db-write", 120, 60))
        }
        ("databases" | "tablesdb" | "documentsdb" | "vectorsdb", Method::Delete) => Some(("db-write", 60, 60)),
        ("storage", Method::Post | Method::Put | Method::Patch | Method::Delete) if path.contains("/files") => {
            Some(("storage-write", 60, 60))
        }
        ("tokens", Method::Post | Method::Put | Method::Patch | Method::Delete) => Some(("token-write", 60, 60)),
        _ => None,
    }
}

pub(crate) async fn valid_origin_key(request: &Request, env: &Env, db: &D1Database, project: &str) -> Result<bool> {
    let headers = request.headers();
    let Some(secret) = headers.get("x-appwrite-key")?.filter(|key| !key.is_empty()) else { return Ok(false) };
    Ok(resolve_key(env, db, headers, project, &secret, "").await?.is_ok())
}

/// Resolves the standard project key on the request. Realtime admin mode accepts a
/// key as a server credential; ephemeral and dynamic keys are not admin-capable
/// and are refused here.
pub(crate) async fn resolve_standard_key(
    env: &Env,
    db: &D1Database,
    request: &Request,
    project: &str,
) -> Result<std::result::Result<(String, Vec<String>), Denial>> {
    let headers = request.headers();
    let Some(secret) = headers.get("x-appwrite-key")?.filter(|key| !key.is_empty()) else {
        return Ok(Err(Denial::Unauthorized));
    };
    if secret.split_once('_').is_some_and(|(kind, _)| kind != "standard") {
        return Ok(Err(Denial::UnsupportedCredentials));
    }
    let (digest, key) = match resolve_key(env, db, headers, project, &secret, "").await? {
        Ok(key) => key,
        Err(denial) => return Ok(Err(denial)),
    };
    // Realtime is a separate transport, but a standard key still needs the
    // project's realtime service and REST flag, like every other standard key.
    let settings = db
        .prepare("SELECT rest_enabled, graphql_enabled, locale_enabled, account_enabled, services FROM platform_projects WHERE id = ?1")
        .bind_refs([&D1Type::Text(project)].into_iter())?
        .first::<Project>(None)
        .await?;
    let Some(settings) = settings else { return Ok(Err(Denial::ProjectNotFound)) };
    if let Some(denial) = project_enabled(&settings, Scope::Public, "realtime")? {
        return Ok(Err(denial));
    }
    Ok(Ok((digest, serde_json::from_str(&key.scopes)?)))
}

pub(crate) async fn key_scopes(db: &D1Database, project: &str, digest: &str) -> Result<Option<Vec<String>>> {
    let scopes = db
        .prepare(
            "SELECT scopes FROM platform_project_keys
             WHERE project_id=?1 AND secret_digest=?2
               AND (expires_at_ms IS NULL OR expires_at_ms>=?3)",
        )
        .bind_refs([&D1Type::Text(project), &D1Type::Text(digest), &D1Type::Real(Date::now().as_millis() as f64)])?
        .first::<String>(Some("scopes"))
        .await?;
    scopes.map(|scopes| serde_json::from_str::<Vec<String>>(&scopes).map_err(worker::Error::from)).transpose()
}

async fn resolve_key(
    env: &Env,
    db: &D1Database,
    headers: &Headers,
    project: &str,
    secret: &str,
    sdk: &str,
) -> Result<std::result::Result<(String, ProjectKey), Denial>> {
    let project_header = headers.get("x-appwrite-project")?.unwrap_or_default();
    let ephemeral = match secret.split_once('_') {
        Some(("ephemeral" | "dynamic", token)) => {
            // The signed grant is the credential: verify it before anything about
            // the request can change the answer. A forged or expired token is
            // unauthorized even when the project header is absent, like the
            // reference, and only a grant that verified is checked for a header.
            if token.is_empty() || !crate::project::keys::accept(env, db, project, secret, token).await? {
                return Ok(Err(Denial::Unauthorized));
            }
            if project_header != project {
                return Ok(Err(Denial::ProjectHeaderRequired));
            }
            true
        }
        Some(("standard", _)) | None => false,
        // An unknown `kind_` prefix is an unknown credential, not a disabled
        // authentication method: the reference answers 401 `user_unauthorized`
        // and only uses `user_auth_method_unsupported` for a method the project
        // policy turned off.
        _ => return Ok(Err(Denial::Unauthorized)),
    };
    let digest = format!("{:x}", Sha256::digest(secret.as_bytes()));
    let cached = cache::key(project, &digest, sdk, ephemeral);
    let key = if cached.is_some() {
        cached
    } else {
        db.prepare(
            "SELECT scopes,expires_at_ms,
         iif(id IS NOT NULL AND ephemeral=0 AND (
            coalesce(unixepoch(json_extract(profile,'$.accessedAt')),0)<unixepoch()-86400
            OR (?3<>'' AND NOT EXISTS (SELECT 1 FROM json_each(profile,'$.sdks') WHERE value=?3))
         ),1,0) AS track FROM platform_project_keys
         WHERE project_id=?1 AND secret_digest=?2 AND (?4='1' OR ephemeral=0)",
        )
        .bind_refs([project, &digest, sdk, if ephemeral { "1" } else { "0" }].map(D1Type::Text).iter())?
        .first::<ProjectKey>(None)
        .await?
    };
    let Some(key) = key else { return Ok(Err(Denial::Unauthorized)) };
    // The first lookup records the access (`track`); a cached copy never does again.
    cache::remember_key(project, &digest, sdk, ephemeral, &ProjectKey { track: 0, ..key.clone() });
    if project_header != project {
        return Ok(Err(Denial::ProjectHeaderRequired));
    }
    if key.expires_at_ms.is_some_and(|expiry| expiry < Date::now().as_millis() as i64) {
        return Ok(Err(Denial::KeyExpired));
    }
    Ok(Ok((digest, key)))
}

/// The project switches a route must have enabled before a caller is admitted.
/// The reference checks the account/locale service, the route's service and
/// then its protocol, before the caller's scopes. Standard project keys go
/// through the same gate: a server credential is not a way to reopen a service
/// the project turned off. Console/admin paths resolve their own grant earlier.
fn project_enabled(settings: &Project, scope: Scope, service: &str) -> Result<Option<Denial>> {
    if (matches!(scope, Scope::LocaleRead) && settings.locale_enabled == 0)
        || (matches!(scope, Scope::Account | Scope::AccountMfa | Scope::SessionsWrite) && settings.account_enabled == 0)
    {
        return Ok(Some(Denial::ServiceDisabled));
    }
    if !service_enabled(settings, scope, service)? {
        return Ok(Some(Denial::ServiceDisabled));
    }
    let protocol = if matches!(scope, Scope::Graphql) { settings.graphql_enabled } else { settings.rest_enabled };
    Ok((protocol == 0).then_some(Denial::ApiDisabled))
}

fn service_enabled(settings: &Project, scope: Scope, service: &str) -> Result<bool> {
    let flags: serde_json::Value = serde_json::from_str(&settings.services)?;
    match service {
        "account" => Ok(settings.account_enabled != 0),
        "locale" => Ok(settings.locale_enabled != 0),
        "health" if matches!(scope, Scope::Public) => Ok(true),
        "reports" => Ok(flags["advisor"] != false),
        "s3" => Ok(flags["storage"] != false),
        "databases" | "tablesdb" | "storage" | "teams" | "users" | "health" | "project" | "projects" | "avatars"
        | "vcs" | "sites" | "functions" | "proxy" | "migrations" | "messaging" | "advisor" | "presences" | "videos"
        | "webhooks" | "notifications" | "alerts" | "monitors" | "reviews" | "mock" | "tokens" | "console"
        | "organization" | "realtime" | "graphql" => Ok(flags[service] != false),
        _ => Ok(true),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JwtClaims {
    project_id: Option<String>,
    user_id: Option<String>,
    session_id: Option<String>,
    exp: Option<u64>,
    iat: Option<u64>,
    nbf: Option<i64>,
}

impl JwtClaims {
    fn expiry(&self) -> Option<u64> {
        match (self.exp, self.iat) {
            (Some(exp), Some(iat)) => Some(exp.min(iat.saturating_add(3600))),
            (Some(exp), None) => Some(exp),
            (None, Some(iat)) => iat.checked_add(3600),
            (None, None) => None,
        }
    }

    fn binding<'a>(&'a self, project: &str) -> Option<(&'a str, &'a str, bool, u64)> {
        let origin = self.project_id.as_deref().unwrap_or_default();
        let user = self.user_id.as_deref().filter(|user| !user.is_empty())?;
        let session = self.session_id.as_deref().unwrap_or_default();
        let legacy = origin.is_empty();
        if (legacy && session.is_empty()) || (!legacy && origin != project) {
            return None;
        }
        Some((user, session, legacy, self.expiry()?.checked_mul(1000)?))
    }
}

pub(crate) async fn resolve_jwt(
    env: &Env,
    db: &worker::d1::D1Database,
    project: &str,
    token: &str,
) -> Result<std::result::Result<Option<(SessionUser, bool)>, Denial>> {
    let Some(claims) = jwt_claims(env, token) else {
        return Ok(Err(Denial::JwtInvalid));
    };
    let Some((user, id, legacy, expires)) = claims.binding(project) else {
        return Ok(Ok(None));
    };
    Ok(Ok(session::resolve_jwt(db, project, user, id, legacy, expires).await?.map(|user| (user, legacy))))
}

fn jwt_claims(env: &Env, token: &str) -> Option<JwtClaims> {
    let payload = Keys::accepted(env).verify(token, 2048)?;
    let claims: JwtClaims = serde_json::from_slice(&payload).ok()?;
    let now = Date::now().as_millis() / 1000;
    // The server mints `iat` on every token it signs. One dated ahead of this
    // instance is not a clock difference worth accepting: it would let a token
    // in before it is valid, which the reference refuses for its own ID tokens.
    if claims.iat.is_some_and(|issued| issued > now.saturating_add(JWT_CLOCK_SKEW)) {
        return None;
    }
    let expiry = claims.expiry()?;
    // Without `iat` a token carries no age of its own; hold it to the same
    // one-hour ceiling the platform puts on every JWT it mints.
    if expiry <= now || (claims.iat.is_none() && expiry > now.saturating_add(JWT_MAX_AGE)) {
        return None;
    }
    // `nbf` is inclusive in the reference decoder: the token is valid at that second.
    if claims.nbf.is_some_and(|start| (now as i64) < start) {
        return None;
    }
    Some(claims)
}

/// A per-isolate cache of the two lookups every project request makes: the
/// project's service settings and a resolved project key. Entries live for
/// [`cache::TTL_MS`]; any successful project or key write in this isolate clears
/// the cache (`forget_all`, called from `lib.rs`), so a change is seen at once
/// here and within the 10 s TTL by other isolates. Load tests on Cloudflare showed
/// these two reads on every request as the first D1 bottleneck (LIM-94).
pub(crate) mod cache {
    use std::{cell::RefCell, collections::HashMap};

    use super::{Project, ProjectKey};

    pub(super) const TTL_MS: f64 = 10_000.0;
    const MAX_ENTRIES: usize = 4_096;

    thread_local! {
        static PROJECTS: RefCell<HashMap<String, (f64, Project)>> = RefCell::new(HashMap::new());
        static KEYS: RefCell<HashMap<String, (f64, ProjectKey)>> = RefCell::new(HashMap::new());
    }

    #[cfg(not(test))]
    fn now() -> f64 {
        worker::Date::now().as_millis() as f64
    }

    /// Host unit tests have no JavaScript `Date`.
    #[cfg(test)]
    fn now() -> f64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |elapsed| elapsed.as_millis() as f64)
    }

    fn key_id(project: &str, digest: &str, sdk: &str, ephemeral: bool) -> String {
        format!("{project}\u{0}{digest}\u{0}{sdk}\u{0}{ephemeral}")
    }

    fn get<T: Clone>(map: &RefCell<HashMap<String, (f64, T)>>, id: &str) -> Option<T> {
        let mut map = map.borrow_mut();
        match map.get(id) {
            Some((expires, value)) if *expires > now() => Some(value.clone()),
            Some(_) => {
                map.remove(id);
                None
            }
            None => None,
        }
    }

    fn put<T>(map: &RefCell<HashMap<String, (f64, T)>>, id: String, value: T) {
        let mut map = map.borrow_mut();
        if map.len() >= MAX_ENTRIES {
            map.clear();
        }
        map.insert(id, (now() + TTL_MS, value));
    }

    pub(super) fn project(id: &str) -> Option<Project> {
        PROJECTS.with(|map| get(map, id))
    }

    pub(super) fn remember_project(id: &str, project: &Project) {
        PROJECTS.with(|map| put(map, id.to_owned(), project.clone()));
    }

    pub(super) fn key(project: &str, digest: &str, sdk: &str, ephemeral: bool) -> Option<ProjectKey> {
        KEYS.with(|map| get(map, &key_id(project, digest, sdk, ephemeral)))
    }

    pub(super) fn remember_key(project: &str, digest: &str, sdk: &str, ephemeral: bool, key: &ProjectKey) {
        KEYS.with(|map| put(map, key_id(project, digest, sdk, ephemeral), key.clone()));
    }

    /// Drop every cached project and key: after a write that may change them.
    pub(crate) fn forget_all() {
        PROJECTS.with(|map| map.borrow_mut().clear());
        KEYS.with(|map| map.borrow_mut().clear());
    }
}

#[cfg(test)]
mod cache_tests {
    use super::{Project, ProjectKey, cache};

    #[test]
    fn cached_lookups_are_scoped_and_cleared_by_a_write() {
        let settings = Project {
            rest_enabled: 1,
            graphql_enabled: 1,
            locale_enabled: 1,
            account_enabled: 1,
            services: "{}".into(),
        };
        cache::remember_project("alpha", &settings);
        assert!(cache::project("alpha").is_some());
        assert!(cache::project("beta").is_none(), "another project is never served from alpha's entry");
        let key = ProjectKey { scopes: "[\"users.read\"]".into(), expires_at_ms: None, track: 0 };
        cache::remember_key("alpha", "digest", "", false, &key);
        assert!(cache::key("alpha", "digest", "", false).is_some());
        assert!(cache::key("beta", "digest", "", false).is_none(), "a key is cached per project");
        assert!(cache::key("alpha", "digest", "", true).is_none(), "ephemeral lookups are separate");
        assert!(cache::key("alpha", "other", "", false).is_none());
        cache::forget_all();
        assert!(cache::project("alpha").is_none());
        assert!(cache::key("alpha", "digest", "", false).is_none());
    }
}
