mod ephemeral;
mod scopes;

pub(super) fn is_project_scope(name: &str) -> bool {
    scopes::PROJECT_SCOPES.contains(&name)
}

use chrono::DateTime;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{GRANTED, Grant, model::Format, private_json};
use crate::{
    access::Scope,
    account::{input_with_limit, invalid_parameter, iso},
    auth_secrets,
    catalog_page::{self, Page},
    collections::decode_id,
    compat,
    database_queries::Catalog,
    databases::valid_id,
    http, identifiers,
};

pub(crate) use ephemeral::{accept, issue_runtime, prune};

const PURPOSE: &str = "project-api-key";
const UPDATE_COLUMNS: &str = "id,profile,scopes,sealed_secret";

#[derive(Clone, Copy)]
pub enum Route<'a> {
    List,
    Get(&'a str),
    Create,
    Update(&'a str),
    Delete(&'a str),
    Ephemeral,
}

impl<'a> Route<'a> {
    pub(super) fn lookup(method: &Method, action: &'a str, legacy: bool) -> Option<Self> {
        match (method, action) {
            (Method::Get, "keys") => Some(Self::List),
            (Method::Post, "keys") => Some(Self::Create),
            (Method::Post, "keys/ephemeral") if !legacy => Some(Self::Ephemeral),
            (Method::Post, "jwts") if legacy => Some(Self::Ephemeral),
            (_, action) => {
                let id = action.strip_prefix("keys/").filter(|id| !id.is_empty() && !id.contains('/'))?;
                match method {
                    Method::Get => Some(Self::Get(id)),
                    Method::Put => Some(Self::Update(id)),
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

    pub(super) async fn respond(
        self,
        request: &mut Request,
        env: &Env,
        db: &D1Database,
        grant: &Grant<'_>,
        format: Format,
    ) -> Result<Response> {
        let jwt = grant.has_jwt;
        if grant.read(db).await?.is_none() {
            return grant.denied(db).await;
        }
        match self {
            Self::List => list(request, env, db, grant, !jwt).await,
            Self::Create => write(request, env, db, grant, None, format).await,
            Self::Ephemeral => ephemeral::issue(request, env, db, grant, jwt).await,
            action => {
                let raw = match action {
                    Self::Get(raw) | Self::Update(raw) | Self::Delete(raw) => raw,
                    _ => unreachable!("key routes on individual resources"),
                };
                let Some(id) = decode_id(raw) else {
                    return invalid_parameter("keyId", "Value must be a valid UID");
                };
                match action {
                    Self::Get(_) => get(env, db, grant, &id, !jwt).await,
                    Self::Update(_) => write(request, env, db, grant, Some(&id), format).await,
                    Self::Delete(_) => remove(db, grant, &id).await,
                    _ => unreachable!("key routes on individual resources"),
                }
            }
        }
    }
}

// The active key may grant only scopes and a deadline within its own grant.
fn may_grant(scopes: &str, expiry: &str) -> String {
    format!(
        r#"(json_extract(?2,'$.key') IS NULL OR EXISTS (
        SELECT 1 FROM platform_project_keys issuer
        WHERE issuer.project_id=?1 AND issuer.secret_digest=json_extract(?2,'$.key')
          AND 'keys.write' IN (SELECT value FROM json_each(issuer.scopes))
          AND (issuer.expires_at_ms IS NULL OR ({expiry})<=issuer.expires_at_ms)
          AND NOT EXISTS (SELECT value FROM json_each({scopes}) EXCEPT SELECT value FROM json_each(issuer.scopes))
    ))"#
    )
}

/// The grant boundary for creating or changing a key. A project key is bounded
/// by its own scopes and deadline. An organization key holds organization
/// scopes, so project scopes cannot bound it; its own lifetime still does, as
/// the reference's `Key::mayCreate()` special case.
fn grant_boundary(grant: &Grant<'_>, scopes: &str, expiry: &str) -> String {
    if grant.trusted {
        format!(
            r#"(EXISTS (
            SELECT 1 FROM platform_project_keys issuer
            WHERE issuer.project_id='console' AND issuer.id=json_extract(?2,'$.user') AND issuer.ephemeral=0
              AND (issuer.expires_at_ms IS NULL OR ({expiry})<=issuer.expires_at_ms)
        ))"#
        )
    } else {
        may_grant(scopes, expiry)
    }
}

/// Whether a read reveals the stored secret. A project key needs `keys.write`
/// and a grant covering the key it reads; a session that reached an admin route
/// may read it; an organization key follows
/// `organization.projects.keys.write` like the reference organization routes.
fn reveal_condition(scopes: &str, expiry: &str) -> String {
    let can_grant = may_grant(scopes, expiry);
    format!(
        r#"(CASE
        WHEN json_extract(?2,'$.key') IS NOT NULL THEN {can_grant}
        WHEN coalesce(json_extract(?2,'$.session'),'')<>'' THEN 1
        ELSE EXISTS (
          SELECT 1 FROM platform_project_keys organization
          WHERE organization.project_id='console' AND organization.id=json_extract(?2,'$.user')
            AND organization.ephemeral=0
            AND 'organization.projects.keys.write' IN (SELECT value FROM json_each(organization.scopes))
            AND (organization.expires_at_ms IS NULL
                 OR organization.expires_at_ms>=CAST(unixepoch('subsec')*1000 AS INTEGER))
        )
      END)"#
    )
}

fn list_source(identified_only: bool, granted: &str) -> String {
    let reveal = reveal_condition("k.scopes", "k.expires_at_ms");
    let qualified =
        if identified_only { "AND k.id IS NOT NULL" } else { "AND json_type(k.profile,'$.\"$id\"')='text'" };
    format!(
        r#"SELECT k.id AS cursor_key,k.rowid AS sequence,
           json_set(k.profile,'$.scopes',json(k.scopes),'$.secret',
             CASE WHEN ?4='1' AND {reveal} THEN coalesce(k.sealed_secret,'') ELSE '' END) AS response,
           1 AS eligible
      FROM platform_project_keys k WHERE k.project_id=?1 AND k.ephemeral=0 {qualified} AND {granted}"#
    )
}

async fn list(request: &Request, env: &Env, db: &D1Database, grant: &Grant<'_>, reveal: bool) -> Result<Response> {
    let scopes = grant.scopes()?;
    let args = [grant.project, grant.proof, &scopes, if reveal { "1" } else { "0" }];
    let source = list_source(true, authorization(grant));
    match catalog_page::read(request, db, Catalog::ProjectKeys, &source, &args, "Key").await? {
        Page::Rejected(response) => Ok(response),
        Page::Rows { total, documents } => {
            let keys = documents
                .into_iter()
                .map(|document| render(env, grant.project, Value::Object(document)))
                .collect::<Result<Vec<_>>>()?;
            private_json(&json!({"total":total,"keys":keys}))
        }
    }
}

async fn get(env: &Env, db: &D1Database, grant: &Grant<'_>, id: &str, reveal: bool) -> Result<Response> {
    let scopes = grant.scopes()?;
    let view = db
        .prepare(format!(
            "SELECT response FROM ({}) WHERE cursor_key=?5 AND eligible",
            list_source(true, authorization(grant))
        ))
        .bind_refs([grant.project, grant.proof, &scopes, if reveal { "1" } else { "0" }, id].map(D1Type::Text).iter())?
        .first::<String>(Some("response"))
        .await?;
    match view {
        Some(view) => private_json(&render(env, grant.project, serde_json::from_str(&view)?)?),
        None if grant.read(db).await?.is_some() => not_found(),
        None => grant.denied(db).await,
    }
}

pub(super) async fn legacy_profiles(env: &Env, db: &D1Database, grant: &Grant<'_>) -> Result<Vec<Value>> {
    #[derive(Deserialize)]
    struct Stored {
        response: String,
    }
    let scopes = grant.scopes()?;
    let rows = db
        .prepare(format!("SELECT response FROM ({}) ORDER BY sequence", list_source(false, authorization(grant))))
        .bind_refs(
            [grant.project, grant.proof, &scopes, if grant.has_jwt { "0" } else { "1" }].map(D1Type::Text).iter(),
        )?
        .all()
        .await?
        .results::<Stored>()?;
    rows.into_iter()
        .map(|row| {
            let mut document: Map<String, Value> = serde_json::from_str(&row.response)?;
            document.remove("description");
            render(env, grant.project, Value::Object(document))
        })
        .collect()
}

fn render(env: &Env, project: &str, mut view: Value) -> Result<Value> {
    if let Some(secret) = view["secret"].as_str().filter(|value| !value.is_empty()) {
        let id = view["$id"].as_str().ok_or_else(|| worker::Error::RustError("key ID missing from model".into()))?;
        view["secret"] = json!(auth_secrets::open(env, project, "", PURPOSE, id, secret)?);
    }
    Ok(view)
}

#[derive(Deserialize)]
struct KeyRow {
    id: String,
    profile: String,
    scopes: String,
    sealed_secret: Option<String>,
}

impl KeyRow {
    fn view(self, env: &Env, project: &str) -> Result<Value> {
        let mut document: Value = serde_json::from_str(&self.profile)?;
        document["$id"] = json!(self.id);
        document["scopes"] = serde_json::from_str(&self.scopes)?;
        document["secret"] = json!(self.sealed_secret.unwrap_or_default());
        render(env, project, document)
    }
}

async fn write(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant<'_>,
    update_id: Option<&str>,
    format: Format,
) -> Result<Response> {
    let mut body: Map<String, Value> = match input_with_limit(request, 256 * 1024).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    let action = match (update_id, grant.names.is_some()) {
        (Some(_), true) => "organization.updateProjectKey",
        (Some(_), false) => "project.updateKey",
        (None, true) => "organization.createProjectKey",
        (None, false) => "project.createKey",
    };
    if let Err(error) =
        compat::shape_request_selected(format.selection(), action, &mut body, &compat::Context::default())
    {
        return http::request_error(error);
    }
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
        Some(value) if value.as_str().is_some_and(|name| name.chars().count() <= 128) => value,
        _ => {
            return invalid_parameter("name", "Value must be a valid string and no longer than 128 chars");
        }
    };
    let scopes = match validated_scopes(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    // The reference validates the date but stores the caller's string, so a
    // client reading the key back sees the expiration it wrote.
    let expiry = match body.get("expire") {
        None | Some(Value::Null) => None,
        Some(expiry) => {
            let Some(text) = expiry.as_str() else {
                return invalid_parameter("expire", "Value must be a valid date");
            };
            let Ok(date) = DateTime::parse_from_rfc3339(text) else {
                return invalid_parameter("expire", "Value must be a valid date");
            };
            Some((date.timestamp_millis(), text))
        }
    };
    let description = match body.get("description") {
        None | Some(Value::Null) => None,
        Some(value) if value.as_str().is_some_and(|text| text.chars().count() <= 1024) => value.as_str(),
        _ => return invalid_parameter("description", "Value must be a valid string and no longer than 1024 chars"),
    };
    if grant.has_jwt || update_id.is_none() && grant.actor.is_empty() {
        return denied();
    }
    let stamp = iso(Date::now().as_millis() as i64)?;
    let expires_at = expiry.map(|(millis, _)| millis);
    let rendered_expire = expiry.map(|(_, text)| text).unwrap_or_default();
    let update = json!({"name": name, "scopes": scopes, "expires": expires_at, "expire": rendered_expire,
                        "description": description, "updated": stamp})
    .to_string();
    let access = grant.scopes()?;
    let bindings = [grant.project, grant.proof, &access, &id, &update].map(D1Type::Text);
    let boundary = grant_boundary(grant, "json_extract(?5,'$.scopes')", "json_extract(?5,'$.expires')");
    let granted = authorization(grant);
    let (action, statement) = if update_id.is_some() {
        let statement = db
            .prepare(format!(
                r#"UPDATE platform_project_keys SET
            scopes=json_extract(?5,'$.scopes'),expires_at_ms=json_extract(?5,'$.expires'),
            profile=json_set(profile,'$.name',json_extract(?5,'$.name'),'$.expire',json_extract(?5,'$.expire'),
              '$.description',coalesce(json_extract(?5,'$.description'),json_extract(profile,'$.description'),''),
              '$."$updatedAt"',json_extract(?5,'$.updated'))
            WHERE project_id=?1 AND id=?4 AND ephemeral=0 AND {granted} AND {boundary}
            RETURNING {UPDATE_COLUMNS}"#
            ))
            .bind_refs(bindings.iter())?;
        ("update", statement)
    } else {
        let secret = format!("standard_{}", identifiers::random_hex::<128>()?);
        let digest = digest(&secret);
        let sealed = auth_secrets::seal(env, grant.project, "", PURPOSE, &id, &secret)?;
        let statement = db
            .prepare(format!(
                r#"INSERT INTO platform_project_keys
            (project_id,id,secret_digest,scopes,expires_at_ms,profile,sealed_secret)
            SELECT ?1,?4,?6,json_extract(?5,'$.scopes'),json_extract(?5,'$.expires'),
              json_object('$id',?4,'$createdAt',json_extract(?5,'$.updated'),'$updatedAt',json_extract(?5,'$.updated'),
               'name',json_extract(?5,'$.name'),'expire',json_extract(?5,'$.expire'),
               'description',coalesce(json_extract(?5,'$.description'),''),'accessedAt','','sdks',json('[]')),?7
              WHERE {granted} AND json_extract(?2,'$.key') IS NULL
            ON CONFLICT DO NOTHING RETURNING {UPDATE_COLUMNS}"#
            ))
            .bind_refs(bindings.iter().chain([&D1Type::Text(&digest), &D1Type::Text(&sealed)]))?;
        ("create", statement)
    };
    let audit = event(db, grant, &id, action, &stamp, false)?;
    let results = db.batch(vec![statement, audit]).await?;
    let row = first(&results)?.results::<KeyRow>()?.into_iter().next();
    if let Some(row) = row {
        let response = private_json(&row.view(env, grant.project)?)?;
        if update_id.is_some() {
            return Ok(response);
        }
        let stage = if grant.names.is_some() { "organization.createProjectKey" } else { "project.createKey" };
        super::directory::complete_onboarding(request, db, grant.project, stage).await;
        return Ok(response.with_status(201));
    }
    if grant.read(db).await?.is_none() {
        return grant.denied(db).await;
    }
    if update_id.is_none() {
        return http::error(
            409,
            "key_already_exists",
            "Key with the same ID already exists. Try again with a different ID.",
        );
    }
    let allowed = db
        .prepare(format!("SELECT 1 AS allowed WHERE {granted} AND {boundary} AND ?4<>''"))
        .bind_refs(bindings.iter())?
        .first::<u8>(Some("allowed"))
        .await?
        .is_some();
    if allowed { not_found() } else { denied() }
}

async fn remove(db: &D1Database, grant: &Grant<'_>, id: &str) -> Result<Response> {
    let scopes = grant.scopes()?;
    let granted = authorization(grant);
    let stamp = iso(Date::now().as_millis() as i64)?;
    let delete = db
        .prepare(format!(
            "DELETE FROM platform_project_keys WHERE project_id=?1 AND id=?4 AND ephemeral=0 AND {granted} RETURNING id"
        ))
        .bind_refs([grant.project, grant.proof, &scopes, id].map(D1Type::Text).iter())?;
    let results = db.batch(vec![delete, event(db, grant, id, "delete", &stamp, true)?]).await?;
    if first(&results)?.results::<Value>()?.is_empty() {
        return if grant.read(db).await?.is_some() { not_found() } else { grant.denied(db).await };
    }
    Ok(Response::empty()?.with_status(204))
}

fn event(
    db: &D1Database,
    grant: &Grant<'_>,
    id: &str,
    action: &str,
    stamp: &str,
    minimal: bool,
) -> Result<worker::d1::D1PreparedStatement> {
    let name = format!("keys.{id}.{action}");
    let audit = format!("project.key.{action}");
    let resource = format!("project.key/{id}");
    let profile = if minimal {
        "json_object('$id',?7)"
    } else {
        "(SELECT json_set(profile,'$.scopes',json(scopes),'$.secret','') FROM platform_project_keys WHERE project_id=?1 AND id=?7)"
    };
    db.prepare(format!(
        "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT ?1,?2,?3,?4,?5,{profile},?6 WHERE changes()=1"
    ))
    .bind_refs([grant.project, grant.actor, &name, &audit, &resource, stamp, id].map(D1Type::Text).iter())
}

fn authorization(grant: &Grant<'_>) -> &'static str {
    if grant.trusted { "1=1" } else { GRANTED }
}

fn first(results: &[worker::d1::D1Result]) -> Result<&worker::d1::D1Result> {
    results.first().ok_or_else(|| worker::Error::RustError("missing key transaction result".into()))
}

fn digest(secret: &str) -> String {
    format!("{:x}", Sha256::digest(secret.as_bytes()))
}

fn validated_scopes(body: &Map<String, Value>) -> std::result::Result<&[Value], Result<Response>> {
    let Some(scopes) = body.get("scopes") else {
        return Err(missing("scopes"));
    };
    let Some(scopes) = scopes.as_array().filter(|values| {
        values.len() <= 200
            && values.iter().all(|value| value.as_str().is_some_and(|name| scopes::PROJECT_SCOPES.contains(&name)))
    }) else {
        return Err(invalid_parameter(
            "scopes",
            &format!(
                "Value must a valid array no longer than 200 items and Value must be one of ({})",
                scopes::PROJECT_SCOPES.join(", ")
            ),
        ));
    };
    Ok(scopes)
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
        "This request cannot create or change the key. A JWT cannot create or change keys, an API key cannot create another stored API key, and a key never gives out scopes it does not hold or an expiry later than its own. Authenticate with a session instead, or use the ephemeral key endpoint for a short-lived key within your key's grant.",
    )
}

pub(crate) fn sdk(value: String) -> String {
    let name = value.to_ascii_lowercase();
    match name.as_str() {
        "node.js" | "php" | "python" | "ruby" | "go" | ".net" | "dart" | "kotlin" | "swift" | "rust" | "graphql"
        | "rest" | "terraform" => name,
        _ => String::new(),
    }
}

pub(crate) async fn record_access(db: &D1Database, project: &str, digest: &str, sdk: &str) -> Result<()> {
    let stamp = iso(Date::now().as_millis() as i64)?;
    db.prepare(
        r#"UPDATE platform_project_keys SET profile=json_set(profile,'$.accessedAt',?4,'$."$updatedAt"',?4,
        '$.sdks',json(CASE WHEN ?3<>'' AND NOT EXISTS (SELECT 1 FROM json_each(profile,'$.sdks') WHERE value=?3)
           THEN json_insert(coalesce(json_extract(profile,'$.sdks'),'[]'),'$[#]',?3)
           ELSE coalesce(json_extract(profile,'$.sdks'),'[]') END))
        WHERE project_id=?1 AND secret_digest=?2 AND id IS NOT NULL AND ephemeral=0
          AND (expires_at_ms IS NULL OR expires_at_ms>=CAST(unixepoch('subsec')*1000 AS INTEGER))
          AND (coalesce(unixepoch(json_extract(profile,'$.accessedAt')),0)<unixepoch()-86400 OR
             (?3<>'' AND NOT EXISTS (SELECT 1 FROM json_each(profile,'$.sdks') WHERE value=?3)))"#,
    )
    .bind_refs([project, digest, sdk, &stamp].map(D1Type::Text).iter())?
    .run()
    .await?;
    Ok(())
}
