mod jobs;
mod providers;
mod transfer;

use serde_json::{Map, Value};
use worker::{
    Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{
    access::{self, Access, Denial, Scope},
    account::iso,
    collections::invalid_id,
    databases::valid_id,
    http, permissions, project,
};

use providers::Provider;
use transfer::Format;

/// The authenticated caller of a migration route. `key` is `None` for a console admin session;
/// `scopes` then holds only the route's required scope and represents the admin's full grant.
pub(super) struct Grant {
    pub project: String,
    pub actor: String,
    pub key: Option<String>,
    pub scopes: Vec<String>,
}

const READ_SCOPES: &[&str] = &["migrations.read"];
const WRITE_SCOPES: &[&str] = &["migrations.write"];
const DATA_READ: &[&str] = &["rows.read", "documents.read"];
const DOCUMENTS_READ: &[&str] = &["documentsdb.documents.read"];
const VECTORS_READ: &[&str] = &["vectorsdb.documents.read"];
const DATA_WRITE: &[&str] = &["rows.write", "documents.write"];
const DOCUMENTS_WRITE: &[&str] = &["documentsdb.documents.write"];
const VECTORS_WRITE: &[&str] = &["vectorsdb.documents.write"];
const PROVIDER_UNAVAILABLE: &str = "Unable to connect to the migration source. Please verify your \
credentials and ensure the source is reachable from this server. Check for network restrictions such \
as firewalls, IP allowlists, or outbound connectivity limits.";

pub fn matches(path: &str) -> bool {
    path == "/v1/migrations" || path.starts_with("/v1/migrations/")
}

/// The Cron scheduler runs a bounded number of migration batches. Every batch is claimed under a
/// lease and an idempotency key, so a replayed Cron, a lost acknowledgement or a Worker restart
/// resumes the same job without duplicating rows or export objects.
pub async fn scheduled(env: &Env) -> Result<()> {
    let db = env.d1("PLATFORM")?;
    // One batch per Cron keeps a single import or export from monopolising the
    // scheduler; the remaining rows are due again on the next invocation.
    {
        let Some(mut claim) = jobs::claim_next(&db).await? else { return Ok(()) };
        let grant = claim.grant();
        if claim.attempts > 20 {
            jobs::finish(
                &db,
                &grant.project,
                &mut claim.model,
                "failed",
                serde_json::json!({}),
                serde_json::json!({}),
                vec![
                    serde_json::json!({
                        "code": 500,
                        "message": "Migration could not be completed after repeated scheduler attempts.",
                        "resourceName": "",
                        "resourceGroup": "",
                        "resourceId": null
                    })
                    .to_string(),
                ],
            )
            .await?;
            return Ok(());
        }
        if let Err(error) = transfer::run_batch(env, &db, &grant, &mut claim).await {
            worker::console_error!("Migration job {} failed: {error}", claim.id);
            jobs::finish(
                &db,
                &grant.project,
                &mut claim.model,
                "failed",
                serde_json::json!({}),
                serde_json::json!({}),
                vec![
                    serde_json::json!({
                        "code": 500,
                        "message": error.to_string(),
                        "resourceName": "",
                        "resourceGroup": "",
                        "resourceId": null
                    })
                    .to_string(),
                ],
            )
            .await?;
        }
    }
    Ok(())
}

enum Route {
    List,
    Get(String),
    Retry(String),
    Delete(String),
    CreateProvider(Provider),
    ProviderReport(Provider),
    Import(Format),
    Export(Format),
}

impl Route {
    fn lookup(method: &Method, path: &str) -> Option<Self> {
        match (method, path) {
            (Method::Get, "/v1/migrations") => return Some(Self::List),
            (Method::Post, "/v1/migrations/json/imports") => return Some(Self::Import(Format::Json)),
            (Method::Post, "/v1/migrations/json/exports") => return Some(Self::Export(Format::Json)),
            (Method::Post, "/v1/migrations/csv/imports" | "/v1/migrations/csv") => {
                return Some(Self::Import(Format::Csv));
            }
            (Method::Post, "/v1/migrations/csv/exports") => return Some(Self::Export(Format::Csv)),
            _ => (),
        }
        for provider in Provider::ALL {
            if *method == Method::Post && path == provider.path() {
                return Some(Self::CreateProvider(provider));
            }
            if *method == Method::Get && path == provider.report_path() {
                return Some(Self::ProviderReport(provider));
            }
        }
        let id = path.strip_prefix("/v1/migrations/")?;
        if id.is_empty() || id.contains('/') {
            return None;
        }
        match method {
            Method::Get => Some(Self::Get(id.to_owned())),
            Method::Patch => Some(Self::Retry(id.to_owned())),
            Method::Delete => Some(Self::Delete(id.to_owned())),
            _ => None,
        }
    }

    fn scopes(&self) -> &'static [&'static str] {
        match self {
            Self::List | Self::Get(_) => READ_SCOPES,
            Self::ProviderReport(_) => WRITE_SCOPES,
            _ => WRITE_SCOPES,
        }
    }
}

