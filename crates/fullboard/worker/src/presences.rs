use serde::Deserialize;
use serde_json::{Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{
    access::{self, Access, Denial, Scope},
    account::{input_with_limit, invalid_parameter, iso},
    catalog_page::{self, Page},
    collections::decode_id,
    database_queries::Catalog,
    databases::valid_id,
    http, identifiers, permissions,
    session::SessionUser,
};

const MAX_BODY: usize = 65_536;
const MAX_LIFE: i64 = 30 * 24 * 60 * 60 * 1000;
const LEASE_MS: u64 = 90_000;
const AUTHORIZED: &str = "EXISTS (
    SELECT 1 FROM platform_projects p WHERE p.id = ?1 AND coalesce(json_extract(p.services, '$.presences'), 1)
      AND ((?2 = '' AND EXISTS (
         SELECT 1 FROM platform_project_keys k JOIN json_each(k.scopes) sc
         WHERE k.project_id = p.id AND k.secret_digest = ?4 AND sc.value = 'presences.write'
           AND (k.expires_at_ms IS NULL OR k.expires_at_ms >= ?5)
      )) OR (?2 <> '' AND p.rest_enabled = 1 AND EXISTS (
         SELECT 1 FROM platform_users u WHERE (u.project_id,u.id) = (?1,?2)
           AND u.enabled = 1 AND u.password_reset_required = 0 AND (?6 IS NULL OR ?5 < ?6)
           AND ((?3 = '' AND ?6 IS NOT NULL) OR EXISTS (
               SELECT 1 FROM platform_sessions s WHERE (s.project_id,s.user_id,s.id,s.secret_digest) = (?1,?2,?3,?4)
                 AND s.expires_at_ms >= ?5 AND s.factors >= u.minimum_factors
                 AND (p.sessions_invalidated_at_ms IS NULL OR s.created_at_ms > p.sessions_invalidated_at_ms)
           ))
      )))
)";

/// A realtime presence lives only while the socket holding it renews its lease. A row whose
/// holds have all lapsed belongs to a broker that stopped without releasing it, so it is expired
/// even though its 30-day `expiresAt` has not been reached. REST presences have no hold and keep
/// their own expiry.
const ACTIVE: &str = r#"CASE WHEN json_extract(platform_presences.response, '$.source') = 'realtime' THEN EXISTS (
           SELECT 1 FROM platform_presence_holds h
           WHERE (h.project_id, h.presence_id, h.generation) =
                 (platform_presences.project_id, platform_presences.id, platform_presences.generation)
             AND h.expires_at_ms > CAST(?3 AS INTEGER)
       ) ELSE 1 END AS active"#;

const CATALOG: &str = r#"SELECT id AS cursor_key, sequence, user_id AS presence_user, response, 1 AS eligible
       FROM platform_presences s WHERE project_id = ?1 AND expires_at_ms > CAST(?2 AS INTEGER)
       AND (?3 = '1' OR EXISTS (
           SELECT 1 FROM json_each(s.response, '$."$permissions"') p
           JOIN json_each(?4) r ON p.value = 'read("' || r.value || '")'
       ))
       AND (json_extract(s.response, '$.source') <> 'realtime' OR EXISTS (
           SELECT 1 FROM platform_presence_holds h
           WHERE (h.project_id, h.presence_id, h.generation) = (s.project_id, s.id, s.generation)
             AND h.expires_at_ms > CAST(?2 AS INTEGER)
       ))"#;

