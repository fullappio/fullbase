use serde::Deserialize;
use serde_json::{Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use super::{
    abuse::{Kind, Reservation},
    input_fields, invalid_parameter, iso,
    policy::{self, Policy},
    sessions::{self, StoredSession},
};
use crate::{
    access::{self, Access, Denial, Scope},
    collections::decode_id,
    http, identifiers,
    session::{self, ACTIVE_ACCOUNT, SessionUser},
};

const ENABLED: &str = "coalesce(json_extract(p.auth_policy,'$.accountDevices'),1) <> 0
    AND p.rest_enabled = 1 AND p.account_enabled = 1";
const CLOCK_MS: &str = "CAST(unixepoch('subsec') * 1000 AS INTEGER)";
const SESSION_FIELDS: &str = "s.id, s.user_id, s.created_at_ms, s.expires_at_ms, s.response,
    coalesce(json_extract(u.account_profile,'$.name'),'') AS user_name";

pub(super) enum Route<'a> {
    Create,
    Get(&'a str),
    Switch(&'a str),
    Delete(&'a str),
}

pub(super) struct Device {
    pub id: String,
    digest: String,
    credential: String,
}

#[derive(Deserialize)]
struct StoredDevice {
    id: String,
    created_at_ms: i64,
    updated_at_ms: i64,
    expires_at_ms: i64,
    active_user_id: Option<String>,
    active_session_id: Option<String>,
}

#[derive(Deserialize)]
struct HeldSession {
    user_id: String,
    #[serde(flatten)]
    session: StoredSession,
}

impl<'a> Route<'a> {
    pub(super) fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        if *method == Method::Post && path == "/v1/account/devices" {
            return Some(Self::Create);
        }
        let suffix = path.strip_prefix("/v1/account/devices/")?;
        let (id, action) = suffix.split_once('/').map_or((suffix, None), |(id, action)| (id, Some(action)));
        if id.is_empty() {
            return None;
        }
        match (method, action) {
            (Method::Get, None) => Some(Self::Get(id)),
            (Method::Patch, Some("session")) => Some(Self::Switch(id)),
            (Method::Delete, None) => Some(Self::Delete(id)),
            _ => None,
        }
    }

    pub(super) async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        let (project, mut user, trusted) = match access::require(request, env, Scope::SessionsWrite).await? {
            Access::Granted { project, session, key_digest } => (project, session, key_digest.is_some()),
            Access::Denied(denial) => return denial.response(),
        };
        let target = match self {
            Self::Create => None,
            Self::Get(id) | Self::Switch(id) | Self::Delete(id) => match decode_id(id) {
                Some(id) => Some(id),
                None => return invalid_parameter("deviceId", "Value is not a valid identifier"),
            },
        };
        let db = env.d1("PLATFORM")?;
        // A project key does not authenticate the session cookie beside it, but the cookie still proves that
        // session's secret. Reference adoption follows that proof, so a key request that carries a session
        // joins it to the new device instead of coming back empty.
        if matches!(&self, Self::Create) && user.is_none() && trusted {
            user = session::resolve(request, &db, &project).await?;
        }
        let device = resolve(request, &db, &project).await?;
        if let Self::Get(_) = self {
            let Some(device) = matching(device.as_ref(), target.as_deref()) else {
                return missing();
            };
            return present(request, env, &db, &project, device, 200, None).await;
        }

        let (route, maximum) = match self {
            Self::Create => ("device-create", 50),
            Self::Switch(_) => ("device-session", 100),
            Self::Delete(_) => ("device-delete", 100),
            Self::Get(_) => unreachable!("reads have no abuse reservation"),
        };
        let now = Date::now().as_millis() as i64;
        let reservation = match Reservation::acquire(
            env,
            &db,
            &project,
            &policy::client_ip(request)?,
            Kind::AccountDevice(route, maximum),
            trusted,
            now,
        )
        .await?
        {
            Ok(reservation) => reservation,
            Err(response) => return Ok(response),
        };
        let mut response = match self {
            Self::Create => {
                if let Some(device) = &device {
                    present(request, env, &db, &project, device, 201, None).await?
                } else {
                    create(request, env, &db, &project, user.as_ref(), trusted, now).await?
                }
            }
            Self::Switch(_) | Self::Delete(_) => {
                let Some(device) = matching(device.as_ref(), target.as_deref()) else {
                    return missing();
                };
                if matches!(self, Self::Switch(_)) {
                    switch(request, env, &db, &project, device, trusted, now).await?
                } else {
                    delete(request, &db, &project, device, user.as_ref(), now).await?
                }
            }
            Self::Get(_) => unreachable!("read already answered"),
        };
        reservation.headers(&mut response)?;
        Ok(response)
    }
}

pub(super) async fn resolve(request: &Request, db: &D1Database, project: &str) -> Result<Option<Device>> {
    let Some(session::Credential { id, secret }) =
        session::named_credential(request, &cookie_name(project), "x-appwrite-device")?
    else {
        return Ok(None);
    };
    if !crate::databases::valid_id(&id) {
        return Ok(None);
    }
    let digest = session::digest(&secret);
    let found = db
        .prepare(format!("SELECT 1 AS found WHERE {}", exists(2)))
        .bind_refs([project, &id, &digest].map(D1Type::Text).iter())?
        .first::<u8>(Some("found"))
        .await?;
    Ok(found
        .map(|_| -> Result<Device> {
            let credential = session::encode(&id, secret)?;
            Ok(Device { id, digest, credential })
        })
        .transpose()?)
}

fn matching<'a>(device: Option<&'a Device>, target: Option<&str>) -> Option<&'a Device> {
    device.filter(|device| target.is_some_and(|id| id == "current" || id == device.id))
}

