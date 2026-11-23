mod challenges;
mod delivery;
mod factors;

use crate::auth_secrets::{self, open};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{
    abuse::{Kind, Reservation},
    input, invalid_parameter, iso,
    sessions::private_json,
};
use crate::{
    access::{Denial, Scope},
    http, identifiers,
    session::SessionUser,
};

pub(crate) use challenges::{custom_code, custom_route};
pub(crate) use delivery::send_pending as send_pending_email;
pub(crate) use factors::{user_factors, user_factors_route};

const ACTIVE: &str = "s.project_id = ?1 AND s.user_id = ?2 AND s.id = ?3 AND s.secret_digest = ?4
    AND s.expires_at_ms >= ?5 AND u.enabled = 1 AND u.password_reset_required = 0
    AND p.rest_enabled = 1 AND p.account_enabled = 1
    AND (p.sessions_invalidated_at_ms IS NULL OR s.created_at_ms > p.sessions_invalidated_at_ms)";
const RECENT_MS: i64 = 1_800_000;

#[derive(Clone, Copy)]
pub(crate) enum Route<'a> {
    ListFactors,
    CreateChallenge,
    ConfirmChallenge,
    Enable,
    CreateAuthenticator(&'a str),
    VerifyAuthenticator(&'a str),
    DeleteAuthenticator(&'a str),
    ReadRecovery,
    CreateRecovery,
    RotateRecovery,
}

impl<'a> Route<'a> {
    pub(crate) fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        let path = path.strip_prefix("/v1/account/mfa")?;
        match (method, path) {
            (Method::Get, "/factors") => Some(Self::ListFactors),
            (Method::Post, "/challenge" | "/challenges") => Some(Self::CreateChallenge),
            (Method::Put, "/challenge" | "/challenges") => Some(Self::ConfirmChallenge),
            (Method::Patch, "") => Some(Self::Enable),
            (Method::Get, "/recovery-codes") => Some(Self::ReadRecovery),
            (Method::Post, "/recovery-codes") => Some(Self::CreateRecovery),
            (Method::Patch, "/recovery-codes") => Some(Self::RotateRecovery),
            (method, _) => {
                let kind =
                    path.strip_prefix("/authenticators/").filter(|kind| !kind.is_empty() && !kind.contains('/'))?;
                match method {
                    Method::Post => Some(Self::CreateAuthenticator(kind)),
                    Method::Put => Some(Self::VerifyAuthenticator(kind)),
                    Method::Delete => Some(Self::DeleteAuthenticator(kind)),
                    _ => None,
                }
            }
        }
    }

    pub(crate) fn scope(&self) -> Scope {
        match self {
            Self::ListFactors | Self::CreateChallenge | Self::ConfirmChallenge => Scope::AccountMfa,
            _ => Scope::Account,
        }
    }

    pub(crate) async fn respond(self, request: &mut Request, env: &Env, user: &SessionUser) -> Result<Response> {
        let db = env.d1("PLATFORM")?;
        let now = Date::now().as_millis();
        if user.credential_expired(now) {
            return Denial::JwtInvalid.response();
        }
        if !user.has_session() {
            return match self {
                Self::ListFactors => factors::list_for_account(&db, user, now).await,
                Self::ReadRecovery | Self::RotateRecovery | Self::DeleteAuthenticator(_) => recent_required(),
                _ => Denial::Unauthorized.response(),
            };
        }
        let mfa = Context { env, db: &db, user, now: now as i64 };
        let Some(row) = mfa.read().await? else {
            return Denial::Unauthorized.response();
        };
        let guard = match self {
            Self::ListFactors | Self::CreateChallenge | Self::ConfirmChallenge => Guard::Session,
            Self::DeleteAuthenticator(_) | Self::ReadRecovery | Self::RotateRecovery => Guard::Recent,
            _ => Guard::Full,
        };
        if guard.full() && row.session_factors < row.required {
            return Denial::MoreFactorsRequired.response();
        }
        if guard.recent() && !mfa.recent(&row) {
            return recent_required();
        }
        let snapshot = Snapshot::from_row(row)?;
        match self {
            Self::ListFactors => factors::list(&snapshot),
            Self::CreateChallenge => challenges::create(request, &mfa, &snapshot).await,
            Self::ConfirmChallenge => challenges::confirm(request, &mfa, snapshot).await,
            Self::Enable => factors::enable(request, &mfa, snapshot).await,
            Self::CreateAuthenticator(kind) => factors::enroll(&mfa, snapshot, kind).await,
            Self::VerifyAuthenticator(kind) => factors::verify(request, &mfa, snapshot, kind).await,
            Self::DeleteAuthenticator(kind) => factors::remove(&mfa, snapshot, kind).await,
            Self::ReadRecovery => factors::recovery(&mfa, &snapshot),
            Self::CreateRecovery => factors::replace_recovery(&mfa, snapshot, false).await,
            Self::RotateRecovery => factors::replace_recovery(&mfa, snapshot, true).await,
        }
    }
}

#[derive(Clone, Copy)]
enum Guard {
    Session,
    Full,
    Recent,
}

impl Guard {
    fn full(self) -> bool {
        !matches!(self, Self::Session)
    }
    fn recent(self) -> bool {
        matches!(self, Self::Recent)
    }
}

#[derive(Deserialize)]
struct Row {
    policy: String,
    project_name: String,
    profile: String,
    required: u8,
    session_factors: u8,
    mfa_checked_at_ms: Option<i64>,
    session: String,
    totp_id: Option<String>,
    totp_secret: Option<String>,
    totp_verified: u8,
    totp_step: i64,
    recovery_codes: String,
    revision: i64,
}

struct Snapshot {
    row: Row,
    profile: Value,
    session: Value,
    policy: Value,
    recovery: Vec<RecoveryCode>,
}

#[derive(Serialize, Deserialize)]
struct RecoveryCode {
    id: String,
    secret: String,
}

impl Snapshot {
    fn from_row(row: Row) -> Result<Self> {
        Ok(Self {
            profile: serde_json::from_str(&row.profile)?,
            session: serde_json::from_str(&row.session)?,
            policy: serde_json::from_str(&row.policy)?,
            recovery: serde_json::from_str(&row.recovery_codes)?,
            row,
        })
    }

    fn enabled(&self, factor: &str) -> bool {
        enabled(&self.policy, factor)
    }

    fn address(&self, factor: &str) -> Option<&str> {
        address(&self.profile, factor)
    }
}

fn enabled(policy: &Value, factor: &str) -> bool {
    factor == "recoveryCode" || policy["mfaFactors"][factor].as_bool().unwrap_or(factor != "custom")
}

fn address<'a>(profile: &'a Value, factor: &str) -> Option<&'a str> {
    let verified = match factor {
        "email" => "emailVerification",
        "phone" => "phoneVerification",
        _ => return None,
    };
    profile[verified].as_bool().filter(|value| *value)?;
    profile[factor].as_str().filter(|address| !address.is_empty())
}

