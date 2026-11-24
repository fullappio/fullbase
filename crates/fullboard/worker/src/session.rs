use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_PAD_INDIFFERENT},
};
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use worker::{
    Date, Request, Response, Result,
    d1::{D1Database, D1Type},
};

pub const ACTIVE_ACCOUNT: &str = "SELECT 1 FROM platform_users u JOIN platform_projects p ON p.id = u.project_id
    WHERE u.project_id = ?1 AND u.id = ?2 AND u.enabled = 1 AND u.password_reset_required = 0
      AND p.rest_enabled = 1 AND p.account_enabled = 1 AND (?6 IS NULL OR ?5 < ?6)
      AND ((?3 = '' AND ?6 IS NOT NULL) OR EXISTS (
          SELECT 1 FROM platform_sessions active
          WHERE active.project_id = ?1 AND active.user_id = ?2 AND active.id = ?3 AND active.secret_digest = ?4
            AND active.expires_at_ms >= ?5 AND active.factors >= u.minimum_factors
            AND (p.sessions_invalidated_at_ms IS NULL OR active.created_at_ms > p.sessions_invalidated_at_ms)
      ))";

#[derive(Deserialize, Serialize)]
pub(crate) struct Credential {
    pub id: String,
    pub secret: String,
}

#[derive(Deserialize)]
pub struct SessionUser {
    pub project_id: String,
    pub user_id: String,
    pub session_id: String,
    pub digest: String,
    pub enabled: u8,
    pub password_reset_required: u8,
    pub minimum_factors: u8,
    pub factors: u32,
    pub prefs: String,
    pub membership_roles: String,
    pub account_profile: String,
    #[serde(skip)]
    pub jwt_expires_at_ms: Option<u64>,
}

impl SessionUser {
    pub fn has_session(&self) -> bool {
        !self.session_id.is_empty()
    }

    pub fn active_bindings(&self, now: u64) -> [D1Type<'_>; 6] {
        [
            D1Type::Text(&self.project_id),
            D1Type::Text(&self.user_id),
            D1Type::Text(&self.session_id),
            D1Type::Text(&self.digest),
            D1Type::Real(now as f64),
            self.jwt_expires_at_ms.map_or(D1Type::Null, |expiry| D1Type::Real(expiry as f64)),
        ]
    }

    pub fn credential_expired(&self, now: u64) -> bool {
        self.jwt_expires_at_ms.is_some_and(|expiry| now >= expiry)
    }
}

pub async fn resolve(request: &Request, db: &D1Database, project: &str) -> Result<Option<SessionUser>> {
    let Some(credential) = credential(request, project)? else {
        return Ok(None);
    };
    resolve_credential(credential, db, project).await
}

pub async fn resolve_encoded(encoded: &str, db: &D1Database, project: &str) -> Result<Option<SessionUser>> {
    let Some(credential) = decode(encoded) else {
        return Ok(None);
    };
    resolve_credential(credential, db, project).await
}

async fn resolve_credential(credential: Credential, db: &D1Database, project: &str) -> Result<Option<SessionUser>> {
    let digest = digest(&credential.secret);
    let now = Date::now().as_millis() as f64;
    db.prepare(
        "SELECT s.project_id, s.user_id, s.id AS session_id, s.secret_digest AS digest, u.enabled, u.password_reset_required, u.minimum_factors, u.prefs, u.account_profile, s.factors,
                (SELECT json_group_array(role) FROM platform_team_role_grants g
                 WHERE (g.project_id, g.user_id) = (u.project_id, u.id)) AS membership_roles
         FROM platform_sessions s
         JOIN platform_users u ON u.project_id = s.project_id AND u.id = s.user_id
         JOIN platform_projects p ON p.id = s.project_id
         WHERE s.project_id = ?1 AND s.user_id = ?2 AND s.secret_digest = ?3
           AND s.expires_at_ms >= ?4
           AND (p.sessions_invalidated_at_ms IS NULL OR s.created_at_ms > p.sessions_invalidated_at_ms)",
    )
    .bind_refs([&D1Type::Text(project), &D1Type::Text(&credential.id), &D1Type::Text(&digest), &D1Type::Real(now)])?
    .first::<SessionUser>(None)
    .await
}

pub async fn resolve_user(db: &D1Database, project: &str, user_id: &str) -> Result<Option<SessionUser>> {
    db.prepare(
        "SELECT u.project_id, u.id AS user_id, '' AS session_id, '' AS digest, 0 AS factors,
                u.enabled, u.password_reset_required, u.minimum_factors, u.prefs, u.account_profile,
                (SELECT json_group_array(role) FROM platform_team_role_grants g
                 WHERE (g.project_id, g.user_id) = (u.project_id, u.id)) AS membership_roles
         FROM platform_users u WHERE u.project_id = ?1 AND u.id = ?2",
    )
    .bind_refs([&D1Type::Text(project), &D1Type::Text(user_id)])?
    .first::<SessionUser>(None)
    .await
}

