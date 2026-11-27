//! `/v1/webhooks` — project webhooks, signing keys and outbound deliveries.
//!
//! Storage is the platform D1 database (`platform_webhooks`), scoped by project.
//! The response model mirrors `Appwrite\Utopia\Response\Model\Webhook`: the
//! signing secret is returned only by creation and secret rotation, the HTTP
//! basic-auth password is always returned empty, and the TLS flag is exposed as
//! `tls` although it is stored as `tls`.
//!
//! Delivery rows are produced by the outbox trigger in migration 0106 and
//! processed by the scheduler hook in `events.rs`. See `delivery.rs`.

mod catalogue;
mod delivery;
mod query;
mod url;

pub(crate) use delivery::drain;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{
    access::{self, Denial},
    account::{input_with_limit, invalid_parameter, iso},
    auth_secrets,
    collections::decode_id,
    compat,
    databases::valid_id,
    http, identifiers, project,
};

const SECRET_PURPOSE: &str = "webhook-signature";
const PASSWORD_PURPOSE: &str = "webhook-password";
const MAX_EVENTS: usize = 100;
const READ_SCOPE: &[&str] = &["webhooks.read"];
const WRITE_SCOPE: &[&str] = &["webhooks.write"];
const PROJECT_READ_SCOPE: &[&str] = &["project.read"];
const PROJECT_WRITE_SCOPE: &[&str] = &["project.write"];

const COLUMNS: &str = "id,name,description,url,events,enabled,tls,http_user,secret,logs,attempts,\
                       created_at,created_at_ms,updated_at,sequence,revision";

#[derive(Deserialize)]
struct Row {
    id: String,
    name: String,
    description: String,
    url: String,
    events: String,
    enabled: u8,
    tls: u8,
    http_user: String,
    secret: String,
    logs: String,
    attempts: i64,
    created_at: String,
    updated_at: String,
    sequence: i64,
    revision: i64,
}

impl Row {
    fn events(&self) -> Vec<String> {
        serde_json::from_str(&self.events).unwrap_or_default()
    }

    fn model(&self, secret: &str) -> Value {
        json!({
            "$id": self.id,
            "$createdAt": self.created_at,
            "$updatedAt": self.updated_at,
            "name": self.name,
            "description": self.description,
            "url": self.url,
            "events": self.events(),
            "tls": self.tls == 1,
            "authUsername": self.http_user,
            "authPassword": "",
            "secret": secret,
            "enabled": self.enabled == 1,
            "logs": self.logs,
            "attempts": self.attempts,
        })
    }
}

#[derive(Deserialize)]
struct Settings {
    rest_enabled: u8,
    services: String,
}

/// `/v1/projects/:projectId/webhooks` is a project-scoped alias of
/// `/v1/webhooks`, as in the reference module's `httpAlias`. The path project
/// must match the request project; a key or session for another project is
/// refused before the handler runs.
fn alias(path: &str) -> Option<(&str, String)> {
    let rest = path.strip_prefix("/v1/projects/")?;
    let (project, tail) = rest.split_once('/')?;
    if project.is_empty() || !valid_id(project) {
        return None;
    }
    if tail == "webhooks" {
        return Some((project, "/v1/webhooks".to_owned()));
    }
    let tail = tail.strip_prefix("webhooks/")?;
    if tail.is_empty() {
        return None;
    }
    Some((project, format!("/v1/webhooks/{tail}")))
}

pub fn matches(path: &str) -> bool {
    path == "/v1/webhooks" || path.starts_with("/v1/webhooks/") || alias(path).is_some()
}

