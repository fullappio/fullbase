use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use super::{EVENT_PAYLOAD, Grant, KEY_ACTIVE, create::valid_phone, missing};
use crate::{
    account::{
        authenticate::{contact_target, email_policy, valid_email},
        input, invalid_parameter, iso, password, policy,
        sessions::private_json,
    },
    http, identifiers,
};

const CLAIMED: &str = "SELECT 1 FROM platform_users WHERE project_id = ?1 AND id = ?2 AND security_mutation_id = ?3";
const EMAIL_CONFLICT: &str = "EXISTS (SELECT 1 FROM platform_identity_emails e
    WHERE e.project_id = ?1 AND e.user_id <> ?5 AND e.email = ?8)";
const TARGET_CONFLICT: &str = "EXISTS (SELECT 1 FROM platform_users owner
    JOIN json_each(owner.account_profile, '$.targets') target
    WHERE owner.project_id = ?1 AND json_extract(target.value, '$.identifier') = ?8)";

#[derive(Clone, Copy)]
pub(crate) enum Property {
    Password,
    Email,
    Phone,
}

#[derive(Deserialize)]
struct Snapshot {
    profile: String,
    policy: String,
    password_hash: Option<String>,
    password_algorithm: String,
    password_options: String,
    password_history: String,
}

#[derive(Deserialize)]
struct Updated {
    response: String,
}

impl Property {
    pub(super) fn lookup(method: &Method, path: &str) -> Option<Self> {
        match (method, path) {
            (Method::Patch, "password") => Some(Self::Password),
            (Method::Patch, "email") => Some(Self::Email),
            (Method::Patch, "phone") => Some(Self::Phone),
            _ => None,
        }
    }

    pub(super) async fn respond(
        self,
        request: &mut Request,
        env: &Env,
        db: &D1Database,
        grant: &Grant,
        id: &str,
    ) -> Result<Response> {
        let field = match self {
            Self::Password => "password",
            Self::Email => "email",
            Self::Phone => "number",
        };
        let mut body = match input::<Map<String, Value>>(request).await? {
            Ok(body) => body,
            Err(response) => return Ok(response),
        };
        let Some(value) = body.remove(field) else {
            return invalid_parameter(field, "Value is required");
        };
        let Some(value) = value.as_str() else {
            return invalid_parameter(field, "Value must be a string");
        };
        let snapshot = db
            .prepare(format!(
                "SELECT u.account_profile AS profile, p.auth_policy AS policy, u.password_hash, u.password_algorithm,
                    u.password_options, u.password_history
             FROM platform_users u JOIN platform_projects p ON p.id = u.project_id
             WHERE u.project_id = ?1 AND u.id = ?5 AND {KEY_ACTIVE}",
            ))
            .bind_refs(grant.bindings().iter().chain([&D1Type::Text(id)]))?
            .first::<Snapshot>(None)
            .await?;
        let Some(snapshot) = snapshot else {
            return missing();
        };
        let mutation = Mutation::new(grant, id, &snapshot)?;
        match self {
            Self::Password => mutation.password(env, db, value).await,
            Self::Email => mutation.contact(db, "email", value).await,
            Self::Phone => mutation.contact(db, "phone", value).await,
        }
    }
}

struct Mutation<'a> {
    grant: &'a Grant,
    user: &'a str,
    nonce: String,
    snapshot: &'a Snapshot,
    settings: policy::Policy,
    now: i64,
    stamp: String,
}

impl<'a> Mutation<'a> {
    fn new(grant: &'a Grant, user: &'a str, snapshot: &'a Snapshot) -> Result<Self> {
        let now = Date::now().as_millis() as i64;
        Ok(Self {
            grant,
            user,
            snapshot,
            now,
            nonce: identifiers::mutation_token()?,
            settings: serde_json::from_str(&snapshot.policy)?,
            stamp: iso(now)?,
        })
    }

