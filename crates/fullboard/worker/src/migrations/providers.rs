use std::net::IpAddr;

use serde_json::{Map, Value, json};
use worker::{Request, Response, Result, d1::D1Database};

use super::jobs::{self, Draft};
use super::{Grant, invalid_parameter, provider_error, query_lists, text, unsupported};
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Provider {
    Appwrite,
    Firebase,
    NHost,
    Supabase,
}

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
    let body = match super::body(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    let resources = match super::string_list(&body, "resources", provider.resources()) {
        Ok(resources) => resources,
        Err(response) => return Ok(response),
    };
    let mut options = Map::new();
    match provider {
        Provider::Appwrite => {
            let Some(endpoint) = text(&body, "endpoint", 1, 2048) else {
                return invalid_parameter("endpoint");
            };
            if !public_url(&endpoint) {
                return http::error(
                    400,
                    "general_argument_invalid",
                    "The source endpoint must be a public http or https URL.",
                );
            }
            if !text(&body, "projectId", 1, 36).is_some_and(|id| crate::databases::valid_id(&id)) {
                return invalid_parameter("projectId");
            }
            if text(&body, "apiKey", 1, 512).is_none() {
                return invalid_parameter("apiKey");
            }
            let on_duplicate = text(&body, "onDuplicate", 1, 16).unwrap_or_else(|| "fail".to_owned());
            if !ON_DUPLICATE.contains(&on_duplicate.as_str()) {
                return invalid_parameter("onDuplicate");
            }
            options.insert("onDuplicate".to_owned(), Value::String(on_duplicate));
        }
        Provider::Firebase => {
            let Some(service_account) = text(&body, "serviceAccount", 1, 65536) else {
                return invalid_parameter("serviceAccount");
            };
            if !valid_service_account(&service_account) {
                return provider_error("Invalid Service Account JSON");
            }
        }
        Provider::NHost | Provider::Supabase => {
            if provider == Provider::Supabase {
                let Some(endpoint) = text(&body, "endpoint", 1, 2048) else {
                    return invalid_parameter("endpoint");
                };
                if !public_url(&endpoint) {
                    return http::error(
                        400,
                        "general_argument_invalid",
                        "The source endpoint must be a public http or https URL.",
                    );
                }
                if text(&body, "apiKey", 1, 512).is_none() {
                    return invalid_parameter("apiKey");
                }
                let Some(host) = text(&body, "databaseHost", 1, 512) else {
                    return invalid_parameter("databaseHost");
                };
                if !public_host(&host) {
                    return http::error(
                        400,
                        "general_argument_invalid",
                        "The source database host must be a public hostname or address.",
                    );
                }
            } else {
                if text(&body, "subdomain", 1, 128).is_none() {
                    return invalid_parameter("subdomain");
                }
                if text(&body, "region", 1, 128).is_none() {
                    return invalid_parameter("region");
                }
                if text(&body, "adminSecret", 1, 512).is_none() {
                    return invalid_parameter("adminSecret");
                }
                let database = text(&body, "database", 1, 63);
                if database.is_none() {
                    return invalid_parameter("database");
                }
            }
            if text(&body, "username", 1, 512).is_none() {
                return invalid_parameter("username");
            }
            if text(&body, "password", 1, 512).is_none() {
                return invalid_parameter("password");
            }
            if !port(&body) {
                return invalid_parameter("port");
            }
        }
    }
    options.insert("scopes".to_owned(), if grant.is_key() { json!(grant.scopes) } else { Value::Null });
    let mut draft = Draft::new(provider.name(), "Appwrite");
    draft.resources = resources;
    draft.options = Value::Object(options);
    let mut model = jobs::create(db, &grant.project, draft).await?;
    fail_job(db, &grant.project, &mut model).await?;
    Ok(http::json_response(&model)?.with_status(202))
}

