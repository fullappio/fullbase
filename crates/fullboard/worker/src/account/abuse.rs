use serde::Deserialize;
use sha2::{Digest, Sha256};
use worker::{
    Date, Env, Response, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

const WINDOW_MS: i64 = 3_600_000;
/// The widest window and highest count the shared route limiter will accept.
const ROUTE_WINDOW_MAX: u32 = 3_600;
const ROUTE_LIMIT_MAX: u32 = 1_000;

/// A refused reservation, carrying the reference headers for the 429 response.
pub(crate) struct RateLimit {
    pub(crate) limit: u32,
    pub(crate) reset: i64,
    pub(crate) retry_after: u32,
}

impl RateLimit {
    pub(crate) fn response(&self) -> Result<Response> {
        let mut response = crate::http::error(
            429,
            "general_rate_limit_exceeded",
            "Rate limit for the current endpoint has been exceeded. Please try again after some time.",
        )?;
        let headers = response.headers_mut();
        headers.set("Retry-After", &self.retry_after.to_string())?;
        headers.set("X-RateLimit-Limit", &self.limit.to_string())?;
        headers.set("X-RateLimit-Remaining", "0")?;
        headers.set("X-RateLimit-Reset", &self.reset.to_string())?;
        Ok(response)
    }
}

fn limited(expiry: i64, now: i64, limit: u32) -> Result<Response> {
    RateLimit {
        limit,
        reset: expiry / 1000,
        retry_after: u32::try_from((expiry - now + 999).max(1000) / 1000).unwrap_or(ROUTE_WINDOW_MAX),
    }
    .response()
}

#[derive(Clone, Copy)]
pub(crate) enum Kind<'a> {
    Registration,
    Anonymous,
    Email(&'a str),
    Mfa(&'static str, &'a str),
    AccountJwt(&'static str, &'a str),
    ConsoleResource(&'a str),
    TeamInvitation(&'static str),
    Graphql(&'static str),
    EmailProofIssue(&'static str, &'a str, bool),
    EmailProofConfirm(&'static str, &'a str),
    LoginEmailIssue(&'static str, &'a str, u32),
    LoginToken(&'static str, &'a str),
    AccountPassword,
    AccountDevice(&'static str, u32),
    Passkey(&'static str, &'a str),
    PasskeyLogin(&'static str),
    NativeOidc,
    SessionRenewal(&'a str),
}

pub(crate) struct Reservation {
    project: String,
    limits: String,
    expiry: f64,
    closest: Option<(u32, u32)>,
}

#[derive(Deserialize)]
struct Count {
    subject: String,
    attempts: u32,
}

impl Reservation {
    pub async fn acquire(
        env: &Env,
        db: &D1Database,
        project: &str,
        ip: &str,
        kind: Kind<'_>,
        trusted: bool,
        now: i64,
    ) -> Result<std::result::Result<Self, Response>> {
        let window = if matches!(kind, Kind::AccountJwt(..) | Kind::Graphql(_) | Kind::ConsoleResource(_)) {
            60_000
        } else {
            WINDOW_MS
        };
        let expiry = (now / window + 1) * window;
        let mut reservation =
            Self { project: project.to_owned(), limits: "[]".to_owned(), expiry: expiry as f64, closest: None };
        // A trusted caller, or every caller while abuse checks are disabled,
        // only peeks at its counters: app/controllers/shared/api.php still
        // reports the closest limit through `TimeLimit::peek()` without counting.
        let peek = (trusted && !matches!(kind, Kind::LoginToken(..)))
            || env.var("_APP_OPTIONS_ABUSE").ok().is_some_and(|value| value.to_string() == "disabled");
        let multiplier = if env
            .var("_APP_OPTIONS_ABUSE_INCREASED_LIMIT_PROJECTS")
            .ok()
            .is_some_and(|value| value.to_string().split(',').any(|id| id.trim() == project))
        {
            100
        } else {
            1
        };
        let subject = |name: &str, value: &str| format!("{name}:{:x}", Sha256::digest(value.as_bytes()));
        let limits: Vec<(String, u32)> = match kind {
            Kind::Registration => vec![(subject("signup-ip", ip), 10 * multiplier)],
            Kind::Anonymous => vec![(subject("anon-ip", ip), 50 * multiplier)],
            Kind::Email(email) => {
                vec![(subject("email", email), 10 * multiplier), (subject("login-ip", ip), 100 * multiplier)]
            }
            Kind::Mfa(action, identifier) => vec![(subject(action, identifier), 10 * multiplier)],
            Kind::AccountJwt(route, user) => vec![(subject(route, user), 120 * multiplier)],
            Kind::ConsoleResource(user) => vec![(subject("console-resource", user), 120 * multiplier)],
            Kind::TeamInvitation(route) => vec![(subject(route, ip), 10 * multiplier)],
            Kind::Graphql(route) => vec![(subject(route, ip), 60 * multiplier)],
            Kind::EmailProofIssue(route, address, recovery) => {
                let mut limits = vec![(subject(route, address), 10 * multiplier)];
                if recovery {
                    limits.push((subject(&format!("{route}-ip"), ip), 10 * multiplier));
                }
                limits
            }
            Kind::EmailProofConfirm(route, user) => vec![(subject(route, user), 10 * multiplier)],
            Kind::LoginEmailIssue(route, address, maximum) => vec![
                (subject(route, address), maximum * multiplier),
                (subject(&format!("{route}-ip"), ip), maximum * multiplier),
            ],
            Kind::LoginToken(route, user) => {
                let mut limits = vec![
                    (subject(route, user), 10 * multiplier),
                    (subject(&format!("{route}-ip-user"), &format!("{ip}/{user}")), 10 * multiplier),
                ];
                if !trusted {
                    limits.push((subject(&format!("{route}-ip"), ip), 100 * multiplier));
                }
                limits
            }
            Kind::AccountPassword => vec![(subject("account-password-ip", ip), 10 * multiplier)],
            Kind::AccountDevice(route, maximum) => vec![(subject(route, ip), maximum * multiplier)],
            Kind::Passkey(route, actor) => vec![(subject(route, actor), 10 * multiplier)],
            Kind::PasskeyLogin(route) => vec![(subject(route, ip), 10 * multiplier)],
            Kind::NativeOidc => vec![(subject("id-token-session", ip), 10 * multiplier)],
            Kind::SessionRenewal(path) => vec![(subject("session-renewal", &format!("{path}/{ip}")), 10 * multiplier)],
        };
        if matches!(kind, Kind::Registration | Kind::Anonymous | Kind::PasskeyLogin(_) | Kind::Graphql(_)) {
            // The reference keeps these counters per URL and IP, without a
            // project: signing up or querying GraphQL on one project must not
            // buy a fresh budget on another.
            reservation.project = "console".to_owned();
        }
        if peek {
            // The reservation stays empty, so no release can take back a hit
            // this request never made.
            let subjects = serde_json::to_string(&limits)?;
            let counts = db
                .prepare(
                    "SELECT subject, attempts FROM platform_auth_attempts
                      WHERE project_id = ?1 AND expires_at_ms = ?2
                        AND subject IN (SELECT json_extract(value, '$[0]') FROM json_each(?3))",
                )
                .bind_refs(
                    [D1Type::Text(&reservation.project), D1Type::Real(reservation.expiry), D1Type::Text(&subjects)]
                        .iter(),
                )?
                .all()
                .await?
                .results::<Count>()?;
            // `TimeLimit::result()`: remaining is `max(0, limit - used - 1)`.
            reservation.closest = limits
                .iter()
                .map(|(subject, maximum)| {
                    let used = counts.iter().find(|row| row.subject == *subject).map_or(0, |row| row.attempts);
                    (*maximum, maximum.saturating_sub(used).saturating_sub(1))
                })
                .min_by_key(|(_, remaining)| *remaining);
            return Ok(Ok(reservation));
        }
        reservation.limits = serde_json::to_string(&limits)?;
        let rows = db
            .prepare(
                "WITH limits(subject, maximum) AS MATERIALIZED (
                    SELECT json_extract(value, '$[0]'), json_extract(value, '$[1]') FROM json_each(?3)
                 ), accepted(ok) AS MATERIALIZED (
                    SELECT NOT EXISTS (SELECT 1 FROM limits l JOIN platform_auth_attempts a USING(subject)
                       WHERE a.project_id = ?1 AND a.expires_at_ms = ?2 AND a.attempts >= l.maximum)
                 )
             INSERT INTO platform_auth_attempts (project_id, subject, expires_at_ms, attempts)
             SELECT ?1, l.subject, ?2, 1 FROM limits l CROSS JOIN accepted WHERE ok
             ON CONFLICT(project_id, subject, expires_at_ms) DO UPDATE SET attempts = attempts + 1
             RETURNING subject, attempts",
            )
            .bind_refs(reservation.bindings().iter())?
            .all()
            .await?
            .results::<Count>()?;
        if rows.len() != limits.len() {
            // The reference reports the closest limit on a refusal. The tightest
            // maximum is the limit that blocks first, and is exact for every
            // counter kept per the same request.
            let limit = limits.iter().map(|(_, maximum)| *maximum).min().unwrap_or(0);
            return Ok(Err(limited(expiry, now, limit)?));
        }
        reservation.closest = rows
            .into_iter()
            .filter_map(|row| {
                let (_, maximum) = limits.iter().find(|(subject, _)| *subject == row.subject)?;
                Some((*maximum, maximum.saturating_sub(row.attempts)))
            })
            .min_by_key(|(_, remaining)| *remaining);
        Ok(Ok(reservation))
    }

    /// A bounded throughput counter for a non-account route.
    ///
    /// The reference keys these limits by project, method, URL, IP and user;
    /// project keys and privileged console callers are trusted with throughput
    /// and do not consume the counter. `class` is the shared route class the
    /// caller derived (for example `db-create`), so a family of concrete paths
    /// shares one budget instead of opening a counter per resource ID.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn route(
        env: &Env,
        db: &D1Database,
        project: &str,
        ip: &str,
        actor: &str,
        key: &str,
        class: &str,
        method: &str,
        maximum: u32,
        seconds: u32,
        trusted: bool,
    ) -> Result<std::result::Result<Self, RateLimit>> {
        let now = Date::now().as_millis() as i64;
        let maximum = maximum.clamp(1, ROUTE_LIMIT_MAX);
        let seconds = seconds.clamp(1, ROUTE_WINDOW_MAX);
        let window = i64::from(seconds) * 1000;
        let expiry = (now / window + 1) * window;
        let mut reservation =
            Self { project: project.to_owned(), limits: "[]".to_owned(), expiry: expiry as f64, closest: None };
        if trusted || env.var("_APP_OPTIONS_ABUSE").ok().is_some_and(|value| value.to_string() == "disabled") {
            return Ok(Ok(reservation));
        }
        let subject =
            format!("route:{:x}", Sha256::digest(format!("{class}\0{method}\0{actor}\0{key}\0{ip}").as_bytes()));
        let limits = vec![(subject, maximum)];
        reservation.limits = serde_json::to_string(&limits)?;
        let rows = db
            .prepare(
                "WITH limits(subject, maximum) AS MATERIALIZED (
                    SELECT json_extract(value, '$[0]'), json_extract(value, '$[1]') FROM json_each(?3)
                 ), accepted(ok) AS MATERIALIZED (
                    SELECT NOT EXISTS (SELECT 1 FROM limits l JOIN platform_auth_attempts a USING(subject)
                       WHERE a.project_id = ?1 AND a.expires_at_ms = ?2 AND a.attempts >= l.maximum)
                 )
             INSERT INTO platform_auth_attempts (project_id, subject, expires_at_ms, attempts)
             SELECT ?1, l.subject, ?2, 1 FROM limits l CROSS JOIN accepted WHERE ok
             ON CONFLICT(project_id, subject, expires_at_ms) DO UPDATE SET attempts = attempts + 1
             RETURNING subject, attempts",
            )
            .bind_refs(reservation.bindings().iter())?
            .all()
            .await?
            .results::<Count>()?;
        if rows.len() != limits.len() {
            return Ok(Err(RateLimit {
                limit: maximum,
                reset: expiry / 1000,
                retry_after: u32::try_from((expiry - now + 999).max(1000) / 1000).unwrap_or(seconds),
            }));
        }
        reservation.closest = rows
            .into_iter()
            .filter_map(|row| {
                let (_, maximum) = limits.iter().find(|(subject, _)| *subject == row.subject)?;
                Some((*maximum, maximum.saturating_sub(row.attempts)))
            })
            .min_by_key(|(_, remaining)| *remaining);
        Ok(Ok(reservation))
    }

    fn bindings(&self) -> [D1Type<'_>; 3] {
        [D1Type::Text(&self.project), D1Type::Real(self.expiry), D1Type::Text(&self.limits)]
    }

    pub fn headers(&self, response: &mut Response) -> Result<()> {
        if let Some((limit, remaining)) = self.closest {
            let headers = response.headers_mut();
            headers.set("X-RateLimit-Limit", &limit.to_string())?;
            headers.set("X-RateLimit-Remaining", &remaining.to_string())?;
            headers.set("X-RateLimit-Reset", &(self.expiry as i64 / 1000).to_string())?;
        }
        Ok(())
    }

    pub fn release_with_session(&self, db: &D1Database, user: &str, session: &str) -> Result<D1PreparedStatement> {
        db.prepare(
            "UPDATE platform_auth_attempts SET attempts = max(attempts - 1, 0)
             WHERE project_id = ?1 AND expires_at_ms = ?2 AND subject IN (SELECT json_extract(value, '$[0]') FROM json_each(?3))
               AND EXISTS (SELECT 1 FROM platform_sessions WHERE project_id = ?1 AND user_id = ?4 AND id = ?5)"
        ).bind_refs(self.bindings().iter().chain([&D1Type::Text(user), &D1Type::Text(session)]))
    }
}

pub async fn prune(env: &Env) -> Result<()> {
    env.d1("PLATFORM")?
        .prepare(
            "DELETE FROM platform_auth_attempts WHERE rowid IN (
            SELECT rowid FROM platform_auth_attempts WHERE expires_at_ms <= ?1 ORDER BY expires_at_ms LIMIT 1000)",
        )
        .bind_refs([&D1Type::Real(Date::now().as_millis() as f64)])?
        .run()
        .await?;
    Ok(())
}
