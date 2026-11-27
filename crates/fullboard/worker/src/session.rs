use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_PAD_INDIFFERENT},
};
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use utopia_auth::hash_equals;
use worker::{
    Date, Request, Response, Result,
    d1::{D1Database, D1Type},
};

pub(crate) mod cleanup;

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
    /// The actor this session was substituted for by an impersonation selector.
    #[serde(skip)]
    pub impersonated_by: Option<String>,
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

    /// Records the user's activity like `app/controllers/shared/api.php` (step 6):
    /// at most once per `APP_USER_ACCESS` (24 h), never for an impersonated
    /// request, before any scope, status or factor check. The stored document
    /// gets `accessedAt` and, through the reference's `updateDocument`, a new
    /// `$updatedAt`; the request's own copy only gets `accessedAt`, which is what
    /// the reference's in-memory user carries for the rest of the request. The
    /// `WHERE` repeats the 24 h bound, so concurrent requests write once, which
    /// is what the reference's `tryWithKey` lock achieves.
    pub async fn record_access(&mut self, db: &D1Database) -> Result<()> {
        if self.impersonated_by.is_some() {
            return Ok(());
        }
        let Ok(serde_json::Value::Object(mut profile)) =
            serde_json::from_str::<serde_json::Value>(&self.account_profile)
        else {
            return Ok(());
        };
        let now = Date::now().as_millis() as i64;
        let accessed = profile
            .get("accessedAt")
            .and_then(serde_json::Value::as_str)
            .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
            .map_or(0, |date| date.timestamp_millis());
        if accessed >= now - USER_ACCESS_MS {
            return Ok(());
        }
        let timestamp = crate::account::iso(now)?;
        db.prepare(
            "UPDATE platform_users
                SET account_profile = json_set(account_profile, '$.accessedAt', ?3, '$.\"$updatedAt\"', ?3)
              WHERE project_id = ?1 AND id = ?2
                AND coalesce(unixepoch(json_extract(account_profile, '$.accessedAt')), 0) < ?4",
        )
        .bind_refs([
            &D1Type::Text(&self.project_id),
            &D1Type::Text(&self.user_id),
            &D1Type::Text(&timestamp),
            &D1Type::Real(((now - USER_ACCESS_MS) / 1000) as f64),
        ])?
        .run()
        .await?;
        profile.insert("accessedAt".to_owned(), serde_json::Value::String(timestamp));
        self.account_profile = serde_json::Value::Object(profile).to_string();
        Ok(())
    }
}

/// `APP_USER_ACCESS` in `app/init/constants.php`: 24 hours.
const USER_ACCESS_MS: i64 = 24 * 60 * 60 * 1000;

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
    let expected = digest(&credential.secret);
    let now = Date::now().as_millis() as f64;
    // The reference verifies every stored digest with `hash_equals` rather than
    // looking the secret up by equality. Read the user's sessions and compare in
    // constant time, without returning at the first match: a position-dependent
    // early return would leak which session matched.
    let sessions = db
        .prepare(
            "SELECT s.project_id, s.user_id, s.id AS session_id, s.secret_digest AS digest, u.enabled, u.password_reset_required, u.minimum_factors, u.prefs, u.account_profile, s.factors,
                    (SELECT json_group_array(role) FROM (
                       SELECT 'team:' || m.team_id AS role, m.source_sequence AS o, m.rowid AS r, 0 AS k, 0 AS p
                         FROM platform_memberships m WHERE (m.project_id, m.user_id, m.confirmed) = (u.project_id, u.id, 1)
                       UNION ALL SELECT 'member:' || m.id, m.source_sequence, m.rowid, 1, 0
                         FROM platform_memberships m WHERE (m.project_id, m.user_id, m.confirmed) = (u.project_id, u.id, 1)
                       UNION ALL SELECT 'team:' || m.team_id || '/' || j.value, m.source_sequence, m.rowid, 2, j.key
                         FROM platform_memberships m, json_each(m.roles) j WHERE (m.project_id, m.user_id, m.confirmed) = (u.project_id, u.id, 1)
                       ORDER BY o, r, k, p)) AS membership_roles
             FROM platform_sessions s
             JOIN platform_users u ON u.project_id = s.project_id AND u.id = s.user_id
             JOIN platform_projects p ON p.id = s.project_id
             WHERE s.project_id = ?1 AND s.user_id = ?2
               AND s.expires_at_ms >= ?3
               AND (p.sessions_invalidated_at_ms IS NULL OR s.created_at_ms > p.sessions_invalidated_at_ms)",
        )
        .bind_refs([&D1Type::Text(project), &D1Type::Text(&credential.id), &D1Type::Real(now)])?
        .all()
        .await?
        .results::<SessionUser>()?;
    let mut matched = None;
    for session in sessions {
        if hash_equals(session.digest.as_bytes(), expected.as_bytes()) {
            matched = Some(session);
        }
    }
    Ok(matched)
}