pub async fn resolve_jwt(
    db: &D1Database,
    project: &str,
    user_id: &str,
    session_id: &str,
    legacy: bool,
    expires_at_ms: u64,
) -> Result<Option<SessionUser>> {
    let now = Date::now().as_millis();
    if now >= expires_at_ms {
        return Ok(None);
    }
    let user = if session_id.is_empty() {
        resolve_user(db, project, user_id).await?
    } else {
        db.prepare(
            "SELECT s.project_id, s.user_id, s.id AS session_id, s.secret_digest AS digest, s.factors,
                    u.enabled, u.password_reset_required, u.minimum_factors, u.prefs, u.account_profile,
                    (SELECT json_group_array(role) FROM platform_team_role_grants g
                     WHERE (g.project_id, g.user_id) = (u.project_id, u.id)) AS membership_roles
             FROM platform_sessions s
             JOIN platform_users u ON u.project_id = s.project_id AND u.id = s.user_id
             JOIN platform_projects p ON p.id = s.project_id
             WHERE s.project_id = ?1 AND s.user_id = ?2 AND s.id = ?3 AND s.expires_at_ms >= ?4
               AND (p.sessions_invalidated_at_ms IS NULL OR s.created_at_ms > p.sessions_invalidated_at_ms)
               AND (?5 = 0 OR EXISTS (
                   SELECT 1 FROM platform_jwt_session_owners owner
                   WHERE owner.session_id = ?3 AND owner.project_id = ?1 AND owner.ambiguous = 0
               ))",
        )
        .bind_refs([
            &D1Type::Text(project),
            &D1Type::Text(user_id),
            &D1Type::Text(session_id),
            &D1Type::Real(now as f64),
            &D1Type::Integer(i32::from(legacy)),
        ])?
        .first::<SessionUser>(None)
        .await?
    };
    Ok(user.map(|mut user| {
        user.jwt_expires_at_ms = Some(expires_at_ms);
        user
    }))
}

pub fn digest(secret: &str) -> String {
    format!("{:x}", Sha256::digest(secret.as_bytes()))
}

pub fn encode(user_id: &str, secret: String) -> Result<String> {
    Ok(STANDARD.encode(serde_json::to_vec(&Credential { id: user_id.to_owned(), secret })?))
}

pub fn headers(
    response: &mut Response,
    request: &Request,
    project: &str,
    credential: Option<&str>,
    expires_at_ms: i64,
) -> Result<()> {
    let name = cookie_name(project);
    let fallback = if let Some(credential) = credential {
        serde_json::to_string(&json!({ name.clone(): credential }))?
    } else {
        "[]".to_owned()
    };
    append_cookie_pair(response, request, &name, credential, expires_at_ms)?;
    response.headers_mut().set("X-Fallback-Cookies", &fallback)
}

pub(crate) fn append_cookie_pair(
    response: &mut Response,
    request: &Request,
    name: &str,
    credential: Option<&str>,
    expires_at_ms: i64,
) -> Result<()> {
    let secure = request.url()?.scheme() == "https";
    let transport = if secure { "; Secure" } else { "" };
    let same_site = if secure { "; SameSite=None" } else { "; SameSite=Lax" };
    let expiry = chrono::DateTime::from_timestamp_millis(expires_at_ms)
        .ok_or_else(|| worker::Error::RustError("invalid cookie expiration".into()))?
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string();
    let value = utf8_percent_encode(credential.unwrap_or("deleted"), NON_ALPHANUMERIC);
    let max_age = if credential.is_none() { "; Max-Age=0" } else { "" };
    let attributes = format!("; Path=/; Expires={expiry}{max_age}; HttpOnly{transport}");
    let headers = response.headers_mut();
    headers.append("Set-Cookie", &format!("{name}_legacy={value}{attributes}"))?;
    headers.append("Set-Cookie", &format!("{name}={value}{attributes}{same_site}"))
}

pub(crate) fn cookie_name(project: &str) -> String {
    format!("a_session_{project}")
}

fn credential(request: &Request, project: &str) -> Result<Option<Credential>> {
    named_credential(request, &cookie_name(project), "x-appwrite-session")
}

pub(crate) fn named_credential(request: &Request, name: &str, header: &str) -> Result<Option<Credential>> {
    let headers = request.headers();
    let legacy = format!("{name}_legacy");
    let cookies = headers.get("cookie")?.unwrap_or_default();
    let mut primary = None;
    let mut secondary = None;
    for (key, value) in cookies.split(';').filter_map(|cookie| cookie.trim().split_once('=')) {
        if key == name && primary.is_none() {
            primary = Some(value);
        } else if key == legacy && secondary.is_none() {
            secondary = Some(value);
        }
    }
    let from_cookie = primary.or(secondary).and_then(|value| {
        let decoded = percent_decode_str(value.trim_matches('"')).decode_utf8().ok()?;
        decode(&decoded)
    });
    if from_cookie.is_some() {
        return Ok(from_cookie);
    }

    if let Some(from_header) = headers.get(header)?.as_deref().and_then(decode) {
        return Ok(Some(from_header));
    }

    let Some(fallback) = headers.get("x-fallback-cookies")? else {
        return Ok(None);
    };
    let from_fallback = serde_json::from_str::<serde_json::Value>(&fallback)
        .ok()
        .and_then(|fallback| fallback.get(name)?.as_str().and_then(decode));
    Ok(from_fallback)
}

fn decode(value: &str) -> Option<Credential> {
    let bytes = STANDARD_PAD_INDIFFERENT.decode(value).ok()?;
    let credential: Credential = serde_json::from_slice(&bytes).ok()?;
    if credential.id.is_empty() || credential.secret.is_empty() {
        return None;
    }
    Some(credential)
}
