#[path = "../outbound.rs"]
mod outbound;

use serde_json::{Map, Value, json};
use worker::{Request, Response, Result, Url, d1::D1Database};

use super::jobs::{self, Draft};
use super::{Grant, invalid_parameter, provider_error, query_lists, response, text, unsupported};
use crate::http;

const APPWRITE_RESOURCES: &[&str] = &[
    "user",
    "team",
    "membership",
    "auth-methods",
    "policies",
    "oauth2-provider",
    "database",
    "table",
    "column",
    "index",
    "row",
    "document",
    "attribute",
    "collection",
    "documentsdb",
    "vectorsdb",
    "bucket",
    "file",
    "function",
    "deployment",
    "environment-variable",
    "provider",
    "topic",
    "subscriber",
    "message",
    "site",
    "site-deployment",
    "site-variable",
    "platform",
    "api-key",
    "webhook",
    "smtp",
    "backup-policy",
    "project-variable",
    "project-protocols",
    "project-labels",
    "project-preferences",
    "project-services",
    "project-email-template",
    "project-environment",
    "rule",
];
const FIREBASE_RESOURCES: &[&str] =
    &["user", "database", "table", "column", "row", "document", "attribute", "collection", "bucket", "file"];
const NHOST_RESOURCES: &[&str] =
    &["user", "database", "table", "column", "index", "row", "document", "attribute", "collection", "bucket", "file"];
const ON_DUPLICATE: &[&str] = &["fail", "skip", "overwrite"];

/// Provider credentials and source parameters that must never travel in a URL: proxies,
/// access logs and browser history keep query strings. They are accepted from the JSON
/// request body (`create`) or from this header (`report`).
const CREDENTIALS_HEADER: &str = "x-appwrite-migration-credentials";
const SOURCE_PARAMS: &[&str] = &[
    "endpoint",
    "projectID",
    "projectId",
    "key",
    "apiKey",
    "serviceAccount",
    "databaseHost",
    "subdomain",
    "region",
    "adminSecret",
    "database",
    "username",
    "password",
    "port",
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Provider {
    Appwrite,
    Firebase,
    NHost,
    Supabase,
}

/// The names each surface uses for the source project and key: the SDK body names on
/// `create`, the documented report names in the credentials header.
#[derive(Clone, Copy)]
struct Names {
    project: &'static str,
    key: &'static str,
}

const CREATE: Names = Names { project: "projectId", key: "apiKey" };
const REPORT: Names = Names { project: "projectID", key: "key" };

impl Provider {
    pub(super) const ALL: [Self; 4] = [Self::Appwrite, Self::Firebase, Self::NHost, Self::Supabase];

    pub(super) fn path(self) -> &'static str {
        match self {
            Self::Appwrite => "/v1/migrations/appwrite",
            Self::Firebase => "/v1/migrations/firebase",
            Self::NHost => "/v1/migrations/nhost",
            Self::Supabase => "/v1/migrations/supabase",
        }
    }

    pub(super) fn report_path(self) -> &'static str {
        match self {
            Self::Appwrite => "/v1/migrations/appwrite/report",
            Self::Firebase => "/v1/migrations/firebase/report",
            Self::NHost => "/v1/migrations/nhost/report",
            Self::Supabase => "/v1/migrations/supabase/report",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Appwrite => "Appwrite",
            Self::Firebase => "Firebase",
            Self::NHost => "NHost",
            Self::Supabase => "Supabase",
        }
    }

    fn resources(self) -> &'static [&'static str] {
        match self {
            Self::Appwrite => APPWRITE_RESOURCES,
            Self::Firebase => FIREBASE_RESOURCES,
            Self::NHost | Self::Supabase => NHOST_RESOURCES,
        }
    }
}

pub(super) fn is_provider(source: &str) -> bool {
    Provider::ALL.iter().any(|provider| provider.name() == source)
}