pub async fn resolve_user(db: &D1Database, project: &str, user_id: &str) -> Result<Option<SessionUser>> {
    db.prepare(
        "SELECT u.project_id, u.id AS user_id, '' AS session_id, '' AS digest, 0 AS factors,
                u.enabled, u.password_reset_required, u.minimum_factors, u.prefs, u.account_profile,
                (SELECT json_group_array(role) FROM (
                   SELECT 'team:' || m.team_id AS role, m.source_sequence AS o, m.rowid AS r, 0 AS k, 0 AS p
                     FROM platform_memberships m WHERE (m.project_id, m.user_id, m.confirmed) = (u.project_id, u.id, 1)
                   UNION ALL SELECT 'member:' || m.id, m.source_sequence, m.rowid, 1, 0
                     FROM platform_memberships m WHERE (m.project_id, m.user_id, m.confirmed) = (u.project_id, u.id, 1)
                   UNION ALL SELECT 'team:' || m.team_id || '/' || j.value, m.source_sequence, m.rowid, 2, j.key
                     FROM platform_memberships m, json_each(m.roles) j WHERE (m.project_id, m.user_id, m.confirmed) = (u.project_id, u.id, 1)
                   ORDER BY o, r, k, p)) AS membership_roles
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
                    (SELECT json_group_array(role) FROM (
                       SELECT 'team:' || m.team_id AS role, m.source_sequence AS o, m.rowid AS r, 0 AS k, 0 AS p
                         FROM platform_memberships m WHERE (m.project_id, m.user_id, m.confirmed) = (u.project_id, u.id, 1)
                       UNION ALL SELECT 'member:' || m.id, m.source_sequence, m.rowid, 1, 0
                         FROM platform_memberships m WHERE (m.project_id, m.user_id, m.confirmed) = (u.project_id, u.id, 1)
                       UNION ALL SELECT 'team:' || m.team_id || '/' || j.value, m.source_sequence, m.rowid, 2, j.key
                         FROM platform_memberships m, json_each(m.roles) j WHERE (m.project_id, m.user_id, m.confirmed) = (u.project_id, u.id, 1)
                       ORDER BY o, r, k, p)) AS membership_roles
             FROM platform_sessions s
             JOIN platform_users u ON u.project_id = s.project_id AND u.id = s.user_id
             JOIN platform_projects p ON p.id = s.project_id
             WHERE s.project_id = ?1 AND s.user_id = ?2 AND s.id = ?3 AND s.expires_at_ms >= ?4
               AND (p.sessions_invalidated_at_ms IS NULL OR s.created_at_ms > p.sessions_invalidated_at_ms)
               -- A session ID held by more than one project is ambiguous, and an id
               -- whose owner row names another project cannot be used here. The
               -- owner table outlives deleted sessions, so an id that was ever
               -- shared stays refused even when one of the rows is gone.
               AND NOT EXISTS (
                   SELECT 1 FROM platform_jwt_session_owners owner
                   WHERE owner.session_id = ?3 AND (owner.ambiguous = 1 OR owner.project_id <> ?1)
               )
               -- Tokens minted before the project claim existed have nothing but
               -- the session ID to establish their project; require that owner.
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
    // `X-Fallback-Cookies` carries the credential whenever the reference's
    // `domainVerification` fails (`Account/Base.php:270-272`,
    // `Sessions/Delete.php:141-143`): browser origins on another registrable
    // domain included, so web SDKs without third-party cookies keep their
    // session. Owner decision 6 (P-21) in `docs/product-decisions.md`.
    if fallback_allowed(request) {
        response.headers_mut().set("X-Fallback-Cookies", &fallback)?;
    }
    Ok(())
}

/// Whether a response repeats the session credential in
/// `X-Fallback-Cookies`: unless the reference's `domainVerification` holds
/// (`app/init/resources/request.php:335-342`), that is unless the `Origin`
/// (else `Referer`) host shares a known registrable domain with the API host.
/// Localhost and IP addresses have none, so they always get the header.
pub(crate) fn fallback_allowed(request: &Request) -> bool {
    let headers = request.headers();
    let origin = match headers.get("origin") {
        Ok(Some(origin)) => origin,
        _ => headers.get("referer").ok().flatten().unwrap_or_default(),
    };
    let registerable = |host: &str| utopia_domains::Domain::new(host).map(|domain| domain.registerable());
    let end = worker::Url::parse(&origin)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .and_then(|host| registerable(&host).ok())
        .unwrap_or_default();
    let own = request
        .url()
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .and_then(|host| registerable(&host).ok())
        .unwrap_or_default();
    end.is_empty() || own != end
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
    // The reference configures every session cookie `SameSite=None`
    // (`Config::setParam('cookieSamesite', COOKIE_SAMESITE_NONE)`), including on
    // plain HTTP where `Secure` is omitted. Only the primary cookie carries it;
    // the legacy cookie is sent without a SameSite attribute.
    let domain = cookie_domain(request);
    let attributes = match credential {
        Some(credential) => {
            let expiry = chrono::DateTime::from_timestamp_millis(expires_at_ms)
                .ok_or_else(|| worker::Error::RustError("invalid cookie expiration".into()))?
                .format("%a, %d %b %Y %H:%M:%S GMT")
                .to_string();
            let value = utf8_percent_encode(credential, NON_ALPHANUMERIC);
            format!("={value}; Path=/{domain}; Expires={expiry}; HttpOnly{transport}")
        }
        // A cleared cookie is what the reference's Swoole response writes for an
        // empty value, like PHP's `setcookie()`: the value `deleted`, the epoch
        // expiry and `Max-Age=0`, whatever expiry the caller passed.
        None => {
            format!("=deleted; expires=Thu, 01-Jan-1970 00:00:01 GMT; Max-Age=0; path=/{domain}; HttpOnly{transport}")
        }
    };
    let headers = response.headers_mut();
    headers.append("Set-Cookie", &format!("{name}_legacy{attributes}"))?;
    headers.append("Set-Cookie", &format!("{name}{attributes}; SameSite=None"))
}

/// The `Domain` attribute of the reference session cookies: the request hostname
/// prefixed with a dot, except on localhost and IP addresses where the reference
/// leaves the cookie host-only.
fn cookie_domain(request: &Request) -> String {
    let Ok(url) = request.url() else { return String::new() };
    let host = url.host_str().unwrap_or_default().trim_start_matches('[').trim_end_matches(']');
    if host.is_empty() || host.eq_ignore_ascii_case("localhost") || host.parse::<std::net::IpAddr>().is_ok() {
        return String::new();
    }
    format!("; Domain=.{host}")
}

pub(crate) fn cookie_name(project: &str) -> String {
    format!("a_session_{project}")
}

fn credential(request: &Request, project: &str) -> Result<Option<Credential>> {
    named_credential(request, &cookie_name(project), "x-appwrite-session")
}

/// The encoded credential the caller presented. A renewal re-issues the same
/// secret with the extended expiry; the database only stores its digest.
pub(crate) fn presented(request: &Request, project: &str) -> Result<Option<String>> {
    match credential(request, project)? {
        Some(credential) => Ok(Some(encode(&credential.id, credential.secret)?)),
        None => Ok(None),
    }
}

pub(crate) fn named_credential(request: &Request, name: &str, header: &str) -> Result<Option<Credential>> {
    let headers = request.headers();
    let legacy = format!("{name}_legacy");
    let cookies = headers.get("cookie")?.unwrap_or_default();
    let mut primary = None;
    let mut secondary = None;
    // PHP's cookie parser keeps the last value for a repeated name.
    for (key, value) in cookies.split(';').filter_map(|cookie| cookie.trim().split_once('=')) {
        if key == name {
            primary = Some(value);
        } else if key == legacy {
            secondary = Some(value);
        }
    }

    // The reference decodes one cookie (primary, else legacy), then only falls
    // back to the header when the cookie left both `id` and `secret` empty. A
    // cookie that carries one of them but not the other is not a reason to try
    // another credential.
    let mut partial = false;
    if let Some(value) = primary.or(secondary) {
        match decode_cookie(value) {
            Decoded::Credential(credential) => return Ok(Some(credential)),
            Decoded::Partial => partial = true,
            Decoded::Empty => {}
        }
    }

    if !partial && let Some(value) = headers.get(header)?.filter(|value| !value.is_empty()) {
        match decode_value(value.trim()) {
            Decoded::Credential(credential) => return Ok(Some(credential)),
            Decoded::Partial => partial = true,
            Decoded::Empty => {}
        }
    }
    if partial {
        return Ok(None);
    }

    let Some(fallback) = headers.get("x-fallback-cookies")? else {
        return Ok(None);
    };
    let Some(value) = serde_json::from_str::<serde_json::Value>(&fallback)
        .ok()
        .and_then(|fallback| fallback.get(name)?.as_str().map(str::to_owned))
    else {
        return Ok(None);
    };
    Ok(match decode_value(&value) {
        Decoded::Credential(credential) => Some(credential),
        Decoded::Partial | Decoded::Empty => None,
    })
}

enum Decoded {
    Credential(Credential),
    /// `id` or `secret` is present while the other is empty.
    Partial,
    /// The value is not base64 JSON, or both fields are empty.
    Empty,
}

#[derive(Default, Deserialize)]
struct PartialCredential {
    #[serde(default)]
    id: String,
    #[serde(default)]
    secret: String,
}

fn decode_cookie(value: &str) -> Decoded {
    let Ok(decoded) = percent_decode_str(value.trim().trim_matches('"')).decode_utf8() else {
        return Decoded::Empty;
    };
    decode_value(&decoded)
}

fn decode_value(value: &str) -> Decoded {
    let Ok(bytes) = STANDARD_PAD_INDIFFERENT.decode(value) else {
        return Decoded::Empty;
    };
    let Ok(credential) = serde_json::from_slice::<PartialCredential>(&bytes) else {
        return Decoded::Empty;
    };
    match (credential.id.is_empty(), credential.secret.is_empty()) {
        (false, false) => Decoded::Credential(Credential { id: credential.id, secret: credential.secret }),
        (true, true) => Decoded::Empty,
        _ => Decoded::Partial,
    }
}

fn decode(value: &str) -> Option<Credential> {
    match decode_value(value) {
        Decoded::Credential(credential) => Some(credential),
        Decoded::Partial | Decoded::Empty => None,
    }
}
