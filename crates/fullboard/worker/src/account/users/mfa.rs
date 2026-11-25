use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{EVENT_PAYLOAD, Grant, KEY_ACTIVE, missing, no_content};
use crate::{
    account::{input_fields, invalid_parameter, iso, sessions::private_json},
    auth_secrets, identifiers,
};

#[derive(Clone, Copy)]
pub(crate) enum Operation<'a> {
    Update,
    DeleteAuthenticator(&'a str),
    CreateRecoveryCodes,
    ReadRecoveryCodes,
    UpdateRecoveryCodes,
}

impl<'a> Operation<'a> {
    pub(super) fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        match (method, path) {
            (Method::Patch, "mfa") => Some(Self::Update),
            (Method::Patch, "mfa/recovery-codes") => Some(Self::CreateRecoveryCodes),
            (Method::Get, "mfa/recovery-codes") => Some(Self::ReadRecoveryCodes),
            (Method::Put, "mfa/recovery-codes") => Some(Self::UpdateRecoveryCodes),
            (Method::Delete, _) => {
                let kind =
                    path.strip_prefix("mfa/authenticators/").filter(|kind| !kind.is_empty() && !kind.contains('/'))?;
                Some(Self::DeleteAuthenticator(kind))
            }
            _ => None,
        }
    }

    pub(super) async fn respond(
        self,
        request: &mut Request,
        env: &Env,
        db: &D1Database,
        grant: &Grant,
        user: &str,
    ) -> Result<Response> {
        match self {
            Self::Update => {
                let input = match input_fields(request, &["mfa"]).await? {
                    Ok(input) => input,
                    Err(response) => return Ok(response),
                };
                let Some(mfa) = input.get("mfa").and_then(boolean) else {
                    return invalid_parameter("mfa", "Value must be a valid boolean");
                };
                if !exists(db, grant, user).await? {
                    return missing();
                }
                update(db, grant, user, mfa).await
            }
            Self::DeleteAuthenticator(kind) => {
                if kind != "totp" {
                    return invalid_parameter("type", "Value must be one of (totp)");
                }
                if !exists(db, grant, user).await? {
                    return missing();
                }
                delete_authenticator(db, grant, user).await
            }
            Self::CreateRecoveryCodes => {
                if !exists(db, grant, user).await? {
                    return missing();
                }
                replace_recovery(env, db, grant, user, false).await
            }
            Self::UpdateRecoveryCodes => {
                if !exists(db, grant, user).await? {
                    return missing();
                }
                if !has_recovery(db, grant, user).await? {
                    return recovery_missing();
                }
                replace_recovery(env, db, grant, user, true).await
            }
            Self::ReadRecoveryCodes => {
                if !exists(db, grant, user).await? {
                    return missing();
                }
                read_recovery(env, db, grant, user).await
            }
        }
    }
}

async fn exists(db: &D1Database, grant: &Grant, user: &str) -> Result<bool> {
    Ok(db
        .prepare(format!(
            "SELECT 1 AS present FROM platform_users
             WHERE project_id = ?1 AND id = ?5 AND (?2 = '' OR {KEY_ACTIVE})",
        ))
        .bind_refs(grant.bindings().iter().chain([&D1Type::Text(user)]))?
        .first::<u8>(Some("present"))
        .await?
        .is_some())
}

fn boolean(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(value) => Some(*value),
        Value::Number(value) => value.as_i64().and_then(|value| match value {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }),
        Value::String(value) => match value.as_str() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

async fn update(db: &D1Database, grant: &Grant, user: &str, mfa: bool) -> Result<Response> {
    let stamp = iso(Date::now().as_millis() as i64)?;
    let model = grant.read_model();
    let change = db
        .prepare(format!(
            r#"WITH proposed AS MATERIALIZED (
               SELECT json_set(account_profile, '$.mfa', json(iif(?6, 'true', 'false')),
                                      '$."$updatedAt"', ?7) AS profile
               FROM platform_users
               WHERE project_id = ?1 AND id = ?5 AND (?2 = '' OR {KEY_ACTIVE})
           )
           UPDATE platform_users
           SET account_profile = proposed.profile,
               minimum_factors = CASE WHEN ?6 = 1 AND (
                   json_extract(proposed.profile, '$.emailVerification')
                   OR json_extract(proposed.profile, '$.phoneVerification')
                   OR EXISTS (SELECT 1 FROM platform_mfa
                              WHERE project_id = ?1 AND user_id = ?5 AND totp_verified = 1)
               ) THEN 2 ELSE 1 END
           FROM proposed
           WHERE platform_users.project_id = ?1 AND platform_users.id = ?5
           RETURNING {model} AS response"#,
        ))
        .bind_refs(grant.bindings().iter().chain([
            &D1Type::Text(user),
            &D1Type::Integer(i32::from(mfa)),
            &D1Type::Text(&stamp),
        ]))?;
    let event = db
        .prepare(format!(
            "INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
             SELECT ?1, '', 'users.' || ?2 || '.update.mfa', 'user.update', 'user/' || ?2,
                    {EVENT_PAYLOAD}, ?3
             FROM platform_users WHERE project_id = ?1 AND id = ?2 AND changes() = 1",
        ))
        .bind_refs([
            &D1Type::Text(&grant.project),
            &D1Type::Text(user),
            &D1Type::Text(&stamp),
        ])?;
    let results = db.batch(vec![change, event]).await?;
    let Some(row) = results.first() else {
        return Err(worker::Error::RustError("missing Users MFA update result".into()));
    };
    #[derive(Deserialize)]
    struct Row {
        response: String,
    }
    let Some(row) = row.results::<Row>()?.into_iter().next() else {
        return missing();
    };
    private_json(&serde_json::from_str(&row.response)?, 200)
}

