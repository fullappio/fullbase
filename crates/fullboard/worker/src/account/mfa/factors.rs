use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Deserialize;
use serde_json::{Value, json};
use utopia_auth::totp;
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{
    Context, Guard, Mutation, RecoveryCode, Snapshot, address, enabled, input, internal, invalid_parameter,
    invalid_token, private_json, recent_required,
};
use crate::{
    access::{self, Access, Denial, Scope},
    collections::decode_id,
    http, identifiers,
    project::{self, GrantedAt},
    session::{ACTIVE_ACCOUNT, SessionUser},
};

const URI_COMPONENT: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');

pub(super) fn list(snapshot: &Snapshot) -> Result<Response> {
    list_model(&snapshot.policy, &snapshot.profile, snapshot.row.totp_verified == 1, !snapshot.recovery.is_empty())
}

fn list_model(policy: &Value, profile: &Value, totp: bool, recovery: bool) -> Result<Response> {
    private_json(
        &json!({
            "totp": enabled(policy, "totp") && totp,
            "email": enabled(policy, "email") && address(profile, "email").is_some(),
            "phone": enabled(policy, "phone") && address(profile, "phone").is_some(),
            "custom": enabled(policy, "custom"),
            "recoveryCode": recovery,
        }),
        200,
    )
}

#[derive(Deserialize)]
struct UserFactors {
    policy: String,
    profile: String,
    totp_verified: u8,
    recovery: u8,
}

impl UserFactors {
    fn response(&self) -> Result<Response> {
        list_model(
            &serde_json::from_str(&self.policy)?,
            &serde_json::from_str(&self.profile)?,
            self.totp_verified == 1,
            self.recovery == 1,
        )
    }
}

const USER_FACTORS: &str = "SELECT p.auth_policy AS policy, u.account_profile AS profile,
        m.totp_verified, json_array_length(m.recovery_codes) > 0 AS recovery
    FROM platform_users u JOIN platform_mfa m ON (u.project_id, u.id) = (m.project_id, m.user_id)
    JOIN platform_projects p ON u.project_id = p.id
    WHERE u.project_id = ?1 AND u.id = ?2";

pub(super) async fn list_for_account(db: &D1Database, user: &SessionUser, now: u64) -> Result<Response> {
    let row = db
        .prepare(format!("{USER_FACTORS} AND EXISTS ({ACTIVE_ACCOUNT})"))
        .bind_refs(user.active_bindings(now).iter())?
        .first::<UserFactors>(None)
        .await?;
    match row {
        Some(row) => row.response(),
        None => Denial::Unauthorized.response(),
    }
}

pub(crate) fn user_factors_route(method: Method, path: &str) -> Option<&str> {
    if method != Method::Get {
        return None;
    }
    path.strip_prefix("/v1/users/")?.strip_suffix("/mfa/factors").filter(|id| !id.is_empty() && !id.contains('/'))
}

