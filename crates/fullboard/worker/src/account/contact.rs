use serde::Deserialize;
use serde_json::{Value, json};
use worker::{
    Date, Env, Request, Response, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use super::{
    authenticate::{email_policy, invalid_credentials, valid_email},
    input_fields, invalid_parameter, iso, password,
    policy::{self, Policy},
    sessions::private_json,
    users::{personal_password_error, valid_phone},
};
use crate::{
    access::Denial,
    http, identifiers,
    session::{ACTIVE_ACCOUNT, SessionUser},
};

const CLAIM: &str = "SELECT 1 FROM platform_users WHERE project_id=?1 AND id=?2 AND security_mutation_id=?3";
const COLLISION: &str = "CASE
    WHEN ?8='email' AND EXISTS (
        SELECT 1 FROM platform_identity_emails WHERE project_id=?1 AND user_id<>?2 AND email=?9
    ) THEN 'identity'
    WHEN EXISTS (
        SELECT 1 FROM platform_users owner JOIN json_each(owner.account_profile,'$.targets') target
        WHERE owner.project_id=?1 AND json_extract(target.value,'$.identifier')=?9
    ) THEN 'target'
    WHEN ?8='email' AND EXISTS (
        SELECT 1 FROM platform_users WHERE project_id=?1 AND id<>?2 AND email=?9
    ) THEN 'email'
    WHEN ?8='phone' AND EXISTS (
        SELECT 1 FROM platform_users WHERE project_id=?1 AND id<>?2 AND json_extract(account_profile,'$.phone')=?9
    ) THEN 'phone'
    END";

pub(super) enum Field {
    Email,
    Phone,
}

impl Field {
    fn keys(&self) -> (&'static str, &'static str) {
        match self {
            Self::Email => ("email", "emailVerification"),
            Self::Phone => ("phone", "phoneVerification"),
        }
    }
}

#[derive(Deserialize)]
struct Snapshot {
    profile: String,
    policy: String,
    #[serde(flatten)]
    password: password::State,
}

#[derive(Deserialize)]
struct Profile {
    response: String,
}

struct Mutation<'a> {
    user: &'a SessionUser,
    nonce: String,
    now: u64,
    stamp: String,
}

impl<'a> Mutation<'a> {
    fn new(user: &'a SessionUser) -> Result<Self> {
        let now = Date::now().as_millis();
        Ok(Self { user, nonce: identifiers::mutation_token()?, now, stamp: iso(now as i64)? })
    }

    fn bindings(&self) -> [D1Type<'_>; 3] {
        [self.user.project_id.as_str(), &self.user.user_id, &self.nonce].map(D1Type::Text)
    }

    async fn commit(
        &self,
        db: &D1Database,
        update: D1PreparedStatement,
        field: &str,
        changed_contact: bool,
    ) -> Result<Option<Response>> {
        let bindings = self.bindings();
        let event = db
            .prepare(format!(
                "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT ?1,?2,'users.'||?2||'.update.'||?4,'user.update','user/'||?2,account_profile,?5
             FROM platform_users WHERE project_id=?1 AND id=?2 AND security_mutation_id=?3",
            ))
            .bind_refs(bindings.iter().chain([&D1Type::Text(field), &D1Type::Text(&self.stamp)]))?;
        let mut statements = vec![update, event];
        if changed_contact {
            statements.push(db.prepare(format!(
                "DELETE FROM platform_mfa_challenges WHERE project_id=?1 AND user_id=?2 AND factor=?4 AND EXISTS ({CLAIM})",
            )).bind_refs(bindings.iter().chain([&D1Type::Text(field)]))?);
            if field == "phone" {
                statements.push(
                    db.prepare(format!(
                        "DELETE FROM platform_account_tokens WHERE project_id=?1 AND user_id=?2
                     AND kind <> 'generic' AND substr(destination,1,1)='+' AND EXISTS ({CLAIM})",
                    ))
                    .bind_refs(bindings.iter())?,
                );
            }
        }
        let results = db.batch(statements).await?;
        let row = results.first().ok_or_else(|| worker::Error::RustError("missing account write result".into()))?;
        row.results::<Profile>()?
            .into_iter()
            .next()
            .map(|row| private_json(&serde_json::from_str::<Value>(&row.response)?, 200))
            .transpose()
    }

    async fn active(&self, db: &D1Database) -> Result<bool> {
        Ok(db
            .prepare(format!("SELECT EXISTS ({ACTIVE_ACCOUNT}) AS active"))
            .bind_refs(self.user.active_bindings(Date::now().as_millis()).iter())?
            .first::<u8>(Some("active"))
            .await?
            == Some(1))
    }
}