pub(super) async fn create(
    request: &mut Request,
    db: &D1Database,
    grant: &Grant,
    provider: Provider,
) -> Result<Response> {
    if let Some(field) = query_source_param(request)? {
        return Ok(query_source_param_error(field));
    }
    let body = match super::body(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    let resources = match super::string_list(&body, "resources", provider.resources()) {
        Ok(resources) => resources,
        Err(response) => return Ok(response),
    };
    if let Err(response) = validate(provider, &body, CREATE).await {
        return Ok(response);
    }
    let mut options = Map::new();
    if provider == Provider::Appwrite {
        let on_duplicate = text(&body, "onDuplicate", 1, 16).unwrap_or_else(|| "fail".to_owned());
        if !ON_DUPLICATE.contains(&on_duplicate.as_str()) {
            return invalid_parameter("onDuplicate");
        }
        options.insert("onDuplicate".to_owned(), Value::String(on_duplicate));
    }
    options.insert("scopes".to_owned(), if grant.is_key() { json!(grant.scopes) } else { Value::Null });
    let mut draft = Draft::new(provider.name(), "Appwrite");
    draft.resources = resources;
    draft.options = Value::Object(options);
    let mut model = jobs::create(db, &grant.project, draft).await?;
    fail_job(db, &grant.project, &mut model).await?;
    Ok(http::json_response(&model)?.with_status(202))
}

/// The report takes the source parameters from [`CREDENTIALS_HEADER`], a JSON object, so a
/// source key never reaches the request URL. Any source parameter in the query string is
/// refused with the reference validation error instead of being read. Provider outbound
/// access is disabled in this deployment, so a validated report still answers 501.
pub(super) async fn report(request: &Request, _grant: &Grant, provider: Provider) -> Result<Response> {
    let resources = query_lists(request, "resources")?;
    if resources.iter().any(|resource| !provider.resources().contains(&resource.as_str())) {
        return invalid_parameter("resources");
    }
    if let Some(field) = query_source_param(request)? {
        return Ok(query_source_param_error(field));
    }
    let values = match credentials(request)? {
        Ok(values) => values,
        Err(response) => return Ok(response),
    };
    if let Err(response) = validate(provider, &values, REPORT).await {
        return Ok(response);
    }
    unsupported(
        "External migration provider reports (Appwrite, Firebase, NHost, Supabase) are unavailable in this deployment: \
         outbound network access to provider APIs is disabled, so no source was read and no data was imported.",
    )
}

/// Validates the source parameters shared by `create` and `report`, and checks every
/// destination the provider would connect to.
async fn validate(provider: Provider, values: &Map<String, Value>, names: Names) -> std::result::Result<(), Response> {
    match provider {
        Provider::Appwrite => {
            destination(values, "endpoint").await?;
            if !text(values, names.project, 1, 36).is_some_and(|id| crate::databases::valid_id(&id)) {
                return Err(response(invalid_parameter(names.project)));
            }
            if text(values, names.key, 1, 512).is_none() {
                return Err(response(invalid_parameter(names.key)));
            }
        }
        Provider::Firebase => {
            let Some(service_account) = text(values, "serviceAccount", 1, 65536) else {
                return Err(response(invalid_parameter("serviceAccount")));
            };
            if !valid_service_account(&service_account) {
                return Err(response(provider_error("Invalid Service Account JSON")));
            }
        }
        Provider::NHost | Provider::Supabase => {
            if provider == Provider::Supabase {
                destination(values, "endpoint").await?;
                if text(values, "apiKey", 1, 512).is_none() {
                    return Err(response(invalid_parameter("apiKey")));
                }
                destination_host(values, "databaseHost").await?;
            } else {
                for field in ["subdomain", "region", "adminSecret"] {
                    if text(values, field, 1, 128).is_none() {
                        return Err(response(invalid_parameter(field)));
                    }
                }
                if text(values, "database", 1, 63).is_none() {
                    return Err(response(invalid_parameter("database")));
                }
            }
            for field in ["username", "password"] {
                if text(values, field, 1, 512).is_none() {
                    return Err(response(invalid_parameter(field)));
                }
            }
            if !port(values) {
                return Err(response(invalid_parameter("port")));
            }
        }
    }
    Ok(())
}

/// Validates an endpoint URL and refuses a destination whose address is private or
/// reserved. A name that does not resolve yet is accepted here, like the reference; the
/// connection path calls [`outbound::pin`] again and refuses it there.
async fn destination(values: &Map<String, Value>, field: &str) -> std::result::Result<Url, Response> {
    let Some(value) = text(values, field, 1, 2048) else {
        return Err(response(invalid_parameter(field)));
    };
    let Some(url) = outbound::public_url(&value) else {
        return Err(response(http::error(
            400,
            "general_argument_invalid",
            "The source endpoint must be a public http or https URL.",
        )));
    };
    match outbound::pin(&url).await {
        Ok(outbound::Pinned { url: pinned, host }) => {
            worker::console_debug!("Migration source {host} is pinned to {pinned}");
            Ok(url)
        }
        Err(outbound::Refusal::Unresolved(_)) => Ok(url),
        Err(refusal) => Err(response(http::error(400, "general_argument_invalid", refusal.message()))),
    }
}

/// Validates a host a provider dials without a URL (Supabase's Postgres host) and refuses
/// a private or reserved address. An unresolved name is deferred to the connection, which
/// must call [`outbound::resolve_address`] again.
async fn destination_host(values: &Map<String, Value>, field: &str) -> std::result::Result<(), Response> {
    let Some(host) = text(values, field, 1, 512) else {
        return Err(response(invalid_parameter(field)));
    };
    if !outbound::public_host(&host) {
        return Err(response(http::error(
            400,
            "general_argument_invalid",
            "The source database host must be a public hostname or address.",
        )));
    }
    match outbound::resolve_address(&host).await {
        Ok(address) => {
            worker::console_debug!("Migration database host {host} is pinned to {address}");
            Ok(())
        }
        Err(outbound::Refusal::Unresolved(_)) => Ok(()),
        Err(refusal) => Err(response(http::error(400, "general_argument_invalid", refusal.message()))),
    }
}

/// The first source parameter found in the query string, if any.
fn query_source_param(request: &Request) -> Result<Option<&'static str>> {
    let url = request.url()?;
    Ok(url
        .query_pairs()
        .map(|(key, _)| key)
        .find_map(|key| SOURCE_PARAMS.iter().copied().find(|field| key == *field)))
}