struct Context<'a> {
    env: &'a Env,
    db: &'a D1Database,
    user: &'a SessionUser,
    now: i64,
}

impl Context<'_> {
    fn bindings(&self) -> [D1Type<'_>; 5] {
        [
            D1Type::Text(&self.user.project_id),
            D1Type::Text(&self.user.user_id),
            D1Type::Text(&self.user.session_id),
            D1Type::Text(&self.user.digest),
            D1Type::Real(self.now as f64),
        ]
    }

    async fn read(&self) -> Result<Option<Row>> {
        self.db
            .prepare(format!(
                "SELECT p.auth_policy AS policy, coalesce(nullif(p.display_name,''), p.id) AS project_name,
                 u.account_profile AS profile, u.minimum_factors AS required, s.factors AS session_factors,
                 s.mfa_checked_at_ms, s.response AS session, m.totp_id, m.totp_secret, m.totp_verified,
                 m.totp_step, m.recovery_codes, m.revision
             FROM platform_sessions s JOIN platform_projects p ON s.project_id = p.id
             JOIN platform_users u ON (s.project_id, s.user_id) = (u.project_id, u.id)
             JOIN platform_mfa m ON (m.project_id, m.user_id) = (u.project_id, u.id)
             WHERE {ACTIVE}",
            ))
            .bind_refs(self.bindings().iter())?
            .first(None)
            .await
    }

    fn recent(&self, row: &Row) -> bool {
        row.mfa_checked_at_ms.is_some_and(|date| date >= self.now - RECENT_MS)
    }

    async fn rate(&self, route: &'static str, id: &str) -> Result<std::result::Result<Reservation, Response>> {
        Reservation::acquire(self.env, self.db, &self.user.project_id, "", Kind::Mfa(route, id), false, self.now).await
    }

    fn seal(&self, purpose: &str, id: &str, secret: &str) -> Result<String> {
        auth_secrets::seal(self.env, &self.user.project_id, &self.user.user_id, purpose, id, secret)
    }

    fn open(&self, purpose: &str, id: &str, value: &str) -> Result<String> {
        open(self.env, &self.user.project_id, &self.user.user_id, purpose, id, value)
    }
}

