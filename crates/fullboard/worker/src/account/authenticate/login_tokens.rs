use base64::{Engine, engine::general_purpose::STANDARD_PAD_INDIFFERENT};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use worker::{
    Date, Env, Method, Request, Response, Result, Url,
    d1::{D1Database, D1Type},
};

use super::{
    Grant, NewSession, OPEN_PROJECT, account_profile, country_code, create_user, email_policy, env_list, inserted,
    oauth2_proofs, rejection,
};
use crate::{
    access::{self, Access, Denial, Scope},
    account::{
        abuse::{Kind, Reservation},
        authenticate::valid_email,
        devices, email_tokens, input, invalid_parameter, iso, password,
        policy::{self, Policy},
        sessions::private_json,
        tokens,
    },
    auth_secrets,
    databases::valid_id,
    email, http, identifiers,
};

const CLAIM: &str = "SELECT 1 FROM platform_users WHERE project_id=?1 AND id=?2 AND security_mutation_id=?3";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::account) enum ExchangeMode {
    SessionToken,
    MagicUrl,
    Phone,
}

#[derive(Clone, Copy)]
pub(in crate::account) enum Route {
    Issue(EmailToken),
    Exchange { mode: ExchangeMode },
}

#[derive(Clone, Copy)]
pub(in crate::account) enum EmailToken {
    Code,
    MagicUrl,
}

impl EmailToken {
    fn kind(self) -> &'static str {
        match self {
            Self::Code => "loginOtp",
            Self::MagicUrl => "magicUrl",
        }
    }

    fn settings(self, policy: &Policy) -> (bool, &'static str, i64, u32) {
        match self {
            Self::Code => (policy.email_otp.unwrap_or(true), "Email OTP", 900_000, 10),
            Self::MagicUrl => (policy.magic_url.unwrap_or(true), "Magic URL", 3_600_000, 60),
        }
    }
}

