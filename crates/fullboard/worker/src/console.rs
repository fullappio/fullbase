mod redirects;

use serde_json::{Map, Value, json};
use utopia_domains::Domain;
use worker::{Date, Env, Method, Request, Response, Result, d1::D1Type};

use crate::{
    access::{self, Access, Denial, Scope},
    account::{
        abuse::{Kind, Reservation},
        invalid_parameter,
    },
    http,
    origin::variable,
    project::proxy,
    session::SessionUser,
};

const PROJECT_SCOPES: &str = include_str!(concat!(env!("OUT_DIR"), "/console-project-scopes.json"));
const ORGANIZATION_SCOPES: &str = include_str!(concat!(env!("OUT_DIR"), "/console-organization-scopes.json"));
const OAUTH_PROVIDERS: &str = include_str!(concat!(env!("OUT_DIR"), "/console-oauth2-providers.json"));
const VERSIONS: &str = include_str!(concat!(env!("OUT_DIR"), "/console-sdk-versions.json"));

pub(crate) enum Route {
    Variables,
    Resources,
    Catalogue { field: &'static str, data: &'static str },
    Versions,
    Redirect(redirects::Route),
}

impl Route {
    pub fn lookup(method: &Method, path: &str) -> Option<Self> {
        if *method != Method::Get {
            return None;
        }
        match path {
            "/v1/console/variables" => Some(Self::Variables),
            "/v1/console/resources" => Some(Self::Resources),
            "/v1/console/scopes/project" => Some(Self::Catalogue { field: "scopes", data: PROJECT_SCOPES }),
            "/v1/console/scopes/organization" => Some(Self::Catalogue { field: "scopes", data: ORGANIZATION_SCOPES }),
            "/v1/console/oauth2-providers" => Some(Self::Catalogue { field: "oAuth2Providers", data: OAUTH_PROVIDERS }),
            "/versions" => Some(Self::Versions),
            _ => redirects::Route::lookup(path).map(Self::Redirect),
        }
    }

    pub async fn respond(self, request: &Request, env: &Env) -> Result<Response> {
        match self {
            Self::Redirect(route) => route.respond(request, env),
            Self::Versions => {
                let mut data: Map<String, Value> = serde_json::from_str(VERSIONS)?;
                data.insert("server".to_owned(), http::API_VERSION.into());
                http::json_response(&data)
            }
            Self::Catalogue { field, data } => {
                if let Access::Denied(denial) = access::require(request, env, Scope::Public).await? {
                    return denial.response();
                }
                let Some(total) = include_total(request)? else {
                    return invalid_parameter("total", "Value must be a valid boolean");
                };
                let entries: Vec<Value> = serde_json::from_str(data)?;
                let count = if total { entries.len() } else { 0 };
                http::json_response(&json!({"total":count,(field):entries}))
            }
            route => {
                if access::request_project(request)? != "console" {
                    return http::error(401, "general_access_forbidden", "Access to this API is forbidden.");
                }
                let user = match access::require_project(request, env, Scope::Account, "console").await? {
                    Access::Granted { session: Some(user), .. } => user,
                    Access::Denied(Denial::Scope { role, .. }) => {
                        return Denial::Scope { role, names: &["projects.read"] }.response();
                    }
                    Access::Denied(denial) => return denial.response(),
                    Access::Granted { .. } => return Denial::Unauthorized.response(),
                };
                if matches!(route, Self::Variables) { variables(env) } else { resource(request, env, &user).await }
            }
        }
    }
}

fn include_total(request: &Request) -> Result<Option<bool>> {
    let url = request.url()?;
    Ok(match url.query_pairs().filter(|(name, _)| name == "total").last().map(|(_, value)| value).as_deref() {
        None | Some("true" | "1") => Some(true),
        Some("false" | "0") => Some(false),
        _ => None,
    })
}