struct Mutation {
    state: Snapshot,
    guard: Guard,
    event: &'static str,
    update_profile: bool,
    verify_session: bool,
    append: Vec<&'static str>,
    challenge: Option<String>,
}

impl Mutation {
    fn new(state: Snapshot, guard: Guard) -> Self {
        Self {
            state,
            guard,
            event: "update.mfa",
            update_profile: false,
            verify_session: false,
            append: Vec::new(),
            challenge: None,
        }
    }

    async fn commit(mut self, mfa: &Context<'_>) -> Result<Option<Snapshot>> {
        let nonce = identifiers::mutation_token()?;
        let now = Date::now().as_millis();
        if mfa.user.credential_expired(now) {
            return Ok(None);
        }
        let now = now as i64;
        let stamp = iso(now)?;
        let mut session_args = mfa.bindings();
        session_args[4] = D1Type::Real(now as f64);
        let row = &self.state.row;
        let active = format!(
            "SELECT 1 FROM platform_sessions s
              JOIN platform_projects p ON p.id = s.project_id
              JOIN platform_users u ON (u.project_id, u.id) = (s.project_id, s.user_id)
              WHERE {ACTIVE} AND p.auth_policy = ?6 AND (?7 = 0 OR s.factors >= u.minimum_factors)
                AND (?8 = 0 OR s.mfa_checked_at_ms >= ?5 - {RECENT_MS}) AND u.account_profile = ?17"
        );
        let recovery = serde_json::to_string(&self.state.recovery)?;
        fn bind_text(text: Option<&str>) -> D1Type<'_> {
            text.map_or(D1Type::Null, D1Type::Text)
        }
        let change = mfa
            .db
            .prepare(format!(
                "UPDATE platform_mfa SET totp_id = ?10, totp_secret = ?11, totp_verified = ?12, totp_step = ?13,
                                     recovery_codes = ?14, mutation_id = ?15, revision = revision + 1
             WHERE project_id = ?1 AND user_id = ?2 AND revision = ?9 AND EXISTS ({active})
               AND (?16 IS NULL OR EXISTS (SELECT 1 FROM platform_mfa_challenges c
                    WHERE c.project_id = ?1 AND c.user_id = ?2 AND c.id = ?16 AND c.expires_at_ms >= ?5))
             RETURNING revision",
            ))
            .bind_refs(session_args.iter().chain([
                &D1Type::Text(&row.policy),
                &D1Type::Integer(i32::from(self.guard.full())),
                &D1Type::Integer(i32::from(self.guard.recent())),
                &D1Type::Real(row.revision as f64),
                &bind_text(row.totp_id.as_deref()),
                &bind_text(row.totp_secret.as_deref()),
                &D1Type::Integer(i32::from(row.totp_verified)),
                &D1Type::Real(row.totp_step as f64),
                &D1Type::Text(&recovery),
                &D1Type::Text(&nonce),
                &bind_text(self.challenge.as_deref()),
                &D1Type::Text(&row.profile),
            ]))?;
        let claimed = "SELECT 1 FROM platform_mfa WHERE project_id = ?1 AND user_id = ?2 AND mutation_id = ?3";
        let guards = [&D1Type::Text(&mfa.user.project_id), &D1Type::Text(&mfa.user.user_id), &D1Type::Text(&nonce)];
        let mut writes = vec![change];
        if let Some(challenge) = self.challenge.as_deref() {
            writes.push(
                mfa.db
                    .prepare(format!(
                        "DELETE FROM platform_mfa_challenges
                WHERE project_id = ?1 AND user_id = ?2 AND id = ?4 AND EXISTS ({claimed})"
                    ))
                    .bind_refs(guards.into_iter().chain([&D1Type::Text(challenge)]))?,
            );
        }
        if self.update_profile {
            self.state.profile["$updatedAt"] = json!(stamp);
        }
        let enabled = self.state.profile["mfa"].as_bool().unwrap_or(false);
        let available = row.totp_verified == 1
            || self.state.profile["emailVerification"] == true
            || self.state.profile["phoneVerification"] == true;
        let required = if enabled && available { 2 } else { 1 };
        let profile = self.state.profile.to_string();
        writes.push(
            mfa.db
                .prepare(format!(
                    "UPDATE platform_users SET minimum_factors = ?4,
                account_profile = CASE WHEN ?5 IS NULL THEN account_profile ELSE
                  json_set(account_profile, '$.mfa', json(?5), '$.\"$updatedAt\"', ?6) END
                WHERE project_id = ?1 AND id = ?2 AND EXISTS ({claimed})"
                ))
                .bind_refs(guards.into_iter().chain([
                    &D1Type::Integer(required),
                    &if self.update_profile {
                        D1Type::Text(if enabled { "true" } else { "false" })
                    } else {
                        D1Type::Null
                    },
                    &D1Type::Text(&stamp),
                ]))?,
        );
        if !self.append.is_empty() {
            // Keep the order of the initial authentication factors.
            let current = self.state.session["factors"].as_array().cloned().unwrap_or_default();
            let mut factors = current;
            for factor in self.append {
                if !factors.iter().any(|existing| existing.as_str() == Some(factor)) {
                    factors.push(json!(factor));
                }
            }
            let labels = serde_json::to_string(&factors)?;
            if self.verify_session {
                self.state.session["mfaUpdatedAt"] = json!(stamp);
            }
            self.state.session["factors"] = json!(factors);
            writes.push(
                mfa.db
                    .prepare(format!(
                        "UPDATE platform_sessions SET factors = max(factors, json_array_length(?5)),
                   response = iif(?6 IS NULL, json_set(response, '$.factors', json(?5)),
                                  json_set(response, '$.factors', json(?5), '$.mfaUpdatedAt', ?7)),
                   mfa_checked_at_ms = coalesce(?6, mfa_checked_at_ms)
                 WHERE project_id = ?1 AND user_id = ?2 AND id = ?4 AND EXISTS ({claimed})",
                    ))
                    .bind_refs(guards.into_iter().chain([
                        &D1Type::Text(&mfa.user.session_id),
                        &D1Type::Text(&labels),
                        &if self.verify_session { D1Type::Real(now as f64) } else { D1Type::Null },
                        &D1Type::Text(&stamp),
                    ]))?,
            );
        }
        let (event, audit, payload) = if self.verify_session {
            (
                format!("users.{}.sessions.{}.create", mfa.user.user_id, mfa.user.session_id),
                "challenges.update",
                self.state.session.to_string(),
            )
        } else {
            (format!("users.{}.{}", mfa.user.user_id, self.event), "user.update", profile)
        };
        writes.push(
            mfa.db
                .prepare(format!(
                    "INSERT INTO platform_outbox
             (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
             SELECT ?1, ?2, ?4, ?5, 'user/' || ?2, ?6, ?7 WHERE EXISTS ({claimed})"
                ))
                .bind_refs(guards.into_iter().chain([
                    &D1Type::Text(&event),
                    &D1Type::Text(audit),
                    &D1Type::Text(&payload),
                    &D1Type::Text(&stamp),
                ]))?,
        );
        let results = mfa.db.batch(writes).await?;
        let changed = results.first().ok_or_else(|| internal("missing MFA mutation result"))?;
        if changed.results::<Value>()?.is_empty() {
            return Ok(None);
        }
        Ok(Some(self.state))
    }
}

fn recent_required() -> Result<Response> {
    http::error(
        401,
        "user_challenge_required",
        "A recently successful challenge is required to complete this action. A challenge is considered recent for 5 minutes.",
    )
}

fn invalid_token() -> Result<Response> {
    http::error(401, "user_invalid_token", "Invalid token passed in the request.")
}

fn internal(message: &str) -> worker::Error {
    worker::Error::RustError(message.to_owned())
}

pub(crate) async fn prune(env: &Env) -> Result<()> {
    env.d1("PLATFORM")?
        .prepare(
            "DELETE FROM platform_mfa_challenges WHERE rowid IN (
        SELECT rowid FROM platform_mfa_challenges WHERE expires_at_ms < ?1 ORDER BY expires_at_ms LIMIT 500)",
        )
        .bind_refs([&D1Type::Real(Date::now().as_millis() as f64)])?
        .run()
        .await?;
    Ok(())
}
