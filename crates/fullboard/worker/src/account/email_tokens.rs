mod delivery;

use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::{Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result, Url,
    d1::{D1Database, D1Type},
};

use super::{
    abuse::{Kind, Reservation},
    authenticate::valid_email,
    input, invalid_parameter, iso, password,
    policy::{self, Policy},
    sessions::private_json,
    tokens::{fingerprint, fingerprints, invalid_token, key_version, model},
};
use crate::{
    access::{self, Access, Denial, Scope},
    auth_secrets,
    databases::valid_id,
    email, http, identifiers,
    session::{ACTIVE_ACCOUNT, SessionUser},
};

pub(crate) use delivery::maintain;
const OPEN: &str = "p.rest_enabled = 1 AND p.account_enabled = 1";
const CLAIM: &str = "SELECT 1 FROM platform_users WHERE project_id=?1 AND id=?2 AND security_mutation_id=?3";

#[derive(Clone, Copy)]
pub struct Route {
    recovery: bool,
    otp: bool,
    issue: bool,
}

impl Route {
    pub fn lookup(method: &Method, path: &str) -> Option<Self> {
        let (recovery, otp) = match path {
            "/v1/account/recovery" => (true, false),
            "/v1/account/recovery/otp" => (true, true),
            "/v1/account/verification" | "/v1/account/verifications/email" => (false, false),
            "/v1/account/verifications/email/otp" => (false, true),
            _ => return None,
        };
        let issue = match method {
            Method::Post => true,
            Method::Put => false,
            _ => return None,
        };
        Some(Self { recovery, otp, issue })
    }

    fn kind(self) -> &'static str {
        match (self.recovery, self.otp) {
            (true, false) => "recovery",
            (true, true) => "recoveryOtp",
            (false, false) => "verification",
            (false, true) => "verificationOtp",
        }
    }

    pub async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        let scope = match (self.recovery, self.issue) {
            (true, _) => Scope::SessionsWrite,
            (false, true) => Scope::Account,
            (false, false) => Scope::Public,
        };
        let (project, session, key) = match access::require(request, env, scope).await? {
            Access::Granted { project, session, key_digest } => (project, session, key_digest),
            Access::Denied(denial) => return denial.response(),
        };
        let db = env.d1("PLATFORM")?;
        let context = Context { db, env, project, key };
        if self.issue {
            let issue = match input::<Issue>(request).await? {
                Ok(issue) => issue,
                Err(response) => return Ok(response),
            };
            context.issue(self, request, issue, session.as_ref()).await
        } else {
            let confirm = match input::<Confirm>(request).await? {
                Ok(confirm) => confirm,
                Err(response) => return Ok(response),
            };
            context.confirm(self, request, confirm).await
        }
    }
}

#[derive(Deserialize)]
struct Issue {
    email: Option<String>,
    url: Option<String>,
    #[serde(default)]
    phrase: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Confirm {
    user_id: String,
    secret: String,
    password: Option<String>,
}

#[derive(Deserialize)]
struct User {
    id: String,
    profile: String,
    email: Option<String>,
}

#[derive(Deserialize)]
struct Account {
    profile: String,
    policy: String,
    #[serde(flatten)]
    password: password::State,
    minimum_factors: u8,
}

#[derive(Deserialize)]
struct Token {
    id: String,
    proof_digest: String,
    response: String,
}

struct Context<'a> {
    db: D1Database,
    env: &'a Env,
    project: String,
    key: Option<String>,
}