enum Route<'a> {
    List,
    Create,
    Get(&'a str),
    Update(&'a str),
    Delete(&'a str),
    Secret(&'a str),
    Retry(&'a str),
}

impl<'a> Route<'a> {
    fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        if path == "/v1/webhooks" {
            return match method {
                Method::Get => Some(Self::List),
                Method::Post => Some(Self::Create),
                _ => None,
            };
        }
        let tail = path.strip_prefix("/v1/webhooks/")?;
        let tail = tail.strip_suffix('/').unwrap_or(tail);
        if tail.is_empty() {
            return None;
        }
        if let Some(id) = tail.strip_suffix("/secret")
            && !id.is_empty()
        {
            return (*method == Method::Patch).then_some(Self::Secret(id));
        }
        if let Some(id) = tail.strip_suffix("/signature")
            && !id.is_empty()
        {
            return (*method == Method::Patch).then_some(Self::Secret(id));
        }
        // Operator retry for deliveries the worker parked as failed after the
        // webhook was paused. The reference exposes the same reset through
        // `queue-retry`; this route gives the Console and API clients a scoped
        // way to do it without shell access.
        if let Some(id) = tail.strip_suffix("/retry")
            && !id.is_empty()
        {
            return (*method == Method::Post).then_some(Self::Retry(id));
        }
        if tail.contains('/') {
            return None;
        }
        match method {
            Method::Get => Some(Self::Get(tail)),
            Method::Put | Method::Patch => Some(Self::Update(tail)),
            Method::Delete => Some(Self::Delete(tail)),
            _ => None,
        }
    }

    fn read(&self) -> bool {
        matches!(self, Self::List | Self::Get(_))
    }

    fn scope_names(&self) -> &'static [&'static str] {
        if self.read() { READ_SCOPE } else { WRITE_SCOPE }
    }

    fn alias_scope_names(&self) -> &'static [&'static str] {
        if self.read() { PROJECT_READ_SCOPE } else { PROJECT_WRITE_SCOPE }
    }
}

struct Grant {
    project: String,
    proof: String,
    actor: String,
    scope: &'static [&'static str],
}

impl Grant {
    fn scopes(&self) -> Result<String> {
        Ok(serde_json::to_string(self.scope)?)
    }

    async fn permitted(&self, db: &D1Database) -> Result<bool> {
        let scopes = self.scopes()?;
        db.prepare(format!(
            "SELECT 1 AS ok FROM platform_projects WHERE id=?1 AND rest_enabled=1 AND {}",
            project::GRANTED
        ))
        .bind_refs([self.project.as_str(), self.proof.as_str(), scopes.as_str()].map(D1Type::Text).iter())?
        .first::<u8>(Some("ok"))
        .await
        .map(|row| row.is_some())
    }

    async fn denied(&self, db: &D1Database) -> Result<Response> {
        if !self.actor.is_empty()
            && db
                .prepare(
                    "SELECT 1 AS member FROM platform_projects p JOIN platform_memberships m
                     ON (m.project_id,m.team_id)=('console',json_extract(p.project_metadata,'$.teamId'))
                     WHERE p.id=?1 AND m.user_id=?2 AND m.confirmed=1 AND json_array_length(m.roles)>0",
                )
                .bind_refs([self.project.as_str(), self.actor.as_str()].map(D1Type::Text).iter())?
                .first::<u8>(Some("member"))
                .await?
                .is_some()
        {
            return Denial::ProjectNotFound.response();
        }
        Denial::Unauthorized.response()
    }
}

