use chrono::DateTime;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use worker::{
    Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{input_with_limit, invalid_parameter, iso, private_json};
use crate::{
    access::Scope,
    catalog_page::{self, Page},
    collections::decode_id,
    database_queries::Catalog,
    databases::valid_id,
    http, identifiers,
    session::SessionUser,
};

/// The account key catalog. The reference defines the account key type around
/// the account API (`app/config/scopes/account.php`); the key-management
/// routes use the same `keys.read`/`keys.write` pair as project keys.
pub(super) const ACCOUNT_SCOPES: &[&str] = &["account", "keys.read", "keys.write"];

const PREFIX: &str = "account_";
const MAX_SCOPES: usize = 200;

#[derive(Clone, Copy)]
pub(super) enum Route<'a> {
    List,
    Get(&'a str),
    Create,
    Update(&'a str),
    Delete(&'a str),
}

impl<'a> Route<'a> {
    pub(super) fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        match (method, path) {
            (Method::Get, "/v1/account/keys") => Some(Self::List),
            (Method::Post, "/v1/account/keys") => Some(Self::Create),
            (_, path) => {
                let id = path.strip_prefix("/v1/account/keys/").filter(|id| !id.is_empty() && !id.contains('/'))?;
                match method {
                    Method::Get => Some(Self::Get(id)),
                    // The reference updates a key with PUT. Account clients
                    // commonly use PATCH, so both verbs reach the same action.
                    Method::Put | Method::Patch => Some(Self::Update(id)),
                    Method::Delete => Some(Self::Delete(id)),
                    _ => None,
                }
            }
        }
    }

    pub(super) fn scope(self) -> Scope {
        match self {
            Self::List | Self::Get(_) => Scope::KeysRead,
            _ => Scope::KeysWrite,
        }
    }
}

pub(super) async fn respond(
    request: &mut Request,
    env: &Env,
    user: &SessionUser,
    route: Route<'_>,
) -> Result<Response> {
    let db = env.d1("PLATFORM")?;
    match route {
        Self::List => list(request, &db, user).await,
        Self::Create => write(request, &db, user, None).await,
        Self::Get(raw) => {
            let Some(id) = decode_id(raw) else {
                return invalid_parameter("keyId", "Value must be a valid UID");
            };
            get(&db, user, &id).await
        }
        Self::Update(raw) => {
            let Some(id) = decode_id(raw) else {
                return invalid_parameter("keyId", "Value must be a valid UID");
            };
            write(request, &db, user, Some(&id)).await
        }
        Self::Delete(raw) => {
            let Some(id) = decode_id(raw) else {
                return invalid_parameter("keyId", "Value must be a valid UID");
            };
            remove(&db, user, &id).await
        }
    }
}

fn source() -> String {
    "SELECT k.id AS cursor_key,k.rowid AS sequence,
            json_set(k.profile,'$.scopes',json(k.scopes),'$.secret','') AS response,
            1 AS eligible
       FROM platform_account_keys k WHERE k.project_id=?1 AND k.user_id=?2"
        .to_owned()
}

async fn list(request: &Request, db: &D1Database, user: &SessionUser) -> Result<Response> {
    let source = source();
    let args = [user.project_id.as_str(), user.user_id.as_str()];
    match catalog_page::read(request, db, Catalog::ProjectKeys, &source, &args, "Key").await? {
        Page::Rejected(response) => Ok(response),
        Page::Rows { total, documents } => private_json(&json!({"total": total, "keys": documents})),
    }
}

async fn get(db: &D1Database, user: &SessionUser, id: &str) -> Result<Response> {
    let source = source();
    let document = db
        .prepare(format!("SELECT response FROM ({source}) WHERE cursor_key=?3"))
        .bind_refs([user.project_id.as_str(), user.user_id.as_str(), id].map(D1Type::Text).iter())?
        .first::<String>(Some("response"))
        .await?;
    match document {
        Some(document) => private_json(&serde_json::from_str::<Value>(&document)?),
        None => not_found(),
    }
}

#[derive(Deserialize)]
struct KeyRow {
    profile: String,
    scopes: String,
}

impl KeyRow {
    fn view(self, secret: &str) -> Result<Value> {
        let mut document: Value = serde_json::from_str(&self.profile)?;
        document["scopes"] = serde_json::from_str(&self.scopes)?;
        document["secret"] = json!(secret);
        Ok(document)
    }
}

/// What credential the request authenticated with. An account key is a grant
/// that may only hand out a subset of itself; a session is the account owner;
/// a JWT stands in for a session for a few minutes and must not leave a stored
/// key behind.
enum Credential {
    Session,
    Jwt,
    Key { scopes: Vec<String>, expires_at_ms: Option<i64> },
}

async fn credential(db: &D1Database, user: &SessionUser) -> Result<Credential> {
    #[derive(Deserialize)]
    struct KeyGrant {
        scopes: String,
        expires_at_ms: Option<i64>,
    }
    let key = db
        .prepare(
            "SELECT scopes,expires_at_ms FROM platform_account_keys
             WHERE project_id=?1 AND user_id=?2 AND secret_digest=?3",
        )
        .bind_refs(
            [user.project_id.as_str(), user.user_id.as_str(), user.digest.as_str()].map(D1Type::Text).iter(),
        )?
        .first::<KeyGrant>(None)
        .await?;
    Ok(match key {
        Some(key) => Credential::Key { scopes: serde_json::from_str(&key.scopes)?, expires_at_ms: key.expires_at_ms },
        None if user.jwt_expires_at_ms.is_some() => Credential::Jwt,
        None => Credential::Session,
    })
}

async fn write(
    request: &mut Request,
    db: &D1Database,
    user: &SessionUser,
    update_id: Option<&str>,
) -> Result<Response> {
    let mut body: Map<String, Value> = match input_with_limit(request, 256 * 1024).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    let id = match update_id {
        Some(id) => id.to_owned(),
        None => match body.get("keyId") {
            None => return missing("keyId"),
            Some(id) if id.as_str() == Some("unique()") => identifiers::unique()?,
            Some(id) if id.as_str().is_some_and(valid_id) => id.as_str().unwrap_or_default().to_owned(),
            _ => return invalid_parameter("keyId", "Value must be a valid UID"),
        },
    };
    let name = match body.get("name") {
        None => return missing("name"),
        Some(value) if value.as_str().is_some_and(|name| !name.is_empty() && name.chars().count() <= 128) => {
            value.as_str().unwrap_or_default().to_owned()
        }
        _ => {
            return invalid_parameter(
                "name",
                "Value must be a valid string and at least 1 chars and no longer than 128 chars",
            );
        }
    };
    let scopes = match validated_scopes(&body) {
        Ok(scopes) => scopes,
        Err(response) => return response,
    };
    let expiry = match body.get("expire") {
        None | Some(Value::Null) => None,
        Some(expiry) => {
            let Some(millis) = expiry
                .as_str()
                .and_then(|date| DateTime::parse_from_rfc3339(date).ok())
                .map(|date| date.timestamp_millis())
            else {
                return invalid_parameter("expire", "Value must be a valid date");
            };
            Some(millis)
        }
    };
    let description = match body.get("description") {
        None | Some(Value::Null) => None,
        Some(value) if value.as_str().is_some_and(|text| text.chars().count() <= 1024) => {
            Some(value.as_str().unwrap_or_default().to_owned())
        }
        _ => return invalid_parameter("description", "Value must be a valid string and no longer than 1024 chars"),
    };

    let credential = credential(db, user).await?;
    if matches!(credential, Credential::Jwt) {
        return denied();
    }
    if let Credential::Key { scopes: granted, expires_at_ms: granted_expiry } = &credential {
        if !scopes.iter().all(|scope| granted.contains(scope)) {
            return denied();
        }
        // A key never mints a key that outlives it.
        if let Some(issuer) = *granted_expiry
            && expiry.is_none_or(|requested| requested > issuer)
        {
            return denied();
        }
    }

    let stamp = iso(Date::now().as_millis() as i64)?;
    let rendered_expire = expiry.map(iso).transpose()?.unwrap_or_default();
    let scopes_json = serde_json::to_string(&scopes)?;
    let (action, secret, statement) = if update_id.is_some() {
        let statement = db
            .prepare(
                r#"UPDATE platform_account_keys SET
                    scopes=?4,expires_at_ms=?5,
                    profile=json_set(profile,'$.name',?6,'$.expire',?7,
                      '$.description',coalesce(?8,json_extract(profile,'$.description'),''),
                      '$."$updatedAt"',?9)
                   WHERE project_id=?1 AND user_id=?2 AND id=?3
                   RETURNING profile,scopes"#,
            )
            .bind_refs([
                D1Type::Text(&user.project_id),
                D1Type::Text(&user.user_id),
                D1Type::Text(&id),
                D1Type::Text(&scopes_json),
                expiry.map_or(D1Type::Null, |value| D1Type::Real(value as f64)),
                D1Type::Text(&name),
                D1Type::Text(&rendered_expire),
                description.as_deref().map_or(D1Type::Null, D1Type::Text),
                D1Type::Text(&stamp),
            ])?;
        ("update", String::new(), statement)
    } else {
        let secret = format!("{PREFIX}{}", identifiers::random_hex::<128>()?);
        let profile = json!({
            "$id": &id,
            "$createdAt": &stamp,
            "$updatedAt": &stamp,
            "name": &name,
            "description": description.as_deref().unwrap_or_default(),
            "expire": &rendered_expire,
            "accessedAt": "",
            "sdks": [],
        })
        .to_string();
        let digest = digest(&secret);
        let statement = db
            .prepare(
                r#"INSERT INTO platform_account_keys
                    (project_id,user_id,id,secret_digest,scopes,expires_at_ms,profile)
                   VALUES(?1,?2,?3,?4,?5,?6,?7)
                   ON CONFLICT DO NOTHING
                   RETURNING profile,scopes"#,
            )
            .bind_refs([
                D1Type::Text(&user.project_id),
                D1Type::Text(&user.user_id),
                D1Type::Text(&id),
                D1Type::Text(&digest),
                D1Type::Text(&scopes_json),
                expiry.map_or(D1Type::Null, |value| D1Type::Real(value as f64)),
                D1Type::Text(&profile),
            ])?;
        ("create", secret, statement)
    };

    let event = event(db, user, &id, action, &stamp, update_id.is_some())?;
    let results = db.batch(vec![statement, event]).await?;
    let row = first(&results)?.results::<KeyRow>()?.into_iter().next();
    if let Some(row) = row {
        return Ok(private_json(&row.view(&secret)?)?.with_status(if update_id.is_none() { 201 } else { 200 }));
    }
    if update_id.is_some() {
        return not_found();
    }
    http::error(409, "key_already_exists", "Key with the same ID already exists. Try again with a different ID.")
}

async fn remove(db: &D1Database, user: &SessionUser, id: &str) -> Result<Response> {
    let stamp = iso(Date::now().as_millis() as i64)?;
    let delete = db
        .prepare(
            "DELETE FROM platform_account_keys WHERE project_id=?1 AND user_id=?2 AND id=?3 RETURNING id",
        )
        .bind_refs([user.project_id.as_str(), user.user_id.as_str(), id].map(D1Type::Text).iter())?;
    let results = db.batch(vec![delete, event(db, user, id, "delete", &stamp, true)?]).await?;
    if first(&results)?.results::<Value>()?.is_empty() {
        return not_found();
    }
    Ok(Response::empty()?.with_status(204))
}

fn event(
    db: &D1Database,
    user: &SessionUser,
    id: &str,
    action: &str,
    stamp: &str,
    minimal: bool,
) -> Result<worker::d1::D1PreparedStatement> {
    let name = format!("keys.{id}.{action}");
    let audit = format!("account.key.{action}");
    let resource = format!("account.key/{id}");
    let payload = if minimal {
        "json_object('$id',?7)".to_owned()
    } else {
        "(SELECT json_set(profile,'$.scopes',json(scopes),'$.secret','')
            FROM platform_account_keys WHERE project_id=?1 AND user_id=?2 AND id=?7)".to_owned()
    };
    db.prepare(format!(
        "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT ?1,?2,?3,?4,?5,{payload},?6 WHERE changes()=1"
    ))
    .bind_refs(
        [
            user.project_id.as_str(),
            user.user_id.as_str(),
            &name,
            &audit,
            &resource,
            stamp,
            id,
        ]
        .map(D1Type::Text)
        .iter(),
    )
}

fn first(results: &[worker::d1::D1Result]) -> Result<&worker::d1::D1Result> {
    results.first().ok_or_else(|| worker::Error::RustError("missing account key transaction result".into()))
}

fn digest(secret: &str) -> String {
    format!("{:x}", Sha256::digest(secret.as_bytes()))
}

fn validated_scopes(body: &Map<String, Value>) -> std::result::Result<Vec<String>, Result<Response>> {
    let Some(scopes) = body.get("scopes") else {
        return Err(missing("scopes"));
    };
    let Some(scopes) = scopes.as_array().filter(|values| {
        values.len() <= MAX_SCOPES
            && values.iter().all(|value| value.as_str().is_some_and(|name| ACCOUNT_SCOPES.contains(&name)))
    }) else {
        return Err(invalid_parameter(
            "scopes",
            &format!(
                "Value must a valid array no longer than {MAX_SCOPES} items and Value must be one of ({})",
                ACCOUNT_SCOPES.join(", ")
            ),
        ));
    };
    Ok(scopes.iter().filter_map(|value| value.as_str().map(str::to_owned)).collect())
}

fn missing(field: &str) -> Result<Response> {
    http::error(400, "general_argument_invalid", &format!("Param \"{field}\" is not optional."))
}

fn not_found() -> Result<Response> {
    http::error(404, "key_not_found", "Key with the requested ID could not be found.")
}

fn denied() -> Result<Response> {
    http::error(
        403,
        "key_creation_denied",
        "This request cannot create or change the key. A JWT cannot create or change keys, and an account key never gives out scopes it does not hold or an expiry later than its own. Authenticate with a session instead.",
    )
}