impl Context<'_> {
    async fn issue(
        &self,
        route: Route,
        request: &Request,
        input: Issue,
        session: Option<&SessionUser>,
    ) -> Result<Response> {
        if email::sender(self.env).is_none() {
            return http::error(503, "general_smtp_disabled", "SMTP Disabled");
        }
        let Some(hosts) = self
            .db
            .prepare("SELECT platform_hosts FROM platform_projects WHERE id=?1")
            .bind_refs([&D1Type::Text(&self.project)])?
            .first::<String>(Some("platform_hosts"))
            .await?
        else {
            return Denial::ProjectNotFound.response();
        };
        let redirect = if route.otp {
            None
        } else {
            let allowed = allowed_hosts(self.env, &self.project, &hosts)?;
            let Some(url) = input.url.as_deref().and_then(|url| http::registered_redirect(url, &allowed)) else {
                return match input.url.as_deref() {
                    Some(url) => invalid_parameter("url", &crate::origin::Origin::parse(url).redirect_denial()),
                    None => invalid_parameter("url", "Redirect URL must match a registered platform hostname"),
                };
            };
            Some(url)
        };
        let email = if route.recovery {
            let Some(address) = input.email.as_deref().and_then(valid_email) else {
                return invalid_parameter("email", "Value must be a valid email address");
            };
            String::from_utf8_lossy(address.get()).to_ascii_lowercase()
        } else {
            String::new()
        };
        let identifier = session.map_or(email.as_str(), |user| user.user_id.as_str());
        let now = Date::now().as_millis();
        let kind =
            Kind::EmailProofIssue(route.kind(), if route.recovery { &email } else { identifier }, route.recovery);
        let reservation = match Reservation::acquire(
            self.env,
            &self.db,
            &self.project,
            &policy::client_ip(request)?,
            kind,
            self.key.is_some(),
            now as i64,
        )
        .await?
        {
            Ok(value) => value,
            Err(response) => return Ok(response),
        };
        let version = key_version(self.env, "_APP_OPENSSL_KEY_CURRENT");
        let proof_key = auth_secrets::instance_key(self.env, version)?;
        let column = if route.recovery { "email" } else { "id" };
        let user = self.db.prepare(format!(
            "SELECT id, account_profile AS profile, email FROM platform_users WHERE project_id=?1 AND {column}=?2 AND enabled=1"
        )).bind_refs([&D1Type::Text(&self.project), &D1Type::Text(if route.recovery { &email } else { identifier })])?
            .first::<User>(None).await?;
        if !route.recovery {
            let Some(user) = &user else { return Denial::Unauthorized.response() };
            if user.email.as_deref().is_none_or(str::is_empty) {
                return email_missing();
            }
            if serde_json::from_str::<Value>(&user.profile)?["emailVerification"] == true {
                return already_verified();
            }
        }

        let id = identifiers::unique()?;
        let expires_ms = now + if route.otp { 900_000 } else { 3_600_000 };
        let expire = iso(expires_ms as i64)?;
        let stamp = iso(now as i64)?;
        let secret =
            if route.otp { format!("{:06}", random_index(1_000_000)?) } else { identifiers::random_hex::<128>()? };
        let phrase = if route.otp && input.phrase { security_phrase()? } else { String::new() };
        let fallback = identifiers::unique()?;
        let mut user_id = user.as_ref().map_or(fallback.as_str(), |user| user.id.as_str());
        let mut response = model(&id, user_id, &stamp, &expire, &phrase);
        if let Some(user) = &user
            && let Some(address) = &user.email
        {
            let proof = fingerprint(&proof_key, version, &self.project, &user.id, route.kind(), &secret);
            let argument = redirect
                .map_or_else(|| secret.clone(), |redirect| link(redirect, &user.id, &secret, &expire).to_string());
            let envelope = auth_secrets::seal(self.env, &self.project, &user.id, "email-token", &id, &argument)?;
            let locale = crate::locale::requested_locale(request, self.env)?;
            let origin = if route.otp { email::otp_origin(request)? } else { None };
            let args = [
                D1Type::Text(&self.project),
                D1Type::Text(&user.id),
                D1Type::Null,
                D1Type::Null,
                D1Type::Real(now as f64),
                D1Type::Null,
            ];
            let auth = if route.recovery { args } else { session.map_or(args, |session| session.active_bindings(now)) };
            let restriction = if route.recovery {
                format!(
                    "AND ((?16 IS NULL AND {OPEN}) OR EXISTS (
                    SELECT 1 FROM platform_project_keys k JOIN json_each(k.scopes) s
                    WHERE k.project_id=p.id AND k.secret_digest=?16 AND s.value='sessions.write'
                      AND (k.expires_at_ms IS NULL OR k.expires_at_ms>=?5)
                ))"
                )
            } else {
                format!(
                    "AND ?16 IS NULL AND EXISTS ({ACTIVE_ACCOUNT}) AND NOT coalesce(json_extract(u.account_profile,'$.emailVerification'),0)"
                )
            };
            let body = response.to_string();
            let insert = self.db.prepare(format!(
                "INSERT INTO platform_account_tokens(project_id,user_id,id,kind,proof_digest,destination,expires_at_ms,response,envelope,locale,delivery_state,code_origin)
                 SELECT ?1,?2,?7,?8,?9,?10,?11,?12,?13,?14,'pending',?17
                 FROM platform_users u JOIN platform_projects p ON p.id=u.project_id
                 WHERE u.project_id=?1 AND u.id=?2 AND u.email=?10 AND u.enabled=1
                   AND p.platform_hosts=?15 {restriction} RETURNING id"
            )).bind_refs(auth.iter().chain([
                &D1Type::Text(&id), &D1Type::Text(route.kind()), &D1Type::Text(&proof),
                &D1Type::Text(address), &D1Type::Real(expires_ms as f64), &D1Type::Text(&body),
                &D1Type::Text(&envelope), &D1Type::Text(&locale), &D1Type::Text(&hosts), &self.key.as_deref().map_or(D1Type::Null, D1Type::Text),
                &origin.as_deref().map_or(D1Type::Null, D1Type::Text),
            ]))?;
            let event = self.db.prepare(
                "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
                 SELECT project_id,user_id,?4,?5,'user/'||user_id,response,?6 FROM platform_account_tokens
                 WHERE (project_id,user_id,id)=(?1,?2,?3)"
            ).bind_refs([
                self.project.as_str(), &user.id, &id, &event_name(route, &user.id, &id, "create"),
                &audit(route, "create"), &stamp,
            ].map(D1Type::Text).iter())?;
            let results = self.db.batch(vec![insert, event]).await?;
            if results.first().map(|result| result.results::<Value>()).transpose()?.is_none_or(|rows| rows.is_empty()) {
                if !route.recovery {
                    return email_missing();
                }
                user_id = &fallback;
                response = model(&id, user_id, &stamp, &expire, &phrase);
            }
        }
        if route.recovery
            && let Some(key) = &self.key
            && self
                .db
                .prepare(
                    "SELECT 1 AS ok FROM platform_project_keys k JOIN json_each(k.scopes) s
                WHERE k.project_id=?1 AND k.secret_digest=?2 AND s.value='users.write'
                  AND (k.expires_at_ms IS NULL OR k.expires_at_ms>=?3)",
                )
                .bind_refs([
                    &D1Type::Text(&self.project),
                    &D1Type::Text(key),
                    &D1Type::Real(Date::now().as_millis() as f64),
                ])?
                .first::<u8>(Some("ok"))
                .await?
                == Some(1)
        {
            response["secret"] = json!(secret);
        }
        let mut response = private_json(&response, 201)?;
        reservation.headers(&mut response)?;
        Ok(response)
    }

    async fn confirm(&self, route: Route, request: &Request, input: Confirm) -> Result<Response> {
        if !valid_id(&input.user_id) {
            return invalid_parameter("userId", "Value must be a valid UID");
        }
        if input.secret.is_empty() || input.secret.len() > 256 {
            return invalid_parameter("secret", "Value must contain between 1 and 256 characters");
        }
        let now = Date::now().as_millis();
        let scope = match route.kind() {
            "recovery" => "recovery-link-proof",
            "recoveryOtp" => "recovery-otp-proof",
            "verification" => "verification-link-proof",
            _ => "verification-otp-proof",
        };
        let reservation = match Reservation::acquire(
            self.env,
            &self.db,
            &self.project,
            &policy::client_ip(request)?,
            Kind::EmailProofConfirm(scope, &input.user_id),
            false,
            now as i64,
        )
        .await?
        {
            Ok(value) => value,
            Err(response) => return Ok(response),
        };
        let Some(account) = self
            .db
            .prepare(
                "SELECT u.account_profile AS profile,p.auth_policy AS policy,password_hash,password_history,
                    password_algorithm,password_options,password_changed_at_ms,minimum_factors
             FROM platform_users u JOIN platform_projects p ON p.id=u.project_id
             WHERE u.project_id=?1 AND u.id=?2 AND u.enabled=1",
            )
            .bind_refs([self.project.as_str(), &input.user_id].map(D1Type::Text).iter())?
            .first::<Account>(None)
            .await?
        else {
            return http::error(404, "user_not_found", "User with the requested ID could not be found.");
        };
        let policy: Policy = serde_json::from_str(&account.policy)?;
        let password = input.password.as_deref().unwrap_or_default();
        if route.recovery && !policy.password_format(password) {
            return invalid_parameter("password", "Password does not meet the project's strength requirements");
        }
        let proofs =
            serde_json::to_string(&fingerprints(self.env, &self.project, &input.user_id, route.kind(), &input.secret))?;
        let row = self
            .db
            .prepare(
                "SELECT t.id,t.proof_digest,t.response FROM platform_account_tokens t
             JOIN platform_users u ON (u.project_id,u.id)=(t.project_id,t.user_id)
             WHERE t.project_id=?1 AND t.user_id=?2 AND t.kind=?3 AND t.expires_at_ms>=?4
               AND t.proof_digest IN (SELECT value FROM json_each(?5)) AND t.destination=u.email
             ORDER BY t.expires_at_ms DESC,t.id DESC LIMIT 1",
            )
            .bind_refs([
                &D1Type::Text(&self.project),
                &D1Type::Text(&input.user_id),
                &D1Type::Text(route.kind()),
                &D1Type::Real(now as f64),
                &D1Type::Text(&proofs),
            ])?
            .first::<Token>(None)
            .await?;
        let Some(token) = row else { return invalid_token() };
        let mut profile: Value = serde_json::from_str(&account.profile)?;
        let guarded = account.minimum_factors > 1;
        let claim = route.recovery && !guarded && profile["emailVerification"] != true;
        let replacement = if route.recovery {
            match account.password.replacement(self.env, &policy, &input.user_id, &profile, password)? {
                Ok(replacement) => Some(replacement),
                Err(response) => return Ok(response),
            }
        } else {
            None
        };
        if !route.recovery || !guarded {
            profile["emailVerification"] = json!(true);
        }
        if claim {
            profile["phone"] = json!("");
            profile["phoneVerification"] = json!(false);
            profile["mfa"] = json!(false);
            if let Some(targets) = profile["targets"].as_array_mut() {
                targets.retain(|target| target["providerType"] == "email");
            }
        }
        let fresh = Date::now().as_millis();
        let stamp = iso(fresh as i64)?;
        if let Some(replacement) = &replacement {
            profile["passwordUpdate"] = json!(stamp);
            profile["passwordPwned"] = replacement.breach.clone();
        }
        profile["$updatedAt"] = json!(stamp);
        let new_profile = profile.to_string();
        let nonce = identifiers::mutation_token()?;
        let args = [self.project.as_str(), &input.user_id, &nonce].map(D1Type::Text);
        let update = self
            .db
            .prepare(
                "UPDATE platform_users AS u SET security_mutation_id=?3,account_profile=?4,
               password_hash=coalesce(?5,password_hash),password_history=?6,
               password_changed_at_ms=CASE WHEN ?5 IS NOT NULL THEN ?7 ELSE password_changed_at_ms END,
               password_algorithm=CASE WHEN ?5 IS NOT NULL THEN 'argon2' ELSE password_algorithm END,
               password_options=CASE WHEN ?5 IS NOT NULL THEN ?8 ELSE password_options END,
               minimum_factors=CASE WHEN json_extract(?4,'$.mfa') AND
                  (json_extract(?4,'$.emailVerification') OR json_extract(?4,'$.phoneVerification')
                   OR EXISTS (SELECT 1 FROM platform_mfa WHERE project_id=?1 AND user_id=?2 AND totp_verified=1))
                   THEN 2 ELSE 1 END
             WHERE project_id=?1 AND id=?2 AND enabled=1 AND account_profile=?9 AND password_hash IS ?10
               AND password_history=?11 AND minimum_factors=?12
               AND EXISTS (SELECT 1 FROM platform_projects p WHERE p.id=?1 AND p.auth_policy=?13
                   AND ((?17 IS NULL AND p.rest_enabled=1 AND p.account_enabled=1) OR EXISTS (
                       SELECT 1 FROM platform_project_keys k WHERE k.project_id=p.id AND k.secret_digest=?17
                         AND (k.expires_at_ms IS NULL OR k.expires_at_ms>=?7)
                         AND (?16 IN ('verification','verificationOtp')
                              OR 'sessions.write' IN (SELECT value FROM json_each(k.scopes)))
                   )))
               AND EXISTS (SELECT 1 FROM platform_account_tokens t WHERE t.project_id=?1 AND t.user_id=?2 AND t.id=?14
                       AND t.proof_digest=?15 AND t.kind=?16 AND t.expires_at_ms>=?7 AND t.destination=u.email)
             RETURNING id",
            )
            .bind_refs(args.iter().chain([
                &D1Type::Text(&new_profile),
                &replacement.as_ref().map_or(D1Type::Null, |next| D1Type::Text(&next.hash)),
                &D1Type::Text(replacement.as_ref().map_or(&account.password.password_history, |next| &next.history)),
                &D1Type::Real(fresh as f64),
                &D1Type::Text(password::current_options()),
                &D1Type::Text(&account.profile),
                &account.password.password_hash.as_deref().map_or(D1Type::Null, D1Type::Text),
                &D1Type::Text(&account.password.password_history),
                &D1Type::Integer(i32::from(account.minimum_factors)),
                &D1Type::Text(&account.policy),
                &D1Type::Text(&token.id),
                &D1Type::Text(&token.proof_digest),
                &D1Type::Text(route.kind()),
                &self.key.as_deref().map_or(D1Type::Null, D1Type::Text),
            ]))?;
        let consume = self
            .db
            .prepare(format!(
                "DELETE FROM platform_account_tokens WHERE project_id=?1 AND user_id=?2 AND EXISTS ({CLAIM})
               AND (id=?4 OR ?5=1 OR (?6=1 AND kind IN ('recovery','recoveryOtp'))
                    OR (kind=?7 AND proof_digest IN (SELECT value FROM json_each(?8))))"
            ))
            .bind_refs(args.iter().chain([
                &D1Type::Text(&token.id),
                &D1Type::Integer(i32::from(claim)),
                &D1Type::Integer(i32::from(route.recovery)),
                &D1Type::Text(route.kind()),
                &D1Type::Text(&proofs),
            ]))?;
        let mut statements = vec![update, consume];
        if claim || (route.recovery && policy.invalidate_sessions.unwrap_or(true)) {
            for table in ["platform_sessions", "platform_mfa_challenges"] {
                statements.push(
                    self.db
                        .prepare(format!("DELETE FROM {table} WHERE project_id=?1 AND user_id=?2 AND EXISTS ({CLAIM})"))
                        .bind_refs(args.iter())?,
                );
            }
        }
        if claim {
            for table in super::identities::OWNED_TABLES.into_iter().chain(super::passkeys::OWNED_TABLES) {
                statements.push(
                    self.db
                        .prepare(format!("DELETE FROM {table} WHERE project_id=?1 AND user_id=?2 AND EXISTS ({CLAIM})"))
                        .bind_refs(args.iter())?,
                );
            }
            statements.push(
                self.db
                    .prepare(format!(
                        "UPDATE platform_mfa SET totp_id=NULL,totp_secret=NULL,totp_verified=0,totp_step=-1,
                    recovery_codes='[]',revision=revision+1,mutation_id=?3
                 WHERE project_id=?1 AND user_id=?2 AND EXISTS ({CLAIM})"
                    ))
                    .bind_refs(args.iter())?,
            );
        }
        statements.push(
            self.db
                .prepare(format!(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT ?1,?2,?4,?5,'user/'||?2,?6,?7 WHERE EXISTS ({CLAIM})"
        ))
                .bind_refs(args.iter().chain([
                    &D1Type::Text(&event_name(route, &input.user_id, &token.id, "update")),
                    &D1Type::Text(&audit(route, "update")),
                    &D1Type::Text(&token.response),
                    &D1Type::Text(&stamp),
                ]))?,
        );
        if !route.recovery || claim {
            statements.push(
                self.db
                    .prepare(format!(
                        "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
                         SELECT ?1,?2,'users.'||?2||'.email.verified','verification.verified','user/'||?2,
                                json_object('userId',?2),?4 WHERE EXISTS ({CLAIM})"
                    ))
                    .bind_refs(args.iter().chain([&D1Type::Text(&stamp)]))?,
            );
        }
        let results = self.db.batch(statements).await?;
        if results.first().map(|result| result.results::<Value>()).transpose()?.is_none_or(|rows| rows.is_empty()) {
            return invalid_token();
        }
        let mut response = private_json(&serde_json::from_str(&token.response)?, 200)?;
        reservation.headers(&mut response)?;
        Ok(response)
    }
}