fn query_source_param_error(field: &str) -> Response {
    response(http::error(
        400,
        "general_argument_invalid",
        &format!(
            "Invalid `{field}` param. Migration provider credentials are accepted only in the request body or \
             the `{CREDENTIALS_HEADER}` header, never in the query string."
        ),
    ))
}

fn credentials(request: &Request) -> Result<std::result::Result<Map<String, Value>, Response>> {
    let Some(value) = request.headers().get(CREDENTIALS_HEADER)? else {
        return Ok(Ok(Map::new()));
    };
    if value.len() > 65_536 {
        return Ok(Err(invalid_credentials()));
    }
    match serde_json::from_str::<Value>(&value) {
        Ok(Value::Object(values)) => Ok(Ok(values)),
        _ => Ok(Err(invalid_credentials())),
    }
}

fn invalid_credentials() -> Response {
    response(http::error(
        400,
        "general_argument_invalid",
        &format!(
            "Invalid `{CREDENTIALS_HEADER}` header: expected a JSON object with the provider report parameters."
        ),
    ))
}

pub(super) async fn fail_job(db: &D1Database, project: &str, model: &mut Value) -> Result<()> {
    let errors = jobs::provider_error(model);
    jobs::finish(db, project, model, "failed", json!({}), json!({}), errors).await
}

fn port(body: &Map<String, Value>) -> bool {
    match body.get("port") {
        None | Some(Value::Null) => true,
        Some(Value::Number(value)) => value.as_u64().is_some_and(|port| (1..=65535).contains(&port)),
        Some(Value::String(value)) => value.parse::<u16>().is_ok_and(|port| port > 0),
        _ => false,
    }
}

fn valid_service_account(value: &str) -> bool {
    let Ok(account) = serde_json::from_str::<Value>(value) else {
        return false;
    };
    ["project_id", "client_email", "private_key"]
        .iter()
        .all(|field| account.get(field).and_then(Value::as_str).is_some_and(|value| !value.trim().is_empty()))
}