    async fn password(&self, env: &Env, db: &D1Database, value: &str) -> Result<Response> {
        if !value.is_empty() && !self.settings.password_format(value) {
            return invalid_parameter("password", "Password does not meet the project's strength requirements");
        }
        let model: Value = serde_json::from_str(&self.snapshot.profile)?;
        let personal = |field: &str| model[field].as_str().unwrap_or_default();
        if (value.is_empty() && self.settings.checks_personal_data())
            || self.settings.personal_password_for_account(
                value,
                self.user,
                personal("email"),
                personal("name"),
                personal("phone"),
                true,
            )
        {
            return super::personal_password_error();
        }
        let mut history: Vec<String> = serde_json::from_str(&self.snapshot.password_history)?;
        let history_limit = self.settings.password_history.unwrap_or_default() as usize;
        let (hash, breach) = if value.is_empty() {
            (None, None)
        } else {
            let breach = match policy::read_breach(&self.settings, env, value)? {
                Ok(result) => result,
                Err(response) => return Ok(response),
            };
            if self.settings.reject_pwned_users(breach) {
                return policy::pwned_error();
            }
            let options: Value = serde_json::from_str(&self.snapshot.password_options)?;
            if history_limit != 0
                && history.iter().any(|saved| {
                    let algorithm = if saved.starts_with("$argon2") {
                        "argon2"
                    } else if saved.starts_with("$2") {
                        "bcrypt"
                    } else if saved.starts_with("$P$") || saved.starts_with("$H$") {
                        "phpass"
                    } else {
                        &self.snapshot.password_algorithm
                    };
                    password::check(value, algorithm, saved, &options).is_some()
                })
            {
                return http::error(
                    400,
                    "user_password_recently_used",
                    "The password you are trying to use is similar to your previous password. For your security, please choose a different password and try again.",
                );
            }
            let hash = password::hash(value)?;
            if history_limit != 0 {
                history.push(hash.clone());
                history.drain(..history.len().saturating_sub(history_limit));
            }
            (Some(hash), breach)
        };
        let history = serde_json::to_string(&history)?;
        let model = self.grant.read_model();
        let change = db
            .prepare(format!(
                r#"UPDATE platform_users
               SET password_hash = ?6, password_history = ?7, security_mutation_id = ?8,
                   password_algorithm = CASE WHEN ?6 IS NULL THEN password_algorithm ELSE 'argon2' END,
                   password_options = CASE WHEN ?6 IS NULL THEN password_options ELSE ?9 END,
                   password_changed_at_ms = ?10,
                   account_profile = json_set(account_profile, '$.passwordPwned', json(?11),
                                                '$.passwordUpdate', ?12, '$."$updatedAt"', ?12)
               WHERE project_id = ?1 AND id = ?5 AND {KEY_ACTIVE}
                 AND password_hash IS ?13 AND password_history = ?14 AND account_profile = ?15
                 AND EXISTS (SELECT 1 FROM platform_projects WHERE id = ?1 AND auth_policy = ?16)
               RETURNING {model} AS response"#,
            ))
            .bind_refs(self.grant.bindings().iter().chain([
                &D1Type::Text(self.user),
                &hash.as_deref().map_or(D1Type::Null, D1Type::Text),
                &D1Type::Text(&history),
                &D1Type::Text(&self.nonce),
                &D1Type::Text(password::current_options()),
                &D1Type::Real(self.now as f64),
                &D1Type::Text(&json!(breach).to_string()),
                &D1Type::Text(&self.stamp),
                &self.snapshot.password_hash.as_deref().map_or(D1Type::Null, D1Type::Text),
                &D1Type::Text(&self.snapshot.password_history),
                &D1Type::Text(&self.snapshot.profile),
                &D1Type::Text(&self.snapshot.policy),
            ]))?;
        let mut effects = Vec::new();
        if self.settings.invalidate_sessions.unwrap_or(true) {
            effects.push(
                db.prepare(format!(
                    "DELETE FROM platform_sessions WHERE project_id = ?1 AND user_id = ?2 AND EXISTS ({CLAIMED})",
                ))
                .bind_refs(self.claim().iter())?,
            );
            effects.push(
                db.prepare(format!(
                    "DELETE FROM platform_mfa_challenges WHERE project_id = ?1 AND user_id = ?2 AND EXISTS ({CLAIMED})",
                ))
                .bind_refs(self.claim().iter())?,
            );
        }
        self.commit(db, change, effects, "password").await
    }