pub async fn respond(request: &mut Request, env: &Env) -> Result<Response> {
    let method = request.method();
    let path = request.path();
    let (route_path, alias_project) = match alias(&path) {
        Some((project, path)) => (path, Some(project.to_owned())),
        None => (path, None),
    };
    let Some(route) = Route::lookup(&method, &route_path) else {
        return http::route_not_found();
    };
    let project = access::request_project(request)?;
    if let Some(alias_project) = &alias_project
        && alias_project != &project
    {
        return Denial::ProjectNotFound.response();
    }
    if project == "console" {
        return http::error(401, "general_access_forbidden", "Access to this API is forbidden.");
    }
    let db = env.d1("PLATFORM")?;
    let Some(settings) = db
        .prepare("SELECT rest_enabled, services FROM platform_projects WHERE id=?1")
        .bind_refs([D1Type::Text(&project)].iter())?
        .first::<Settings>(None)
        .await?
    else {
        return Denial::ProjectNotFound.response();
    };
    // A project key passes both switches, like the reference's `isKey($roles)`
    // exemption (`app/controllers/shared/api.php:538-555`); `authorize` below
    // still resolves the key and refuses an unknown one with 401, as the
    // reference does before step 8 (`:147`). Owner decision 1.
    let project_key =
        request.headers().get("x-appwrite-key")?.is_some_and(|key| !key.is_empty() && !key.starts_with("account_"));
    if !project_key && settings.rest_enabled == 0 {
        return Denial::ApiDisabled.response();
    }
    let services: Value = serde_json::from_str(&settings.services)?;
    if !project_key && services["webhooks"] == false {
        return Denial::ServiceDisabled.response();
    }
    let plan = http::format_plan(request, env)?;

    // The project-scoped path is the Console API shape of the same action: it is
    // gated by the project scope (`project.read`/`project.write`), while the
    // canonical `/v1/webhooks` surface keeps the `webhooks.*` scopes.
    let scopes = if alias_project.is_some() { route.alias_scope_names() } else { route.scope_names() };
    let grant = match authorize(request, env, &db, &project, scopes).await? {
        Ok(grant) => grant,
        Err(response) => return Ok(response),
    };
    if !grant.permitted(&db).await? {
        return grant.denied(&db).await;
    }

    match route {
        Route::List => list(request, &db, &grant, &plan).await,
        Route::Create => create(request, env, &db, &grant, &plan).await,
        Route::Get(raw) => {
            let Some(id) = decode_id(raw) else {
                return invalid_parameter("webhookId", "Value must be a valid UID");
            };
            get(&db, &grant, &id, &plan).await
        }
        Route::Update(raw) => {
            let Some(id) = decode_id(raw) else {
                return invalid_parameter("webhookId", "Value must be a valid UID");
            };
            update(request, env, &db, &grant, &id, &plan).await
        }
        Route::Delete(raw) => {
            let Some(id) = decode_id(raw) else {
                return invalid_parameter("webhookId", "Value must be a valid UID");
            };
            delete(&db, &grant, &id).await
        }
        Route::Secret(raw) => {
            let Some(id) = decode_id(raw) else {
                return invalid_parameter("webhookId", "Value must be a valid UID");
            };
            rotate(request, env, &db, &grant, &id, &plan).await
        }
        Route::Retry(raw) => {
            let Some(id) = decode_id(raw) else {
                return invalid_parameter("webhookId", "Value must be a valid UID");
            };
            retry(&db, &grant, &id, &plan).await
        }
    }
}

async fn authorize(
    request: &Request,
    env: &Env,
    db: &D1Database,
    project: &str,
    names: &'static [&'static str],
) -> Result<std::result::Result<Grant, Response>> {
    // The scope strings come from the same catalogue the project-key validator
    // uses; `access::Scope` has no webhook variant in this batch.
    let admin = access::admin_mode(request, project)?;
    if admin {
        let (proof, actor) = match project::console_proof(request, db).await? {
            Ok(proof) => proof,
            Err(denial) => return Ok(Err(denial.response()?)),
        };
        return Ok(Ok(Grant { project: project.to_owned(), proof, actor, scope: names }));
    }
    let (digest, scopes) = match access::resolve_standard_key(env, db, request, project).await? {
        Ok(key) => key,
        Err(denial) => return Ok(Err(denial.response()?)),
    };
    if !names.iter().any(|name| scopes.iter().any(|scope| scope == name)) {
        return Ok(Err(Denial::Scope { names, role: "applications" }.response()?));
    }
    let proof = json!({"key": digest}).to_string();
    Ok(Ok(Grant { project: project.to_owned(), proof, actor: String::new(), scope: names }))
}

/// Serializes a webhook model through the selected response filters.
fn shaped(plan: &compat::Plan, data: &Value) -> Result<Response> {
    http::json_response_shaped(plan.selection(), "webhook", &compat::Context::default(), data)
}

fn reject(message: impl AsRef<str>) -> Response {
    http::error(400, "general_argument_invalid", message.as_ref()).expect("the error body is always serializable")
}

fn conflict() -> Result<Response> {
    http::error(409, "general_conflict", "The webhook changed concurrently. Retry the request.")
}

fn missing() -> Result<Response> {
    http::error(404, "webhook_not_found", "Webhook with the requested ID could not be found.")
}

fn duplicate() -> Result<Response> {
    http::error(
        409,
        "webhook_already_exists",
        "Webhook with the same ID already exists. Try again with a different ID.",
    )
}

async fn body(request: &mut Request) -> Result<std::result::Result<Map<String, Value>, Response>> {
    match input_with_limit::<Value>(request, 65_536).await? {
        Ok(Value::Object(map)) => Ok(Ok(map)),
        Ok(_) => Ok(Err(http::error(400, "general_argument_invalid", "Expected a JSON object")?)),
        Err(response) => Ok(Err(response)),
    }
}