pub enum Route<'a> {
    List,
    Get(&'a str),
    Put(&'a str),
    Patch(&'a str),
    Delete(&'a str),
}

impl<'a> Route<'a> {
    pub fn lookup(method: Method, path: &'a str) -> Option<Self> {
        if method == Method::Get && path == "/v1/presences" {
            return Some(Self::List);
        }
        let id = path.strip_prefix("/v1/presences/").filter(|id| !id.contains('/'))?;
        match method {
            Method::Get => Some(Self::Get(id)),
            Method::Put => Some(Self::Put(id)),
            Method::Patch => Some(Self::Patch(id)),
            Method::Delete => Some(Self::Delete(id)),
            _ => None,
        }
    }

    pub async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        let scope =
            if matches!(self, Self::List | Self::Get(_)) { Scope::PresencesRead } else { Scope::PresencesWrite };
        let (project, session, key) = match access::require(request, env, scope).await? {
            Access::Granted { project, session, key_digest } => (project, session, key_digest),
            Access::Denied(denial) => return denial.response(),
        };
        let db = env.d1("PLATFORM")?;
        let roles = permissions::caller_roles(session.as_ref())?;
        let actor = Actor { project: &project, session: session.as_ref(), key: key.as_deref(), roles };
        if matches!(self, Self::List) {
            let now = Date::now().as_millis().to_string();
            let roles = serde_json::to_string(&actor.roles)?;
            let key = if actor.key.is_some() { "1" } else { "0" };
            let page = catalog_page::read(
                request,
                &db,
                Catalog::Presences,
                CATALOG,
                &[&project, &now, key, &roles],
                "Presence",
            )
            .await?;
            return match page {
                Page::Rows { total, documents } => http::json_response(&json!({"total":total,"presences":documents})),
                Page::Rejected(response) => Ok(response),
            };
        }
        let raw = match self {
            Self::Get(id) | Self::Put(id) | Self::Patch(id) | Self::Delete(id) => id,
            Self::List => unreachable!("handled list"),
        };
        let generated = matches!(self, Self::Put(_))
            && percent_encoding::percent_decode_str(raw).decode_utf8().is_ok_and(|value| value == "unique()");
        let id = if generated {
            std::borrow::Cow::Owned(identifiers::unique()?)
        } else if let Some(id) = decode_id(raw) {
            id
        } else {
            return invalid_parameter("presenceId", "Value must be a valid UID");
        };
        if matches!(self, Self::Get(_) | Self::Delete(_)) {
            let now = Date::now().as_millis();
            let Some(item) = current(&db, &project, &id, false, now).await? else {
                return Failure::Missing.response();
            };
            let payload: Value = serde_json::from_str(&item.response)?;
            if !actor.permits(&payload, "read") {
                return Failure::Missing.response();
            }
            if matches!(self, Self::Delete(_)) {
                return delete(&db, &actor, item, payload).await;
            }
            if item.active == 0 || item.expires_at_ms < now as i64 {
                return Failure::Missing.response();
            }
            return http::json_response(&payload);
        }
        let body = match input_with_limit::<Input>(request, MAX_BODY).await? {
            Ok(body) => body,
            Err(response) => return Ok(response),
        };
        let mode = if matches!(self, Self::Put(_)) {
            let source = if request.headers().get("x-appwrite-source")?.as_deref() == Some("graphql") {
                "graphql"
            } else {
                "rest"
            };
            Change::Upsert(source)
        } else {
            Change::Patch
        };
        match write(&db, &actor, &id, body, mode).await? {
            Ok(payload) => http::json_response(&payload),
            Err(error) => error.response(),
        }
    }
}

struct Actor<'a> {
    project: &'a str,
    session: Option<&'a SessionUser>,
    key: Option<&'a str>,
    roles: Vec<String>,
}

impl Actor<'_> {
    fn id(&self) -> &str {
        self.session.map_or("", |user| user.user_id.as_str())
    }

    fn bindings(&self, now: u64) -> [D1Type<'_>; 6] {
        if let Some(user) = self.session {
            user.active_bindings(now)
        } else {
            [
                D1Type::Text(self.project),
                D1Type::Text(""),
                D1Type::Text(""),
                D1Type::Text(self.key.unwrap_or_default()),
                D1Type::Real(now as f64),
                D1Type::Null,
            ]
        }
    }

    fn permits(&self, payload: &Value, action: &str) -> bool {
        self.key.is_some()
            || payload["$permissions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter_map(|permission| permissions::parse(permission, false))
                .any(|(grant, role)| grant == action && self.has_role(role))
    }

    fn has_role(&self, role: &str) -> bool {
        self.roles.iter().any(|candidate| candidate == role)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    user_id: Option<String>,
    status: Option<String>,
    expires_at: Option<String>,
    metadata: Option<Value>,
    permissions: Option<Vec<String>>,
}

#[derive(Clone, Copy)]
enum Change<'a> {
    Upsert(&'a str),
    Patch,
    Socket(&'a str),
}

impl Change<'_> {
    fn action(self) -> &'static str {
        if matches!(self, Self::Patch) { "update" } else { "upsert" }
    }
}

#[derive(Deserialize)]
struct Item {
    id: String,
    user_id: String,
    generation: String,
    revision: String,
    expires_at_ms: i64,
    active: u8,
    response: String,
}

async fn current(db: &D1Database, project: &str, value: &str, by_user: bool, now: u64) -> Result<Option<Item>> {
    let column = if by_user { "user_id" } else { "id" };
    db.prepare(format!(
        "SELECT id, user_id, generation, revision, expires_at_ms, response, {ACTIVE}
                         FROM platform_presences WHERE project_id = ?1 AND {column} = ?2"
    ))
    .bind_refs([D1Type::Text(project), D1Type::Text(value), D1Type::Real(now as f64)].iter())?
    .first(None)
    .await
}

enum Failure {
    Missing,
    UserMissing,
    Unauthorized,
    TargetDenied,
    Invalid(&'static str, &'static str),
    Duplicate(String),
    Conflict,
}

impl Failure {
    fn response(self) -> Result<Response> {
        match self {
            Self::Missing => {
                http::error(404, "presence_not_found", "Presence with the requested ID could not be found.")
            }
            Self::UserMissing => http::error(404, "user_not_found", "User with the requested ID could not be found."),
            Self::Unauthorized => Denial::Unauthorized.response(),
            Self::TargetDenied => http::error(
                401,
                "general_unauthorized_scope",
                "userId is not allowed for non-API key and non-privileged users",
            ),
            Self::Invalid(field, detail) => invalid_parameter(field, detail),
            Self::Duplicate(id) => http::error(
                409,
                "presence_already_exists",
                &format!(
                    "Presence with the requested ID '{id}' already exists. Try again with a different ID or use ID.unique() to generate a unique ID."
                ),
            ),
            Self::Conflict => {
                http::error(409, "document_update_conflict", "The document was updated by another request.")
            }
        }
    }

    fn socket_error(self) -> crate::realtime::FrameError {
        use crate::realtime::FrameError as Error;
        match self {
            Self::Unauthorized | Self::TargetDenied => Error::unauthorized("User must be authorized"),
            Self::UserMissing => Error { code: 404, message: "User with the requested ID could not be found." },
            Self::Missing => Error { code: 404, message: "Presence with the requested ID could not be found." },
            Self::Invalid("status", _) => {
                Error::invalid("status: Value must be a valid string and no longer than 2048 chars")
            }
            Self::Invalid("permissions", _) => Error::invalid("permissions: Permissions must be an array of strings"),
            Self::Invalid("metadata", _) => Error::invalid("metadata: Value must be a valid JSON object"),
            Self::Invalid(_, _) => Error::invalid("Payload is not valid."),
            Self::Duplicate(_) | Self::Conflict => {
                Error { code: 409, message: "Presence was updated by another request." }
            }
        }
    }
}

fn grants(actor: &Actor<'_>, input: Option<&[String]>, user: &str) -> std::result::Result<Vec<String>, Failure> {
    let mut result = Vec::new();
    if let Some(raw) = input {
        if raw.len() > 100 {
            return Err(Failure::Invalid("permissions", "Too many permissions."));
        }
        for permission in raw {
            let Some((action, role)) = permissions::parse(permission, false) else {
                return Err(Failure::Invalid("permissions", "Invalid permission."));
            };
            if actor.key.is_none() && !actor.has_role(role) {
                return Err(Failure::Unauthorized);
            }
            if action == "write" {
                result.extend(["update", "delete"].map(|action| permissions::format(action, role)));
            } else {
                result.push(permission.clone());
            }
        }
    } else {
        let role = format!("user:{user}");
        result.extend(["read", "update", "delete", "write"].map(|action| permissions::format(action, &role)));
    }
    if actor.key.is_none() {
        let role = format!("user:{}", actor.id());
        result.extend(["update", "delete"].map(|action| permissions::format(action, &role)));
    }
    result.sort_unstable();
    result.dedup();
    Ok(result)
}

/// Row bookkeeping the reference keeps beside a presence but removes from every payload it
/// returns or publishes. None of these is a client field.
const INTERNAL: &[&str] = &["hostname", "permissionsHash", "userInternalId", "connections", "secret"];

fn scrub(payload: &mut Value) {
    if let Some(fields) = payload.as_object_mut() {
        for key in INTERNAL {
            fields.remove(*key);
        }
    }
}

fn expires_at(now: i64, input: &Input, change: Change<'_>) -> std::result::Result<Option<i64>, Failure> {
    if let Some(value) = &input.expires_at {
        let Ok(date) = chrono::DateTime::parse_from_rfc3339(value) else {
            return Err(Failure::Invalid("expiresAt", "Value must be an ISO 8601 datetime."));
        };
        let expiry = date.timestamp_millis();
        if !(now + 1..=now + MAX_LIFE).contains(&expiry) {
            return Err(Failure::Invalid("expiresAt", "Expiry must be in the next 30 days."));
        }
        return Ok(Some(expiry));
    }
    Ok(match change {
        Change::Upsert(_) => Some(now + 900_000),
        Change::Socket(_) => Some(now + MAX_LIFE),
        Change::Patch => None,
    })
}

/// Metadata as the reference returns it after its database round trip. The presence document
/// stores `metadata` through the `json` filter, and every response is the document decoded with
/// `json_decode($value, true)`: nested objects become PHP arrays, so an empty one encodes back
/// as `[]` and one keyed `"0".."n-1"` in order encodes as a list. Only an empty top level is
/// turned back into `{}` (`Model\Presence::filter`). Reference: `Presences/State.php`
/// `normalizeMetadata`, `Response/Model/Presence.php` `filter`; observed body for
/// `{"device":{}}` is `{"device":[]}`.
fn stored_metadata(metadata: &Value) -> Value {
    match php_array(metadata) {
        Value::Array(values) if values.is_empty() => json!({}),
        value => value,
    }
}

fn php_array(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            // `array_is_list()`: PHP turns the canonical keys "0", "1", … into integers.
            let list = map.keys().enumerate().all(|(index, key)| *key == index.to_string());
            if list {
                Value::Array(map.values().map(php_array).collect())
            } else {
                Value::Object(map.iter().map(|(key, value)| (key.clone(), php_array(value))).collect())
            }
        }
        Value::Array(values) => Value::Array(values.iter().map(php_array).collect()),
        value => value.clone(),
    }
}