fn query(id: usize) -> String {
    query_at(id, CLOCK_MS)
}

fn query_at(id: usize, now: &str) -> String {
    let digest = id + 1;
    format!(
        "FROM platform_auth_devices d JOIN platform_projects p ON p.id=d.project_id
            WHERE d.project_id=?1 AND d.id=?{id} AND d.secret_digest=?{digest}
              AND d.expires_at_ms >= {now} AND {ENABLED}"
    )
}

fn exists(id: usize) -> String {
    format!("EXISTS (SELECT 1 {})", query(id))
}

pub(super) fn login_guard(id: usize) -> String {
    login_guard_at(id, CLOCK_MS)
}

pub(super) fn login_guard_at(id: usize, now: &str) -> String {
    format!("(?{id} IS NULL OR EXISTS (SELECT 1 {}))", query_at(id, now))
}

pub(super) fn login_bindings(device: Option<&Device>) -> [D1Type<'_>; 2] {
    match device {
        Some(device) => [D1Type::Text(&device.id), D1Type::Text(&device.digest)],
        None => [D1Type::Null, D1Type::Null],
    }
}

impl Device {
    fn new(id: String) -> Result<Self> {
        let secret = identifiers::random_hex::<128>()?;
        let digest = session::digest(&secret);
        let credential = session::encode(&id, secret)?;
        Ok(Self { id, digest, credential })
    }

    fn args<'a>(&'a self, project: &'a str) -> [D1Type<'a>; 3] {
        [project, &self.id, &self.digest].map(D1Type::Text)
    }

    pub(super) async fn refresh(
        &self,
        db: &D1Database,
        request: &Request,
        response: &mut Response,
        project: &str,
    ) -> Result<()> {
        if let Some(expiry) = db
            .prepare(format!("SELECT d.expires_at_ms {}", query(2)))
            .bind_refs(self.args(project).iter())?
            .first::<i64>(Some("expires_at_ms"))
            .await?
        {
            self.headers(request, response, project, expiry, true)?;
        }
        Ok(())
    }

    fn headers(
        &self,
        request: &Request,
        response: &mut Response,
        project: &str,
        expiry: i64,
        merge: bool,
    ) -> Result<()> {
        let name = cookie_name(project);
        let mut fallback = serde_json::Map::new();
        if merge {
            let session_name = session::cookie_name(project);
            for raw in [request.headers().get("X-Fallback-Cookies")?, response.headers().get("X-Fallback-Cookies")?]
                .into_iter()
                .flatten()
            {
                if let Some(credential) = serde_json::from_str::<Value>(&raw)
                    .ok()
                    .and_then(|value| value[&session_name].as_str().map(str::to_owned))
                {
                    fallback.insert(session_name.clone(), Value::String(credential));
                }
            }
        }
        fallback.insert(name.clone(), json!(self.credential));
        session::append_cookie_pair(response, request, &name, Some(&self.credential), expiry)?;
        // Only when `domainVerification` fails, like the session fallback
        // (`src/Appwrite/Auth/AuthDevice.php:190-210`).
        if session::fallback_allowed(request) {
            response.headers_mut().set("X-Fallback-Cookies", &Value::Object(fallback).to_string())?;
        }
        Ok(())
    }
}