#[derive(Deserialize)]
struct Project {
    auth_policy: String,
    platform_hosts: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Issue {
    #[serde(default)]
    user_id: String,
    email: String,
    url: Option<String>,
    #[serde(default)]
    phrase: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Exchange {
    user_id: String,
    secret: String,
}

#[derive(Deserialize)]
struct VerifiedToken {
    id: String,
    kind: String,
    proof_digest: String,
    destination: Option<String>,
    account_profile: String,
    minimum_factors: u8,
}

impl Route {
    pub(in crate::account) fn lookup(method: &Method, path: &str) -> Option<Self> {
        match (method, path) {
            (Method::Post, "/v1/account/tokens/email") => Some(Self::Issue(EmailToken::Code)),
            (Method::Post, "/v1/account/tokens/magic-url" | "/v1/account/sessions/magic-url") => {
                Some(Self::Issue(EmailToken::MagicUrl))
            }
            (Method::Post, "/v1/account/sessions/token") => Some(Self::Exchange { mode: ExchangeMode::SessionToken }),
            (Method::Put, "/v1/account/sessions/magic-url") => Some(Self::Exchange { mode: ExchangeMode::MagicUrl }),
            (Method::Put, "/v1/account/sessions/phone") => Some(Self::Exchange { mode: ExchangeMode::Phone }),
            _ => None,
        }
    }

    pub(in crate::account) async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        let (project, key, active) = match access::require(request, env, Scope::SessionsWrite).await? {
            Access::Granted { project, session, key_digest } => (project, key_digest, session.is_some()),
            Access::Denied(denial) => return denial.response(),
        };
        let db = env.d1("PLATFORM")?;
        let exchanging = matches!(self, Self::Exchange { .. });
        let device = if exchanging { devices::resolve(request, &db, &project).await? } else { None };
        if active && exchanging && device.is_none() {
            return http::error(
                401,
                "user_session_already_exists",
                "Creation of a session is prohibited when a session is active.",
            );
        }
        if project == "console"
            && env_list(env, "_APP_CONSOLE_COUNTRIES_DENYLIST")
                .iter()
                .any(|country| country.eq_ignore_ascii_case(&country_code(request)))
        {
            return http::error(
                451,
                "general_region_access_denied",
                "Your location is not supported due to legal requirements.",
            );
        }
        let Some(Project { auth_policy, platform_hosts }) = db
            .prepare("SELECT auth_policy,platform_hosts FROM platform_projects WHERE id=?1")
            .bind_refs([&D1Type::Text(&project)])?
            .first::<Project>(None)
            .await?
        else {
            return Denial::ProjectNotFound.response();
        };
        let policy: Policy = serde_json::from_str(&auth_policy)?;
        let grant = Grant {
            limit: policy.limit.unwrap_or(0),
            project,
            key,
            policy,
            policy_document: auth_policy,
            now: Date::now().as_millis() as i64,
            ip: policy::client_ip(request)?,
            device,
        };
        match self {
            Self::Issue(method) => issue(request, env, &db, &grant, method, &platform_hosts).await,
            Self::Exchange { mode } => exchange(request, env, &db, grant, mode).await,
        }
    }
}

async fn issue(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant,
    method: EmailToken,
    hosts: &str,
) -> Result<Response> {
    let (enabled, label, ttl, maximum_attempts) = method.settings(&grant.policy);
    if !enabled && grant.key.is_none() {
        return http::error(
            501,
            "user_auth_method_unsupported",
            &format!("{label} authentication is disabled for this project"),
        );
    }
    let input = match input::<Issue>(request).await? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    if input.user_id != "unique()" && !valid_id(&input.user_id) {
        return invalid_parameter("userId", "Value is not a valid identifier");
    }
    let Some(address) = valid_email(&input.email) else {
        return invalid_parameter("email", "Value must be a valid email address");
    };
    let address_text = String::from_utf8_lossy(address.get()).to_ascii_lowercase();
    let redirect = match method {
        EmailToken::Code => None,
        EmailToken::MagicUrl => {
            let url = match input.url.as_deref().filter(|url| !url.is_empty()) {
                Some(url) => http::registered_redirect(url, &email_tokens::allowed_hosts(env, &grant.project, hosts)?),
                None => email_tokens::console_magic_url(env, request.url()?.port()),
            };
            let Some(url) = url else {
                // `Appwrite\Network\Validator\Redirect::getDescription()`.
                let raw = input.url.as_deref().unwrap_or_default();
                return invalid_parameter("url", &crate::origin::Origin::parse(raw).redirect_denial());
            };
            Some(url)
        }
    };
    if email::sender(env).is_none() {
        return http::error(503, "general_smtp_disabled", "SMTP disabled");
    }
    let kind = method.kind();
    let reservation = match Reservation::acquire(
        env,
        db,
        &grant.project,
        &grant.ip,
        Kind::LoginEmailIssue(kind, &address_text, maximum_attempts),
        grant.key.is_some(),
        grant.now,
    )
    .await?
    {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let existing = db
        .prepare("SELECT id FROM platform_users WHERE project_id=?1 AND email=?2")
        .bind_refs([grant.project.as_str(), address_text.as_str()].map(D1Type::Text).iter())?
        .first::<String>(Some("id"))
        .await?;
    let stamp = iso(grant.now)?;
    let expiry = grant.now + ttl;
    let expires = iso(expiry)?;
    let mut statements = Vec::new();
    let new_user = existing.is_none();
    let user = if let Some(existing) = existing {
        existing
    } else {
        let user = if input.user_id == "unique()" { identifiers::unique()? } else { input.user_id };
        let metadata = match email_policy(&address, &grant.policy)? {
            Ok(value) => value,
            Err(response) => return Ok(response),
        };
        let mut profile = account_profile(&user, "", Some(&address_text), grant.now)?;
        profile.as_object_mut().expect("account profile is an object").extend(metadata);
        profile["passwordUpdate"] = json!("");
        if matches!(method, EmailToken::MagicUrl) {
            profile["targets"] = json!([]);
        }
        statements.push(create_user(db, grant, &profile, Some(&address_text), None, None, Some(hosts))?);
        user
    };
    let secret = match method {
        EmailToken::Code => format!("{:06}", email_tokens::random_index(1_000_000)?),
        EmailToken::MagicUrl => identifiers::random_hex::<32>()?,
    };
    let phrase = if input.phrase { email_tokens::security_phrase()? } else { String::new() };
    let id = identifiers::unique()?;
    let version = tokens::key_version(env, "_APP_OPENSSL_KEY_CURRENT");
    let fingerprint =
        tokens::fingerprint(&auth_secrets::instance_key(env, version)?, version, &grant.project, &user, kind, &secret);
    let content = redirect.map_or_else(|| secret.clone(), |url| link(url, &grant.project, &user, &secret, &expires));
    let envelope = auth_secrets::seal(env, &grant.project, &user, "email-token", &id, &content)?;
    let locale = crate::locale::requested_locale(request, env)?;
    let origin = if matches!(method, EmailToken::Code) { email::otp_origin(request)? } else { None };
    let mut model = tokens::model(&id, &user, &stamp, &expires, &phrase);
    let payload = model.to_string();
    statements.push(db.prepare(format!(
        "INSERT INTO platform_account_tokens(project_id,user_id,id,kind,proof_digest,destination,expires_at_ms,response,envelope,locale,delivery_state,code_origin)
         SELECT p.id,u.id,?5,?6,?7,?8,?9,?10,?11,?12,iif(u.enabled=1,'pending','failed'),?16
         FROM platform_projects p JOIN platform_users u ON u.project_id=p.id AND u.id=?13 AND u.email=?8
         WHERE {OPEN_PROJECT} AND p.platform_hosts=?14 AND (?15=0 OR changes()=1) RETURNING id",
    )).bind_refs(grant.bindings().iter().chain([
        &D1Type::Text(&id), &D1Type::Text(kind), &D1Type::Text(&fingerprint), &D1Type::Text(&address_text),
        &D1Type::Real(expiry as f64), &D1Type::Text(&payload), &D1Type::Text(&envelope), &D1Type::Text(&locale),
        &D1Type::Text(&user), &D1Type::Text(hosts), &D1Type::Integer(i32::from(new_user)),
        &origin.as_deref().map_or(D1Type::Null, D1Type::Text),
    ]))?);
    statements.push(
        db.prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT project_id,user_id,'','session.create','user/'||user_id,response,?4 FROM platform_account_tokens
         WHERE (project_id,user_id,id)=(?1,?2,?3)",
        )
        .bind_refs([grant.project.as_str(), &user, &id, &stamp].map(D1Type::Text).iter())?,
    );
    let rows = db.batch(statements).await?;
    if !inserted(&rows[usize::from(new_user)..])? {
        if new_user && matches!(method, EmailToken::MagicUrl) && db.prepare(
            "SELECT EXISTS (SELECT 1 FROM platform_identity_emails WHERE project_id=?1 AND email=?2) AS reserved",
        ).bind_refs([grant.project.as_str(), address_text.as_str()].map(D1Type::Text).iter())?
            .first::<u8>(Some("reserved")).await? == Some(1)
        {
            return http::error(409, "user_email_already_exists", "A user with the same email already exists in the current project.");
        }
        return rejection(db, grant, Some((&user, &address_text))).await;
    }
    if let Some(key) = grant.key.as_deref()
        && db
            .prepare(
                "SELECT 1 AS permitted FROM platform_project_keys k
             WHERE k.project_id=?1 AND k.secret_digest=?2 AND (k.expires_at_ms IS NULL OR k.expires_at_ms>=?3)
             AND EXISTS (SELECT 1 FROM json_each(k.scopes) WHERE value='users.write')",
            )
            .bind_refs([
                &D1Type::Text(&grant.project),
                &D1Type::Text(key),
                &D1Type::Real(Date::now().as_millis() as f64),
            ])?
            .first::<u8>(Some("permitted"))
            .await?
            == Some(1)
    {
        model["secret"] = json!(secret);
    }
    let mut response = private_json(&model, 201)?;
    reservation.headers(&mut response)?;
    Ok(response)
}

fn link(mut url: Url, project: &str, user: &str, secret: &str, expires: &str) -> String {
    let fields = ["userId", "secret", "expire", "project"];
    let previous = url
        .query_pairs()
        .filter(|(name, _)| !fields.contains(&name.as_ref()))
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect::<Vec<_>>();
    url.set_query(None);
    url.query_pairs_mut().extend_pairs(previous).extend_pairs(fields.into_iter().zip([user, secret, expires, project]));
    url.to_string()
}

fn supplied_secret(user: &str, value: &str) -> String {
    STANDARD_PAD_INDIFFERENT
        .decode(value)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<crate::session::Credential>(&bytes).ok())
        .filter(|credential| credential.id == user)
        .map_or_else(|| value.to_owned(), |credential| credential.secret)
}