fn variables(env: &Env) -> Result<Response> {
    let value = |name| variable(env, name).unwrap_or_default();
    let first = |name| value(name).split(',').next().unwrap_or_default().to_owned();
    let numeric = |name, default| variable(env, name).and_then(|value| value.parse::<u64>().ok()).unwrap_or(default);
    let a = first("_APP_DOMAIN_TARGET_A");
    let aaaa = value("_APP_DOMAIN_TARGET_AAAA");
    let cname = value("_APP_DOMAIN_TARGET_CNAME");
    let caa = value("_APP_DOMAIN_TARGET_CAA");
    let domain_enabled = a.parse::<std::net::Ipv4Addr>().is_ok()
        || aaaa.parse::<std::net::Ipv6Addr>().is_ok()
        || Domain::new(&cname).is_ok_and(|name| name.is_known() && !name.is_test());
    let mut response = http::json_response(&json!({
        "_APP_DOMAIN_TARGET_CNAME":cname,
        "_APP_DOMAIN_TARGET_AAAA":aaaa,
        "_APP_DOMAIN_TARGET_A":a,
        "_APP_DOMAIN_TARGET_CAA":if caa.is_empty(){String::new()}else{format!("0 issue \"{caa}\"")},
        "_APP_STORAGE_LIMIT":numeric("_APP_STORAGE_LIMIT",0),
        "_APP_COMPUTE_BUILD_TIMEOUT":numeric("_APP_COMPUTE_BUILD_TIMEOUT",0),
        "_APP_COMPUTE_SIZE_LIMIT":numeric("_APP_COMPUTE_SIZE_LIMIT",30_000_000),
        "_APP_USAGE_STATS":variable(env,"_APP_USAGE_STATS").unwrap_or_else(|| "enabled".to_owned()),
        "_APP_VCS_ENABLED":false,
        "_APP_VCS_PROVIDERS":[],
        "_APP_VCS_PROVIDERS_WITH_REPOSITORY_CREATION":[],
        "_APP_VCS_PROVIDERS_WITH_PUBLIC_REPOSITORIES":[],
        "_APP_DOMAIN_ENABLED":domain_enabled,
        "_APP_REVIEWS_ENABLED":false,
        "_APP_DOMAIN_SITES":first("_APP_DOMAIN_SITES"),
        "_APP_DOMAIN_FUNCTIONS":first("_APP_DOMAIN_FUNCTIONS"),
        "_APP_OPTIONS_FORCE_HTTPS":value("_APP_OPTIONS_FORCE_HTTPS"),
        "_APP_DOMAINS_NAMESERVERS":value("_APP_DOMAINS_NAMESERVERS"),
        "_APP_DB_ADAPTER":"d1",
        "supportForAttributes":true,
        "supportForRelationships":false,
        "supportForOperators":true,
        "supportForSpatials":false,
        "supportForAggregations":false,
        "supportForJoins":false,
        "supportForSpatialIndexNull":false,
        "supportForFulltextWildcard":false,
        "supportForMultipleFulltextIndexes":false,
        "supportForTrigramIndex":false,
        "supportForAttributeResizing":false,
        "supportForSchemas":true,
        "maxIndexLength":768,
        "supportForIntegerIds":true,
    }))?;
    response.headers_mut().set("Cache-Control", "private, no-store")?;
    Ok(response)
}

async fn resource(request: &Request, env: &Env, user: &SessionUser) -> Result<Response> {
    let db = env.d1("PLATFORM")?;
    let now = Date::now().as_millis();
    let limit =
        match Reservation::acquire(env, &db, "console", "", Kind::ConsoleResource(&user.user_id), false, now as i64)
            .await?
        {
            Ok(limit) => limit,
            Err(response) => return Ok(response),
        };
    let url = request.url()?;
    let param =
        |name| url.query_pairs().filter(|(key, _)| key == name).last().map(|(_, value)| value).unwrap_or_default();
    if param("type") != "rules" {
        return invalid_parameter("type", "Value must be one of (rules)");
    }
    let value = param("value");
    let domain = value.to_ascii_lowercase();
    if !proxy::valid_domain(&domain) || proxy::disposition(env, &domain, &url).is_none() {
        return http::error(
            400,
            "general_argument_invalid",
            "This domain name is not allowed. Please use a different domain.",
        );
    }
    let taken = db
        .prepare("SELECT EXISTS(SELECT 1 FROM platform_proxy_rules WHERE domain=?1) AS taken")
        .bind_refs([&D1Type::Text(&domain)])?
        .first::<u8>(Some("taken"))
        .await?
        .unwrap_or(0)
        > 0;
    let mut response = if taken {
        http::error(
            409,
            "resource_already_exists",
            "Resource with the requested ID already exists. Please choose a different ID and try again.",
        )?
    } else {
        Response::empty()?.with_status(204)
    };
    limit.headers(&mut response)?;
    Ok(response)
}