    async fn contact(&self, db: &D1Database, field: &'static str, value: &str) -> Result<Response> {
        let is_email = field == "email";
        let email = (!value.is_empty() && is_email).then(|| valid_email(value)).flatten();
        if !value.is_empty() {
            if is_email && email.is_none() {
                return invalid_parameter("email", "Value must be a valid email address");
            }
            if !is_email && !valid_phone(value) {
                return invalid_parameter(
                    "number",
                    "Phone number must start with a '+' can have a maximum of fifteen digits.",
                );
            }
        }
        let normalized = email.as_ref().map(|email| String::from_utf8_lossy(email.get()));
        let address = normalized.as_deref().unwrap_or(value);
        let mut profile: Value = serde_json::from_str(&self.snapshot.profile)?;
        let previous = profile[field].as_str().unwrap_or_default().to_owned();
        if is_email {
            if let Some(email) = &email {
                let metadata = match email_policy(email, &self.settings)? {
                    Ok(value) => value,
                    Err(response) => return Ok(response),
                };
                profile.as_object_mut().expect("user profile is an object").extend(metadata);
            } else {
                for key in
                    ["emailCanonical", "emailIsCanonical", "emailIsCorporate", "emailIsDisposable", "emailIsFree"]
                {
                    profile[key] = Value::Null;
                }
            }
        }
        profile[field] = json!(address);
        profile[if is_email { "emailVerification" } else { "phoneVerification" }] = Value::Bool(false);
        profile["$updatedAt"] = json!(self.stamp);
        let targets =
            profile["targets"].as_array_mut().ok_or_else(|| worker::Error::RustError("invalid user targets".into()))?;
        let target = targets.iter().position(|target| !previous.is_empty() && target["identifier"] == previous);
        let kind = if is_email { "email" } else { "sms" };
        match (target, address.is_empty()) {
            (Some(index), true) => {
                targets.remove(index);
            }
            (Some(index), false) => {
                targets[index]["identifier"] = json!(address);
                targets[index]["$updatedAt"] = json!(self.stamp);
            }
            (None, false) => targets.push(contact_target(self.user, kind, address, &self.stamp)?),
            (None, true) => {}
        }
        let profile = profile.to_string();
        let model = self.grant.read_model();
        let change = db
            .prepare(format!(
                "UPDATE OR IGNORE platform_users
             SET security_mutation_id = ?6, account_profile = ?7,
                 email = CASE WHEN ?9 = 1 THEN nullif(?8, '') ELSE email END,
                 minimum_factors = CASE WHEN json_extract(?7, '$.mfa') AND (
                     json_extract(?7, '$.emailVerification') OR json_extract(?7, '$.phoneVerification')
                     OR EXISTS (SELECT 1 FROM platform_mfa WHERE project_id = ?1 AND user_id = ?5 AND totp_verified = 1)
                 ) THEN 2 ELSE 1 END
             WHERE project_id = ?1 AND id = ?5 AND {KEY_ACTIVE} AND account_profile = ?10
               AND EXISTS (SELECT 1 FROM platform_projects WHERE id = ?1 AND auth_policy = ?11)
               AND (?8 = '' OR (NOT {TARGET_CONFLICT} AND (?9 = 0 OR NOT {EMAIL_CONFLICT})))
             RETURNING {model} AS response",
            ))
            .bind_refs(self.grant.bindings().iter().chain([
                &D1Type::Text(self.user),
                &D1Type::Text(&self.nonce),
                &D1Type::Text(&profile),
                &D1Type::Text(address),
                &D1Type::Integer(i32::from(is_email)),
                &D1Type::Text(&self.snapshot.profile),
                &D1Type::Text(&self.snapshot.policy),
            ]))?;
        let invalidate = db
            .prepare(format!(
                "DELETE FROM platform_mfa_challenges
             WHERE project_id = ?1 AND user_id = ?2 AND factor = ?4 AND ?5 <> ?6 AND EXISTS ({CLAIMED})",
            ))
            .bind_refs(self.claim().iter().chain([
                &D1Type::Text(field),
                &D1Type::Text(&previous),
                &D1Type::Text(address),
            ]))?;
        let mut effects = vec![invalidate];
        if !is_email && previous != address {
            effects.push(
                db.prepare(format!(
                    "DELETE FROM platform_account_tokens
                     WHERE project_id = ?1 AND user_id = ?2 AND destination = ?4 AND kind <> 'generic'
                       AND EXISTS ({CLAIMED})",
                ))
                .bind_refs(self.claim().iter().chain([&D1Type::Text(&previous)]))?,
            );
        }
        if is_email && !previous.is_empty() && !previous.eq_ignore_ascii_case(address) {
            // A corrected address must stop owning the old one (privacy finding
            // P-14). The legacy import row is removed first; its trigger and the
            // explicit release below drop the owner row unless an OAuth identity
            // still claims the address.
            effects.push(
                db.prepare(format!(
                    "DELETE FROM platform_legacy_identity_emails
                     WHERE project_id = ?1 AND user_id = ?2 AND lower(email) = lower(?4)
                       AND EXISTS ({CLAIMED})",
                ))
                .bind_refs(self.claim().iter().chain([&D1Type::Text(&previous)]))?,
            );
            effects.push(
                db.prepare(format!(
                    "DELETE FROM platform_identity_email_owners
                     WHERE project_id = ?1 AND user_id = ?2 AND email = lower(?4)
                       AND NOT EXISTS (SELECT 1 FROM platform_legacy_identity_emails l
                                        WHERE l.project_id = ?1 AND l.user_id = ?2
                                          AND lower(l.email) = lower(?4))
                       AND NOT EXISTS (SELECT 1 FROM platform_identities i
                                        WHERE i.project_id = ?1 AND i.user_id = ?2
                                          AND lower(i.provider_email) = lower(?4))
                       AND EXISTS ({CLAIMED})",
                ))
                .bind_refs(self.claim().iter().chain([&D1Type::Text(&previous)]))?,
            );
        }
        let result = self.commit(db, change, effects, field).await?;
        if result.status_code() != 409 || address.is_empty() {
            return Ok(result);
        }
        Ok(self.contact_conflict(db, address, is_email).await?.unwrap_or(result))
    }

