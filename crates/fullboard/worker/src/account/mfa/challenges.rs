use serde::Deserialize;
use serde_json::{Value, json};
use utopia_auth::hash_equals;
use worker::{Date, Env, Method, Request, Response, Result, d1::D1Type};

use super::{
    ACTIVE, Context, Guard, Mutation, Snapshot, delivery, factors, input, internal, invalid_parameter, invalid_token,
    iso, open, private_json,
};
use crate::{
    access::{self, Access, Denial, Scope},
    account::sessions,
    collections::decode_id,
    http, identifiers,
};

const LIFETIME: i64 = 3_600_000;

#[derive(Deserialize)]
struct Challenge {
    factor: String,
    code: Option<String>,
    destination: Option<String>,
    created_at_ms: i64,
    expires_at_ms: i64,
}

pub(super) async fn create(request: &mut Request, mfa: &Context<'_>, snapshot: &Snapshot) -> Result<Response> {
    #[derive(Deserialize)]
    struct Input {
        #[serde(default)]
        factor: String,
    }
    let factor = match input::<Input>(request).await? {
        Ok(value) => value.factor,
        Err(error) => return Ok(error),
    };
    if !matches!(factor.as_str(), "totp" | "recoveryCode" | "email" | "phone" | "custom") {
        return invalid_parameter("factor", "Value must be one of (email, phone, totp, recoveryCode, custom)");
    }
    let rate = match mfa.rate("mfa-create", &mfa.user.user_id).await? {
        Ok(rate) => rate,
        Err(error) => return Ok(error),
    };
    let mut response = create_challenge(request, mfa, snapshot, &factor).await?;
    rate.headers(&mut response)?;
    Ok(response)
}

async fn create_challenge(request: &Request, mfa: &Context<'_>, snapshot: &Snapshot, factor: &str) -> Result<Response> {
    if !snapshot.enabled(factor) {
        return factor_disabled();
    }
    if factor == "phone" {
        return http::error(503, "general_phone_disabled", "Phone provider not configured");
    }
    let destination = if factor == "email" {
        if delivery::sender(mfa.env).is_none() {
            return http::error(503, "general_smtp_disabled", "SMTP disabled");
        }
        if snapshot.profile["email"].as_str().is_none_or(str::is_empty) {
            return http::error(
                400,
                "user_email_not_found",
                "The current user does not have an email address associated with their account.",
            );
        }
        match snapshot.address("email") {
            Some(address) => Some(address),
            None => return http::error(400, "user_email_not_verified", "User email is not verified"),
        }
    } else {
        None
    };
    let id = identifiers::unique()?;
    let code =
        if matches!(factor, "email" | "custom") { Some(mfa.seal("challenge", &id, &generate_code()?)?) } else { None };
    let expires = mfa.now + LIFETIME;
    let model = model(&id, &mfa.user.user_id, mfa.now, expires)?;
    let payload = model.to_string();
    let locale = crate::locale::requested_locale(request, mfa.env)?;
    let now = Date::now().as_millis();
    if mfa.user.credential_expired(now) {
        return Denial::JwtInvalid.response();
    }
    let mut arguments = mfa.bindings();
    arguments[4] = D1Type::Real(now as f64);
    let statement = mfa.db.prepare(format!(
        "INSERT INTO platform_mfa_challenges (project_id, user_id, id, factor, created_at_ms, expires_at_ms, code, destination, locale, delivery_state)
         SELECT ?1, ?2, ?6, ?7, ?14, ?8, ?9, ?10, ?11, CASE WHEN ?7 = 'email' THEN 'pending' END
         FROM platform_sessions s JOIN platform_projects p ON p.id = s.project_id
         JOIN platform_users u ON (u.project_id, u.id) = (s.project_id, s.user_id)
         WHERE {ACTIVE} AND u.account_profile = ?12 AND p.auth_policy = ?13 RETURNING id"
    )).bind_refs(arguments.iter().chain([
        &D1Type::Text(&id), &D1Type::Text(factor), &D1Type::Real(expires as f64),
        &code.as_deref().map_or(D1Type::Null, D1Type::Text), &destination.map_or(D1Type::Null,D1Type::Text),
        &D1Type::Text(&locale), &D1Type::Text(&snapshot.row.profile), &D1Type::Text(&snapshot.row.policy),
        &D1Type::Real(mfa.now as f64),
    ]))?;
    let log = mfa.db.prepare(
        "INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
         SELECT ?1, ?2, 'users.' || ?2 || '.challenges.' || ?3 || '.create', 'challenge.create', 'user/' || ?2, ?4, ?5
         WHERE EXISTS (SELECT 1 FROM platform_mfa_challenges WHERE project_id = ?1 AND user_id = ?2 AND id = ?3)",
    ).bind_refs([
        &D1Type::Text(&mfa.user.project_id), &D1Type::Text(&mfa.user.user_id), &D1Type::Text(&id),
        &D1Type::Text(&payload), &D1Type::Text(&iso(mfa.now)?),
    ])?;
    let result = mfa.db.batch(vec![statement, log]).await?;
    let changed = result.first().ok_or_else(|| internal("missing challenge creation result"))?;
    if changed.results::<Value>()?.is_empty() {
        return Denial::Unauthorized.response();
    }
    private_json(&model, 201)
}

