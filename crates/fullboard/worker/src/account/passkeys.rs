mod cbor;
mod registration;
mod signin;
mod webauthn;

use std::borrow::Cow;

use serde::Deserialize;
use serde_json::{Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result, Url,
    d1::{D1Database, D1Type},
};

use crate::{
    access::{self, Access, Denial, Scope},
    auth_secrets, catalog_page,
    collections::decode_id,
    database_queries::Catalog,
    http, project,
    session::{ACTIVE_ACCOUNT, SessionUser},
};

use super::{
    abuse::{Kind, Reservation},
    input_fields, invalid_parameter, iso, policy,
    sessions::private_json,
};

const TTL: i64 = 300_000;
pub(super) const OWNED_TABLES: [&str; 4] =
    ["platform_passkeys", "platform_passkey_challenges", "platform_passkey_tokens", "platform_passkey_handles"];
const RECENT: &str = "EXISTS (SELECT 1 FROM platform_sessions recent
     WHERE recent.project_id=?1 AND recent.user_id=?2 AND recent.id=?3
       AND max(recent.created_at_ms,coalesce(recent.mfa_checked_at_ms,0))>=?5-600000)";
const MODEL: &str = r#"json_object('$id',id,'$createdAt',json_extract(document,'$."$createdAt"'),
     '$updatedAt',json_extract(document,'$."$updatedAt"'),'name',coalesce(json_extract(document,'$.name'),''),
     'accessedAt',coalesce(json_extract(document,'$.accessedAt'),''))"#;