    async fn contact_conflict(&self, db: &D1Database, address: &str, is_email: bool) -> Result<Option<Response>> {
        let collision = db
            .prepare(format!(
                "SELECT CASE
                WHEN ?9 = 1 AND {EMAIL_CONFLICT} THEN 'email'
                WHEN {TARGET_CONFLICT} THEN 'target'
                WHEN ?9 = 1 AND EXISTS (SELECT 1 FROM platform_users WHERE project_id = ?1 AND email = ?8) THEN 'email'
                WHEN ?9 = 0 AND EXISTS (SELECT 1 FROM platform_users WHERE project_id = ?1
                    AND json_extract(account_profile, '$.phone') = ?8) THEN 'phone'
             END AS conflict WHERE {KEY_ACTIVE}",
            ))
            .bind_refs(self.grant.bindings().iter().chain([
                &D1Type::Text(self.user),
                &D1Type::Null,
                &D1Type::Null,
                &D1Type::Text(address),
                &D1Type::Integer(i32::from(is_email)),
            ]))?
            .first::<Option<String>>(Some("conflict"))
            .await?
            .flatten();
        let (kind, message) = match collision.as_deref() {
            Some("email") => {
                ("user_email_already_exists", "A user with the same email already exists in the current project.")
            }
            Some("phone") => (
                "user_phone_already_exists",
                "A user with the same phone number already exists in the current project.",
            ),
            Some("target") => ("user_target_already_exists", "A target with the same ID already exists."),
            _ => return Ok(None),
        };
        Ok(Some(http::error(409, kind, message)?))
    }

    fn claim(&self) -> [D1Type<'_>; 3] {
        [D1Type::Text(&self.grant.project), D1Type::Text(self.user), D1Type::Text(&self.nonce)]
    }

    async fn commit(
        &self,
        db: &D1Database,
        change: D1PreparedStatement,
        mut effects: Vec<D1PreparedStatement>,
        field: &str,
    ) -> Result<Response> {
        let event = db
            .prepare(format!(
                "INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
             SELECT ?1, '', 'users.' || ?2 || '.update.' || ?4, 'user.update', 'user/' || ?2,
                    {EVENT_PAYLOAD}, ?5
             FROM platform_users WHERE project_id = ?1 AND id = ?2 AND security_mutation_id = ?3",
            ))
            .bind_refs(self.claim().iter().chain([&D1Type::Text(field), &D1Type::Text(&self.stamp)]))?;
        let mut writes = vec![change, event];
        writes.append(&mut effects);
        let results = db.batch(writes).await?;
        let results = results.first().ok_or_else(|| worker::Error::RustError("missing Users write result".into()))?;
        let Some(row) = results.results::<Updated>()?.into_iter().next() else {
            return http::error(409, "general_conflict", "The user changed while the request was being processed.");
        };
        private_json(&serde_json::from_str(&row.response)?, 200)
    }
}