pub(super) struct Attachment {
    device: Device,
}

impl Attachment {
    pub(super) fn prepare(
        db: &D1Database,
        project: &str,
        device: &Device,
        (user, session_id, session_digest): (&str, &str, &str),
        expiry: i64,
        now: i64,
        statements: &mut Vec<D1PreparedStatement>,
    ) -> Result<Self> {
        let rotated = Device::new(device.id.clone())?;
        let args = device.args(project);
        let session = [user, session_id, session_digest].map(D1Type::Text);
        let inserted = "EXISTS (SELECT 1 FROM platform_sessions s WHERE s.project_id=?1 AND s.user_id=?4
            AND s.id=?5 AND s.secret_digest=?6 AND s.device_id=?2)";
        // The preceding session insert proves the old device credential inside the same batch.
        let activate = db
            .prepare(format!(
                "UPDATE platform_auth_devices SET secret_digest=?7, active_user_id=?4, active_session_id=?5,
                     updated_at_ms=max(updated_at_ms,?8), expires_at_ms=max(expires_at_ms,?9)
             WHERE project_id=?1 AND id=?2 AND secret_digest=?3 AND {inserted} RETURNING expires_at_ms"
            ))
            .bind_refs(args.iter().chain(session.iter()).chain([
                &D1Type::Text(&rotated.digest),
                &D1Type::Real(now as f64),
                &D1Type::Real(expiry as f64),
            ]))?;
        statements.push(activate);
        Ok(Self { device: rotated })
    }

    pub(super) fn headers(
        self,
        request: &Request,
        response: &mut Response,
        project: &str,
        last: Option<&worker::d1::D1Result>,
    ) -> Result<()> {
        #[derive(Deserialize)]
        struct Expiry {
            expires_at_ms: i64,
        }
        let expiry = last
            .ok_or_else(|| worker::Error::RustError("missing device rotation result".into()))?
            .results::<Expiry>()?
            .into_iter()
            .next()
            .ok_or_else(|| worker::Error::RustError("device rotation was not recorded".into()))?;
        self.device.headers(request, response, project, expiry.expires_at_ms, true)
    }
}

async fn present(
    request: &Request,
    env: &Env,
    db: &D1Database,
    project: &str,
    proof: &Device,
    status: u16,
    new_credential: Option<bool>,
) -> Result<Response> {
    let args = proof.args(project);
    let now = D1Type::Real(Date::now().as_millis() as f64);
    let query = query_at(2, "?4");
    let device = db
        .prepare(format!(
            "SELECT d.id,d.created_at_ms,d.updated_at_ms,d.expires_at_ms,
        d.active_user_id,d.active_session_id {query}"
        ))
        .bind_refs(args.iter().chain([&now]))?;
    let held = db
        .prepare(format!(
            "SELECT {SESSION_FIELDS} FROM platform_sessions s
        JOIN platform_users u ON (u.project_id,u.id)=(s.project_id,s.user_id)
        WHERE s.project_id=?1 AND s.device_id=?2 AND EXISTS (SELECT 1 {query})
        ORDER BY s.source_session_sequence IS NULL,s.source_session_sequence,s.rowid LIMIT 1000",
        ))
        .bind_refs(args.iter().chain([&now]))?;
    let result = db.batch(vec![device, held]).await?;
    let [device, held] = result.as_slice() else {
        return Err(worker::Error::RustError("incomplete device snapshot".into()));
    };
    let Some(device) = device.results::<StoredDevice>()?.into_iter().next() else {
        return missing();
    };
    let locale = env.var("APP_LOCALE")?.to_string();
    let mut sessions = Vec::new();
    for HeldSession { user_id, session } in held.results::<HeldSession>()? {
        let active =
            device.active_user_id.as_deref().filter(|id| *id == user_id).and(device.active_session_id.as_deref());
        let mut model = sessions::render_record(request, &locale, &user_id, active, session)?;
        model["providerAccessToken"] = json!("");
        model["providerRefreshToken"] = json!("");
        sessions.push(model);
    }
    let mut response = sessions::private_json(
        &json!({
            "$id": device.id, "$createdAt": iso(device.created_at_ms)?, "$updatedAt": iso(device.updated_at_ms)?,
            "expire": iso(device.expires_at_ms)?, "activeSessionId": device.active_session_id.unwrap_or_default(),
            "sessions": sessions, "secret": if new_credential == Some(true) { &proof.credential } else { "" },
        }),
        status,
    )?;
    if new_credential.is_some() {
        proof.headers(request, &mut response, project, device.expires_at_ms, false)?;
    }
    Ok(response)
}

