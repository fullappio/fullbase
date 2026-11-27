pub(super) mod login_tokens;
pub(super) mod native_oidc;
pub(super) mod oauth2_proofs;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use utopia_domains::Domain;
use utopia_emails::{Email, Lists};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use super::{
    abuse::{Kind, Reservation},
    devices::{self, Attachment, Device},
    input, invalid_parameter, iso, password,
    policy::{self, Policy},
    sessions,
};
use crate::{
    access::{self, Access, Denial, Scope},
    databases::valid_id,
    http, identifiers, session,
};

const OPEN_PROJECT: &str = "p.id = ?1 AND p.auth_policy = ?2
    AND ((?3 IS NULL AND p.rest_enabled = 1 AND p.account_enabled = 1)
        OR EXISTS (SELECT 1 FROM platform_project_keys k JOIN json_each(k.scopes) s
         WHERE k.project_id = p.id AND k.secret_digest = ?3 AND s.value = 'sessions.write'
           AND (k.expires_at_ms IS NULL OR k.expires_at_ms >= ?4)))";

#[derive(Clone, Copy)]
pub(super) enum Operation {
    Register,
    Email,
    Anonymous,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Signup {
    #[serde(default)]
    user_id: String,
    #[serde(default)]
    email: String,
    #[serde(default)]
    password: String,
    name: Option<String>,
}

#[derive(Deserialize)]
struct Login {
    #[serde(default)]
    email: String,
    #[serde(default)]
    password: String,
    duration: Option<u32>,
}

#[derive(Deserialize)]
struct PasswordRecord {
    id: String,
    enabled: u8,
    password_reset_required: u8,
    password_algorithm: String,
    password_hash: String,
    password_options: String,
    password_changed_at_ms: i64,
    name: String,
}

struct Grant {
    project: String,
    key: Option<String>,
    policy: Policy,
    policy_document: String,
    limit: u32,
    now: i64,
    ip: String,
    device: Option<Device>,
}

impl Grant {
    fn bindings(&self) -> [D1Type<'_>; 4] {
        [
            D1Type::Text(&self.project),
            D1Type::Text(&self.policy_document),
            self.key.as_deref().map_or(D1Type::Null, D1Type::Text),
            D1Type::Real(self.now as f64),
        ]
    }
}

impl Operation {
    pub(super) fn lookup(method: &Method, path: &str) -> Option<Self> {
        match (method, path) {
            (Method::Post, "/v1/account") => Some(Self::Register),
            (Method::Post, "/v1/account/sessions" | "/v1/account/sessions/email") => Some(Self::Email),
            (Method::Post, "/v1/account/sessions/anonymous") => Some(Self::Anonymous),
            _ => None,
        }
    }

    pub(super) async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        let (project, active, key) = match access::require(request, env, Scope::SessionsWrite).await? {
            Access::Granted { project, session, key_digest } => (project, session.is_some(), key_digest),
            Access::Denied(denial) => return denial.response(),
        };
        if !valid_id(&project) {
            return Denial::ProjectNotFound.response();
        }
        let db = env.d1("PLATFORM")?;
        let device =
            if matches!(self, Self::Register) { None } else { devices::resolve(request, &db, &project).await? };
        if !matches!(self, Self::Register) && active && device.is_none() {
            return http::error(
                401,
                "user_session_already_exists",
                "Creation of a session is prohibited when a session is active.",
            );
        }
        if matches!(self, Self::Anonymous)
            && request.headers().get("Sec-Fetch-Site")?.as_deref() == Some("cross-site")
            && !request
                .headers()
                .get("Content-Type")?
                .is_some_and(|kind| kind.split(';').next() == Some("application/json"))
        {
            return Denial::Unauthorized.response();
        }
        let Some(policy_document) = policy::policy_document(&db, &project).await? else {
            return Denial::ProjectNotFound.response();
        };
        let policy: Policy = serde_json::from_str(&policy_document)?;
        let anonymous = matches!(self, Self::Anonymous);
        if key.is_none() && !policy.allows(anonymous) {
            let method = if anonymous { "Anonymous" } else { "Email / Password" };
            return http::error(
                501,
                "user_auth_method_unsupported",
                &format!("{method} authentication is disabled for this project"),
            );
        }
        let mut limit = policy.limit.unwrap_or(u32::from(project == "console"));
        if project == "console" {
            if env_list(env, "_APP_CONSOLE_COUNTRIES_DENYLIST")
                .iter()
                .any(|code| code.eq_ignore_ascii_case(&country_code(request)))
            {
                return http::error(
                    451,
                    "general_region_access_denied",
                    "Your location is not supported due to legal requirements.",
                );
            }
            if env.var("_APP_CONSOLE_WHITELIST_ROOT").ok().is_some_and(|flag| flag.to_string() != "enabled") {
                limit = 0;
            }
        }
        let grant = Grant {
            project,
            key,
            policy,
            policy_document,
            limit,
            now: Date::now().as_millis() as i64,
            ip: policy::client_ip(request)?,
            device,
        };
        match self {
            Self::Register => register(request, env, &db, &grant).await,
            Self::Email => email_login(request, env, &db, &grant).await,
            Self::Anonymous => anonymous_login(request, env, &db, &grant).await,
        }
    }
}