fn text<'a>(body: &'a Map<String, Value>, name: &str) -> std::result::Result<Option<&'a str>, Response> {
    match body.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value)),
        Some(_) => Err(reject(format!("Invalid `{name}` param: Value must be a string"))),
    }
}

fn required_text<'a>(body: &'a Map<String, Value>, name: &str) -> std::result::Result<&'a str, Response> {
    match text(body, name)? {
        Some(value) => Ok(value),
        None => Err(reject(format!("Invalid `{name}` param: Value is required"))),
    }
}

fn boolean(body: &Map<String, Value>, name: &str, default: bool) -> std::result::Result<bool, Response> {
    match body.get(name) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(value)) => Ok(*value),
        Some(Value::Number(value)) => Ok(value.as_i64().is_some_and(|value| value != 0)),
        Some(Value::String(value)) => match value.as_str() {
            "true" | "1" => Ok(true),
            "false" | "0" => Ok(false),
            _ => Err(reject(format!("Invalid `{name}` param: Value must be a boolean"))),
        },
        Some(_) => Err(reject(format!("Invalid `{name}` param: Value must be a boolean"))),
    }
}

fn limited(value: &str, name: &str, limit: usize) -> std::result::Result<(), Response> {
    if value.chars().count() > limit {
        return Err(reject(format!("Invalid `{name}` param: Value must be at most {limit} characters")));
    }
    Ok(())
}

fn events(body: &Map<String, Value>) -> std::result::Result<Vec<String>, Response> {
    let Some(Value::Array(values)) = body.get("events") else {
        return Err(reject("Invalid `events` param: Value is required"));
    };
    if values.len() > MAX_EVENTS {
        return Err(reject(format!("Invalid `events` param: Maximum of {MAX_EVENTS} events are allowed")));
    }
    let mut events = Vec::with_capacity(values.len());
    for value in values {
        let Some(value) = value.as_str() else {
            return Err(reject("Invalid `events` param: Event is not valid."));
        };
        if !catalogue::valid(value) {
            return Err(reject("Invalid `events` param: Event is not valid."));
        }
        events.push(value.to_owned());
    }
    Ok(events)
}