pub(super) fn link(mut url: Url, user: &str, secret: &str, expire: &str) -> Url {
    let fields = ["userId", "secret", "expire"];
    let previous = url
        .query_pairs()
        .filter(|(key, _)| !fields.contains(&key.as_ref()))
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect::<Vec<_>>();
    url.set_query(None);
    url.query_pairs_mut().extend_pairs(previous).extend_pairs(fields.into_iter().zip([user, secret, expire]));
    url
}

pub(super) fn allowed_hosts(env: &Env, project: &str, hosts: &str) -> Result<Vec<String>> {
    let mut hosts: Vec<String> = serde_json::from_str(hosts)?;
    if project == "console"
        && let Ok(configured) = env.var("_APP_CONSOLE_HOSTNAMES")
    {
        hosts.extend(
            configured.to_string().split(',').map(str::trim).filter(|host| !host.is_empty()).map(str::to_owned),
        );
    }
    Ok(hosts)
}

pub(super) fn console_magic_url(env: &Env, request_port: Option<u16>) -> Option<Url> {
    let configured = env.var("_APP_CONSOLE_URL").ok().map(|value| value.to_string()).filter(|url| !url.is_empty());
    let explicit = configured.is_some();
    let base = configured.unwrap_or_else(|| crate::origin::default_console_url(env));
    let mut url = Url::parse(&format!("{}/auth/magic-url", base.trim_end_matches('/'))).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.host_str().is_none()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    if !explicit && request_port.is_some() {
        url.set_port(request_port).ok()?;
    }
    Some(url)
}