async fn exchange(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    mut grant: Grant,
    mode: ExchangeMode,
) -> Result<Response> {
    let request_body = match input::<Exchange>(request).await? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let user = &request_body.user_id;
    if !valid_id(user) {
        return invalid_parameter("userId", "Value is not a valid identifier");
    }
    let secret = supplied_secret(user, &request_body.secret);
    let oauth2 =
        (mode == ExchangeMode::SessionToken).then(|| oauth2_proofs::Secret::open(env, &secret, grant.now)).flatten();
    if secret.is_empty() || (secret.len() > 256 && oauth2.is_none()) {
        return invalid_parameter("secret", "Value must contain between 1 and 256 characters");
    }
    let route = match mode {
        ExchangeMode::SessionToken => "session-token-proof",
        ExchangeMode::MagicUrl => "magic-url-proof",
        ExchangeMode::Phone => "phone-token-proof",
    };
    let reservation = match Reservation::acquire(
        env,
        db,
        &grant.project,
        &grant.ip,
        Kind::LoginToken(route, user),
        grant.key.is_some(),
        grant.now,
    )
    .await?
    {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    if let Some(secret) = oauth2 {
        let mut response = oauth2_proofs::redeem(request, env, db, grant, user, secret, &reservation).await?;
        reservation.headers(&mut response)?;
        return Ok(response);
    }
    let proofs = [EmailToken::Code.kind(), EmailToken::MagicUrl.kind(), "generic", "passkey"]
        .map(|kind| (kind, tokens::fingerprints(env, &grant.project, user, kind, &secret)))
        .into_iter()
        .collect::<BTreeMap<_, _>>();
    let proofs = serde_json::to_string(&proofs)?;
    // Historical digests use SHA-256. The selected row still sets the provider and
    // must carry a kind that is allowed to create a session.
    let Some(token) = db
        .prepare(
            "SELECT t.id,t.kind,t.proof_digest,t.destination,u.account_profile,u.minimum_factors
         FROM platform_login_proofs t JOIN platform_users u ON (u.project_id,u.id)=(t.project_id,t.user_id)
         WHERE t.project_id=?1 AND t.user_id=?2 AND u.enabled=1
           AND t.expires_at_ms>=?3
           AND (t.destination IS NULL OR t.destination=u.email
                OR t.destination=json_extract(u.account_profile,'$.phone'))
           AND t.proof_digest IN (SELECT value FROM json_each(?4,'$.'||t.kind))
         ORDER BY t.expires_at_ms DESC,t.id DESC LIMIT 1",
        )
        .bind_refs([
            &D1Type::Text(&grant.project),
            &D1Type::Text(user),
            &D1Type::Real(grant.now as f64),
            &D1Type::Text(&proofs),
        ])?
        .first::<VerifiedToken>(None)
        .await?
    else {
        let mut response = tokens::invalid_token()?;
        reservation.headers(&mut response)?;
        return Ok(response);
    };
    grant.now = Date::now().as_millis() as i64;
    let phone_token = token.destination.as_deref().is_some_and(|destination| destination.starts_with('+'));
    let method = match token.kind.as_str() {
        "magicUrl" => ("magic-url", "email"),
        "loginOtp" if phone_token => ("phone", "phone"),
        "loginOtp" => ("token", "email"),
        "passkey" => ("passkey", "passkey"),
        _ if phone_token => ("phone", "phone"),
        _ => ("token", "token"),
    };
    let mut candidate = NewSession::with_provider(
        request,
        &grant,
        user,
        method,
        None,
        grant.policy.duration(),
        mode == ExchangeMode::MagicUrl,
    )?;
    let with_passkey = method.1 == "passkey";
    let mut profile: Value = serde_json::from_str(&token.account_profile)?;
    let name = profile["name"].as_str().unwrap_or_default().to_owned();
    let claim = match method.1 {
        "email" => token.minimum_factors <= 1 && profile["emailVerification"] != true,
        "phone" => token.minimum_factors <= 1 && profile["phoneVerification"] != true,
        _ => false,
    };
    let stamp = iso(grant.now)?;
    if with_passkey {
        candidate.model["factors"] = json!(["passkey", "userVerification"]);
        candidate.model["mfaUpdatedAt"] = json!(stamp);
    }
    if claim {
        profile["mfa"] = json!(false);
        profile["passwordUpdate"] = json!("");
        profile["passwordPwned"] = Value::Null;
        profile["$updatedAt"] = json!(stamp);
        if method.1 == "phone" {
            profile["phoneVerification"] = json!(true);
            profile["email"] = json!("");
            profile["emailVerification"] = json!(false);
            profile["emailCanonical"] = Value::Null;
            profile["emailIsCanonical"] = Value::Null;
            profile["emailIsCorporate"] = Value::Null;
            profile["emailIsDisposable"] = Value::Null;
            profile["emailIsFree"] = Value::Null;
            if let Some(targets) = profile["targets"].as_array_mut() {
                targets.retain(|target| target["providerType"] == "sms");
            }
        } else {
            profile["emailVerification"] = json!(true);
            profile["phone"] = json!("");
            profile["phoneVerification"] = json!(false);
            if let Some(targets) = profile["targets"].as_array_mut() {
                targets.retain(|target| target["providerType"] == "email");
            }
        }
    }
    let nonce = identifiers::mutation_token()?;
    let args = [grant.project.as_str(), user, &nonce].map(D1Type::Text);
    let device = devices::login_guard(15);
    let update = db
        .prepare(format!(
            "UPDATE platform_users AS u SET security_mutation_id=?6,account_profile=?7,
             password_hash=iif(?8=1,NULL,password_hash),password_history=iif(?8=1,'[]',password_history),
             password_changed_at_ms=iif(?8=1,NULL,password_changed_at_ms),
             password_algorithm=iif(?8=1,'argon2',password_algorithm),password_options=iif(?8=1,?9,password_options),
             password_reset_required=iif(?8=1,0,password_reset_required)
         WHERE project_id=?1 AND id=?5 AND enabled=1 AND account_profile=?10 AND minimum_factors=?11
           AND EXISTS (SELECT 1 FROM platform_projects p WHERE {OPEN_PROJECT} AND {device}
               AND (p.sessions_invalidated_at_ms IS NULL OR ?4>p.sessions_invalidated_at_ms))
           AND EXISTS (SELECT 1 FROM platform_login_proofs t WHERE t.project_id=?1 AND t.user_id=?5
               AND t.id=?12 AND t.kind=?13 AND t.proof_digest=?14 AND t.expires_at_ms>=?4
               AND (t.destination IS NULL OR t.destination=u.email
                    OR t.destination=json_extract(u.account_profile,'$.phone')))
         RETURNING id",
        ))
        .bind_refs(
            grant
                .bindings()
                .iter()
                .chain([
                    &D1Type::Text(user),
                    &D1Type::Text(&nonce),
                    &D1Type::Text(&profile.to_string()),
                    &D1Type::Integer(i32::from(claim)),
                    &D1Type::Text(password::current_options()),
                    &D1Type::Text(&token.account_profile),
                    &D1Type::Integer(i32::from(token.minimum_factors)),
                    &D1Type::Text(&token.id),
                    &D1Type::Text(&token.kind),
                    &D1Type::Text(&token.proof_digest),
                ])
                .chain(devices::login_bindings(grant.device.as_ref()).iter()),
        )?;
    let consume = db
        .prepare(format!(
            "DELETE FROM platform_account_tokens WHERE project_id=?1 AND user_id=?2 AND EXISTS ({CLAIM})
         AND (?4=1 OR (kind=?6 AND (id=?5 OR proof_digest IN (
             SELECT value FROM json_each(?7,'$.'||?6)
         ))))",
        ))
        .bind_refs(args.iter().chain([
            &D1Type::Integer(i32::from(claim)),
            &D1Type::Text(&token.id),
            &D1Type::Text(&token.kind),
            &D1Type::Text(&proofs),
        ]))?;
    let mut statements = vec![update, consume];
    if with_passkey {
        statements.push(
            db.prepare(format!(
                "DELETE FROM platform_passkey_tokens
             WHERE project_id=?1 AND user_id=?2 AND EXISTS ({CLAIM}) AND
             (id=?4 OR proof_digest IN (SELECT value FROM json_each(?5,'$.passkey')))"
            ))
            .bind_refs(args.iter().chain([&D1Type::Text(&token.id), &D1Type::Text(&proofs)]))?,
        );
    }
    if claim {
        for table in ["platform_sessions", "platform_mfa_challenges"]
            .into_iter()
            .chain(crate::account::identities::OWNED_TABLES)
            .chain(crate::account::passkeys::OWNED_TABLES)
        {
            statements.push(
                db.prepare(format!("DELETE FROM {table} WHERE project_id=?1 AND user_id=?2 AND EXISTS ({CLAIM})",))
                    .bind_refs(args.iter())?,
            );
        }
        statements.push(
            db.prepare(format!(
                "UPDATE platform_mfa SET totp_id=NULL,totp_secret=NULL,totp_verified=0,totp_step=-1,
             recovery_codes='[]',revision=revision+1,mutation_id=?3
             WHERE project_id=?1 AND user_id=?2 AND EXISTS ({CLAIM})",
            ))
            .bind_refs(args.iter())?,
        );
        statements.push(
            db.prepare(format!(
                "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT ?1,?2,'users.'||?2||'.sessions.delete','','user/'||?2,json_object('userId',?2),?4
             WHERE EXISTS ({CLAIM})",
            ))
            .bind_refs(args.iter().chain([&D1Type::Text(&stamp)]))?,
        );
        if method.1 == "email" {
            statements.push(
                db.prepare(format!(
                    "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
                     SELECT ?1,?2,'users.'||?2||'.email.verified','verification.verified','user/'||?2,
                            json_object('userId',?2),?4 WHERE EXISTS ({CLAIM})"
                ))
                .bind_refs(args.iter().chain([&D1Type::Text(&stamp)]))?,
            );
        }
    }
    statements.push(db.prepare(format!(
        "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors,response,native_session,device_id,mfa_checked_at_ms)
         SELECT ?1,?2,?4,?5,?6,?7,1+?10,?8,1,?9,iif(?10=1,?6,NULL) WHERE EXISTS ({CLAIM}) RETURNING id",
    )).bind_refs(args.iter().chain([
        &D1Type::Text(&candidate.id), &D1Type::Text(&candidate.digest), &D1Type::Real(grant.now as f64),
        &D1Type::Real(candidate.expiry as f64), &D1Type::Text(&candidate.model.to_string()),
        &grant.device.as_ref().map_or(D1Type::Null, |device| D1Type::Text(&device.id)),
        &D1Type::Integer(i32::from(with_passkey)),
    ]))?);
    statements.push(reservation.release_with_session(db, user, &candidate.id)?);
    let attachment = candidate.attach(db, &grant, &mut statements)?;
    let result = db.batch(statements).await?;
    let mut response = if inserted(&result)? {
        candidate.response(request, env, &grant, &name, attachment, &result)?
    } else {
        tokens::invalid_token()?
    };
    reservation.headers(&mut response)?;
    Ok(response)
}