fn random_secret() -> Result<String> {
    let mut bytes = [0_u8; 64];
    getrandom::fill(&mut bytes).map_err(|_| worker::Error::RustError("Could not generate a webhook secret".into()))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn sealed(env: &Env, project: &str, id: &str, purpose: &str, value: &str) -> Result<String> {
    if value.is_empty() {
        return Ok(String::new());
    }
    auth_secrets::seal(env, project, "", purpose, id, value)
}

fn outbox(
    db: &D1Database,
    grant: &Grant,
    id: &str,
    action: &str,
    audit: &str,
    stamp: &str,
    payload: &str,
) -> Result<worker::d1::D1PreparedStatement> {
    let event = format!("webhooks.{id}.{action}");
    let resource = format!("webhook/{id}");
    db.prepare(
        "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT ?1,?2,?3,?4,?5,?6,?7 WHERE changes()=1",
    )
    .bind_refs(
        [grant.project.as_str(), grant.actor.as_str(), event.as_str(), audit, resource.as_str(), payload, stamp]
            .map(D1Type::Text)
            .iter(),
    )
}

async fn load(db: &D1Database, project: &str, id: &str) -> Result<Option<Row>> {
    db.prepare(format!("SELECT {COLUMNS} FROM platform_webhooks WHERE project_id=?1 AND id=?2"))
        .bind_refs([project, id].map(D1Type::Text).iter())?
        .first(None)
        .await
}

async fn create(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant,
    plan: &compat::Plan,
) -> Result<Response> {
    let mut body = match body(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    if let Err(error) = compat::shape_request(plan, "webhooks.create", &mut body, &compat::Context::default()) {
        return http::request_error(error);
    }
    let id = match text(&body, "webhookId") {
        Ok(None) | Ok(Some("unique()")) => identifiers::unique()?,
        Ok(Some(value)) if valid_id(value) => value.to_owned(),
        Ok(_) => return invalid_parameter("webhookId", "Value must be a valid UID"),
        Err(response) => return Ok(response),
    };
    let url = match required_text(&body, "url") {
        Ok(url) => url,
        Err(response) => return Ok(response),
    };
    if !url::valid(env, url) {
        return invalid_parameter("url", "Value must be a valid URL on a public domain");
    }
    let name = match required_text(&body, "name") {
        Ok(name) => name,
        Err(response) => return Ok(response),
    };
    if let Err(response) = limited(name, "name", 128) {
        return Ok(response);
    }
    let events = match events(&body) {
        Ok(events) => events,
        Err(response) => return Ok(response),
    };
    let enabled = match boolean(&body, "enabled", true) {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let tls = match boolean(&body, "tls", false) {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let http_user = match text(&body, "authUsername") {
        Ok(Some(value)) => value,
        Ok(None) => "",
        Err(response) => return Ok(response),
    };
    if let Err(response) = limited(http_user, "authUsername", 255) {
        return Ok(response);
    }
    let http_pass = match text(&body, "authPassword") {
        Ok(Some(value)) => value,
        Ok(None) => "",
        Err(response) => return Ok(response),
    };
    if let Err(response) = limited(http_pass, "authPassword", 2048) {
        return Ok(response);
    }
    let description = match text(&body, "description") {
        Ok(Some(value)) => value,
        Ok(None) => "",
        Err(response) => return Ok(response),
    };
    if let Err(response) = limited(description, "description", 1024) {
        return Ok(response);
    }
    let clear_secret = match text(&body, "secret") {
        Ok(Some(value)) => {
            if !(8..=256).contains(&value.chars().count()) {
                return invalid_parameter("secret", "Value must be between 8 and 256 characters");
            }
            Some(value)
        }
        Ok(None) => None,
        Err(response) => return Ok(response),
    };
    let clear_secret = match clear_secret {
        Some(value) => value.to_owned(),
        None => random_secret()?,
    };
    let secret = sealed(env, &grant.project, &id, SECRET_PURPOSE, &clear_secret)?;
    let password = sealed(env, &grant.project, &id, PASSWORD_PURPOSE, http_pass)?;
    let now = Date::now().as_millis() as i64;
    let stamp = iso(now)?;
    let stamp_ms = now.to_string();
    let events_json = serde_json::to_string(&events)?;
    let args = [
        D1Type::Text(&grant.project),
        D1Type::Text(&id),
        D1Type::Text(name),
        D1Type::Text(description),
        D1Type::Text(url),
        D1Type::Text(&events_json),
        D1Type::Integer(i32::from(enabled)),
        D1Type::Integer(i32::from(tls)),
        D1Type::Text(http_user),
        D1Type::Text(&password),
        D1Type::Text(&secret),
        D1Type::Text(&stamp),
        D1Type::Text(&stamp_ms),
    ];
    let write = db
        .prepare(
            "INSERT INTO platform_webhooks
                (project_id,id,sequence,name,description,url,events,enabled,tls,http_user,http_pass,
                 secret,logs,attempts,created_at,created_at_ms,updated_at)
             SELECT ?1,?2,coalesce(max(sequence),0)+1,?3,?4,?5,?6,?7,?8,?9,?10,?11,'',0,?12,
                    CAST(?13 AS INTEGER),?12
             FROM platform_webhooks WHERE project_id=?1
             ON CONFLICT (project_id,id) DO NOTHING
             RETURNING id",
        )
        .bind_refs(args.iter())?;
    let model = json!({
        "$id": id,
        "$createdAt": stamp,
        "$updatedAt": stamp,
        "name": name,
        "description": description,
        "url": url,
        "events": events,
        "tls": tls,
        "authUsername": http_user,
        "authPassword": "",
        "secret": "",
        "enabled": enabled,
        "logs": "",
        "attempts": 0,
    })
    .to_string();
    let event = outbox(db, grant, &id, "create", "webhook.create", &stamp, &model)?;
    let results = db.batch(vec![write, event]).await?;
    if results.first().map(|result| result.results::<Value>()).transpose()?.is_none_or(|rows| rows.is_empty()) {
        return duplicate();
    }
    let row = Row {
        id,
        name: name.to_owned(),
        description: description.to_owned(),
        url: url.to_owned(),
        events: events_json,
        enabled: u8::from(enabled),
        tls: u8::from(tls),
        http_user: http_user.to_owned(),
        secret,
        logs: String::new(),
        attempts: 0,
        created_at: stamp.clone(),
        updated_at: stamp,
        sequence: 0,
        revision: 0,
    };
    Ok(shaped(plan, &row.model(&clear_secret))?.with_status(201))
}

/// Webhook documents for the legacy `< 1.9.5` project expansion, in stored
/// shape: `compat::v26_webhook` maps `tls`/`authUsername` onto the old model.
/// Secrets stay out; the expansion is a read.
pub(crate) async fn documents(db: &D1Database, project: &str) -> Result<Vec<Value>> {
    let rows = db
        .prepare(format!("SELECT {COLUMNS} FROM platform_webhooks WHERE project_id=?1 ORDER BY sequence"))
        .bind_refs([D1Type::Text(project)].iter())?
        .all()
        .await?
        .results::<Row>()?;
    Ok(rows.into_iter().map(|row| row.model("")).collect())
}

async fn list(request: &Request, db: &D1Database, grant: &Grant, plan: &compat::Plan) -> Result<Response> {
    let list = match query::parse(request)? {
        Ok(list) => list,
        Err(response) => return Ok(response),
    };
    let rows = db
        .prepare(format!("SELECT {COLUMNS} FROM platform_webhooks WHERE project_id=?1 ORDER BY sequence"))
        .bind_refs([D1Type::Text(&grant.project)].iter())?
        .all()
        .await?
        .results::<Row>()?;
    let rows = rows
        .into_iter()
        .map(|row| query::Row { sequence: row.sequence, model: row.model("").as_object().cloned().unwrap_or_default() })
        .collect();
    match query::evaluate(&list, rows)? {
        Ok((total, page)) => {
            let webhooks: Vec<Value> = page.into_iter().map(|row| Value::Object(row.model)).collect();
            http::json_response_shaped(
                plan.selection(),
                "webhookList",
                &compat::Context::default(),
                &json!({"total": total, "webhooks": webhooks}),
            )
        }
        Err(response) => Ok(response),
    }
}

async fn get(db: &D1Database, grant: &Grant, id: &str, plan: &compat::Plan) -> Result<Response> {
    let Some(row) = load(db, &grant.project, id).await? else { return missing() };
    shaped(plan, &row.model(""))
}

async fn update(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant,
    id: &str,
    plan: &compat::Plan,
) -> Result<Response> {
    let Some(current) = load(db, &grant.project, id).await? else { return missing() };
    let mut body = match body(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    if let Err(error) = compat::shape_request(plan, "webhooks.update", &mut body, &compat::Context::default()) {
        return http::request_error(error);
    }
    let url = match required_text(&body, "url") {
        Ok(url) => url,
        Err(response) => return Ok(response),
    };
    if !url::valid(env, url) {
        return invalid_parameter("url", "Value must be a valid URL on a public domain");
    }
    let name = match required_text(&body, "name") {
        Ok(name) => name,
        Err(response) => return Ok(response),
    };
    if let Err(response) = limited(name, "name", 128) {
        return Ok(response);
    }
    let events = match events(&body) {
        Ok(events) => events,
        Err(response) => return Ok(response),
    };
    let enabled = match boolean(&body, "enabled", true) {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let tls = match boolean(&body, "tls", false) {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let http_user = match text(&body, "authUsername") {
        Ok(Some(value)) => value,
        Ok(None) => "",
        Err(response) => return Ok(response),
    };
    if let Err(response) = limited(http_user, "authUsername", 255) {
        return Ok(response);
    }
    let password = match text(&body, "authPassword") {
        Ok(value) => value.map(str::to_owned),
        Err(response) => return Ok(response),
    };
    if let Some(password) = &password
        && let Err(response) = limited(password, "authPassword", 2048)
    {
        return Ok(response);
    }
    let description = match text(&body, "description") {
        Ok(value) => value.map(str::to_owned),
        Err(response) => return Ok(response),
    };
    if let Some(description) = &description
        && let Err(response) = limited(description, "description", 1024)
    {
        return Ok(response);
    }

    // A stored password is bound to its endpoint: omitting it keeps it only
    // while the URL is unchanged and TLS verification is not downgraded.
    let same_endpoint = url == current.url && (tls || current.tls == 0);
    let write_password = password.is_some() || !same_endpoint;
    let password_value = password.as_deref().unwrap_or("");
    let password = sealed(env, &grant.project, &current.id, PASSWORD_PURPOSE, password_value)?;
    let stamp = iso(Date::now().as_millis() as i64)?;
    let events_json = serde_json::to_string(&events)?;
    let description_set = i32::from(description.is_some());
    let description_value = description.as_deref().unwrap_or("");
    let revision = current.revision.to_string();
    let args = [
        D1Type::Text(&grant.project),
        D1Type::Text(&current.id),
        D1Type::Text(name),
        D1Type::Text(url),
        D1Type::Text(&events_json),
        D1Type::Integer(i32::from(enabled)),
        D1Type::Integer(i32::from(tls)),
        D1Type::Text(http_user),
        D1Type::Integer(description_set),
        D1Type::Text(description_value),
        D1Type::Integer(i32::from(write_password)),
        D1Type::Text(&password),
        D1Type::Text(&stamp),
        D1Type::Text(&revision),
    ];
    let update = db
        .prepare(
            "UPDATE platform_webhooks
             SET name=?3,url=?4,events=?5,enabled=?6,tls=?7,http_user=?8,
                 description=CASE WHEN ?9=1 THEN ?10 ELSE description END,
                 http_pass=CASE WHEN ?11=1 THEN ?12 ELSE http_pass END,
                 attempts=CASE WHEN ?6=1 THEN 0 ELSE attempts END,
                 updated_at=?13, revision=revision+1
             WHERE project_id=?1 AND id=?2 AND revision=?14
             RETURNING id",
        )
        .bind_refs(args.iter())?;
    let attempts = if enabled { 0 } else { current.attempts };
    let model = json!({
        "$id": current.id,
        "$createdAt": current.created_at,
        "$updatedAt": stamp,
        "name": name,
        "description": description.clone().unwrap_or_else(|| current.description.clone()),
        "url": url,
        "events": events,
        "tls": tls,
        "authUsername": http_user,
        "authPassword": "",
        "secret": "",
        "enabled": enabled,
        "logs": current.logs,
        "attempts": attempts,
    })
    .to_string();
    let event = outbox(db, grant, &current.id, "update", "webhooks.update", &stamp, &model)?;
    let results = db.batch(vec![update, event]).await?;
    if results.first().map(|result| result.results::<Value>()).transpose()?.is_none_or(|rows| rows.is_empty()) {
        return conflict();
    }
    let description = description.unwrap_or(current.description);
    let row = Row {
        id: current.id,
        name: name.to_owned(),
        description,
        url: url.to_owned(),
        events: events_json,
        enabled: u8::from(enabled),
        tls: u8::from(tls),
        http_user: http_user.to_owned(),
        secret: current.secret,
        logs: current.logs,
        attempts,
        created_at: current.created_at,
        updated_at: stamp,
        sequence: current.sequence,
        revision: current.revision + 1,
    };
    shaped(plan, &row.model(""))
}

async fn rotate(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant,
    id: &str,
    plan: &compat::Plan,
) -> Result<Response> {
    let Some(current) = load(db, &grant.project, id).await? else { return missing() };
    let body = match body(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    let clear_secret = match text(&body, "secret") {
        Ok(Some(value)) => {
            if !(8..=256).contains(&value.chars().count()) {
                return invalid_parameter("secret", "Value must be between 8 and 256 characters");
            }
            value.to_owned()
        }
        Ok(None) => random_secret()?,
        Err(response) => return Ok(response),
    };
    let secret = sealed(env, &grant.project, &current.id, SECRET_PURPOSE, &clear_secret)?;
    let stamp = iso(Date::now().as_millis() as i64)?;
    let revision = current.revision.to_string();
    let args = [
        D1Type::Text(&grant.project),
        D1Type::Text(&current.id),
        D1Type::Text(&secret),
        D1Type::Text(&stamp),
        D1Type::Text(&revision),
    ];
    let update = db
        .prepare(
            "UPDATE platform_webhooks SET secret=?3, updated_at=?4, revision=revision+1
             WHERE project_id=?1 AND id=?2 AND revision=?5 RETURNING id",
        )
        .bind_refs(args.iter())?;
    let row = Row {
        id: current.id,
        name: current.name,
        description: current.description,
        url: current.url,
        events: current.events,
        enabled: current.enabled,
        tls: current.tls,
        http_user: current.http_user,
        secret,
        logs: current.logs,
        attempts: current.attempts,
        created_at: current.created_at,
        updated_at: stamp.clone(),
        sequence: current.sequence,
        revision: current.revision + 1,
    };
    let model = row.model("");
    let event = outbox(db, grant, &row.id, "update", "webhooks.update", &stamp, &model.to_string())?;
    let results = db.batch(vec![update, event]).await?;
    if results.first().map(|result| result.results::<Value>()).transpose()?.is_none_or(|rows| rows.is_empty()) {
        return conflict();
    }
    shaped(plan, &row.model(&clear_secret))
}

/// Puts every delivery the worker parked as `failed` back in the queue and
/// re-enables a webhook that automatic pause disabled. This is the HTTP form of
/// the reference `queue-retry` operator command: the delivery payload, event and
/// delivery id are kept, so a receiver can still deduplicate the replay.
/// Attempts on both the webhook and the delivery start again at zero; otherwise
/// the first replayed failure would immediately hit the pause threshold.
async fn retry(db: &D1Database, grant: &Grant, id: &str, plan: &compat::Plan) -> Result<Response> {
    let Some(current) = load(db, &grant.project, id).await? else { return missing() };
    let now = Date::now().as_millis() as i64;
    let stamp = iso(now)?;
    let revision = current.revision.to_string();
    let now_text = now.to_string();
    let enable = db
        .prepare(
            "UPDATE platform_webhooks SET attempts=0, enabled=1, updated_at=?3, revision=revision+1
             WHERE project_id=?1 AND id=?2 AND revision=?4 RETURNING id",
        )
        .bind_refs(
            [grant.project.as_str(), current.id.as_str(), stamp.as_str(), revision.as_str()].map(D1Type::Text).iter(),
        )?;
    let row = Row {
        id: current.id.clone(),
        name: current.name.clone(),
        description: current.description.clone(),
        url: current.url.clone(),
        events: current.events.clone(),
        enabled: 1,
        tls: current.tls,
        http_user: current.http_user.clone(),
        secret: current.secret.clone(),
        logs: current.logs.clone(),
        attempts: 0,
        created_at: current.created_at.clone(),
        updated_at: stamp.clone(),
        sequence: current.sequence,
        revision: current.revision + 1,
    };
    let model = row.model("").to_string();
    let event = outbox(db, grant, &current.id, "update", "webhooks.update", &stamp, &model)?;
    let queue = db
        .prepare(
            "UPDATE platform_webhook_deliveries
             SET status='pending', attempts=0, claim_token='', response_status=NULL, error='',
                 next_attempt_at_ms=CAST(?3 AS INTEGER), delivered_at_ms=NULL
             WHERE project_id=?1 AND webhook_id=?2 AND status='failed' AND changes()=1",
        )
        .bind_refs([grant.project.as_str(), current.id.as_str(), now_text.as_str()].map(D1Type::Text).iter())?;
    let results = db.batch(vec![enable, event, queue]).await?;
    if results[0].results::<Value>()?.is_empty() {
        return conflict();
    }
    let retried =
        results.get(2).and_then(|result| result.meta().ok().flatten()).and_then(|meta| meta.changes).unwrap_or(0);
    let mut response = shaped(plan, &row.model(""))?;
    response.headers_mut().set("X-Appwrite-Webhook-Retried", &retried.to_string())?;
    Ok(response)
}

async fn delete(db: &D1Database, grant: &Grant, id: &str) -> Result<Response> {
    let stamp = iso(Date::now().as_millis() as i64)?;
    let payload = json!({"$id": id}).to_string();
    let delete = db
        .prepare("DELETE FROM platform_webhooks WHERE project_id=?1 AND id=?2 RETURNING id")
        .bind_refs([grant.project.as_str(), id].map(D1Type::Text).iter())?;
    let event = outbox(db, grant, id, "delete", "webhook.delete", &stamp, &payload)?;
    let results = db.batch(vec![delete, event]).await?;
    if results.first().map(|result| result.results::<Value>()).transpose()?.is_none_or(|rows| rows.is_empty()) {
        return missing();
    }
    Ok(Response::empty()?.with_status(204))
}