pub async fn respond(request: &mut Request, env: &Env) -> Result<Response> {
    let path = request.path();
    let method = request.method();
    let Some(route) = Route::lookup(&method, &path) else {
        return crate::http::route_not_found();
    };
    let db = env.d1("PLATFORM")?;
    let grant = match Grant::authenticate(request, env, &db, route.scopes()).await? {
        Ok(grant) => grant,
        Err(denial) => return denial.response(),
    };
    match route {
        Route::List => jobs::list(request, &db, &grant).await,
        Route::Get(id) => {
            let Some(id) = migration_id(&id) else {
                return invalid_id("migrationId");
            };
            jobs::get(&db, &grant, &id).await
        }
        Route::Retry(id) => {
            let Some(id) = migration_id(&id) else {
                return invalid_id("migrationId");
            };
            jobs::retry(&db, &grant, &id).await
        }
        Route::Delete(id) => {
            let Some(id) = migration_id(&id) else {
                return invalid_id("migrationId");
            };
            jobs::delete(&db, &grant, &id).await
        }
        Route::CreateProvider(provider) => providers::create(request, &db, &grant, provider).await,
        Route::ProviderReport(provider) => providers::report(request, &grant, provider).await,
        Route::Import(format) => transfer::create_import(request, env, &db, &grant, format).await,
        Route::Export(format) => transfer::create_export(request, env, &db, &grant, format).await,
    }
}

fn migration_id(id: &str) -> Option<String> {
    valid_id(id).then(|| id.to_owned())
}

impl Grant {
    pub(super) async fn authenticate(
        request: &Request,
        env: &Env,
        db: &D1Database,
        required: &'static [&'static str],
    ) -> Result<std::result::Result<Self, Denial>> {
        let project = access::request_project(request)?;
        if access::admin_mode(request, &project)? {
            let (proof, actor) = match project::console_proof(request, db).await? {
                Ok(proof) => proof,
                Err(denial) => return Ok(Err(denial)),
            };
            let scopes = serde_json::to_string(required)?;
            if db
                .prepare(format!("SELECT 1 AS allowed WHERE {}", project::GRANTED))
                .bind_refs([project.as_str(), proof.as_str(), scopes.as_str()].map(D1Type::Text).iter())?
                .first::<u8>(Some("allowed"))
                .await?
                .is_none()
            {
                return Ok(Err(Denial::Unauthorized));
            }
            #[derive(serde::Deserialize)]
            struct Settings {
                rest_enabled: u8,
                services: String,
            }
            let Some(settings) = db
                .prepare("SELECT rest_enabled, services FROM platform_projects WHERE id = ?1")
                .bind_refs([&D1Type::Text(&project)])?
                .first::<Settings>(None)
                .await?
            else {
                return Ok(Err(Denial::ProjectNotFound));
            };
            if settings.rest_enabled == 0 {
                return Ok(Err(Denial::ApiDisabled));
            }
            let services: Value = serde_json::from_str(&settings.services)?;
            if services.get("migrations") == Some(&Value::Bool(false)) {
                return Ok(Err(Denial::ServiceDisabled));
            }
            return Ok(Ok(Self {
                project,
                actor,
                key: None,
                scopes: required.iter().map(|s| (*s).to_owned()).collect(),
            }));
        }
        let (session, key) = match access::require_project(request, env, Scope::Public, &project).await? {
            Access::Granted { session, key_digest, .. } => (session, key_digest),
            Access::Denied(denial) => return Ok(Err(denial)),
        };
        let Some(key) = key else {
            return Ok(Err(Denial::Unauthorized));
        };
        let scopes = access::key_scopes(db, &project, &key).await?.unwrap_or_default();
        if !required.iter().any(|required| scopes.iter().any(|scope| scope == required)) {
            return Ok(Err(Denial::Scope { names: required, role: "applications" }));
        }
        let actor = session.map_or_else(String::new, |user| user.user_id);
        Ok(Ok(Self { project, actor, key: Some(key), scopes }))
    }

    pub(super) fn is_key(&self) -> bool {
        self.key.is_some()
    }

    pub(super) fn has_any(&self, names: &[&str]) -> bool {
        !self.is_key() || names.iter().any(|name| self.scopes.iter().any(|scope| scope == name))
    }

    pub(super) fn data_read(&self, parent_resource_type: &str) -> &'static [&'static str] {
        match parent_resource_type {
            "documentsdb" => DOCUMENTS_READ,
            "vectorsdb" => VECTORS_READ,
            _ => DATA_READ,
        }
    }

    pub(super) fn data_write(&self, parent_resource_type: &str) -> &'static [&'static str] {
        match parent_resource_type {
            "documentsdb" => DOCUMENTS_WRITE,
            "vectorsdb" => VECTORS_WRITE,
            _ => DATA_WRITE,
        }
    }

    pub(super) fn redact(&self, migration: &mut Value) {
        if !self.is_key() {
            return;
        }
        let parent = migration.get("parentResourceType").and_then(Value::as_str).unwrap_or_default();
        if self.has_any(self.data_read(parent)) {
            return;
        }
        if let Some(options) = migration.get_mut("options").and_then(Value::as_object_mut) {
            options.remove("downloadUrl");
        }
    }
}

