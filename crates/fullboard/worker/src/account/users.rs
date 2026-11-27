mod create;
mod mfa;
mod passkeys;
mod security;
mod token;
mod update;
pub(crate) use create::valid_phone;

use serde_json::{Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{invalid_parameter, sessions::private_json};
use crate::{
    access::{self, Access, Scope},
    catalog_page::{self, Page},
    collections::decode_id,
    database_queries::Catalog,
    http, project,
};

/// The privileged gate of the admin Users statements: `project::GRANTED` with
/// `?2` the credential proof (`{"key": digest}` for a project key, the console
/// session proof for admin mode), `?3` the route scope and `?4` the request time.
const KEY_ACTIVE: project::GrantedAt = project::GrantedAt { proof: "?2", scopes: "json_array(?3)", now: "?4" };

/// Push targets are device credentials in every admin projection, so their
/// identifier is reduced to `push:last4` (privacy finding P-05).
macro_rules! user_model {
    ($credentials:literal) => {
        concat!(
            r#"json_set(
    json_set(account_profile, '$.targets', (
        SELECT coalesce(json_group_array(
            CASE WHEN json_extract(value, '$.providerType') = 'push'
                 THEN json_set(value, '$.identifier',
                      'push:' || substr(json_extract(value, '$.identifier'), -4))
                 ELSE json(value) END), json('[]'))
        FROM json_each(account_profile, '$.targets'))),"#,
            $credentials,
            r#"
    '$.impersonatorUserId', json_extract(account_profile, '$.impersonatorUserId'))"#
        )
    };
}

/// Admin user projection with the credential fields, as the reference's
/// `User` model sends them (`credential` rules, `Response.php:680-682`): the
/// stored verifier, its algorithm and the options the hash constructor stored.
/// An empty option object is PHP's `[]`. An account that never had a password
/// stores `password => null`, which `Response::output` sends as `null` before
/// any credential rule (`isset()`, `Response.php:620-623`); a cleared password
/// is the reference's `''` (`Users/Password/Update.php:101-104`), kept here as
/// `NULL` with a change time. Owner decision 2 (P-01) in
/// `docs/product-decisions.md`.
const USER_MODEL: &str = user_model!(
    r#"
    '$.password', CASE WHEN password_hash IS NULL AND password_changed_at_ms IS NULL THEN NULL
                       ELSE coalesce(password_hash, '') END,
    '$.hash', password_algorithm,
    '$.hashOptions', CASE WHEN password_options = '{}' THEN json('[]') ELSE json(password_options) END,"#
);
/// The same projection with the credential rules at their defaults, which the
/// reference sends under `setHideCredentials(true)` or impersonation.
const REDACTED_MODEL: &str = user_model!(
    r#"
    '$.password', CASE WHEN password_hash IS NULL AND password_changed_at_ms IS NULL THEN NULL ELSE '' END,
    '$.hash', '',
    '$.hashOptions', json('[]'),"#
);
/// Event projection for every admin user event. Targets carry e-mail, phone and
/// push device credentials, none of which belong in webhook or function
/// payloads (privacy findings P-04/P-05).
pub(super) const EVENT_PAYLOAD: &str = "json_remove(account_profile, '$.targets')";