pub(super) async fn confirm(request: &mut Request, mfa: &Context<'_>, snapshot: Snapshot) -> Result<Response> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Input {
        #[serde(default)]
        challenge_id: String,
        #[serde(default)]
        otp: String,
    }
    let data = match input::<Input>(request).await? {
        Ok(value) => value,
        Err(error) => return Ok(error),
    };
    if data.challenge_id.is_empty() || data.challenge_id.len() > 256 {
        return invalid_parameter("challengeId", "Value must contain between 1 and 256 characters");
    }
    if data.otp.is_empty() || data.otp.len() > 256 {
        return invalid_parameter("otp", "Value must contain between 1 and 256 characters");
    }
    let rate = match mfa.rate("mfa-confirm", &data.challenge_id).await? {
        Ok(rate) => rate,
        Err(error) => return Ok(error),
    };
    let mut response = redeem(request, mfa, snapshot, &data.challenge_id, &data.otp).await?;
    rate.headers(&mut response)?;
    Ok(response)
}

async fn redeem(request: &Request, mfa: &Context<'_>, mut snapshot: Snapshot, id: &str, otp: &str) -> Result<Response> {
    let Some(challenge) = read(mfa.db, &mfa.user.project_id, &mfa.user.user_id, id, mfa.now, None).await? else {
        return invalid_token();
    };
    if !snapshot.enabled(&challenge.factor) {
        return factor_disabled();
    }
    let factor = match challenge.factor.as_str() {
        "totp" => {
            if snapshot.row.totp_verified == 0 {
                return invalid_token();
            }
            let Some(step) = factors::authenticator_step(mfa, &snapshot, otp)? else {
                return invalid_token();
            };
            snapshot.row.totp_step = step;
            "totp"
        }
        "recoveryCode" => {
            let mut keep = Vec::with_capacity(snapshot.recovery.len());
            let mut spent = false;
            for item in std::mem::take(&mut snapshot.recovery) {
                let code = mfa.open("recovery", &item.id, &item.secret)?;
                if hash_equals(code.as_bytes(), otp.as_bytes()) {
                    spent = true;
                } else {
                    keep.push(item);
                }
            }
            if !spent {
                return invalid_token();
            }
            snapshot.recovery = keep;
            "recoveryCode"
        }
        "email" | "phone" | "custom" => {
            if matches!(challenge.factor.as_str(), "email" | "phone")
                && snapshot
                    .address(&challenge.factor)
                    .zip(challenge.destination.as_deref())
                    .is_none_or(|(current, saved)| current != saved)
            {
                return invalid_token();
            }
            let Some(code) = &challenge.code else {
                return invalid_token();
            };
            let code = mfa.open("challenge", id, code)?;
            if !hash_equals(code.as_bytes(), otp.as_bytes()) {
                return invalid_token();
            }
            match challenge.factor.as_str() {
                "email" => "email",
                "phone" => "phone",
                _ => "custom",
            }
        }
        _ => return invalid_token(),
    };
    let mut mutation = Mutation::new(snapshot, Guard::Session);
    mutation.verify_session = true;
    mutation.update_profile = factor == "recoveryCode";
    mutation.challenge = Some(id.to_owned());
    mutation.append.push(factor);
    let Some(updated) = mutation.commit(mfa).await? else {
        return invalid_token();
    };
    let mut model = updated.session.as_object().cloned().unwrap_or_default();
    model.insert("$id".to_owned(), Value::from(mfa.user.session_id.as_str()));
    let name = updated.profile["name"].as_str().unwrap_or_default();
    let locale = mfa.env.var("APP_LOCALE")?.to_string();
    // MFA/Challenges/Update.php answers with the `session` resource, the stored
    // document: it never sets `current` or `countryName` (neither is a stored
    // attribute), so both carry the Session model defaults, false and ''.
    let mut session = sessions::render(request, &locale, &mfa.user.user_id, name, model, false)?;
    session["countryName"] = Value::from("");
    private_json(&session, 200)
}