/// `project::GRANTED` with `?3` the caller's credential proof (`{"key": digest}`
/// or the admin console session) holding `users.read`, `?4` the request time.
const USERS_READ: GrantedAt = GrantedAt { proof: "?3", scopes: r#"'["users.read"]'"#, now: "?4" };

pub(crate) async fn user_factors(request: &Request, env: &Env, id: &str) -> Result<Response> {
    let (project, proof) = match access::require(request, env, Scope::UsersRead).await? {
        Access::Granted { project, session, key_digest } => {
            match project::granted_proof(request, &project, session.as_ref(), key_digest.as_deref())? {
                Some(proof) => (project, proof),
                None => return Denial::Unauthorized.response(),
            }
        }
        Access::Denied(denial) => return denial.response(),
    };
    let Some(user) = decode_id(id) else {
        return invalid_parameter("userId", "Value is not a valid identifier");
    };
    let row = env
        .d1("PLATFORM")?
        .prepare(format!("{USER_FACTORS} AND {USERS_READ}"))
        .bind_refs([
            &D1Type::Text(&project),
            &D1Type::Text(&user),
            &D1Type::Text(&proof),
            &D1Type::Real(Date::now().as_millis() as f64),
        ])?
        .first::<UserFactors>(None)
        .await?;
    let Some(row) = row else {
        return http::error(404, "user_not_found", "User with the requested ID could not be found.");
    };
    row.response()
}

pub(super) async fn enable(request: &mut Request, mfa: &Context<'_>, mut snapshot: Snapshot) -> Result<Response> {
    #[derive(Deserialize)]
    struct Input {
        mfa: bool,
    }

    let enabled = match input::<Input>(request).await? {
        Ok(value) => value.mfa,
        Err(error) => return Ok(error),
    };
    let protect = !enabled && snapshot.row.required > 1;
    if protect && !mfa.recent(&snapshot.row) {
        return recent_required();
    }
    let mut factors = Vec::new();
    if enabled {
        if snapshot.row.totp_verified == 1 {
            factors.push("totp");
        }
        for factor in ["email", "phone"] {
            if snapshot.address(factor).is_some() {
                factors.push(factor);
            }
        }
    }
    snapshot.profile["mfa"] = json!(enabled);
    let mut mutation = Mutation::new(snapshot, if protect { Guard::Recent } else { Guard::Full });
    mutation.update_profile = true;
    mutation.append = factors;
    match mutation.commit(mfa).await? {
        Some(updated) => private_json(&updated.profile, 200),
        None => Denial::Unauthorized.response(),
    }
}

pub(super) async fn enroll(mfa: &Context<'_>, mut snapshot: Snapshot, kind: &str) -> Result<Response> {
    if kind != "totp" {
        return invalid_parameter("type", "Value must be one of (totp)");
    }
    if snapshot.row.totp_verified == 1 {
        return already_verified();
    }
    let issuer = &snapshot.row.project_name;
    let label = snapshot.profile["email"].as_str().unwrap_or_default();
    if label.is_empty() || label.contains(':') || issuer.contains(':') {
        return invalid_parameter("type", "The email or project name cannot be used as an authenticator label");
    }
    let id = identifiers::unique()?;
    let secret = totp::generate_secret().ok_or_else(|| internal("could not generate an authenticator secret"))?;
    let title = format!("{issuer}:{label}");
    let uri = format!(
        "otpauth://totp/{}?issuer={}&secret={secret}",
        utf8_percent_encode(&title, URI_COMPONENT),
        utf8_percent_encode(issuer, URI_COMPONENT)
    );
    snapshot.row.totp_secret = Some(mfa.seal("totp", &id, &secret)?);
    snapshot.row.totp_id = Some(id);
    snapshot.row.totp_verified = 0;
    snapshot.row.totp_step = -1;
    if Mutation::new(snapshot, Guard::Full).commit(mfa).await?.is_none() {
        return Denial::Unauthorized.response();
    }
    private_json(&json!({"secret": secret, "uri": uri}), 200)
}

pub(super) async fn verify(
    request: &mut Request,
    mfa: &Context<'_>,
    mut snapshot: Snapshot,
    kind: &str,
) -> Result<Response> {
    if kind != "totp" {
        return invalid_parameter("type", "Value must be one of (totp)");
    }
    #[derive(Deserialize)]
    struct Input {
        #[serde(default)]
        otp: String,
    }
    let otp = match input::<Input>(request).await? {
        Ok(value) => value.otp,
        Err(error) => return Ok(error),
    };
    if otp.is_empty() || otp.len() > 256 {
        return invalid_parameter("otp", "Value must contain between 1 and 256 characters");
    }
    let rate = match mfa.rate("mfa-enrollment", &mfa.user.user_id).await? {
        Ok(rate) => rate,
        Err(error) => return Ok(error),
    };
    let mut response = if snapshot.row.totp_id.is_none() {
        authenticator_missing()?
    } else if snapshot.row.totp_verified == 1 {
        already_verified()?
    } else if let Some(step) = authenticator_step(mfa, &snapshot, &otp)? {
        snapshot.row.totp_step = step;
        snapshot.row.totp_verified = 1;
        let mut mutation = Mutation::new(snapshot, Guard::Full);
        mutation.append.push("totp");
        match mutation.commit(mfa).await? {
            Some(row) => private_json(&row.profile, 200)?,
            None => invalid_token()?,
        }
    } else {
        invalid_token()?
    };
    rate.headers(&mut response)?;
    Ok(response)
}

pub(super) fn authenticator_step(mfa: &Context<'_>, snapshot: &Snapshot, otp: &str) -> Result<Option<i64>> {
    let (Some(id), Some(secret)) = (&snapshot.row.totp_id, &snapshot.row.totp_secret) else {
        return Ok(None);
    };
    let secret = mfa.open("totp", id, secret)?;
    let step = totp::verify(&secret, otp, Date::now().as_millis()).map(|step| step as i64);
    Ok(step.filter(|step| *step > snapshot.row.totp_step))
}

pub(super) async fn remove(mfa: &Context<'_>, mut snapshot: Snapshot, kind: &str) -> Result<Response> {
    if kind != "totp" {
        return invalid_parameter("type", "Value must be one of (totp)");
    }
    if snapshot.row.totp_id.is_none() {
        return authenticator_missing();
    }
    snapshot.row.totp_id = None;
    snapshot.row.totp_secret = None;
    snapshot.row.totp_verified = 0;
    snapshot.row.totp_step = -1;
    let mut mutation = Mutation::new(snapshot, Guard::Recent);
    mutation.event = "delete.mfa";
    if mutation.commit(mfa).await?.is_none() {
        return Denial::Unauthorized.response();
    }
    Ok(Response::empty()?.with_status(204))
}

pub(super) fn recovery(mfa: &Context<'_>, snapshot: &Snapshot) -> Result<Response> {
    if snapshot.recovery.is_empty() {
        return recovery_missing();
    }
    let codes = snapshot
        .recovery
        .iter()
        .map(|code| mfa.open("recovery", &code.id, &code.secret))
        .collect::<Result<Vec<_>>>()?;
    private_json(&json!({ "recoveryCodes": codes }), 200)
}

pub(super) async fn replace_recovery(mfa: &Context<'_>, mut snapshot: Snapshot, rotate: bool) -> Result<Response> {
    if snapshot.recovery.is_empty() == rotate {
        return if rotate {
            recovery_missing()
        } else {
            http::error(
                409,
                "user_recovery_codes_already_exists",
                "The current user already generated recovery codes and they can only be read once for security reasons.",
            )
        };
    }
    let mut codes = Vec::with_capacity(6);
    let mut rows = Vec::with_capacity(6);
    while codes.len() < 6 {
        let code = identifiers::random_hex::<5>()?;
        if codes.contains(&code) {
            continue;
        }
        let id = identifiers::mutation_token()?;
        let secret = mfa.seal("recovery", &id, &code)?;
        rows.push(RecoveryCode { id, secret });
        codes.push(code);
    }
    snapshot.recovery = rows;
    let mut mutation = Mutation::new(snapshot, if rotate { Guard::Recent } else { Guard::Full });
    mutation.update_profile = true;
    if mutation.commit(mfa).await?.is_none() {
        return Denial::Unauthorized.response();
    }
    private_json(&json!({"recoveryCodes": codes}), if rotate { 200 } else { 201 })
}

fn authenticator_missing() -> Result<Response> {
    http::error(404, "user_authenticator_not_found", "Authenticator could not be found on the current user.")
}

fn already_verified() -> Result<Response> {
    http::error(
        409,
        "user_authenticator_already_verified",
        "This authenticator is already verified on the current user.",
    )
}

fn recovery_missing() -> Result<Response> {
    http::error(404, "user_recovery_codes_not_found", "Recovery codes could not be found on the current user.")
}
