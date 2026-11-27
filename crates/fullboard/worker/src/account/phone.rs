use serde::Deserialize;
use serde_json::{Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{
    abuse::{Kind, Reservation},
    authenticate::{account_profile, contact_target},
    email_tokens, input, invalid_parameter, iso,
    sessions::private_json,
    tokens,
    users::valid_phone,
};
use crate::{
    access::{self, Access, Denial, Scope},
    auth_secrets,
    databases::valid_id,
    http, identifiers,
    session::{self, SessionUser},
};

const VERIFICATION_KIND: &str = "verificationOtp";
const LOGIN_KIND: &str = "loginOtp";
const TOKEN_LIFETIME_MS: i64 = 900_000;

#[derive(Clone, Copy)]
pub(super) enum Route {
    Token,
    VerificationIssue,
    VerificationConfirm,
}

pub(super) fn lookup(method: &Method, path: &str) -> Option<Route> {
    match (method, path) {
        (Method::Post, "/v1/account/tokens/phone" | "/v1/account/sessions/phone") => Some(Route::Token),
        (Method::Post, "/v1/account/verifications/phone" | "/v1/account/verification/phone") => {
            Some(Route::VerificationIssue)
        }
        (Method::Put, "/v1/account/verifications/phone" | "/v1/account/verification/phone") => {
            Some(Route::VerificationConfirm)
        }
        _ => None,
    }
}

impl Route {
    pub(super) async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        match self {
            Self::Token => issue_token(request, env).await,
            Self::VerificationIssue => {
                let user = match access::require(request, env, Scope::Account).await? {
                    Access::Granted { session: Some(user), .. } => user,
                    Access::Granted { .. } => return Denial::Unauthorized.response(),
                    Access::Denied(denial) => return denial.response(),
                };
                issue_verification(request, env, &user).await
            }
            Self::VerificationConfirm => confirm_verification(request, env).await,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TokenInput {
    #[serde(default)]
    user_id: String,
    #[serde(default)]
    phone: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VerificationInput {
    #[serde(default)]
    user_id: String,
    #[serde(default)]
    secret: String,
}

#[derive(Deserialize)]
struct Project {
    auth_policy: String,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Auths {
    limit: Option<u32>,
    #[serde(default)]
    mock_numbers: Vec<MockNumber>,
}

#[derive(Deserialize)]
struct MockNumber {
    phone: String,
    otp: String,
}

#[derive(Deserialize)]
struct Account {
    profile: String,
    minimum_factors: u8,
    policy: String,
}

#[derive(Deserialize)]
struct UserSnapshot {
    profile: String,
    policy: String,
}

#[derive(Deserialize)]
struct Proof {
    id: String,
    proof_digest: String,
    response: String,
}

async fn issue_token(request: &mut Request, env: &Env) -> Result<Response> {
    let (project, key) = match access::require(request, env, Scope::SessionsWrite).await? {
        Access::Granted { project, key_digest, .. } => (project, key_digest),
        Access::Denied(denial) => return denial.response(),
    };
    let input = match input::<TokenInput>(request).await? {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    if input.user_id != "unique()" && !valid_id(&input.user_id) {
        return invalid_parameter("userId", "Value is not a valid identifier");
    }
    if !valid_phone(&input.phone) {
        return invalid_parameter("phone", "Phone number must start with a '+' can have a maximum of fifteen digits.");
    }
    if !sms_available(env) {
        return phone_disabled();
    }
    let db = env.d1("PLATFORM")?;
    let Some(project_row) = db
        .prepare("SELECT auth_policy FROM platform_projects WHERE id=?1")
        .bind_refs([&D1Type::Text(&project)])?
        .first::<Project>(None)
        .await?
    else {
        return Denial::ProjectNotFound.response();
    };
    let auths: Auths = serde_json::from_str(&project_row.auth_policy).unwrap_or_default();
    let now = Date::now().as_millis();
    let reservation = match Reservation::acquire(
        env,
        &db,
        &project,
        &super::policy::client_ip(request)?,
        Kind::LoginEmailIssue("phone-token", &input.phone, 10),
        key.is_some(),
        now as i64,
    )
    .await?
    {
        Ok(reservation) => reservation,
        Err(response) => return Ok(response),
    };
    let user = db
        .prepare(
            "SELECT id FROM platform_users
             WHERE project_id=?1 AND json_extract(account_profile,'$.phone')=?2
             ORDER BY id LIMIT 1",
        )
        .bind_refs([&D1Type::Text(&project), &D1Type::Text(&input.phone)])?
        .first::<String>(Some("id"))
        .await?;
    let user = match user {
        Some(user) => user,
        None => {
            let limit = auths.limit.unwrap_or(0);
            if limit != 0
                && db
                    .prepare("SELECT count(*) AS total FROM platform_users WHERE project_id=?1")
                    .bind_refs([&D1Type::Text(&project)])?
                    .first::<u32>(Some("total"))
                    .await?
                    .unwrap_or(0)
                    >= limit
            {
                return http::error(
                    400,
                    "user_count_exceeded",
                    "The current project has exceeded the maximum number of users. Please check your user limit in the Appwrite console.",
                );
            }
            let id = if input.user_id == "unique()" { identifiers::unique()? } else { input.user_id };
            let stamp = iso(now as i64)?;
            let mut profile = account_profile(&id, "", None, now as i64)?;
            profile["phone"] = json!(input.phone.clone());
            profile["targets"] = json!([contact_target(&id, "sms", &input.phone, &stamp)?]);
            let created = db
                .prepare(
                    "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,
                        prefs,account_profile,membership_roles,email,password_options)
                     SELECT p.id,?2,1,0,1,'{}',?3,'[]',NULL,?5
                     FROM platform_projects p
                     WHERE p.id=?1 AND p.rest_enabled=1 AND p.account_enabled=1
                       AND NOT EXISTS (SELECT 1 FROM platform_users
                           WHERE project_id=p.id AND (id=?2 OR json_extract(account_profile,'$.phone')=?4))
                     RETURNING id",
                )
                .bind_refs([
                    &D1Type::Text(&project),
                    &D1Type::Text(&id),
                    &D1Type::Text(&profile.to_string()),
                    &D1Type::Text(&input.phone),
                    // `hashOptions` of the reference account (`Modules/Account/Base.php:432-433`).
                    &D1Type::Text(super::password::current_options()),
                ])?
                .first::<String>(Some("id"))
                .await?;
            let Some(created) = created else {
                if db
                    .prepare(
                        "SELECT 1 AS present FROM platform_users
                         WHERE project_id=?1 AND json_extract(account_profile,'$.phone')=?2 LIMIT 1",
                    )
                    .bind_refs([&D1Type::Text(&project), &D1Type::Text(&input.phone)])?
                    .first::<u8>(Some("present"))
                    .await?
                    .is_some()
                {
                    return http::error(
                        409,
                        "user_phone_already_exists",
                        "A user with the same phone number already exists in the current project.",
                    );
                }
                return http::error(
                    409,
                    "user_already_exists",
                    "A user with the same id, email, or phone already exists in this project.",
                );
            };
            created
        }
    };
    let secret = match auths.mock_numbers.iter().find(|number| number.phone == input.phone) {
        Some(number) => number.otp.clone(),
        None => format!("{:06}", email_tokens::random_index(1_000_000)?),
    };
    let id = identifiers::unique()?;
    let version = tokens::key_version(env, "_APP_OPENSSL_KEY_CURRENT");
    let proof =
        tokens::fingerprint(&auth_secrets::instance_key(env, version)?, version, &project, &user, LOGIN_KIND, &secret);
    let expires = now as i64 + TOKEN_LIFETIME_MS;
    let stamp = iso(now as i64)?;
    let expire = iso(expires)?;
    let mut model = tokens::model(&id, &user, &stamp, &expire, "");
    let payload = model.to_string();
    let insert = db
        .prepare(
            "INSERT INTO platform_account_tokens(project_id,user_id,id,kind,proof_digest,destination,
                expires_at_ms,response,envelope,locale,delivery_state,code_origin)
             SELECT ?1,?2,?3,?4,?5,?6,?7,?8,NULL,'en',NULL,NULL
             FROM platform_users u JOIN platform_projects p ON p.id=u.project_id
             WHERE u.project_id=?1 AND u.id=?2 AND json_extract(u.account_profile,'$.phone')=?6
               AND u.enabled=1 AND p.auth_policy=?9
             RETURNING id",
        )
        .bind_refs([
            &D1Type::Text(&project),
            &D1Type::Text(&user),
            &D1Type::Text(&id),
            &D1Type::Text(LOGIN_KIND),
            &D1Type::Text(&proof),
            &D1Type::Text(&input.phone),
            &D1Type::Real(expires as f64),
            &D1Type::Text(&payload),
            &D1Type::Text(&project_row.auth_policy),
        ])?;
    let event = db
        .prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT ?1,?2,'','session.create','user/'||?2,response,?4 FROM platform_account_tokens
             WHERE (project_id,user_id,id)=(?1,?2,?3)",
        )
        .bind_refs([&D1Type::Text(&project), &D1Type::Text(&user), &D1Type::Text(&id), &D1Type::Text(&stamp)])?;
    let results = db.batch(vec![insert, event]).await?;
    if results.first().map(|result| result.results::<Value>()).transpose()?.is_none_or(|rows| rows.is_empty()) {
        return http::error(
            409,
            "user_phone_already_exists",
            "A user with the same phone number already exists in the current project.",
        );
    }
    // An API key that cannot already mint tokens through users.write never sees the
    // secret. Sessions, JWTs and trusted keys receive the encoded proof.
    if key.is_none() || key_is_trusted(&db, &project, key.as_deref()).await? {
        model["secret"] = json!(session::encode(&user, secret.clone())?);
    }
    let mut response = private_json(&model, 201)?;
    reservation.headers(&mut response)?;
    Ok(response)
}

async fn issue_verification(request: &mut Request, env: &Env, user: &SessionUser) -> Result<Response> {
    if !sms_available(env) {
        return phone_disabled();
    }
    let db = env.d1("PLATFORM")?;
    let Some(snapshot) = db
        .prepare(
            "SELECT u.account_profile AS profile,p.auth_policy AS policy
             FROM platform_users u JOIN platform_projects p ON p.id=u.project_id
             WHERE u.project_id=?1 AND u.id=?2 AND u.enabled=1 AND p.rest_enabled=1 AND p.account_enabled=1",
        )
        .bind_refs([&D1Type::Text(&user.project_id), &D1Type::Text(&user.user_id)])?
        .first::<UserSnapshot>(None)
        .await?
    else {
        return Denial::Unauthorized.response();
    };
    let profile: Value = serde_json::from_str(&snapshot.profile)?;
    let policy = snapshot.policy;
    let phone = profile["phone"].as_str().unwrap_or_default().to_owned();
    if phone.is_empty() {
        return http::error(
            400,
            "user_phone_not_found",
            "The current user does not have a phone number associated with their account.",
        );
    }
    if profile["phoneVerification"] == true {
        return http::error(409, "user_phone_already_verified", "User phone is already verified");
    }
    let auths: Auths = serde_json::from_str(&policy).unwrap_or_default();
    let now = Date::now().as_millis();
    let reservation = match Reservation::acquire(
        env,
        &db,
        &user.project_id,
        &super::policy::client_ip(request)?,
        Kind::EmailProofIssue("phone-verification", &phone, false),
        false,
        now as i64,
    )
    .await?
    {
        Ok(reservation) => reservation,
        Err(response) => return Ok(response),
    };
    let secret = match auths.mock_numbers.iter().find(|number| number.phone == phone) {
        Some(number) => number.otp.clone(),
        None => format!("{:06}", email_tokens::random_index(1_000_000)?),
    };
    let id = identifiers::unique()?;
    let version = tokens::key_version(env, "_APP_OPENSSL_KEY_CURRENT");
    let proof = tokens::fingerprint(
        &auth_secrets::instance_key(env, version)?,
        version,
        &user.project_id,
        &user.user_id,
        VERIFICATION_KIND,
        &secret,
    );
    let expires = now as i64 + TOKEN_LIFETIME_MS;
    let stamp = iso(now as i64)?;
    let expire = iso(expires)?;
    let response_model = tokens::model(&id, &user.user_id, &stamp, &expire, "");
    let payload = response_model.to_string();
    let insert = db
        .prepare(
            "INSERT INTO platform_account_tokens(project_id,user_id,id,kind,proof_digest,destination,
                expires_at_ms,response,envelope,locale,delivery_state,code_origin)
             SELECT ?1,?2,?3,?4,?5,?6,?7,?8,NULL,'en',NULL,NULL
             FROM platform_users u
             WHERE u.project_id=?1 AND u.id=?2 AND u.account_profile=?9
               AND json_extract(u.account_profile,'$.phone')=?6
               AND NOT coalesce(json_extract(u.account_profile,'$.phoneVerification'),0)
             RETURNING id",
        )
        .bind_refs([
            &D1Type::Text(&user.project_id),
            &D1Type::Text(&user.user_id),
            &D1Type::Text(&id),
            &D1Type::Text(VERIFICATION_KIND),
            &D1Type::Text(&proof),
            &D1Type::Text(&phone),
            &D1Type::Real(expires as f64),
            &D1Type::Text(&payload),
            &D1Type::Text(&profile.to_string()),
        ])?;
    let event = db
        .prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT ?1,?2,'users.'||?2||'.verification.'||?3||'.create','verification.create',
                'user/'||?2,response,?4
             FROM platform_account_tokens WHERE (project_id,user_id,id)=(?1,?2,?3)",
        )
        .bind_refs([
            &D1Type::Text(&user.project_id),
            &D1Type::Text(&user.user_id),
            &D1Type::Text(&id),
            &D1Type::Text(&stamp),
        ])?;
    let results = db.batch(vec![insert, event]).await?;
    if results.first().map(|result| result.results::<Value>()).transpose()?.is_none_or(|rows| rows.is_empty()) {
        return http::error(409, "user_phone_already_verified", "User phone is already verified");
    }
    let mut response_model = response_model;
    response_model["secret"] = json!(secret);
    let mut response = private_json(&response_model, 201)?;
    reservation.headers(&mut response)?;
    Ok(response)
}

async fn confirm_verification(request: &mut Request, env: &Env) -> Result<Response> {
    let (project, _) = match access::require(request, env, Scope::Public).await? {
        Access::Granted { project, .. } => (project, ()),
        Access::Denied(denial) => return denial.response(),
    };
    let input = match input::<VerificationInput>(request).await? {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    if !valid_id(&input.user_id) {
        return invalid_parameter("userId", "Value is not a valid UID");
    }
    if input.secret.is_empty() || input.secret.len() > 256 {
        return invalid_parameter("secret", "Value must contain between 1 and 256 characters");
    }
    let db = env.d1("PLATFORM")?;
    let now = Date::now().as_millis();
    let reservation = match Reservation::acquire(
        env,
        &db,
        &project,
        &super::policy::client_ip(request)?,
        Kind::EmailProofConfirm("phone-verification", &input.user_id),
        false,
        now as i64,
    )
    .await?
    {
        Ok(reservation) => reservation,
        Err(response) => return Ok(response),
    };
    let Some(account) = db
        .prepare(
            "SELECT u.account_profile AS profile,u.minimum_factors,p.auth_policy AS policy
             FROM platform_users u JOIN platform_projects p ON p.id=u.project_id
             WHERE u.project_id=?1 AND u.id=?2 AND u.enabled=1",
        )
        .bind_refs([&D1Type::Text(&project), &D1Type::Text(&input.user_id)])?
        .first::<Account>(None)
        .await?
    else {
        return http::error(404, "user_not_found", "User with the requested ID could not be found.");
    };
    let mut profile: Value = serde_json::from_str(&account.profile)?;
    let phone = profile["phone"].as_str().unwrap_or_default().to_owned();
    if phone.is_empty() {
        return tokens::invalid_token();
    }
    let proofs =
        serde_json::to_string(&tokens::fingerprints(env, &project, &input.user_id, VERIFICATION_KIND, &input.secret))?;
    let Some(token) = db
        .prepare(
            "SELECT t.id,t.proof_digest,t.response FROM platform_account_tokens t
             JOIN platform_users u ON (u.project_id,u.id)=(t.project_id,t.user_id)
             WHERE t.project_id=?1 AND t.user_id=?2 AND t.kind=?3 AND t.expires_at_ms>=?4
               AND t.destination=?5 AND t.destination=json_extract(u.account_profile,'$.phone')
               AND t.proof_digest IN (SELECT value FROM json_each(?6))
             ORDER BY t.expires_at_ms DESC,t.id DESC LIMIT 1",
        )
        .bind_refs([
            &D1Type::Text(&project),
            &D1Type::Text(&input.user_id),
            &D1Type::Text(VERIFICATION_KIND),
            &D1Type::Real(now as f64),
            &D1Type::Text(&phone),
            &D1Type::Text(&proofs),
        ])?
        .first::<Proof>(None)
        .await?
    else {
        return tokens::invalid_token();
    };
    profile["phoneVerification"] = json!(true);
    profile["$updatedAt"] = json!(iso(now as i64)?);
    let rendered = profile.to_string();
    let nonce = identifiers::mutation_token()?;
    let update = db
        .prepare(
            "UPDATE platform_users AS u SET security_mutation_id=?3,account_profile=?4,
                minimum_factors=CASE WHEN json_extract(?4,'$.mfa') AND (
                    json_extract(?4,'$.emailVerification') OR json_extract(?4,'$.phoneVerification')
                    OR EXISTS (SELECT 1 FROM platform_mfa WHERE project_id=?1 AND user_id=?2 AND totp_verified=1)
                ) THEN 2 ELSE 1 END
             WHERE u.project_id=?1 AND u.id=?2 AND u.enabled=1 AND u.account_profile=?5
               AND u.minimum_factors=?6
               AND EXISTS (SELECT 1 FROM platform_projects p WHERE p.id=?1 AND p.auth_policy=?7
                   AND p.rest_enabled=1 AND p.account_enabled=1)
               AND EXISTS (SELECT 1 FROM platform_account_tokens t
                   WHERE t.project_id=?1 AND t.user_id=?2 AND t.id=?8 AND t.kind=?9
                     AND t.proof_digest=?10 AND t.expires_at_ms>=?11 AND t.destination=?12)
             RETURNING id",
        )
        .bind_refs([
            &D1Type::Text(&project),
            &D1Type::Text(&input.user_id),
            &D1Type::Text(&nonce),
            &D1Type::Text(&rendered),
            &D1Type::Text(&account.profile),
            &D1Type::Integer(i32::from(account.minimum_factors)),
            &D1Type::Text(&account.policy),
            &D1Type::Text(&token.id),
            &D1Type::Text(VERIFICATION_KIND),
            &D1Type::Text(&token.proof_digest),
            &D1Type::Real(now as f64),
            &D1Type::Text(&phone),
        ])?;
    let claim = [D1Type::Text(&project), D1Type::Text(&input.user_id), D1Type::Text(&nonce)];
    let consume = db
        .prepare(format!(
            "DELETE FROM platform_account_tokens
             WHERE project_id=?1 AND user_id=?2 AND id=?4 AND kind=?5 AND EXISTS ({})",
            "SELECT 1 FROM platform_users WHERE project_id=?1 AND id=?2 AND security_mutation_id=?3"
        ))
        .bind_refs(claim.iter().chain([&D1Type::Text(&token.id), &D1Type::Text(VERIFICATION_KIND)].into_iter()))?;
    let event = db
        .prepare(format!(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT ?1,?2,'users.'||?2||'.verification.'||?4||'.update','verification.update',
                'user/'||?2,?5,?6
             WHERE EXISTS ({})",
            "SELECT 1 FROM platform_users WHERE project_id=?1 AND id=?2 AND security_mutation_id=?3"
        ))
        .bind_refs(claim.iter().chain(
            [&D1Type::Text(&token.id), &D1Type::Text(&token.response), &D1Type::Text(&iso(now as i64)?)].into_iter(),
        ))?;
    let results = db.batch(vec![update, consume, event]).await?;
    if results.first().map(|result| result.results::<Value>()).transpose()?.is_none_or(|rows| rows.is_empty()) {
        return tokens::invalid_token();
    }
    let mut response = private_json(&serde_json::from_str(&token.response)?, 200)?;
    reservation.headers(&mut response)?;
    Ok(response)
}

async fn key_is_trusted(db: &D1Database, project: &str, key: Option<&str>) -> Result<bool> {
    let Some(key) = key else { return Ok(false) };
    Ok(db
        .prepare(
            "SELECT 1 AS trusted FROM platform_project_keys k
             WHERE k.project_id=?1 AND k.secret_digest=?2 AND (k.expires_at_ms IS NULL OR k.expires_at_ms>=?3)
               AND EXISTS (SELECT 1 FROM json_each(k.scopes) WHERE value='users.write')",
        )
        .bind_refs([&D1Type::Text(project), &D1Type::Text(key), &D1Type::Real(Date::now().as_millis() as f64)])?
        .first::<u8>(Some("trusted"))
        .await?
        == Some(1))
}

fn sms_available(env: &Env) -> bool {
    env.var("_APP_SMS_PROVIDER").ok().is_some_and(|value| !value.to_string().trim().is_empty())
}

fn phone_disabled() -> Result<Response> {
    http::error(503, "general_phone_disabled", "Phone provider not configured")
}