pub(crate) enum Route<'a> {
    Create(create::Format),
    List,
    Get(&'a str),
    Preferences(&'a str),
    Delete(&'a str),
    CreateToken(&'a str),
    Update(&'a str, update::Property),
    Security(&'a str, security::Property),
    Mfa(&'a str, mfa::Operation<'a>),
    Passkey(&'a str, passkeys::Operation<'a>),
}

struct Grant {
    project: String,
    /// Empty for a caller without a privileged credential; otherwise the
    /// JSON proof `KEY_ACTIVE` checks.
    credential: String,
    scope: &'static str,
    now: String,
    show_credentials: bool,
}

impl Grant {
    fn args(&self) -> [&str; 4] {
        [&self.project, &self.credential, self.scope, &self.now]
    }

    fn bindings(&self) -> [D1Type<'_>; 4] {
        self.args().map(D1Type::Text)
    }

    fn read_model(&self) -> &'static str {
        if self.show_credentials { USER_MODEL } else { REDACTED_MODEL }
    }
}

impl<'a> Route<'a> {
    pub fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        if path == "/v1/users" {
            return match method {
                Method::Get => Some(Self::List),
                Method::Post => Some(Self::Create(create::Format::Plain)),
                _ => None,
            };
        }
        let tail = path.strip_prefix("/v1/users/")?;
        if let Some((id, property)) = tail.split_once('/') {
            if id.is_empty() {
                return None;
            }
            if *method == Method::Get && property == "prefs" {
                return Some(Self::Preferences(id));
            }
            if *method == Method::Post && property == "tokens" {
                return Some(Self::CreateToken(id));
            }
            if let Some(operation) = mfa::Operation::lookup(method, property) {
                return Some(Self::Mfa(id, operation));
            }
            if let Some(operation) = passkeys::Operation::lookup(method, property) {
                return Some(Self::Passkey(id, operation));
            }
            return update::Property::lookup(method, property)
                .map(|property| Self::Update(id, property))
                .or_else(|| security::Property::lookup(method, property).map(|property| Self::Security(id, property)));
        }
        if tail.is_empty() {
            return None;
        }
        match method {
            Method::Post => create::Format::lookup(tail).map(Self::Create),
            Method::Get => Some(Self::Get(tail)),
            Method::Delete => Some(Self::Delete(tail)),
            _ => None,
        }
    }

    pub async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        let scope = match self {
            Self::Get(_) | Self::List => Scope::UserDiscovery,
            Self::Preferences(_) => Scope::UsersRead,
            Self::Passkey(_, passkeys::Operation::List | passkeys::Operation::Get(_)) => Scope::UsersRead,
            _ => Scope::UsersWrite,
        };
        let (project, credential) = match access::require(request, env, scope).await? {
            Access::Granted { project, session, key_digest } => {
                let proof = project::granted_proof(request, &project, session.as_ref(), key_digest.as_deref())?;
                (project, proof.unwrap_or_default())
            }
            Access::Denied(denial) => return denial.response(),
        };
        let mut impersonating = false;
        for header in
            ["x-appwrite-impersonate-user-id", "x-appwrite-impersonate-user-email", "x-appwrite-impersonate-user-phone"]
        {
            if request.headers().get(header)?.is_some_and(|id| !id.is_empty()) {
                impersonating = true;
            }
        }
        // `app/controllers/shared/api.php:366-394`: credentials are hidden under
        // impersonation and for a `users.read` grant without `users.write`,
        // except a key (every key type but OAuth2, which this Worker does not
        // issue). The privileged grants here are keys and console members whose
        // admin roles all hold `users.write` (`app/config/roles.php:186-196`);
        // a project session reaching `UserDiscovery` has no privileged proof.
        let show_credentials = !credential.is_empty() && !impersonating;
        let grant = Grant {
            project,
            credential,
            scope: scope.names()[0],
            now: Date::now().as_millis().to_string(),
            show_credentials,
        };
        let db = env.d1("PLATFORM")?;
        match self {
            Self::Create(format) => create::respond(request, env, &db, &grant, format).await,
            Self::List => list(request, &db, &grant).await,
            Self::Get(raw)
            | Self::Preferences(raw)
            | Self::Delete(raw)
            | Self::CreateToken(raw)
            | Self::Update(raw, _)
            | Self::Security(raw, _) => {
                let Some(id) = decode_id(raw) else {
                    return invalid_parameter("userId", "Value is not a valid identifier");
                };
                match self {
                    Self::Delete(_) => delete(&db, &grant, &id).await,
                    Self::CreateToken(_) => token::create(request, env, &db, &grant, &id).await,
                    Self::Preferences(_) => get(&db, &grant, &id, "prefs").await,
                    Self::Update(_, property) => property.respond(request, &db, &grant, &id).await,
                    Self::Security(_, property) => property.respond(request, env, &db, &grant, &id).await,
                    _ => get(&db, &grant, &id, grant.read_model()).await,
                }
            }
            Self::Mfa(raw, operation) => {
                let Some(id) = decode_id(raw) else {
                    return invalid_parameter("userId", "Value is not a valid identifier");
                };
                operation.respond(request, env, &db, &grant, &id).await
            }
            Self::Passkey(raw, operation) => {
                let Some(id) = decode_id(raw) else {
                    return invalid_parameter("userId", "Value is not a valid identifier");
                };
                operation.respond(request, &db, &grant, &id).await
            }
        }
    }
}

async fn list(request: &Request, db: &D1Database, grant: &Grant) -> Result<Response> {
    let model = grant.read_model();
    let source = format!(
        "SELECT u.id AS cursor_key, coalesce(u.source_sequence, u.rowid) AS sequence, u.rowid AS user_rowid,
                u.email AS contact_email, nullif(json_extract(account_profile, '$.phone'), '') AS contact_phone,
                u.enabled, {model} AS response, 1 AS eligible
         FROM platform_users u WHERE u.project_id = ?1 AND (?2 = '' OR {KEY_ACTIVE})",
    );
    match catalog_page::read(request, db, Catalog::Users, &source, &grant.args(), "User").await? {
        Page::Rows { total, documents } => private_json(&json!({"total": total, "users": documents}), 200),
        Page::Rejected(response) => Ok(response),
    }
}

async fn get(db: &D1Database, grant: &Grant, id: &str, model: &str) -> Result<Response> {
    let row = db
        .prepare(format!(
            "SELECT {model} AS response FROM platform_users
         WHERE project_id = ?1 AND id = ?5 AND (?2 = '' OR {KEY_ACTIVE})",
        ))
        .bind_refs(grant.bindings().iter().chain([&D1Type::Text(id)]))?
        .first::<String>(Some("response"))
        .await?;
    match row {
        Some(row) => private_json(&serde_json::from_str(&row)?, 200),
        None => missing(),
    }
}

async fn delete(db: &D1Database, grant: &Grant, id: &str) -> Result<Response> {
    let fixed = grant.bindings();
    let parameter = D1Type::Text(id);
    let where_clause = format!("project_id = ?1 AND id = ?5 AND {KEY_ACTIVE}");
    let event = db
        .prepare(format!(
        "INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
         SELECT ?1, '', 'users.' || ?5 || '.delete', 'user.delete', 'user/' || ?5,
                {EVENT_PAYLOAD}, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
         FROM platform_users WHERE {where_clause}",
    ))
        .bind_refs(fixed.iter().chain([&parameter]))?;
    let remove = db
        .prepare(format!("DELETE FROM platform_users WHERE {where_clause} RETURNING id"))
        .bind_refs(fixed.iter().chain([&parameter]))?;
    let results = db.batch(vec![event, remove]).await?;
    let [_, removed] = results.as_slice() else {
        return Err(worker::Error::RustError("unexpected Users deletion result count".into()));
    };
    if removed.results::<Value>()?.is_empty() {
        return missing();
    }
    no_content()
}

pub(super) fn no_content() -> Result<Response> {
    let mut response = Response::empty()?.with_status(204);
    response.headers_mut().set("Cache-Control", "private, no-store")?;
    Ok(response)
}

fn missing() -> Result<Response> {
    http::error(404, "user_not_found", "User with the requested ID could not be found.")
}

fn duplicate() -> Result<Response> {
    http::error(409, "user_already_exists", "A user with the same id, email, or phone already exists in this project.")
}

pub(super) fn personal_password_error() -> Result<Response> {
    http::error(
        400,
        // `Exception::USER_PASSWORD_PERSONAL_DATA` is `password_personal_data`.
        "password_personal_data",
        "The password you are trying to use contains references to your name, email, phone or userID. For your security, please choose a different password and try again.",
    )
}