fn cookie_name(project: &str) -> String {
    format!("a_device_{project}")
}

fn missing() -> Result<Response> {
    http::error(
        404,
        "user_device_not_found",
        "The requested account switching device could not be found. Create one with the create device endpoint first.",
    )
}

fn missing_session() -> Result<Response> {
    http::error(
        404,
        "user_device_session_not_found",
        "The requested session is not held by this account switching device.",
    )
}

fn disabled() -> Result<Response> {
    http::error(501, "user_auth_method_unsupported", "Account devices are disabled for this project")
}

pub async fn prune(env: &Env) -> Result<()> {
    env.d1("PLATFORM")?
        .prepare(format!(
            "DELETE FROM platform_auth_devices WHERE rowid IN (
           SELECT rowid FROM platform_auth_devices WHERE expires_at_ms < {CLOCK_MS} ORDER BY expires_at_ms LIMIT 500)"
        ))
        .run()
        .await?;
    Ok(())
}

async fn create(
    request: &Request,
    env: &Env,
    db: &D1Database,
    project: &str,
    user: Option<&SessionUser>,
    trusted: bool,
    now: i64,
) -> Result<Response> {
    let Some(settings) = policy::policy_document(db, project).await? else {
        return Denial::ProjectNotFound.response();
    };
    let policy: Policy = serde_json::from_str(&settings)?;
    if policy.account_devices == Some(false) {
        return disabled();
    }
    let proof = match Device::new(identifiers::unique()?) {
        Ok(proof) => proof,
        Err(error) => {
            worker::console_error!("device proof creation failed: {error}");
            return Err(error);
        }
    };
    let args = proof.args(project);
    let metadata = json!({
        "userAgent": request.headers().get("User-Agent")?.unwrap_or_else(|| "UNKNOWN".to_owned()),
        "ip": policy::client_ip(request)?,
        "countryCode": super::authenticate::country_code(request),
    })
    .to_string();
    let create = db
        .prepare(format!(
            "INSERT INTO platform_auth_devices(project_id,id,secret_digest,created_at_ms,updated_at_ms,expires_at_ms,client_metadata)
         SELECT p.id,?2,?3,?4,?4,?5,?7 FROM platform_projects p
         WHERE p.id=?1 AND {ENABLED} AND p.auth_policy=?6 RETURNING id"
        ))
        .bind_refs(args.iter().chain([
            &D1Type::Real(now as f64),
            &D1Type::Real((now + i64::from(policy.duration()) * 1000) as f64),
            &D1Type::Text(&settings),
            &D1Type::Text(&metadata),
        ]))?;
    let mut statements = vec![create];
    if let Some(user) = user.filter(|u| u.has_session() && u.jwt_expires_at_ms.is_none()) {
        let bind = user.active_bindings(Date::now().as_millis());
        let adopt = db
            .prepare(format!(
                r#"UPDATE platform_sessions AS s SET device_id=?7, response=json_set(response,'$."$updatedAt"',?9)
             WHERE s.project_id=?1 AND s.user_id=?2 AND s.id=?3 AND EXISTS ({ACTIVE_ACCOUNT})
             AND EXISTS (SELECT 1 FROM platform_auth_devices d WHERE d.project_id=?1 AND d.id=?7 AND d.secret_digest=?8)
             AND NOT EXISTS (SELECT 1 FROM platform_auth_devices d WHERE d.project_id=?1 AND d.id=s.device_id)"#
            ))
            .bind_refs(bind.iter().chain([
                &D1Type::Text(&proof.id),
                &D1Type::Text(&proof.digest),
                &D1Type::Text(&iso(now)?),
            ]))?;
        let activate = db.prepare(
            "UPDATE platform_auth_devices SET active_user_id=?4,active_session_id=?5,
             expires_at_ms=max(expires_at_ms,(SELECT expires_at_ms FROM platform_sessions WHERE project_id=?1 AND user_id=?4 AND id=?5))
             WHERE project_id=?1 AND id=?2 AND secret_digest=?3 AND changes()=1"
        ).bind_refs(args.iter().chain([&D1Type::Text(&user.user_id), &D1Type::Text(&user.session_id)]))?;
        statements.extend([adopt, activate]);
    }
    statements.push(
        db.prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT ?1,?4,'','device.create','user/'||?4,json_object('$id',?2),?5
         FROM platform_auth_devices WHERE project_id=?1 AND id=?2 AND secret_digest=?3",
        )
        .bind_refs(
            args.iter().chain([&D1Type::Text(user.map_or("", |user| &user.user_id)), &D1Type::Text(&iso(now)?)]),
        )?,
    );
    let results = match db.batch(statements).await {
        Ok(results) => results,
        Err(error) => {
            worker::console_error!("device create batch failed: {error}");
            return Err(error);
        }
    };
    if !super::authenticate::inserted(&results)? {
        return Denial::Unauthorized.response();
    }
    match present(request, env, db, project, &proof, 201, Some(trusted)).await {
        Ok(response) => Ok(response),
        Err(error) => {
            worker::console_error!("device creation response failed: {error}");
            Err(error)
        }
    }
}