async fn delete_authenticator(db: &D1Database, grant: &Grant, user: &str) -> Result<Response> {
    let nonce = identifiers::mutation_token()?;
    let stamp = iso(Date::now().as_millis() as i64)?;
    let remove = db
        .prepare(format!(
            "UPDATE platform_mfa
         SET totp_id = NULL, totp_secret = NULL, totp_verified = 0, totp_step = -1,
             mutation_id = ?6, revision = revision + 1
         WHERE project_id = ?1 AND user_id = ?5 AND totp_id IS NOT NULL
           AND (?2 = '' OR {KEY_ACTIVE})
         RETURNING revision",
        ))
        .bind_refs(grant.bindings().iter().chain([&D1Type::Text(user), &D1Type::Text(&nonce)]))?;
    let claim = [D1Type::Text(&grant.project), D1Type::Text(user), D1Type::Text(&nonce)];
    let factors = db
        .prepare(
            "UPDATE platform_users
             SET minimum_factors = CASE WHEN json_extract(account_profile, '$.mfa')
                 AND (json_extract(account_profile, '$.emailVerification')
                      OR json_extract(account_profile, '$.phoneVerification'))
                 THEN 2 ELSE 1 END
             WHERE project_id = ?1 AND id = ?2
               AND EXISTS (SELECT 1 FROM platform_mfa
                           WHERE project_id = ?1 AND user_id = ?2 AND mutation_id = ?3)",
        )
        .bind_refs(claim.iter())?;
    let event = db
        .prepare(format!(
            "INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
             SELECT u.project_id, '', 'users.' || u.id || '.delete.mfa', 'user.update', 'user/' || u.id,
                    {EVENT_PAYLOAD}, ?4
             FROM platform_users u
             WHERE u.project_id = ?1 AND u.id = ?2
               AND EXISTS (SELECT 1 FROM platform_mfa m
                           WHERE m.project_id = ?1 AND m.user_id = ?2 AND m.mutation_id = ?3)",
        ))
        .bind_refs([
            &D1Type::Text(&grant.project),
            &D1Type::Text(user),
            &D1Type::Text(&nonce),
            &D1Type::Text(&stamp),
        ])?;
    let results = db.batch(vec![remove, factors, event]).await?;
    let Some(row) = results.first() else {
        return Err(worker::Error::RustError("missing Users MFA authenticator result".into()));
    };
    if row.results::<Value>()?.is_empty() {
        return authenticator_missing();
    }
    no_content()
}

#[derive(Serialize, Deserialize)]
struct RecoveryCode {
    id: String,
    secret: String,
}

async fn has_recovery(db: &D1Database, grant: &Grant, user: &str) -> Result<bool> {
    Ok(db
        .prepare(format!(
            "SELECT json_array_length(recovery_codes) > 0 AS present FROM platform_mfa
             WHERE project_id = ?1 AND user_id = ?5 AND (?2 = '' OR {KEY_ACTIVE})",
        ))
        .bind_refs(grant.bindings().iter().chain([&D1Type::Text(user)]))?
        .first::<u8>(Some("present"))
        .await?
        .is_some_and(|present| present != 0))
}