pub(super) fn random_index(size: u32) -> Result<u32> {
    let threshold = size.wrapping_neg() % size;
    loop {
        let mut bytes = [0; 4];
        getrandom::fill(&mut bytes).map_err(|error| worker::Error::RustError(error.to_string()))?;
        let value = u32::from_le_bytes(bytes);
        if value >= threshold {
            return Ok(value % size);
        }
    }
}

pub(super) fn security_phrase() -> Result<String> {
    static WORDS: LazyLock<[Vec<&'static str>; 2]> = LazyLock::new(|| {
        serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/auth-phrases.json"))).expect("compiled word lists")
    });
    let adjective = WORDS[0][random_index(WORDS[0].len() as u32)? as usize];
    let noun = WORDS[1][random_index(WORDS[1].len() as u32)? as usize];
    Ok(format!("{adjective} {noun}"))
}

fn event_name(route: Route, user: &str, id: &str, action: &str) -> String {
    let group = if route.recovery { "recovery" } else { "verification" };
    format!("users.{user}.{group}.{id}.{action}")
}

fn audit(route: Route, action: &str) -> String {
    let group = if route.recovery { "recovery" } else { "verification" };
    format!("{group}.{action}")
}

fn email_missing() -> Result<Response> {
    http::error(400, "user_email_not_found", "User email could not be found.")
}

fn already_verified() -> Result<Response> {
    http::error(409, "user_email_already_verified", "User email is already verified")
}