fn model(id: &str, user: &str, created: i64, expires: i64) -> Result<Value> {
    Ok(json!({"$id": id, "$createdAt": iso(created)?, "userId": user, "expire": iso(expires)?}))
}

fn generate_code() -> Result<String> {
    let mut code = String::with_capacity(6);
    while code.len() < 6 {
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes).map_err(|_| internal("could not generate MFA challenge code"))?;
        code.extend(
            bytes.into_iter().filter(|byte| *byte < 250).map(|byte| char::from(b'0' + byte % 10)).take(6 - code.len()),
        );
    }
    Ok(code)
}

async fn read(
    db: &worker::d1::D1Database,
    project: &str,
    user: &str,
    id: &str,
    now: i64,
    key: Option<&str>,
) -> Result<Option<Challenge>> {
    db.prepare(
        "SELECT factor, code, destination, created_at_ms, expires_at_ms FROM platform_mfa_challenges
        WHERE project_id = ?1 AND user_id = ?2 AND id = ?3 AND expires_at_ms >= ?4
          AND (?5 IS NULL OR (factor = 'custom' AND EXISTS (
              SELECT 1 FROM platform_project_keys k JOIN json_each(k.scopes) s
              WHERE k.project_id = ?1 AND k.secret_digest = ?5 AND s.value = 'users.read'
                AND (k.expires_at_ms IS NULL OR k.expires_at_ms >= ?4))))",
    )
    .bind_refs([
        &D1Type::Text(project),
        &D1Type::Text(user),
        &D1Type::Text(id),
        &D1Type::Real(now as f64),
        &key.map_or(D1Type::Null, D1Type::Text),
    ])?
    .first(None)
    .await
}

pub(crate) fn custom_route(method: Method, path: &str) -> Option<(&str, &str)> {
    if method != Method::Get {
        return None;
    }
    let path = path.strip_prefix("/v1/users/")?;
    let (user, challenge) = path.split_once("/mfa/challenges/")?;
    (!user.is_empty() && !user.contains('/') && !challenge.is_empty() && !challenge.contains('/'))
        .then_some((user, challenge))
}

pub(crate) async fn custom_code(request: &Request, env: &Env, user: &str, challenge: &str) -> Result<Response> {
    let (project, key) = match access::require(request, env, Scope::UsersRead).await? {
        Access::Granted { project, key_digest: Some(key), .. } => (project, key),
        Access::Granted { .. } => return Denial::Unauthorized.response(),
        Access::Denied(denial) => return denial.response(),
    };
    let Some(user) = decode_id(user) else {
        return invalid_parameter("userId", "Value is not a valid identifier");
    };
    let Some(id) = decode_id(challenge) else {
        return invalid_token();
    };
    let db = env.d1("PLATFORM")?;
    let exists = db
        .prepare("SELECT 1 AS found FROM platform_users WHERE project_id = ?1 AND id = ?2")
        .bind_refs([&D1Type::Text(&project), &D1Type::Text(&user)])?
        .first::<u8>(Some("found"))
        .await?;
    if exists.is_none() {
        return http::error(404, "user_not_found", "User with the requested ID could not be found.");
    }
    let Some(challenge) = read(&db, &project, &user, &id, Date::now().as_millis() as i64, Some(&key)).await? else {
        return invalid_token();
    };
    let Some(ciphertext) = challenge.code.filter(|_| challenge.factor == "custom") else {
        return invalid_token();
    };
    let mut out = model(&id, &user, challenge.created_at_ms, challenge.expires_at_ms)?;
    out["code"] = json!(open(env, &project, &user, "challenge", &id, &ciphertext)?);
    private_json(&out, 200)
}

fn factor_disabled() -> Result<Response> {
    http::error(501, "user_auth_method_unsupported", "The requested factor is disabled by the MFA factors policy")
}
