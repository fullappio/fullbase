use serde::Deserialize;
use serde_json::{Value, json};
use worker::{Date, Env, Request, Response, Result, d1::D1Type};

use super::{
    abuse::{Kind, Reservation},
    input, invalid_parameter, iso, password,
    policy::{self, Policy},
};
use crate::{
    access::Denial,
    http, identifiers,
    session::{ACTIVE_ACCOUNT, SessionUser},
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    password: String,
    #[serde(default)]
    old_password: String,
}

#[derive(Deserialize)]
struct Snapshot {
    profile: String,
    policy: String,
    #[serde(flatten)]
    password: password::State,
}

const CLAIM: &str = "SELECT 1 FROM platform_users WHERE project_id=?1 AND id=?2 AND security_mutation_id=?3";

pub(super) async fn update(request: &mut Request, env: &Env, user: &SessionUser) -> Result<Response> {
    let input = match input::<Input>(request).await? {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    if input.old_password.len() > 256 {
        return invalid_parameter("oldPassword", "Value must contain at most 256 characters");
    }
    let db = env.d1("PLATFORM")?;
    let reservation = match Reservation::acquire(
        env,
        &db,
        &user.project_id,
        &policy::client_ip(request)?,
        Kind::AccountPassword,
        false,
        Date::now().as_millis() as i64,
    )
    .await?
    {
        Ok(reservation) => reservation,
        Err(response) => return Ok(response),
    };
    let Some(snapshot) = db
        .prepare(
            "SELECT u.account_profile AS profile,p.auth_policy AS policy,
        password_hash,password_history,password_algorithm,password_options,password_changed_at_ms
        FROM platform_users u JOIN platform_projects p ON p.id=u.project_id WHERE u.project_id=?1 AND u.id=?2",
        )
        .bind_refs([user.project_id.as_str(), &user.user_id].map(D1Type::Text).iter())?
        .first::<Snapshot>(None)
        .await?
    else {
        return Denial::Unauthorized.response();
    };
    let policy: Policy = serde_json::from_str(&snapshot.policy)?;
    if !policy.password_format(&input.password) {
        return invalid_parameter("password", "Password does not meet the project's strength requirements");
    }
    let before = &snapshot.password;
    if before.password_changed_at_ms.is_some() || before.password_hash.is_some() {
        let options = serde_json::from_str(&before.password_options)?;
        if before.password_hash.as_deref().is_none_or(|stored| {
            password::check(&input.old_password, &before.password_algorithm, stored, &options).is_none()
        }) {
            return http::error(
                401,
                "user_invalid_credentials",
                "Invalid credentials. Please check the email and password.",
            );
        }
    }
    let mut profile: Value = serde_json::from_str(&snapshot.profile)?;
    let next = match before.replacement(env, &policy, &user.user_id, &profile, &input.password)? {
        Ok(next) => next,
        Err(response) => return Ok(response),
    };
    let now = Date::now().as_millis();
    let timestamp = iso(now as i64)?;
    profile["$updatedAt"] = json!(timestamp);
    profile["passwordUpdate"] = json!(timestamp);
    profile["passwordPwned"] = next.breach;
    let rendered = profile.to_string();
    let nonce = identifiers::mutation_token()?;
    let change = db
        .prepare(format!(
            "UPDATE platform_users AS u SET password_hash=?7,password_history=?8,
           password_algorithm='argon2',password_options=?9,password_changed_at_ms=?5,
           account_profile=?10,security_mutation_id=?11
         WHERE u.project_id=?1 AND u.id=?2 AND EXISTS ({ACTIVE_ACCOUNT})
            AND password_hash IS ?12 AND password_history=?13 AND password_algorithm=?14 AND password_options=?15
            AND password_changed_at_ms IS ?16 AND account_profile=?17
            AND EXISTS (SELECT 1 FROM platform_projects p WHERE p.id=?1 AND p.auth_policy=?18)
         RETURNING id"
        ))
        .bind_refs(user.active_bindings(now).iter().chain([
            &D1Type::Text(&next.hash),
            &D1Type::Text(&next.history),
            &D1Type::Text(password::current_options()),
            &D1Type::Text(&rendered),
            &D1Type::Text(&nonce),
            &before.password_hash.as_deref().map_or(D1Type::Null, D1Type::Text),
            &D1Type::Text(&before.password_history),
            &D1Type::Text(&before.password_algorithm),
            &D1Type::Text(&before.password_options),
            &before.password_changed_at_ms.map_or(D1Type::Null, |date| D1Type::Real(date as f64)),
            &D1Type::Text(&snapshot.profile),
            &D1Type::Text(&snapshot.policy),
        ]))?;
    let effect = [user.project_id.as_str(), &user.user_id, &nonce].map(D1Type::Text);
    let mut statements = vec![
        change,
        db.prepare(format!(
            "DELETE FROM platform_account_tokens WHERE project_id=?1 AND user_id=?2
         AND kind IN ('recovery','recoveryOtp') AND EXISTS ({CLAIM})"
        ))
        .bind_refs(effect.iter())?,
    ];
    if policy.invalidate_sessions.unwrap_or(true) && user.has_session() {
        statements.push(
            db.prepare(format!(
                "DELETE FROM platform_sessions WHERE project_id=?1 AND user_id=?2 AND id<>?4 AND EXISTS ({CLAIM})"
            ))
            .bind_refs(effect.iter().chain([&D1Type::Text(&user.session_id)]))?,
        );
        statements.push(
            db.prepare(format!(
                "DELETE FROM platform_mfa_challenges WHERE project_id=?1 AND user_id=?2 AND EXISTS ({CLAIM})"
            ))
            .bind_refs(effect.iter())?,
        );
    }
    statements.push(
        db.prepare(format!(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT ?1,?2,'users.'||?2||'.update.password','user.update','user/'||?2,?4,?5 WHERE EXISTS ({CLAIM})"
        ))
        .bind_refs(effect.iter().chain([&D1Type::Text(&rendered), &D1Type::Text(&timestamp)]))?,
    );
    let results = db.batch(statements).await?;
    if results.first().map(|result| result.results::<Value>()).transpose()?.is_none_or(|rows| rows.is_empty()) {
        if db
            .prepare(format!("SELECT EXISTS ({ACTIVE_ACCOUNT}) AS active"))
            .bind_refs(user.active_bindings(Date::now().as_millis()).iter())?
            .first::<u8>(Some("active"))
            .await?
            != Some(1)
        {
            return Denial::Unauthorized.response();
        }
        return http::error(
            409,
            "general_conflict",
            "The requested resource is currently being modified by another request. Please retry after a brief delay.",
        );
    }
    let mut response = http::json_response(&profile)?;
    response.headers_mut().set("Cache-Control", "private, no-store")?;
    reservation.headers(&mut response)?;
    Ok(response)
}