async fn read_recovery(env: &Env, db: &D1Database, grant: &Grant, user: &str) -> Result<Response> {
    let stored = db
        .prepare(format!(
            "SELECT recovery_codes FROM platform_mfa
             WHERE project_id = ?1 AND user_id = ?5 AND (?2 = '' OR {KEY_ACTIVE})",
        ))
        .bind_refs(grant.bindings().iter().chain([&D1Type::Text(user)]))?
        .first::<String>(Some("recovery_codes"))
        .await?;
    let Some(stored) = stored else {
        return recovery_missing();
    };
    let rows: Vec<RecoveryCode> = serde_json::from_str(&stored)?;
    if rows.is_empty() {
        return recovery_missing();
    }
    let codes = rows
        .into_iter()
        .map(|code| auth_secrets::open(env, &grant.project, user, "recovery", &code.id, &code.secret))
        .collect::<Result<Vec<_>>>()?;
    private_json(&json!({"recoveryCodes": codes}), 200)
}

async fn replace_recovery(env: &Env, db: &D1Database, grant: &Grant, user: &str, rotate: bool) -> Result<Response> {
    let mut codes = Vec::with_capacity(6);
    while codes.len() < 6 {
        let code = identifiers::random_hex::<5>()?;
        if !codes.contains(&code) {
            codes.push(code);
        }
    }
    let mut rows = Vec::with_capacity(codes.len());
    for code in &codes {
        let id = identifiers::mutation_token()?;
        let secret = auth_secrets::seal(env, &grant.project, user, "recovery", &id, code)?;
        rows.push(RecoveryCode { id, secret });
    }
    let stored = serde_json::to_string(&rows)?;
    let nonce = identifiers::mutation_token()?;
    let stamp = iso(Date::now().as_millis() as i64)?;
    let condition =
        if rotate { "json_array_length(recovery_codes) > 0" } else { "json_array_length(recovery_codes) = 0" };
    let change = db
        .prepare(format!(
            "UPDATE platform_mfa SET recovery_codes = ?6, mutation_id = ?7, revision = revision + 1
         WHERE project_id = ?1 AND user_id = ?5 AND {condition} AND (?2 = '' OR {KEY_ACTIVE})
         RETURNING revision",
        ))
        .bind_refs(grant.bindings().iter().chain([
            &D1Type::Text(user),
            &D1Type::Text(&stored),
            &D1Type::Text(&nonce),
        ]))?;
    let (action, status) = if rotate { ("update.mfa.recovery-codes", 200) } else { ("create.mfa.recovery-codes", 201) };
    let claim = [D1Type::Text(&grant.project), D1Type::Text(user), D1Type::Text(&nonce)];
    let touch = db
        .prepare(
            "UPDATE platform_users
             SET account_profile = json_set(account_profile, '$.\"$updatedAt\"', ?4)
             WHERE project_id = ?1 AND id = ?2
               AND EXISTS (SELECT 1 FROM platform_mfa
                           WHERE project_id = ?1 AND user_id = ?2 AND mutation_id = ?3)",
        )
        .bind_refs(claim.iter().chain([&D1Type::Text(&stamp)]))?;
    let body = json!({"recoveryCodes": &codes});
    // Recovery codes are credentials: the reference marks the field sensitive
    // for events, so the outbox and its webhook/function fan-out get no codes.
    let payload = json!({"recoveryCodes": []}).to_string();
    let audit = db
        .prepare(
            "INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
             SELECT ?1, '', 'users.' || ?2 || '.' || ?3, 'user.update', 'user/' || ?2, ?4, ?5
             WHERE EXISTS (SELECT 1 FROM platform_mfa
                           WHERE project_id = ?1 AND user_id = ?2 AND mutation_id = ?6)",
        )
        .bind_refs([
            &D1Type::Text(&grant.project),
            &D1Type::Text(user),
            &D1Type::Text(action),
            &D1Type::Text(&payload),
            &D1Type::Text(&stamp),
            &D1Type::Text(&nonce),
        ])?;
    let results = db.batch(vec![change, touch, audit]).await?;
    let Some(row) = results.first() else {
        return Err(worker::Error::RustError("missing Users MFA recovery result".into()));
    };
    if row.results::<Value>()?.is_empty() {
        return if rotate { recovery_missing() } else { recovery_exists() };
    }
    private_json(&body, status)
}

fn recovery_missing() -> Result<Response> {
    crate::http::error(404, "user_recovery_codes_not_found", "Recovery codes could not be found on the current user.")
}

fn recovery_exists() -> Result<Response> {
    crate::http::error(
        409,
        "user_recovery_codes_already_exists",
        "The current user already generated recovery codes and they can only be read once for security reasons.",
    )
}

fn authenticator_missing() -> Result<Response> {
    crate::http::error(404, "user_authenticator_not_found", "Authenticator could not be found on the current user.")
}