async fn switch(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    project: &str,
    device: &Device,
    trusted: bool,
    now: i64,
) -> Result<Response> {
    let input = match input_fields(request, &["sessionId"]).await? {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    let Some(id) = input.get("sessionId").and_then(Value::as_str).filter(|id| crate::databases::valid_id(id)) else {
        return invalid_parameter("sessionId", "Value is not a valid identifier");
    };
    let secret = identifiers::random_hex::<128>()?;
    let digest = session::digest(&secret);
    let stamp = iso(now)?;
    let args = device.args(project);
    let held = format!("s.project_id=?1 AND s.device_id=?2 AND s.id=?4
        AND s.expires_at_ms>={CLOCK_MS} AND (p.sessions_invalidated_at_ms IS NULL OR s.created_at_ms>p.sessions_invalidated_at_ms)
        AND {}", exists(2));
    let select = format!(
        "FROM platform_sessions s JOIN platform_projects p ON p.id=s.project_id
        JOIN platform_users u ON (u.project_id,u.id)=(s.project_id,s.user_id) WHERE {held}"
    );
    let lookup = db.prepare(format!("SELECT u.enabled {select}")).bind_refs(args.iter().chain([&D1Type::Text(id)]))?;
    let update = db
        .prepare(format!(
            r#"UPDATE platform_sessions SET secret_digest=?5,response=json_set(response,'$."$updatedAt"',?6)
           WHERE rowid IN (SELECT min(s.rowid) {select} HAVING count(*)=1 AND min(u.enabled)=1)
           RETURNING id,user_id,created_at_ms,expires_at_ms,response,
             (SELECT coalesce(json_extract(u.account_profile,'$.name'),'')
              FROM platform_users u WHERE (u.project_id,u.id)=(?1,platform_sessions.user_id)) AS user_name"#
        ))
        .bind_refs(args.iter().chain([&D1Type::Text(id), &D1Type::Text(&digest), &D1Type::Text(&stamp)]))?;
    let activate = db
        .prepare(
            "UPDATE platform_auth_devices SET active_user_id=(SELECT s.user_id FROM platform_sessions s
             WHERE s.project_id=?1 AND s.device_id=?2 AND s.id=?4 AND s.secret_digest=?5),
             active_session_id=?4, updated_at_ms=max(updated_at_ms,?6)
         WHERE project_id=?1 AND id=?2 AND secret_digest=?3 AND changes()=1",
        )
        .bind_refs(args.iter().chain([&D1Type::Text(id), &D1Type::Text(&digest), &D1Type::Real(now as f64)]))?;
    let audit = db.prepare(
        r#"INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT ?1,s.user_id,'users.'||s.user_id||'.sessions.'||s.id||'.update','device.session.update','user/'||s.user_id,
           json_set(json_remove(s.response,'$.secret','$.providerAccessToken','$.providerRefreshToken'),
                    '$."$id"',s.id,'$.userId',s.user_id,'$.current',json('true')),?6
         FROM platform_auth_devices d JOIN platform_sessions s
           ON (s.project_id,s.device_id,s.user_id,s.id)=(d.project_id,d.id,d.active_user_id,d.active_session_id)
         WHERE d.project_id=?1 AND d.id=?2 AND d.secret_digest=?3 AND s.id=?4 AND s.secret_digest=?5 AND changes()=1"#
    ).bind_refs(args.iter().chain([&D1Type::Text(id), &D1Type::Text(&digest), &D1Type::Text(&stamp)]))?;
    let result = db.batch(vec![lookup, update, activate, audit]).await?;
    let [looked_up, updated, _, _] = result.as_slice() else {
        return Err(worker::Error::RustError("incomplete device switch".into()));
    };
    let Some(HeldSession { user_id, session: record }) = updated.results::<HeldSession>()?.into_iter().next() else {
        let users = looked_up.results::<Value>()?;
        if matches!(users.as_slice(), [user] if user["enabled"] == 0) {
            return Denial::Blocked.response();
        }
        return missing_session();
    };
    let credential = session::encode(&user_id, secret)?;
    let locale = env.var("APP_LOCALE")?.to_string();
    let expiry = record.expires_at_ms;
    let mut model = sessions::render_record(request, &locale, &user_id, Some(id), record)?;
    if trusted {
        model["secret"] = json!(credential);
    }
    let mut response = sessions::private_json(&model, 200)?;
    session::headers(&mut response, request, project, Some(&credential), expiry)?;
    Ok(response)
}

async fn delete(
    request: &Request,
    db: &D1Database,
    project: &str,
    device: &Device,
    user: Option<&SessionUser>,
    now: i64,
) -> Result<Response> {
    let args = device.args(project);
    let clock = D1Type::Real(now as f64);
    let guard = format!("EXISTS (SELECT 1 {})", query_at(2, "?4"));
    let audit = db
        .prepare(format!(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT ?1,?5,'','device.delete','user/'||?5,json_object('$id',?2),strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE {guard}"
        ))
        .bind_refs(args.iter().chain([&clock, &D1Type::Text(user.map_or("", |user| &user.user_id))]))?;
    let events = db
        .prepare(format!(
            r#"INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT ?1,s.user_id,'users.'||s.user_id||'.sessions.'||s.id||'.delete','','user/'||s.user_id,
           json_set(json_remove(s.response,'$.secret','$.providerAccessToken','$.providerRefreshToken'),
                    '$."$id"',s.id,'$.userId',s.user_id,'$.current',
                    json(iif(s.user_id=d.active_user_id AND s.id=d.active_session_id,'true','false'))),
           strftime('%Y-%m-%dT%H:%M:%fZ','now')
         FROM platform_sessions s JOIN platform_auth_devices d ON (d.project_id,d.id)=(s.project_id,s.device_id)
         WHERE s.project_id=?1 AND s.device_id=?2 AND {guard} ORDER BY s.rowid"#
        ))
        .bind_refs(args.iter().chain([&clock]))?;
    // Remove the device after its sessions so the guarded selection still has the credential.
    let sessions = db
        .prepare(format!("DELETE FROM platform_sessions WHERE project_id=?1 AND device_id=?2 AND {guard}"))
        .bind_refs(args.iter().chain([&clock]))?;
    let remove = db
        .prepare(format!("DELETE FROM platform_auth_devices WHERE project_id=?1 AND id=?2 AND {guard} RETURNING id"))
        .bind_refs(args.iter().chain([&clock]))?;
    let result = db.batch(vec![audit, events, sessions, remove]).await?;
    if !super::authenticate::inserted(result.get(3..).unwrap_or_default())? {
        return missing();
    }
    let mut response = Response::empty()?.with_status(204);
    session::headers(&mut response, request, project, None, 0)?;
    session::append_cookie_pair(&mut response, request, &cookie_name(project), None, 0)?;
    Ok(response)
}