pub(super) async fn report(request: &Request, _grant: &Grant, provider: Provider) -> Result<Response> {
    let resources = query_lists(request, "resources")?;
    if resources.iter().any(|resource| !provider.resources().contains(&resource.as_str())) {
        return invalid_parameter("resources");
    }
    match provider {
        Provider::Appwrite => {
            let endpoint = query_text(request, "endpoint");
            if !endpoint.as_deref().is_some_and(public_url) {
                return http::error(
                    400,
                    "general_argument_invalid",
                    "The source endpoint must be a public http or https URL.",
                );
            }
            if !query_text(request, "projectID").is_some_and(|id| crate::databases::valid_id(&id)) {
                return invalid_parameter("projectID");
            }
            if query_text(request, "key").is_none() {
                return invalid_parameter("key");
            }
        }
        Provider::Firebase => {
            let Some(service_account) = query_text(request, "serviceAccount") else {
                return invalid_parameter("serviceAccount");
            };
            if !valid_service_account(&service_account) {
                return provider_error("Invalid Service Account JSON");
            }
        }
        Provider::NHost | Provider::Supabase => {
            if provider == Provider::Supabase {
                if !query_text(request, "endpoint").as_deref().is_some_and(public_url) {
                    return http::error(
                        400,
                        "general_argument_invalid",
                        "The source endpoint must be a public http or https URL.",
                    );
                }
                if query_text(request, "apiKey").is_none() {
                    return invalid_parameter("apiKey");
                }
                let Some(host) = query_text(request, "databaseHost") else {
                    return invalid_parameter("databaseHost");
                };
                if !public_host(&host) {
                    return http::error(
                        400,
                        "general_argument_invalid",
                        "The source database host must be a public hostname or address.",
                    );
                }
            } else {
                for field in ["subdomain", "region", "adminSecret", "database"] {
                    if query_text(request, field).is_none() {
                        return invalid_parameter(field);
                    }
                }
            }
            for field in ["username", "password"] {
                if query_text(request, field).is_none() {
                    return invalid_parameter(field);
                }
            }
            if let Some(port) = query_text(request, "port")
                && port.parse::<u16>().ok().is_none_or(|port| port == 0)
            {
                return invalid_parameter("port");
            }
        }
    }
    unsupported(
        "External migration provider reports (Appwrite, Firebase, NHost, Supabase) are unavailable in this deployment: \
         outbound network access to provider APIs is disabled, so no source was read and no data was imported.",
    )
}

pub(super) async fn fail_job(db: &D1Database, project: &str, model: &mut Value) -> Result<()> {
    let errors = jobs::provider_error(model);
    jobs::finish(db, project, model, "failed", json!({}), json!({}), errors).await
}

fn query_text(request: &Request, field: &str) -> Option<String> {
    let url = request.url().ok()?;
    url.query_pairs()
        .filter(|(key, _)| key == field)
        .last()
        .map(|(_, value)| value.into_owned())
        .filter(|value| !value.is_empty() && value.chars().count() <= 65536)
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

fn public_url(value: &str) -> bool {
    let Ok(url) = worker::Url::parse(value) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    url.host_str().is_some_and(public_host)
}

fn public_host(value: &str) -> bool {
    let host = value.trim().trim_start_matches('[').trim_end_matches(']').trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty()
        || host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
    {
        return false;
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return public_address(ip);
    }
    if host.contains(':') {
        return false;
    }
    host.contains('.')
        && host
            .split('.')
            .all(|label| !label.is_empty() && label.len() <= 63 && !label.starts_with('-') && !label.ends_with('-'))
}

fn public_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_unspecified()
                && !ip.is_broadcast()
                && !ip.is_multicast()
                && !ip.is_documentation()
        }
        IpAddr::V6(ip) => {
            if ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_multicast()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
            {
                return false;
            }
            // `::ffff:127.0.0.1` and `::ffff:7f00:1` must be judged as the
            // IPv4 address they carry, otherwise a mapped loopback address
            // passes the IPv6 checks. The deprecated IPv4-compatible `::/96`
            // range is reserved and refused outright.
            if let Some(mapped) = ip.to_ipv4_mapped() {
                return public_address(IpAddr::V4(mapped));
            }
            !ip.segments()[..6].iter().all(|segment| *segment == 0)
        }
    }
}