async fn write(
    db: &D1Database,
    actor: &Actor<'_>,
    requested: &str,
    mut input: Input,
    change: Change<'_>,
) -> Result<std::result::Result<Value, Failure>> {
    let patch = matches!(change, Change::Patch);
    // PHP decodes `{}` and `[]` alike, so the reference accepts an empty list as an empty object.
    if input.metadata.as_ref().is_some_and(|value| value.as_array().is_some_and(|array| array.is_empty())) {
        input.metadata = Some(json!({}));
    }
    if input.user_id.is_some() && actor.key.is_none() {
        return Ok(Err(Failure::TargetDenied));
    }
    if actor.key.is_some() && !patch && input.user_id.is_none() {
        return Ok(Err(Failure::Invalid("userId", "userId is required for API key authentication")));
    }
    if input.user_id.as_deref().is_some_and(|id| !valid_id(id)) {
        return Ok(Err(Failure::Invalid("userId", "Value must be a valid UID.")));
    }
    let status_limit = if matches!(change, Change::Socket(_)) { 2048 } else { 255 };
    if input.status.as_ref().is_some_and(|value| value.is_empty() || value.chars().count() > status_limit)
        || (!patch && input.status.is_none())
    {
        return Ok(Err(Failure::Invalid("status", "Value must be a non-empty text within the status length limit.")));
    }
    if input.metadata.as_ref().is_some_and(|value| !value.is_object()) {
        return Ok(Err(Failure::Invalid("metadata", "Value must be a valid JSON object.")));
    }
    for _ in 0..4 {
        let now = Date::now().as_millis();
        let expiry = match expires_at(now as i64, &input, change) {
            Ok(expiry) => expiry,
            Err(error) => return Ok(Err(error)),
        };
        let owner = input.user_id.as_deref().unwrap_or(actor.id());
        let item = current(db, actor.project, if patch { requested } else { owner }, !patch, now).await?;
        if patch && item.as_ref().is_none_or(|item| item.active == 0 || item.expires_at_ms < now as i64) {
            return Ok(Err(Failure::Missing));
        }
        let mut payload = item
            .as_ref()
            .map(|item| serde_json::from_str::<Value>(&item.response))
            .transpose()?
            .unwrap_or_else(|| json!({}));
        if item.is_some() {
            if patch && !actor.permits(&payload, "read") {
                return Ok(Err(Failure::Missing));
            }
            if !actor.permits(&payload, "update") {
                return Ok(Err(Failure::Unauthorized));
            }
        }
        let user = if patch && input.user_id.is_none() {
            item.as_ref().expect("patch requires an existing presence").user_id.as_str()
        } else {
            owner
        };
        let id = item.as_ref().map_or(requested, |item| item.id.as_str());
        let now_iso = iso(now as i64)?;
        if patch
            && input.status.is_none()
            && input.expires_at.is_none()
            && input.metadata.is_none()
            && input.permissions.is_none()
            && input.user_id.is_none()
        {
            return Ok(Ok(payload));
        }
        let reassigned = item.as_ref().is_some_and(|item| item.user_id != user);
        if !patch || input.permissions.is_some() || reassigned {
            payload["$permissions"] = match grants(actor, input.permissions.as_deref(), user) {
                Ok(grants) => json!(grants),
                Err(error) => return Ok(Err(error)),
            };
        }
        if let Some(status) = &input.status {
            payload["status"] = json!(status);
        }
        if let Some(metadata) = &input.metadata {
            payload["metadata"] = stored_metadata(metadata);
        } else if matches!(change, Change::Upsert(_)) || item.is_none() {
            payload["metadata"] = json!({});
        }
        match change {
            Change::Upsert(source) => payload["source"] = json!(source),
            Change::Socket(_) => {
                payload["source"] = json!("realtime");
                // The socket response and its `presences.[presenceId].upsert` event are the same
                // payload readers receive on the realtime channel. Strip the bookkeeping columns
                // the reference keeps on the row but never exposes, so a row written by an older
                // build cannot leak them to a subscriber.
                scrub(&mut payload);
            }
            Change::Patch => {}
        }
        let expiry = expiry.or_else(|| item.as_ref().map(|item| item.expires_at_ms)).expect("new presences expire");
        payload["expiresAt"] = json!(iso(expiry)?);
        payload["$id"] = json!(id);
        payload["userId"] = json!(user);
        payload["$updatedAt"] = json!(now_iso);
        if item.is_none() {
            payload["$createdAt"] = json!(now_iso);
        }
        let token = identifiers::mutation_token()?;
        let generation = item.as_ref().filter(|_| !reassigned).map_or(token.as_str(), |item| item.generation.as_str());
        let previous = item.as_ref().map_or("", |item| item.revision.as_str());
        let model = serde_json::to_string(&payload)?;
        let binds = actor.bindings(now);
        let extra = [
            D1Type::Text(id),
            D1Type::Text(user),
            D1Type::Text(generation),
            D1Type::Text(&token),
            D1Type::Real(expiry as f64),
            D1Type::Text(&model),
            D1Type::Text(previous),
        ];
        let sql = if item.is_some() {
            format!("UPDATE platform_presences SET user_id=?8, generation=?9, revision=?10, expires_at_ms=?11, response=?12
                WHERE project_id=?1 AND id=?7 AND revision=?13 AND {AUTHORIZED}
                  AND EXISTS (SELECT 1 FROM platform_users u WHERE (u.project_id,u.id)=(?1,?8) AND u.enabled=1)
                  AND NOT EXISTS (SELECT 1 FROM platform_presences p WHERE p.project_id=?1 AND p.user_id=?8 AND p.id<>?7)
                RETURNING response")
        } else {
            format!(
                "INSERT INTO platform_presences(project_id,id,user_id,generation,revision,expires_at_ms,response)
                SELECT ?1,?7,?8,?9,?10,?11,?12 WHERE ?13='' AND {AUTHORIZED}
                  AND EXISTS (SELECT 1 FROM platform_users u WHERE (u.project_id,u.id)=(?1,?8) AND u.enabled=1)
                ON CONFLICT DO NOTHING RETURNING response"
            )
        };
        let state = db.prepare(sql).bind_refs(binds.iter().chain(extra.iter()))?;
        let action = change.action();
        let event = format!("presences.{id}.{action}");
        let audit = format!("presence.{action}");
        let resource = format!("presence/{id}");
        let outbox = db.prepare("INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
                SELECT project_id,?4,?5,?6,?7,response,?8 FROM platform_presences WHERE (project_id,id,revision)=(?1,?2,?3)")
            .bind_refs([actor.project, id, &token, actor.id(), &event, &audit, &resource, &now_iso].map(D1Type::Text).iter())?;
        let mut statements = vec![state, outbox];
        if reassigned {
            // A socket that held the row before it was reassigned must release the row as it
            // stands now, not as the previous owner's generation, or the close would leave it.
            statements.push(
                db.prepare("UPDATE platform_presence_holds SET generation=?3 WHERE (project_id,presence_id)=(?1,?2)")
                    .bind_refs([D1Type::Text(actor.project), D1Type::Text(id), D1Type::Text(&token)].iter())?,
            );
        }
        if let Change::Socket(socket) = change {
            statements.push(db.prepare("INSERT INTO platform_presence_holds (project_id,socket_id,presence_id,generation,expires_at_ms)
                SELECT project_id,?4,id,generation,?5 FROM platform_presences WHERE (project_id,id,revision)=(?1,?2,?3)
                ON CONFLICT (project_id,socket_id) DO UPDATE SET presence_id=excluded.presence_id, generation=excluded.generation,
                    expires_at_ms=excluded.expires_at_ms")
                .bind_refs([D1Type::Text(actor.project), D1Type::Text(id), D1Type::Text(&token), D1Type::Text(socket),
                    D1Type::Real((now + LEASE_MS) as f64)].iter())?);
        }
        let results = db.batch(statements).await?;
        if results[0].meta()?.and_then(|meta| meta.changes).unwrap_or(0) > 0 {
            return Ok(Ok(payload));
        }
        if !db
            .prepare("SELECT 1 AS valid FROM platform_users WHERE (project_id,id)=(?1,?2) AND enabled=1")
            .bind_refs([actor.project, user].map(D1Type::Text).iter())?
            .first::<u32>(Some("valid"))
            .await?
            .is_some()
        {
            return Ok(Err(Failure::UserMissing));
        }
        if item.is_none()
            && let Some(collision) = current(db, actor.project, requested, false, now).await?
            && collision.user_id != user
        {
            return Ok(Err(Failure::Duplicate(requested.to_owned())));
        }
        if reassigned && current(db, actor.project, user, true, now).await?.is_some() {
            return Ok(Err(Failure::Duplicate(id.to_owned())));
        }
        let allowed = db
            .prepare(format!("SELECT {AUTHORIZED} AS allowed"))
            .bind_refs(binds.iter())?
            .first::<u8>(Some("allowed"))
            .await?;
        if allowed != Some(1) {
            return Ok(Err(Failure::Unauthorized));
        }
    }
    Ok(Err(Failure::Conflict))
}

async fn delete(db: &D1Database, actor: &Actor<'_>, item: Item, payload: Value) -> Result<Response> {
    if !actor.permits(&payload, "delete") {
        return Failure::Unauthorized.response();
    }
    let now = Date::now().as_millis();
    let binds = actor.bindings(now);
    let result = db
        .prepare(format!("DELETE FROM platform_presences WHERE project_id = ?1 AND id = ?7 AND {AUTHORIZED}"))
        .bind_refs(binds.iter().chain([&D1Type::Text(&item.id)]))?
        .run()
        .await?;
    if result.meta()?.and_then(|meta| meta.changes).unwrap_or(0) == 0 {
        let allowed = db
            .prepare(format!("SELECT {AUTHORIZED} AS allowed"))
            .bind_refs(binds.iter())?
            .first::<u8>(Some("allowed"))
            .await?;
        return if allowed == Some(1) { Failure::Missing.response() } else { Failure::Unauthorized.response() };
    }
    Ok(Response::empty()?.with_status(204))
}

pub async fn socket_upsert(
    db: &D1Database,
    user: &SessionUser,
    socket: &str,
    data: Value,
) -> Result<std::result::Result<Value, crate::realtime::FrameError>> {
    use crate::realtime::FrameError;

    let Some(mut data) = data.as_object().cloned() else {
        return Ok(Err(FrameError::invalid("Payload is not valid.")));
    };
    let id = match data.remove("presenceId") {
        None => identifiers::unique()?,
        Some(Value::String(id)) if id == "unique()" => identifiers::unique()?,
        Some(Value::String(id)) if valid_id(&id) => id,
        Some(_) => return Ok(Err(FrameError::invalid("presenceId: Value must be a valid UID"))),
    };
    let Some(status) = data.get("status") else {
        return Ok(Err(FrameError::invalid("Payload is not valid. Status is required")));
    };
    if !status.is_string() {
        return Ok(Err(FrameError::invalid("status: Value must be a valid string")));
    }
    if data.get("permissions").filter(|value| !value.is_null()).is_some_and(|permissions| {
        permissions.as_array().is_none_or(|values| values.iter().any(|value| !value.is_string()))
    }) {
        return Ok(Err(FrameError::invalid("permissions: Permissions must be an array of strings")));
    }
    if data
        .get("metadata")
        .filter(|value| !value.is_null())
        .is_some_and(|value| !value.is_object() && !value.as_array().is_some_and(|array| array.is_empty()))
    {
        return Ok(Err(FrameError::invalid("metadata: Value must be a valid JSON object")));
    }
    // The socket always writes the connection's own presence: the reference message has no
    // `userId` or `expiresAt` parameter, so an unexpected key is ignored rather than applied.
    data.remove("userId");
    data.remove("expiresAt");
    if serde_json::to_vec(&data)?.len() > MAX_BODY {
        return Ok(Err(FrameError::invalid("Payload is not valid.")));
    }
    let Ok(input) = serde_json::from_value(Value::Object(data)) else {
        return Ok(Err(FrameError::invalid("Payload is not valid.")));
    };
    let actor = Actor {
        project: &user.project_id,
        session: Some(user),
        key: None,
        roles: permissions::caller_roles(Some(user))?,
    };
    Ok(write(db, &actor, &id, input, Change::Socket(socket)).await?.map_err(Failure::socket_error))
}

pub async fn release(db: &D1Database, project: &str, socket: &str) -> Result<()> {
    db.prepare("DELETE FROM platform_presence_holds WHERE project_id = ?1 AND socket_id = ?2")
        .bind_refs([project, socket].map(D1Type::Text).iter())?
        .run()
        .await?;
    Ok(())
}

pub async fn renew(db: &D1Database, project: &str, sockets: &[&str]) -> Result<()> {
    if sockets.is_empty() {
        return Ok(());
    }
    let sockets = serde_json::to_string(sockets)?;
    let expiry = Date::now().as_millis() + LEASE_MS;
    db.prepare(
        "UPDATE platform_presence_holds SET expires_at_ms = ?3
        WHERE project_id = ?1 AND socket_id IN (SELECT value FROM json_each(?2))",
    )
    .bind_refs([&D1Type::Text(project), &D1Type::Text(&sockets), &D1Type::Real(expiry as f64)])?
    .run()
    .await?;
    Ok(())
}

pub async fn prune(db: &D1Database) -> Result<()> {
    let now = D1Type::Real(Date::now().as_millis() as f64);
    let holds = db
        .prepare(
            "DELETE FROM platform_presence_holds WHERE rowid IN (
        SELECT h.rowid FROM platform_presence_holds h
        WHERE h.expires_at_ms <= CAST(?1 AS INTEGER)
          AND NOT EXISTS (
              SELECT 1 FROM platform_presences p
              WHERE (p.project_id, p.id, p.generation) = (h.project_id, h.presence_id, h.generation)
                AND json_extract(p.response, '$.source') <> 'realtime'
          )
        ORDER BY h.expires_at_ms LIMIT 500
    )",
        )
        .bind_refs([&now])?;
    let records = db
        .prepare(
            "DELETE FROM platform_presences WHERE sequence IN (
        SELECT sequence FROM platform_presences WHERE expires_at_ms < CAST(?1 AS INTEGER) ORDER BY expires_at_ms LIMIT 500
    )",
        )
        .bind_refs([&now])?;
    // A broker can stop without releasing its holds; the lease then lapses while the row still
    // carries its 30-day `expiresAt`. Such a row is no longer live and goes now, as the reference
    // orphan sweep does for rows from a host that is gone.
    let orphaned = db
        .prepare(
            "DELETE FROM platform_presences WHERE sequence IN (
        SELECT sequence FROM platform_presences p
        WHERE json_extract(p.response, '$.source') = 'realtime'
          AND NOT EXISTS (
              SELECT 1 FROM platform_presence_holds h
              WHERE (h.project_id, h.presence_id, h.generation) = (p.project_id, p.id, p.generation)
                AND h.expires_at_ms > CAST(?1 AS INTEGER)
          )
        ORDER BY p.sequence LIMIT 500
    )",
        )
        .bind_refs([&now])?;
    db.batch(vec![holds, records, orphaned]).await?;
    Ok(())
}
