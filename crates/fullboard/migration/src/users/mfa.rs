use std::{collections::BTreeSet, io::Write};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use utopia_auth::totp;

use super::{
    User, optional_literal,
    secrets::{decoded_text, seal},
    valid_id,
};
use crate::{
    Result,
    projects::{literal, timestamp},
};

pub(super) struct MfaRows {
    authenticator: Option<Totp>,
    recovery: String,
    challenges: Vec<Challenge>,
}

struct Totp {
    id: String,
    secret: String,
    step: i64,
    verified: bool,
}

#[derive(Serialize)]
struct Recovery {
    id: String,
    secret: String,
}

struct Challenge {
    id: String,
    factor: String,
    code: String,
    destination: String,
    created: i64,
    expires: i64,
}

impl MfaRows {
    pub fn prepare(project: &str, user: &User) -> Result<Self> {
        let mut authenticators = user.authenticators.iter().filter(|authenticator| authenticator.kind == "totp");
        let authenticator = if let Some(auth) = authenticators.next() {
            if authenticators.next().is_some() {
                return Err("multiple TOTP authenticators".into());
            }
            let id = auth.id.as_deref().filter(|id| valid_id(id)).ok_or("missing TOTP authenticator ID")?;
            let data = if auth.data.is_object() && auth.data.get("method").is_none() {
                auth.data.clone()
            } else {
                serde_json::from_str::<Value>(&decoded_text(&auth.data)?).map_err(|_| "invalid historical TOTP data")?
            };
            let secret = data["secret"]
                .as_str()
                .filter(|value| totp::valid_secret(value))
                .ok_or("invalid historical TOTP secret")?;
            let step = data
                .get("step")
                .map_or(Some(-1), Value::as_i64)
                .filter(|step| *step >= -1)
                .ok_or("invalid spent TOTP step")?;
            Some(Totp {
                id: id.to_owned(),
                secret: seal(project, &user.id, "totp", id, secret)?,
                step,
                verified: auth.verified,
            })
        } else {
            None
        };
        let mut recovery = Vec::new();
        let mut plaintext = BTreeSet::new();
        if let Some(codes) = user.fields.get("mfaRecoveryCodes").filter(|value| !value.is_null()) {
            for code in codes.as_array().ok_or("recovery codes must be an array")? {
                let code = decoded_text(code)?;
                if code.len() != 10 || !code.bytes().all(|byte| byte.is_ascii_hexdigit()) || plaintext.contains(&code) {
                    return Err("invalid or duplicate historical recovery code".into());
                }
                let id = hex_id()?;
                let secret = seal(project, &user.id, "recovery", &id, &code)?;
                recovery.push(Recovery { id, secret });
                plaintext.insert(code);
            }
        }
        let challenges = challenges(project, user)?;
        Ok(Self { authenticator, recovery: serde_json::to_string(&recovery)?, challenges })
    }

    pub fn verified(&self) -> bool {
        self.authenticator.as_ref().is_some_and(|totp| totp.verified)
    }

    pub fn write_sql(&self, output: &mut impl Write, project: &str, user: &str) -> Result<()> {
        let auth_id = self.authenticator.as_ref().map_or("NULL".to_owned(), |totp| literal(&totp.id));
        let auth_secret = self.authenticator.as_ref().map_or("NULL".to_owned(), |totp| literal(&totp.secret));
        let auth_step = self.authenticator.as_ref().map_or(-1, |totp| totp.step);
        let verified = u8::from(self.verified());
        let recovery = literal(&self.recovery);
        writeln!(
            output,
            "UPDATE platform_mfa SET totp_id = {auth_id}, totp_secret = {auth_secret}, totp_step = {auth_step},
                  totp_verified = {verified}, recovery_codes = {recovery}, revision = revision + 1, mutation_id = NULL
                  WHERE project_id = {project} AND user_id = {user}
                  AND (totp_id IS NOT {auth_id} OR totp_secret IS NOT {auth_secret} OR totp_step <> {auth_step}
                       OR totp_verified <> {verified} OR recovery_codes IS NOT {recovery} OR mutation_id IS NOT NULL);"
        )?;
        writeln!(output, "DELETE FROM platform_mfa_challenges WHERE project_id = {project} AND user_id = {user};")?;
        for challenge in &self.challenges {
            let id = literal(&challenge.id);
            let factor = literal(&challenge.factor);
            let code = optional_literal(&challenge.code);
            let destination = optional_literal(&challenge.destination);
            let created = challenge.created;
            let expires = challenge.expires;
            writeln!(output, "INSERT INTO platform_mfa_challenges (project_id, user_id, id, factor, created_at_ms,
                   expires_at_ms, code, destination) VALUES ({project}, {user}, {id}, {factor}, {created}, {expires}, {code}, {destination});")?;
        }
        Ok(())
    }
}

fn challenges(project: &str, user: &User) -> Result<Vec<Challenge>> {
    #[derive(Deserialize)]
    struct Source {
        #[serde(rename = "$id")]
        id: String,
        #[serde(rename = "$createdAt")]
        created: String,
        expire: String,
        #[serde(rename = "type")]
        kind: String,
        #[serde(default)]
        code: Value,
    }
    let Some(raw) = user.fields.get("challenges").filter(|value| !value.is_null()) else {
        return Ok(Vec::new());
    };
    let records: Vec<Source> = serde_json::from_value(raw.clone()).map_err(|_| "invalid historical MFA challenges")?;
    let mut ids = BTreeSet::new();
    let mut challenges = Vec::new();
    for record in records {
        if !matches!(record.kind.as_str(), "totp" | "recoveryCode" | "email" | "phone" | "custom") {
            continue;
        }
        if !valid_id(&record.id) || !ids.insert(record.id.clone()) {
            return Err("invalid or duplicate MFA challenge ID".into());
        }
        let (code, destination) = match record.kind.as_str() {
            "email" | "phone" | "custom" => {
                let receiver = if record.kind == "custom" {
                    ""
                } else {
                    user.fields
                        .get(&record.kind)
                        .and_then(Value::as_str)
                        .filter(|value| !value.is_empty())
                        .ok_or("missing destination for a historic MFA challenge")?
                };
                let code = decoded_text(&record.code)?;
                if code.len() != 6 || !code.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Err("invalid historical MFA challenge code".into());
                }
                (seal(project, &user.id, "challenge", &record.id, &code)?, receiver.to_owned())
            }
            _ => (String::new(), String::new()),
        };
        let created = timestamp(&record.created).map_err(|_| "invalid MFA challenge creation time")?;
        let expires = timestamp(&record.expire).map_err(|_| "invalid MFA challenge expiration time")?;
        challenges.push(Challenge { id: record.id, factor: record.kind, code, destination, created, expires });
    }
    Ok(challenges)
}

fn hex_id() -> Result<String> {
    use std::fmt::Write;
    let mut result = String::with_capacity(32);
    for byte in utopia_auth::random_bytes(16) {
        write!(result, "{byte:02x}")?;
    }
    Ok(result)
}