async fn register(request: &mut Request, env: &Env, db: &D1Database, grant: &Grant) -> Result<Response> {
    let input = match input::<Signup>(request).await? {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    if input.user_id != "unique()" && !valid_id(&input.user_id) {
        return invalid_parameter("userId", "Value is not a valid identifier");
    }
    let Some(email) = valid_email(&input.email) else {
        return invalid_parameter("email", "Value must be a valid email address");
    };
    let email_text = String::from_utf8_lossy(email.get());
    let name = input.name.as_deref().unwrap_or_default();
    if name.chars().count() > 128 || name.contains('\0') {
        return invalid_parameter("name", "Value must be at most 128 characters");
    }
    if !grant.policy.password_format(&input.password) {
        return invalid_parameter("password", "Password does not meet the project's strength requirements");
    }
    let reservation = match Reservation::acquire(
        env,
        db,
        &grant.project,
        &grant.ip,
        Kind::Registration,
        grant.key.is_some(),
        grant.now,
    )
    .await?
    {
        Ok(reservation) => reservation,
        Err(response) => return Ok(response),
    };
    if grant.project == "console" {
        if !whitelisted_email(env, &email) {
            return http::error(
                401,
                "user_email_not_whitelisted",
                "Console registration is restricted to specific emails. Contact your administrator for more information.",
            );
        }
        let ips = env_list(env, "_APP_CONSOLE_WHITELIST_IPS");
        if !ips.is_empty() && !ips.contains(&grant.ip) {
            return http::error(
                401,
                "user_ip_not_whitelisted",
                "Console registration is restricted to specific IPs. Contact your administrator for more information.",
            );
        }
    }
    if grant.policy.personal_password(&input.password, &input.user_id, &email_text, name) {
        return http::error(
            400,
            "password_personal_data",
            "Password must not include any personal data like your name, email, phone number, or custom blocked terms.",
        );
    }
    let breach = match policy::read_breach(&grant.policy, env, &input.password)? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    if grant.policy.reject_pwned_users(breach) {
        return policy::pwned_error();
    }
    let email_metadata = match email_policy(&email, &grant.policy)? {
        Ok(metadata) => metadata,
        Err(response) => return Ok(response),
    };
    let user_id = if input.user_id == "unique()" { identifiers::unique()? } else { input.user_id };
    let mut profile = account_profile(&user_id, name, Some(&email_text), grant.now)?;
    profile.as_object_mut().expect("profile is an object").extend(email_metadata);
    profile["passwordPwned"] = json!(breach);
    let hash = password::hash(&input.password)?;
    let mut response = if create_user(db, grant, &profile, Some(&email_text), Some(&hash), None, None)?
        .first::<String>(Some("id"))
        .await?
        .is_some()
    {
        sessions::private_json(&profile, 201)?
    } else {
        rejection(db, grant, Some((&user_id, &email_text))).await?
    };
    reservation.headers(&mut response)?;
    Ok(response)
}

async fn email_login(request: &mut Request, env: &Env, db: &D1Database, grant: &Grant) -> Result<Response> {
    let input = match input::<Login>(request).await? {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    let Some(email) = valid_email(&input.email) else {
        return invalid_parameter("email", "Value must be a valid email address");
    };
    if !policy::valid_password_length(&input.password) {
        return invalid_parameter("password", "Password must be between 8 and 256 characters long");
    }
    let duration = match grant.policy.duration_header(input.duration) {
        Ok(duration) => duration,
        Err(message) => return http::error(400, "general_argument_invalid", &message),
    };
    let email = String::from_utf8_lossy(email.get());
    let reservation = match Reservation::acquire(
        env,
        db,
        &grant.project,
        &grant.ip,
        Kind::Email(&email),
        grant.key.is_some(),
        grant.now,
    )
    .await?
    {
        Ok(reservation) => reservation,
        Err(response) => return Ok(response),
    };
    let mut response =
        issue_email_session(request, env, db, grant, &input.password, &email, duration, &reservation).await?;
    reservation.headers(&mut response)?;
    Ok(response)
}

async fn issue_email_session(
    request: &Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant,
    password_value: &str,
    email: &str,
    duration: u32,
    reservation: &Reservation,
) -> Result<Response> {
    for _ in 0..2 {
        let Some(user) = db.prepare(
            "SELECT id, enabled, password_reset_required, password_algorithm, password_hash, password_options, password_changed_at_ms,
                    coalesce(json_extract(account_profile, '$.name'), '') AS name
             FROM platform_users WHERE project_id = ?1 AND email = ?2 AND password_hash IS NOT NULL AND password_changed_at_ms IS NOT NULL",
        ).bind_refs([&D1Type::Text(&grant.project), &D1Type::Text(email)])?.first::<PasswordRecord>(None).await? else {
            return invalid_credentials();
        };
        let options: Value = serde_json::from_str(&user.password_options)?;
        let Some(current_hash) =
            password::check(password_value, &user.password_algorithm, &user.password_hash, &options)
        else {
            return invalid_credentials();
        };
        if user.enabled == 0 {
            return Denial::Blocked.response();
        }
        if user.password_reset_required != 0 || grant.policy.expired_password(user.password_changed_at_ms, grant.now) {
            return Denial::PasswordResetRequired.response();
        }
        let breach = match policy::read_breach(&grant.policy, env, password_value)? {
            Ok(value) => value,
            Err(response) => return Ok(response),
        };
        if grant.policy.reject_pwned_sessions(breach) {
            return policy::pwned_error();
        }
        let candidate = NewSession::new(request, grant, &user.id, Some(email), duration)?;
        let hash = if current_hash { None } else { Some(password::hash(password_value)?) };
        let create = candidate.save(db, grant, SessionAuth::Password(&user))?;
        let change = candidate.upgrade_credentials(db, grant, &user, hash.as_deref(), breach)?;
        let release = reservation.release_with_session(db, &user.id, &candidate.id)?;
        let mut statements = vec![create, change, release];
        let attachment = candidate.attach(db, grant, &mut statements)?;
        let batch = db.batch(statements).await?;
        if inserted(&batch)? {
            return candidate.response(request, env, grant, &user.name, attachment, &batch);
        }
    }
    Denial::Unauthorized.response()
}

async fn anonymous_login(request: &Request, env: &Env, db: &D1Database, grant: &Grant) -> Result<Response> {
    if grant.project == "console" {
        return http::error(401, "user_anonymous_console_prohibited", "Failed to create anonymous user");
    }
    let reservation =
        match Reservation::acquire(env, db, &grant.project, &grant.ip, Kind::Anonymous, grant.key.is_some(), grant.now)
            .await?
        {
            Ok(reservation) => reservation,
            Err(response) => return Ok(response),
        };
    let user_id = identifiers::unique()?;
    let profile = account_profile(&user_id, "", None, grant.now)?;
    let candidate = NewSession::new(request, grant, &user_id, None, grant.policy.duration())?;
    let create = create_user(db, grant, &profile, None, None, Some(&candidate.digest), None)?;
    let start = candidate.save(db, grant, SessionAuth::Registration)?;
    let mut statements = vec![create, start];
    let attachment = candidate.attach(db, grant, &mut statements)?;
    let results = db.batch(statements).await?;
    let mut response = if inserted(&results)? && inserted(results.get(1..).unwrap_or_default())? {
        candidate.response(request, env, grant, "", attachment, &results)?
    } else {
        rejection(db, grant, None).await?
    };
    reservation.headers(&mut response)?;
    Ok(response)
}

fn create_user(
    db: &D1Database,
    grant: &Grant,
    profile: &Value,
    email: Option<&str>,
    hash: Option<&str>,
    nonce: Option<&str>,
    expected_hosts: Option<&str>,
) -> Result<D1PreparedStatement> {
    let id = profile["$id"].as_str().expect("new identity has an ID");
    let json = profile.to_string();
    let history = if grant.policy.password_history.unwrap_or(0) > 0 {
        hash.map_or_else(|| "[]".to_owned(), |hash| json!([hash]).to_string())
    } else {
        "[]".to_owned()
    };
    let device = devices::login_guard_at(14, "?4");
    let sql = format!(
        "INSERT INTO platform_users (project_id, id, enabled, password_reset_required, minimum_factors,
                                   prefs, account_profile, membership_roles, email, password_hash, password_options,
                                   password_changed_at_ms, password_history, native_registration, registration_nonce)
                      SELECT p.id, ?5, 1, 0, 1, '{{}}', ?6, '[]', ?7, ?8, ?9, iif(?8 IS NULL,NULL,?4), ?10, 1, ?11
                      FROM platform_projects p WHERE {OPEN_PROJECT} AND {device}
                        AND (?13 IS NULL OR p.platform_hosts=?13)
                        AND (?11 IS NULL OR p.sessions_invalidated_at_ms IS NULL OR ?4 > p.sessions_invalidated_at_ms)
                        AND (?12 = 0 OR (SELECT count(*) FROM platform_users WHERE project_id = ?1) < ?12)
                        AND NOT EXISTS (SELECT 1 FROM platform_identity_emails WHERE project_id = p.id AND email = ?7)
                      ON CONFLICT DO NOTHING RETURNING id"
    );
    db.prepare(sql).bind_refs(
        grant
            .bindings()
            .iter()
            .chain([
                &D1Type::Text(id),
                &D1Type::Text(&json),
                &email.map_or(D1Type::Null, D1Type::Text),
                &hash.map_or(D1Type::Null, D1Type::Text),
                &D1Type::Text(password::current_options()),
                &D1Type::Text(&history),
                &nonce.map_or(D1Type::Null, D1Type::Text),
                &D1Type::Real(f64::from(grant.limit)),
                &expected_hosts.map_or(D1Type::Null, D1Type::Text),
            ])
            .chain(devices::login_bindings(grant.device.as_ref()).iter()),
    )
}

async fn rejection(db: &D1Database, grant: &Grant, user: Option<(&str, &str)>) -> Result<Response> {
    let (id, email) = user.unwrap_or(("", ""));
    #[derive(Deserialize)]
    struct Rejection {
        count: u32,
        duplicate: u8,
        identity: u8,
    }
    let reason = db
        .prepare(
            "SELECT (SELECT count(*) FROM platform_users WHERE project_id = ?1) AS count,
            EXISTS (SELECT 1 FROM platform_users WHERE project_id = ?1 AND (id = ?2 OR email = ?3)) AS duplicate,
            EXISTS (SELECT 1 FROM platform_identity_emails WHERE project_id = ?1 AND email = ?3) AS identity",
        )
        .bind_refs([&D1Type::Text(&grant.project), &D1Type::Text(id), &D1Type::Text(email)])?
        .first::<Rejection>(None)
        .await?;
    if let Some(reason) = reason {
        if grant.limit != 0 && reason.count >= grant.limit {
            if grant.project == "console" {
                return http::error(
                    501,
                    "user_console_count_exceeded",
                    "Sign up to the console is restricted. You can contact an administrator to update console sign up restrictions by setting _APP_CONSOLE_WHITELIST_ROOT to \"disabled\".",
                );
            }
            return http::error(
                400,
                "user_count_exceeded",
                "The current project has exceeded the maximum number of users. Please check your user limit in the Appwrite console.",
            );
        }
        if reason.identity != 0 {
            return http::error(
                400,
                "general_bad_request",
                "There was an error processing your request. Please check the inputs and try again.",
            );
        }
        if reason.duplicate != 0 {
            return http::error(
                409,
                "user_already_exists",
                "A user with the same id, email, or phone already exists in this project.",
            );
        }
    }
    Denial::Unauthorized.response()
}

struct NewSession {
    user: String,
    id: String,
    credential: String,
    digest: String,
    expiry: i64,
    model: Value,
}

enum SessionAuth<'a> {
    Password(&'a PasswordRecord),
    Registration,
}

impl NewSession {
    fn new(request: &Request, grant: &Grant, user: &str, email: Option<&str>, duration: u32) -> Result<Self> {
        let (provider, factor) = if email.is_some() { ("email", "password") } else { ("anonymous", "anonymous") };
        Self::with_provider(request, grant, user, (provider, factor), email, duration, false)
    }

    fn with_provider(
        request: &Request,
        grant: &Grant,
        user: &str,
        (provider, factor): (&str, &str),
        provider_uid: Option<&str>,
        duration: u32,
        short_secret: bool,
    ) -> Result<Self> {
        let id = identifiers::unique()?;
        let secret = if short_secret { identifiers::random_hex::<32>()? } else { identifiers::random_hex::<128>()? };
        let digest = session::digest(&secret);
        let credential = session::encode(user, secret)?;
        let expiry = grant.now + i64::from(duration) * 1000;
        let now = iso(grant.now)?;
        let model = json!({ "$id": id, "$createdAt": now, "$updatedAt": now, "expire": iso(expiry)?,
            "userId": user, "provider": provider, "providerUid": provider_uid.unwrap_or_default(),
            "ip": grant.ip, "countryCode": country_code(request), "factors": [factor] });
        Ok(Self { user: user.to_owned(), id, credential, digest, expiry, model })
    }

    fn save(&self, db: &D1Database, grant: &Grant, auth: SessionAuth<'_>) -> Result<D1PreparedStatement> {
        let model = self.model.to_string();
        let (criterion, device, extra) = match auth {
            SessionAuth::Password(account) => (
                "u.password_hash = ?12 AND u.password_algorithm = ?13 AND u.password_options = ?14 AND u.password_changed_at_ms = ?15",
                devices::login_guard(10),
                vec![
                    D1Type::Text(&account.password_hash),
                    D1Type::Text(&account.password_algorithm),
                    D1Type::Text(&account.password_options),
                    D1Type::Real(account.password_changed_at_ms as f64),
                ],
            ),
            SessionAuth::Registration => ("u.registration_nonce = ?7", devices::login_guard_at(10, "?4"), Vec::new()),
        };
        db.prepare(format!(
            "INSERT INTO platform_sessions (project_id, user_id, id, secret_digest, created_at_ms, expires_at_ms, factors, response, native_session, device_id)
             SELECT p.id, u.id, ?6, ?7, ?4, ?8, 1, ?9, 1, ?10
             FROM platform_projects p JOIN platform_users u ON p.id = u.project_id
             WHERE {OPEN_PROJECT} AND u.id = ?5 AND u.enabled = 1 AND u.password_reset_required = 0 AND {criterion} AND {device}
               AND (p.sessions_invalidated_at_ms IS NULL OR ?4 > p.sessions_invalidated_at_ms) RETURNING id",
        )).bind_refs(grant.bindings().iter().chain([
            &D1Type::Text(&self.user), &D1Type::Text(&self.id), &D1Type::Text(&self.digest),
            &D1Type::Real(self.expiry as f64), &D1Type::Text(&model),
        ]).chain(devices::login_bindings(grant.device.as_ref()).iter()).chain(extra.iter()))
    }

    fn upgrade_credentials(
        &self,
        db: &D1Database,
        grant: &Grant,
        user: &PasswordRecord,
        hash: Option<&str>,
        breach: Option<bool>,
    ) -> Result<D1PreparedStatement> {
        db.prepare(r#"UPDATE platform_users AS u SET password_hash = coalesce(?5, password_hash),
                password_algorithm = iif(?5 IS NULL, password_algorithm, 'argon2'),
                password_options = iif(?5 IS NULL, password_options, ?6),
                account_profile = CASE WHEN ?7 IS NOT NULL AND json_extract(account_profile, '$.passwordPwned') IS NOT ?7
                     THEN json_set(account_profile, '$.passwordPwned', json(iif(?7 = 1, 'true', 'false')), '$."$updatedAt"', ?8)
                     ELSE account_profile END
              WHERE u.project_id = ?1 AND u.id = ?2 AND u.password_hash = ?3
                AND EXISTS (SELECT 1 FROM platform_sessions s WHERE s.project_id = ?1 AND s.user_id = ?2 AND s.id = ?4)"#,
        ).bind_refs([
            &D1Type::Text(&grant.project), &D1Type::Text(&self.user), &D1Type::Text(&user.password_hash),
            &D1Type::Text(&self.id), &hash.map_or(D1Type::Null, D1Type::Text), &D1Type::Text(password::current_options()),
            &breach.map_or(D1Type::Null, |value| D1Type::Integer(i32::from(value))), &D1Type::Text(&iso(grant.now)?),
        ])
    }

    fn attach(
        &self,
        db: &D1Database,
        grant: &Grant,
        statements: &mut Vec<D1PreparedStatement>,
    ) -> Result<Option<Attachment>> {
        grant
            .device
            .as_ref()
            .map(|device| {
                Attachment::prepare(
                    db,
                    &grant.project,
                    device,
                    (&self.user, &self.id, &self.digest),
                    self.expiry,
                    grant.now,
                    statements,
                )
            })
            .transpose()
    }

    fn response(
        &self,
        request: &Request,
        env: &Env,
        grant: &Grant,
        name: &str,
        attachment: Option<Attachment>,
        results: &[worker::d1::D1Result],
    ) -> Result<Response> {
        self.response_with_secret(request, env, grant, name, attachment, results, grant.key.is_some())
    }

    fn response_with_secret(
        &self,
        request: &Request,
        env: &Env,
        grant: &Grant,
        name: &str,
        attachment: Option<Attachment>,
        results: &[worker::d1::D1Result],
        reveal: bool,
    ) -> Result<Response> {
        let locale = env.var("APP_LOCALE")?.to_string();
        let data = self.model.as_object().expect("new session model is an object").clone();
        let mut data = sessions::render(request, &locale, &self.user, name, data, true)?;
        if reveal {
            data["secret"] = json!(self.credential);
        }
        let mut response = sessions::private_json(&data, 201)?;
        session::headers(&mut response, request, &grant.project, Some(&self.credential), self.expiry)?;
        if let Some(attachment) = attachment {
            attachment.headers(request, &mut response, &grant.project, results.last())?;
        }
        Ok(response)
    }
}

pub(crate) fn account_profile(id: &str, name: &str, email: Option<&str>, timestamp: i64) -> Result<Value> {
    let now = iso(timestamp)?;
    let targets =
        if let Some(address) = email { vec![contact_target(id, "email", address, &now)?] } else { Vec::new() };
    Ok(json!({"$id": id, "$createdAt": now, "$updatedAt": now, "name": name, "registration": now,
         "status": true, "labels": [], "passwordUpdate": email.map(|_| now.as_str()).unwrap_or_default(),
         "email": email.unwrap_or_default(), "phone": "", "emailVerification": false, "phoneVerification": false,
         "mfa": false, "prefs": {}, "targets": targets, "accessedAt": now, "impersonator": false,
         "impersonatorUserId": null, "passwordPwned": null }))
}

pub(crate) fn contact_target(user: &str, provider: &str, address: &str, stamp: &str) -> Result<Value> {
    Ok(json!({ "$id": identifiers::unique()?, "$createdAt": stamp, "$updatedAt": stamp,
        "name": "", "userId": user, "providerId": null, "providerType": provider, "identifier": address, "expired": false }))
}

pub(crate) fn valid_email(value: &str) -> Option<Email> {
    if value.is_empty() || value != value.trim() || !value.bytes().all(|byte| (32..=126).contains(&byte)) {
        return None;
    }
    let email = Email::new(value).ok()?;
    email.is_valid().then_some(email)
}

pub(crate) fn email_policy(
    email: &Email,
    policy: &Policy,
) -> Result<std::result::Result<Map<String, Value>, Response>> {
    let (Ok(domain), Ok(canonical)) = (Domain::new(email.domain()), email.canonical()) else {
        return Ok(Err(http::error(400, "general_invalid_email", "Value must be a valid email address.")?));
    };
    let canonical = canonical.address();
    let is_canonical = canonical == email.get();
    let lists = Lists::global();
    let is_disposable = lists.is_disposable(email.domain(), domain.registerable().as_bytes());
    let is_free = lists.is_on_free_list(email.domain()) && !is_disposable;
    let is_corporate = !is_free && !is_disposable;
    let failure = if policy.disposable_emails && is_disposable {
        Some((
            "user_email_disposable",
            "Disposable email addresses are not allowed. Please use a permanent email address.",
        ))
    } else if policy.canonical_emails && !is_canonical {
        Some((
            "user_email_not_canonical",
            "This email address must already be in its canonical form. Please remove aliases, tags, or provider-specific variations and try again.",
        ))
    } else if policy.free_emails && is_free {
        Some((
            "user_email_free",
            "Free email addresses are not allowed. Please use a business or custom-domain email address.",
        ))
    } else if policy.corporate_emails && !is_corporate {
        Some((
            "user_email_not_corporate",
            "Only corporate email addresses are allowed. Please use a work email address and try again.",
        ))
    } else {
        None
    };
    if let Some((code, message)) = failure {
        return Ok(Err(http::error(400, code, message)?));
    }
    let metadata = json!({ "emailCanonical": String::from_utf8_lossy(&canonical), "emailIsCanonical": is_canonical,
        "emailIsDisposable": is_disposable, "emailIsFree": is_free, "emailIsCorporate": is_corporate });
    Ok(Ok(metadata.as_object().expect("email metadata is an object").clone()))
}

fn whitelisted_email(env: &Env, email: &Email) -> bool {
    let allowed = env_list(env, "_APP_CONSOLE_WHITELIST_EMAILS");
    allowed.is_empty()
        || allowed.iter().any(|value| {
            value.as_bytes() == email.get()
                || value.strip_prefix("*@").is_some_and(|domain| domain.as_bytes() == email.domain())
        })
}

fn env_list(env: &Env, name: &str) -> Vec<String> {
    env.var(name)
        .ok()
        .map(|value| {
            value.to_string().split(',').map(str::trim).filter(|item| !item.is_empty()).map(str::to_owned).collect()
        })
        .unwrap_or_default()
}

pub(super) fn country_code(request: &Request) -> String {
    request
        .cf()
        .and_then(|cf| cf.country())
        .filter(|country| country != "XX" && country != "T1")
        .map_or_else(|| "--".to_owned(), |country| country.to_ascii_lowercase())
}

pub(super) fn invalid_credentials() -> Result<Response> {
    http::error(401, "user_invalid_credentials", "Invalid credentials. Please check the email and password.")
}

pub(super) fn inserted(results: &[worker::d1::D1Result]) -> Result<bool> {
    let result =
        results.first().ok_or_else(|| worker::Error::RustError("missing authentication mutation result".into()))?;
    Ok(!result.results::<Value>()?.is_empty())
}
