use chrono::DateTime;
use serde::Deserialize;
use utopia_auth::password::{self, PersonalData, Strength as PasswordStrength};
use worker::{
    Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::http;

const LONG_SESSION: u32 = 31_536_000;
const COMMON_PASSWORDS: &str = include_str!("../../../../../app/assets/security/10k-common-passwords");

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Policy {
    email_password: Option<bool>,
    pub email_otp: Option<bool>,
    #[serde(rename = "usersAuthMagicURL")]
    pub magic_url: Option<bool>,
    pub account_devices: Option<bool>,
    anonymous: Option<bool>,
    duration: Option<u32>,
    pub limit: Option<u32>,
    password_strength: Option<Strength>,
    #[serde(default)]
    password_dictionary: bool,
    #[serde(default)]
    password_dictionary_deny_list: Vec<String>,
    #[serde(default)]
    personal_data_check: bool,
    #[serde(default)]
    personal_data_deny_list: Vec<String>,
    pub password_history: Option<u32>,
    pub invalidate_sessions: Option<bool>,
    password_rotation: Option<Rotation>,
    pub passwords_invalidated_at: Option<String>,
    password_pwned: Option<Breach>,
    #[serde(default)]
    pub disposable_emails: bool,
    #[serde(default)]
    pub canonical_emails: bool,
    #[serde(default)]
    pub free_emails: bool,
    #[serde(default)]
    pub corporate_emails: bool,
}

#[derive(Deserialize, Default)]
struct Strength {
    min: Option<usize>,
    #[serde(default)]
    uppercase: bool,
    #[serde(default)]
    lowercase: bool,
    #[serde(default)]
    number: bool,
    #[serde(default)]
    symbols: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rotation {
    #[serde(default)]
    enabled: bool,
    max_age: Option<u32>,
}

#[derive(Deserialize)]
struct Breach {
    enabled: Option<bool>,
    #[serde(default)]
    users: bool,
    #[serde(default)]
    sessions: bool,
}

const MOCK_PWNED: &[&str] = &["pwned-fixture-common", "pwned-fixture-uncommon", "pwned-fixture-rare"];

impl Policy {
    pub fn allows(&self, anonymous: bool) -> bool {
        if anonymous { self.anonymous } else { self.email_password }.unwrap_or(true)
    }

    pub fn duration(&self) -> u32 {
        self.duration.unwrap_or(LONG_SESSION)
    }

    pub fn duration_header(&self, duration: Option<u32>) -> std::result::Result<u32, String> {
        let max = self.duration();
        if let Some(seconds) = duration {
            if !(60..=LONG_SESSION).contains(&seconds) {
                return Err("Invalid `duration` param: Value must be between 60 and 31536000".to_owned());
            }
            if seconds > max {
                return Err(format!(
                    "Session duration cannot exceed the project maximum session length of {max} seconds."
                ));
            }
        }
        Ok(duration.unwrap_or(max))
    }

    pub fn expired_password(&self, changed_at: i64, now: i64) -> bool {
        let rotated = self.password_rotation.as_ref().is_some_and(|rotation| {
            rotation.enabled
                && now.saturating_sub(changed_at) > i64::from(rotation.max_age.unwrap_or(LONG_SESSION)) * 1000
        });
        rotated
            || self.passwords_invalidated_at.as_ref().is_some_and(|cutoff| {
                DateTime::parse_from_rfc3339(cutoff).map_or(true, |cutoff| changed_at <= cutoff.timestamp_millis())
            })
    }

    pub fn password_format(&self, password: &str) -> bool {
        password::valid(password, false)
            && self.password_strength.as_ref().is_none_or(|strength| strength.accepts(password))
            && !self.blocked_password(password)
    }

    pub(super) fn first_password_format_error(&self, value: &str) -> Option<String> {
        if let Some(strength) = &self.password_strength
            && !strength.accepts(value)
        {
            return Some(strength.spec().description());
        }
        self.blocked_password(value).then(|| {
            "Password must be between 8 and 256 characters long, and must not be a common or custom blocked password.".to_owned()
        })
    }

    fn blocked_password(&self, value: &str) -> bool {
        self.password_dictionary
            && (COMMON_PASSWORDS.lines().any(|entry| entry == value)
                || self.password_dictionary_deny_list.iter().any(|entry| entry == value))
    }

    pub fn personal_password(&self, password: &str, user: &str, email: &str, name: &str) -> bool {
        self.personal_password_for_account(password, user, email, name, "", true)
    }

    pub fn checks_personal_data(&self) -> bool {
        self.personal_data_check
    }

    pub fn personal_password_for_account(
        &self,
        password: &str,
        user: &str,
        email: &str,
        name: &str,
        phone: &str,
        plaintext: bool,
    ) -> bool {
        if !self.personal_data_check {
            return false;
        }
        let deny_list = if plaintext { self.personal_data_deny_list.as_slice() } else { &[] };
        !PersonalData { user, email, name, phone, strict: false, allow_empty: false, deny_list }.is_valid(password)
    }

    pub fn breach_result(&self, env: &Env, password: &str) -> std::result::Result<Option<bool>, &'static str> {
        if self.password_pwned.as_ref().and_then(|policy| policy.enabled) == Some(false) {
            return Ok(None);
        }
        let dsn = env
            .var("_APP_PWNED_PASSWORDS_DSN")
            .ok()
            .map(|value| value.to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "none://localhost".to_owned());
        let scheme = dsn.split_once("://").map_or("", |(scheme, _)| scheme).to_ascii_lowercase();
        match scheme.as_str() {
            // No breach service is asked; the project policy can be enabled but sees a clean answer.
            "none" => Ok(Some(false)),
            "mock" => {
                if env.var("_APP_ENV").ok().is_some_and(|value| value.to_string().eq_ignore_ascii_case("production")) {
                    return Err("The mock breach validator cannot be used in production.");
                }
                Ok(Some(MOCK_PWNED.contains(&password)))
            }
            // A network provider is intentionally not contacted from this runtime; an
            // operator must explicitly keep the policy off or use the local mock.
            "hibp" | "appwrite" => Err(
                "The configured breached password service is not available in this runtime. Please try again later.",
            ),
            _ => Err("Unknown _APP_PWNED_PASSWORDS_DSN scheme."),
        }
    }

    pub fn reject_pwned_users(&self, breach: Option<bool>) -> bool {
        breach == Some(true) && self.password_pwned.as_ref().is_some_and(|policy| policy.users)
    }

    pub fn reject_pwned_sessions(&self, breach: Option<bool>) -> bool {
        breach == Some(true) && self.password_pwned.as_ref().is_some_and(|policy| policy.sessions)
    }
}

impl Strength {
    fn spec(&self) -> PasswordStrength {
        PasswordStrength::new(self.min.unwrap_or(8), self.uppercase, self.lowercase, self.number, self.symbols)
    }

    fn accepts(&self, value: &str) -> bool {
        self.spec().is_valid(value, false)
    }
}

pub(super) fn valid_password_length(password: &str) -> bool {
    password::valid(password, false)
}

pub(super) fn read_breach(
    policy: &Policy,
    env: &Env,
    password: &str,
) -> Result<std::result::Result<Option<bool>, Response>> {
    match policy.breach_result(env, password) {
        Ok(value) => Ok(Ok(value)),
        Err(message) => Ok(Err(http::error(503, "general_pwned_passwords_unavailable", message)?)),
    }
}

pub(super) fn pwned_error() -> Result<Response> {
    http::error(
        400,
        "user_password_pwned",
        "The password you are trying to use has been exposed in a known data breach. For your security, please choose a different password and try again.",
    )
}

pub(crate) async fn policy_document(db: &D1Database, project: &str) -> Result<Option<String>> {
    db.prepare("SELECT auth_policy FROM platform_projects WHERE id = ?1")
        .bind_refs([&D1Type::Text(project)])?
        .first(Some("auth_policy"))
        .await
}

pub(crate) fn client_ip(request: &Request) -> Result<String> {
    let ip = request.headers().get("CF-Connecting-IP")?.unwrap_or_default();
    if let Ok(ip) = ip.parse::<std::net::IpAddr>() {
        return Ok(ip.to_string());
    }
    Ok("127.0.0.1".to_owned())
}