pub(super) fn migration_missing() -> Result<Response> {
    http::error(
        404,
        "migration_not_found",
        "Migration with the requested ID could not be found. Please verify that the provided ID is correct and try again.",
    )
}

pub(super) fn migration_in_progress() -> Result<Response> {
    http::error(
        409,
        "migration_in_progress",
        "Migration is already in progress. You can check the status of the migration in your Appwrite Console's \"Settings\" > \"Migrations\".",
    )
}

pub(super) fn provider_error(message: &str) -> Result<Response> {
    http::error(400, "migration_provider_error", message)
}

pub(super) fn unsupported(message: &str) -> Result<Response> {
    http::error(501, "general_service_unsupported", message)
}

pub(super) fn invalid_parameter(field: &str) -> Result<Response> {
    http::error(400, "general_argument_invalid", &format!("Invalid `{field}` param."))
}

fn response(result: Result<Response>) -> Response {
    result.unwrap_or_else(|_| unreachable!("building an error response cannot fail"))
}

pub(super) fn query_invalid(message: &str) -> Result<Response> {
    http::error(400, "general_query_invalid", message)
}

pub(super) fn now() -> Result<String> {
    iso(worker::Date::now().as_millis() as i64)
}

pub(super) async fn body(request: &mut Request) -> Result<std::result::Result<Map<String, Value>, Response>> {
    if request.inner().body().is_none() {
        return Ok(Ok(Map::new()));
    }
    match request.json::<Map<String, Value>>().await {
        Ok(body) => Ok(Ok(body)),
        Err(_) => Ok(Err(http::error(400, "general_argument_invalid", "Invalid JSON object")?)),
    }
}

pub(super) fn text(body: &Map<String, Value>, field: &str, min: usize, max: usize) -> Option<String> {
    body.get(field)
        .and_then(Value::as_str)
        .filter(|value| (min..=max).contains(&value.chars().count()))
        .map(str::to_owned)
}

pub(super) fn required_text(
    body: &Map<String, Value>,
    field: &str,
    min: usize,
    max: usize,
) -> std::result::Result<String, Response> {
    text(body, field, min, max).ok_or_else(|| response(invalid_parameter(field)))
}

pub(super) fn boolean(body: &Map<String, Value>, field: &str, default: bool) -> Option<bool> {
    match body.get(field) {
        None | Some(Value::Null) => Some(default),
        Some(Value::Bool(value)) => Some(*value),
        Some(Value::String(value)) if value == "true" => Some(true),
        Some(Value::String(value)) if value == "false" => Some(false),
        _ => None,
    }
}

pub(super) fn string_list(
    body: &Map<String, Value>,
    field: &str,
    allowed: &[&str],
) -> std::result::Result<Vec<String>, Response> {
    let values = match body.get(field) {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(values)) => values
            .iter()
            .map(|value| value.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| response(invalid_parameter(field)))?,
        _ => return Err(response(invalid_parameter(field))),
    };
    if values.iter().any(|value| !allowed.contains(&value.as_str())) {
        return Err(response(invalid_parameter(field)));
    }
    Ok(values)
}

pub(super) fn query_lists(request: &Request, field: &str) -> Result<Vec<String>> {
    let url = request.url()?;
    let bracket = format!("{field}[]");
    let prefix = format!("{field}[");
    Ok(url
        .query_pairs()
        .filter(|(key, _)| key == field || key == &bracket || key.starts_with(&prefix) && key.ends_with(']'))
        .map(|(_, value)| value.into_owned())
        .collect())
}

pub(super) fn query_bool(request: &Request, field: &str, default: bool) -> Result<Option<bool>> {
    let url = request.url()?;
    Ok(match url.query_pairs().filter(|(key, _)| key == field).last().map(|(_, value)| value) {
        None => Some(default),
        Some(value) if value == "true" || value == "1" => Some(true),
        Some(value) if value == "false" || value == "0" => Some(false),
        Some(_) => None,
    })
}

pub(super) fn permissions_list(value: Option<&Value>) -> std::result::Result<Vec<String>, String> {
    let values = match value {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(values)) => values
            .iter()
            .map(|value| value.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| "Invalid permissions format; expected an array of strings.".to_owned())?,
        _ => return Err("Invalid permissions format; expected an array of strings.".to_owned()),
    };
    if values.iter().any(|value| permissions::parse(value, true).is_none()) {
        return Err("Invalid permission value.".to_owned());
    }
    Ok(values)
}