pub(super) enum Route<'a> {
    List,
    Get(&'a str),
    Rename(&'a str),
    Delete(&'a str),
    Register,
    Verify(&'a str),
    Challenge,
    Authenticate,
}

#[derive(Deserialize)]
struct Stored {
    id: String,
    user_id: String,
    document: String,
}

impl Stored {
    fn decoded(&self, env: &Env, project: &str) -> Result<(Value, Value)> {
        let model: Value = serde_json::from_str(&self.document)?;
        let envelope = model["data"].to_string();
        let raw = auth_secrets::open(env, project, &self.user_id, "passkey", &self.id, &envelope)?;
        Ok((model, serde_json::from_str(&raw)?))
    }

    fn seal(&self, env: &Env, project: &str, mut model: Value, data: &Value) -> Result<String> {
        let secret = auth_secrets::seal(env, project, &self.user_id, "passkey", &self.id, &data.to_string())?;
        model["data"] = serde_json::from_str(&secret)?;
        Ok(model.to_string())
    }
}

struct Settings {
    party: webauthn::Party,
    policy: String,
    metadata: String,
    enabled: bool,
}

impl Settings {
    fn configured(&self) -> bool {
        !self.party.id.is_empty() && !self.party.origins.is_empty()
    }
}

async fn settings(request: &Request, db: &D1Database, project: &str) -> Result<Option<Settings>> {
    let origin = request.headers().get("Origin")?.and_then(|value| Url::parse(&value).ok());
    let localhost = origin.as_ref().and_then(Url::host_str) == Some("localhost");
    Ok(project::passkey_configuration(db, project, localhost).await?.map(|chosen| Settings {
        party: webauthn::Party { id: chosen.rp, name: chosen.name, origins: chosen.origins },
        policy: chosen.policy,
        metadata: chosen.metadata,
        enabled: chosen.enabled,
    }))
}

impl<'a> Route<'a> {
    pub(super) fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        match (method, path) {
            (Method::Get, "/v1/account/passkeys") => return Some(Self::List),
            (Method::Post, "/v1/account/passkeys") => return Some(Self::Register),
            (Method::Post, "/v1/account/tokens/passkey") => return Some(Self::Challenge),
            (Method::Put, "/v1/account/tokens/passkey") => return Some(Self::Authenticate),
            _ => (),
        }
        let tail = path.strip_prefix("/v1/account/passkeys/")?;
        if let Some(id) = tail.strip_suffix("/verification").filter(|id| !id.is_empty() && !id.contains('/')) {
            return (*method == Method::Put).then_some(Self::Verify(id));
        }
        if tail.is_empty() || tail.contains('/') {
            return None;
        }
        match method {
            Method::Get => Some(Self::Get(tail)),
            Method::Patch => Some(Self::Rename(tail)),
            Method::Delete => Some(Self::Delete(tail)),
            _ => None,
        }
    }

    pub(super) async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        let login = matches!(self, Self::Challenge | Self::Authenticate);
        let scope = if login { Scope::SessionsWrite } else { Scope::Account };
        let (project, user, key) = match access::require(request, env, scope).await? {
            Access::Granted { project, session, key_digest } => (project, session, key_digest),
            Access::Denied(denial) => return denial.response(),
        };
        let db = env.d1("PLATFORM")?;
        let now = Date::now().as_millis();
        if login {
            let ip = policy::client_ip(request)?;
            let action = if matches!(self, Self::Challenge) { "passkey-auth-start" } else { "passkey-auth-finish" };
            let reservation = match Reservation::acquire(
                env,
                &db,
                &project,
                &ip,
                Kind::PasskeyLogin(action),
                key.is_some(),
                now as i64,
            )
            .await?
            {
                Ok(reservation) => reservation,
                Err(response) => return Ok(response),
            };
            let mut response = if matches!(self, Self::Challenge) {
                signin::challenge(request, &db, &project, key.as_deref(), now as i64).await?
            } else {
                signin::authenticate(request, env, &db, &project, key.as_deref()).await?
            };
            reservation.headers(&mut response)?;
            return Ok(response);
        }
        let Some(user) = user else { return Denial::Unauthorized.response() };
        let id = match self {
            Self::Get(id) | Self::Rename(id) | Self::Delete(id) | Self::Verify(id) => match decode_id(id) {
                Some(id) => id,
                None => return invalid_parameter("passkeyId", "Value is not a valid identifier"),
            },
            _ => Cow::Borrowed(""),
        };
        let recent = matches!(self, Self::Register | Self::Verify(_) | Self::Delete(_));
        if recent
            && !db
                .prepare(format!("SELECT 1 AS present WHERE EXISTS ({ACTIVE_ACCOUNT}) AND {RECENT}"))
                .bind_refs(user.active_bindings(now).iter())?
                .first::<u8>(Some("present"))
                .await?
                .is_some()
        {
            return reauthenticate();
        }
        if matches!(self, Self::Register | Self::Verify(_)) {
            let ip = policy::client_ip(request)?;
            let action = if matches!(self, Self::Register) { "passkey-add" } else { "passkey-verify" };
            let reservation = match Reservation::acquire(
                env,
                &db,
                &project,
                &ip,
                Kind::Passkey(action, &user.user_id),
                false,
                now as i64,
            )
            .await?
            {
                Ok(reservation) => reservation,
                Err(response) => return Ok(response),
            };
            let mut response = if matches!(self, Self::Register) {
                registration::start(request, env, &db, &user, now).await?
            } else {
                registration::verify(request, env, &db, &user, &id).await?
            };
            reservation.headers(&mut response)?;
            return Ok(response);
        }
        match self {
            Self::List => list(request, &db, &user, now).await,
            Self::Get(_) => get(&db, &user, &id, now).await,
            Self::Rename(_) => rename(request, &db, &user, &id, now).await,
            Self::Delete(_) => delete(&db, &user, &id, now).await,
            _ => unreachable!("challenge and registration routes handled above"),
        }
    }
}

async fn list(request: &Request, db: &D1Database, user: &SessionUser, now: u64) -> Result<Response> {
    let source = format!(
        "SELECT id AS cursor_key,rowid AS sequence,{MODEL} AS response,verified AS eligible
        FROM platform_passkeys WHERE project_id=?1 AND user_id=?2 AND EXISTS ({ACTIVE_ACCOUNT})"
    );
    match catalog_page::read_bound(request, db, Catalog::Passkeys, &source, &user.active_bindings(now), "Passkey")
        .await?
    {
        catalog_page::Page::Rows { total, documents } => {
            private_json(&json!({"total":total,"passkeys":documents}), 200)
        }
        catalog_page::Page::Rejected(response) => Ok(response),
    }
}

async fn get(db: &D1Database, user: &SessionUser, id: &str, now: u64) -> Result<Response> {
    let row = db
        .prepare(format!(
            "SELECT {MODEL} AS response FROM platform_passkeys
         WHERE project_id=?1 AND user_id=?2 AND id=?7 AND verified=1 AND EXISTS ({ACTIVE_ACCOUNT})"
        ))
        .bind_refs(user.active_bindings(now).iter().chain([&D1Type::Text(id)]))?
        .first::<String>(Some("response"))
        .await?;
    match row {
        Some(row) => private_json(&serde_json::from_str::<Value>(&row)?, 200),
        None => missing(),
    }
}

async fn rename(request: &mut Request, db: &D1Database, user: &SessionUser, id: &str, now: u64) -> Result<Response> {
    let input = match input_fields(request, &["name"]).await? {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    let Some(name) = input.get("name").and_then(Value::as_str).filter(|name| (1..=128).contains(&name.chars().count()))
    else {
        return invalid_parameter("name", "Value must be between 1 and 128 characters");
    };
    let stamp = iso(now as i64)?;
    let update = db
        .prepare(format!(
            r#"UPDATE platform_passkeys SET document=json_set(document,'$.name',?8,'$."$updatedAt"',?9)
         WHERE project_id=?1 AND user_id=?2 AND id=?7 AND verified=1 AND EXISTS ({ACTIVE_ACCOUNT})
         RETURNING {MODEL} AS response"#
        ))
        .bind_refs(user.active_bindings(now).iter().chain([
            &D1Type::Text(id),
            &D1Type::Text(name),
            &D1Type::Text(&stamp),
        ]))?;
    let audit = audit(db, &user.project_id, &user.user_id, id, "passkey.update", &stamp)?;
    let result = db.batch(vec![update, audit]).await?;
    match first::<Mutation>(&result)? {
        Some(row) => private_json(&serde_json::from_str::<Value>(&row.response)?, 200),
        None => missing(),
    }
}

#[derive(Deserialize)]
struct Mutation {
    response: String,
}

async fn delete(db: &D1Database, user: &SessionUser, id: &str, now: u64) -> Result<Response> {
    let stamp = iso(now as i64)?;
    let delete = db
        .prepare(format!(
            "DELETE FROM platform_passkeys
             WHERE project_id=?1 AND user_id=?2 AND id=?7 AND EXISTS ({ACTIVE_ACCOUNT}) AND {RECENT}
        RETURNING id"
        ))
        .bind_refs(user.active_bindings(now).iter().chain([&D1Type::Text(id)]))?;
    let audit = audit(db, &user.project_id, &user.user_id, id, "passkey.delete", &stamp)?;
    let result = db.batch(vec![delete, audit]).await?;
    if first::<Value>(&result)?.is_none() {
        return missing();
    }
    Ok(Response::empty()?.with_status(204))
}

fn audit(
    db: &D1Database,
    project: &str,
    user: &str,
    passkey: &str,
    action: &str,
    stamp: &str,
) -> Result<worker::d1::D1PreparedStatement> {
    db.prepare(
        "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
                SELECT ?1,?2,'',?4,'user/'||?2,json_object('$id',?3),?5 WHERE changes()=1",
    )
    .bind_refs([project, user, passkey, action, stamp].map(D1Type::Text).iter())
}

/// The `credential` param's `Utopia\Validator\Assoc` check: a non-empty JSON
/// object, or the empty array PHP decodes from `[]` (an empty `{}` reaches the
/// reference as an object and is refused). Returns the credential to verify.
fn assoc_credential(value: Value) -> std::result::Result<Value, Result<Response>> {
    match value {
        Value::Object(fields) if !fields.is_empty() => Ok(Value::Object(fields)),
        Value::Array(items) if items.is_empty() => Ok(json!({})),
        _ => Err(invalid_parameter("credential", "Value must be a valid object.")),
    }
}

fn first<T: serde::de::DeserializeOwned>(result: &[worker::d1::D1Result]) -> Result<Option<T>> {
    let row = result.first().ok_or_else(|| worker::Error::RustError("missing passkey mutation result".to_owned()))?;
    Ok(row.results::<T>()?.into_iter().next())
}

fn challenge_response(id: &str, now: i64, passkey: &str, options: Value) -> Result<Response> {
    private_json(
        &json!({
            "$id":id,"$createdAt":iso(now)?,"expire":iso(now+TTL)?,"passkeyId":passkey,"publicKey":options,
        }),
        201,
    )
}

fn missing() -> Result<Response> {
    http::error(404, "user_passkey_not_found", "Passkey with the requested ID could not be found on the current user.")
}

fn reauthenticate() -> Result<Response> {
    http::error(
        401,
        "user_reauthentication_required",
        "This action requires a recent sign-in. Sign in again or complete an MFA challenge, then retry.",
    )
}

fn unsupported(configured: bool) -> Result<Response> {
    let message = if configured {
        "Passkey authentication is disabled for this project"
    } else {
        "Passkeys are not configured for this project. Set a relying party ID in the passkey policy and add your app's domain as a web platform."
    };
    http::error(501, "user_auth_method_unsupported", message)
}

fn invalid() -> Result<Response> {
    http::error(
        401,
        "user_passkey_invalid",
        "The passkey credential could not be verified. Please restart the ceremony and try again.",
    )
}

pub async fn prune(env: &Env) -> Result<()> {
    let db = env.d1("PLATFORM")?;
    let now = Date::now().as_millis() as i64;
    let retired = db
        .prepare(
            "DELETE FROM platform_passkeys WHERE rowid IN (
        SELECT rowid FROM platform_passkeys WHERE verified=0 AND created_at_ms<?1 ORDER BY created_at_ms LIMIT 500)",
        )
        .bind_refs([&D1Type::Real((now - TTL) as f64)])?;
    let expired = ["platform_passkey_challenges", "platform_passkey_tokens"]
        .into_iter()
        .map(|table| {
            db.prepare(format!(
                "DELETE FROM {table} WHERE rowid IN (
            SELECT rowid FROM {table} WHERE expires_at_ms<?1 ORDER BY expires_at_ms LIMIT 500)"
            ))
            .bind_refs([&D1Type::Real(now as f64)])
        })
        .collect::<Result<Vec<_>>>()?;
    db.batch(std::iter::once(retired).chain(expired).collect()).await?;
    Ok(())
}