pub(super) async fn rename(request: &mut Request, env: &Env, user: &SessionUser) -> Result<Response> {
    let input = match input_fields(request, &["name"]).await? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let name = input.get("name").and_then(Value::as_str).unwrap_or_default();
    if !(1..=128).contains(&name.chars().count()) {
        return invalid_parameter(
            "name",
            "Value must be a valid string and at least 1 chars and no longer than 128 chars",
        );
    }
    let db = env.d1("PLATFORM")?;
    let mutation = Mutation::new(user)?;
    let update = db
        .prepare(format!(
            r#"UPDATE platform_users SET account_profile=json_set(account_profile,'$.name',?7,'$."$updatedAt"',?8),
            security_mutation_id=?9
          WHERE project_id=?1 AND id=?2 AND EXISTS ({ACTIVE_ACCOUNT}) RETURNING account_profile AS response"#,
        ))
        .bind_refs(user.active_bindings(mutation.now).iter().chain([
            &D1Type::Text(name),
            &D1Type::Text(&mutation.stamp),
            &D1Type::Text(&mutation.nonce),
        ]))?;
    match mutation.commit(&db, update, "name", false).await? {
        Some(response) => Ok(response),
        None => Denial::Unauthorized.response(),
    }
}

pub(super) async fn update(request: &mut Request, env: &Env, user: &SessionUser, field: Field) -> Result<Response> {
    let (attribute, verified) = field.keys();
    let input = match input_fields(request, &[attribute, "password"]).await? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let supplied_address = input.get(attribute).and_then(Value::as_str).unwrap_or_default();
    let password = input.get("password").and_then(Value::as_str).unwrap_or_default();
    let mut proposed_email = None;
    let address = match field {
        Field::Email => {
            let Some(email) = valid_email(&supplied_address.to_ascii_lowercase()) else {
                return invalid_parameter("email", "Value must be a valid email address");
            };
            let address = String::from_utf8_lossy(email.get()).to_ascii_lowercase();
            proposed_email = Some(email);
            address
        }
        Field::Phone => {
            if !valid_phone(supplied_address) {
                return invalid_parameter(
                    "phone",
                    "Phone number must start with a '+' can have a maximum of fifteen digits.",
                );
            }
            supplied_address.to_owned()
        }
    };
    if !policy::valid_password_length(password) {
        return invalid_parameter("password", "Password must be between 8 and 256 characters long.");
    }
    let db = env.d1("PLATFORM")?;
    let Some(snapshot) = db
        .prepare(format!(
            "SELECT u.account_profile AS profile,p.auth_policy AS policy,
                u.password_hash,u.password_algorithm,u.password_options,u.password_history,u.password_changed_at_ms
         FROM platform_users u JOIN platform_projects p ON p.id=u.project_id
         WHERE u.project_id=?1 AND u.id=?2 AND EXISTS ({ACTIVE_ACCOUNT})",
        ))
        .bind_refs(user.active_bindings(Date::now().as_millis()).iter())?
        .first::<Snapshot>(None)
        .await?
    else {
        return Denial::Unauthorized.response();
    };
    let settings: Policy = serde_json::from_str(&snapshot.policy)?;
    let before = &snapshot.password;
    let mut profile: Value = serde_json::from_str(&snapshot.profile)?;
    let previous = profile[attribute].as_str().unwrap_or_default().to_owned();
    profile[attribute] = json!(address);
    profile[verified] = Value::Bool(false);

    let first = before.password_changed_at_ms.is_none() && before.password_hash.is_none();
    let replacement = if first {
        if let Some(message) = settings.first_password_format_error(password) {
            return invalid_parameter("password", &message);
        }
        let field = |key| profile.get(key).and_then(Value::as_str).unwrap_or_default();
        if settings.personal_password_for_account(
            password,
            &user.user_id,
            field("email"),
            field("name"),
            field("phone"),
            true,
        ) {
            return personal_password_error();
        }
        let breach = match policy::read_breach(&settings, env, password)? {
            Ok(value) => value,
            Err(response) => return Ok(response),
        };
        if settings.reject_pwned_users(breach) {
            return policy::pwned_error();
        }
        let hash = password::hash(password)?;
        let history = if settings.password_history.unwrap_or(0) > 0 { json!([hash]) } else { json!([]) };
        Some(password::Replacement { hash, history: history.to_string(), breach: json!(breach) })
    } else {
        let options = serde_json::from_str(&before.password_options)?;
        if before
            .password_hash
            .as_deref()
            .is_none_or(|stored| password::check(password, &before.password_algorithm, stored, &options).is_none())
        {
            return invalid_credentials();
        }
        None
    };
    if let Some(email) = &proposed_email {
        let metadata = match email_policy(email, &settings)? {
            Ok(value) => value,
            Err(response) => return Ok(response),
        };
        profile.as_object_mut().expect("account profile is an object").extend(metadata);
    }
    let mutation = Mutation::new(user)?;
    profile["$updatedAt"] = json!(mutation.stamp);
    if let Some(next) = &replacement {
        profile["passwordUpdate"] = json!(mutation.stamp);
        profile["passwordPwned"] = next.breach.clone();
    }
    if let Some(targets) = profile.get_mut("targets").and_then(Value::as_array_mut)
        && let Some(target) = targets.iter_mut().find(|target| !previous.is_empty() && target["identifier"] == previous)
    {
        target["identifier"] = json!(address);
        target["$updatedAt"] = json!(mutation.stamp);
    }
    let rendered = profile.to_string();
    let update = db
        .prepare(format!(
            "UPDATE OR IGNORE platform_users SET account_profile=?7, security_mutation_id=?19,
             email=CASE WHEN ?8='email' THEN ?9 ELSE email END,
             minimum_factors=CASE WHEN json_extract(?7,'$.mfa') AND (
                 json_extract(?7,'$.emailVerification') OR json_extract(?7,'$.phoneVerification')
                 OR EXISTS (SELECT 1 FROM platform_mfa WHERE project_id=?1 AND user_id=?2 AND totp_verified=1)
             ) THEN 2 ELSE 1 END,
             password_hash=coalesce(?16,password_hash),
             password_history=coalesce(?17,password_history),
             password_algorithm=iif(?16 IS NULL,password_algorithm,'argon2'),
             password_options=iif(?16 IS NULL,password_options,?18),
             password_changed_at_ms=iif(?16 IS NULL,password_changed_at_ms,?5)
         WHERE project_id=?1 AND id=?2 AND EXISTS ({ACTIVE_ACCOUNT}) AND ({COLLISION}) IS NULL
           AND account_profile=?10 AND password_hash IS ?11 AND password_algorithm=?12
           AND password_options=?13 AND password_changed_at_ms IS ?14
           AND EXISTS (SELECT 1 FROM platform_projects WHERE id=?1 AND auth_policy=?15)
         RETURNING account_profile AS response",
        ))
        .bind_refs(user.active_bindings(mutation.now).iter().chain([
            &D1Type::Text(&rendered),
            &D1Type::Text(attribute),
            &D1Type::Text(&address),
            &D1Type::Text(&snapshot.profile),
            &before.password_hash.as_deref().map_or(D1Type::Null, D1Type::Text),
            &D1Type::Text(&before.password_algorithm),
            &D1Type::Text(&before.password_options),
            &before.password_changed_at_ms.map_or(D1Type::Null, |date| D1Type::Real(date as f64)),
            &D1Type::Text(&snapshot.policy),
            &replacement.as_ref().map_or(D1Type::Null, |next| D1Type::Text(&next.hash)),
            &replacement.as_ref().map_or(D1Type::Null, |next| D1Type::Text(&next.history)),
            &D1Type::Text(password::current_options()),
            &D1Type::Text(&mutation.nonce),
        ]))?;
    if let Some(response) = mutation.commit(&db, update, attribute, previous != address).await? {
        return Ok(response);
    }
    if !mutation.active(&db).await? {
        return Denial::Unauthorized.response();
    }
    let collision = db
        .prepare(format!("SELECT {COLLISION} AS reason WHERE EXISTS ({ACTIVE_ACCOUNT})"))
        .bind_refs(user.active_bindings(Date::now().as_millis()).iter().chain([
            &D1Type::Null,
            &D1Type::Text(attribute),
            &D1Type::Text(&address),
        ]))?
        .first::<Option<String>>(Some("reason"))
        .await?
        .flatten();
    match collision.as_deref() {
        Some("identity" | "email") => http::error(
            400,
            "general_bad_request",
            "There was an error processing your request. Please check the inputs and try again.",
        ),
        Some("target") => http::error(409, "user_target_already_exists", "A target with the same ID already exists."),
        Some("phone") => http::error(
            409,
            "user_phone_already_exists",
            "A user with the same phone number already exists in the current project.",
        ),
        _ => http::error(
            409,
            "general_conflict",
            "The requested resource is currently being modified by another request. Please retry after a brief delay.",
        ),
    }
}
