mod alerts;
mod redirects;
mod templates;

use serde::Deserialize;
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
};

const PROJECT_SCOPES: &str = include_str!(concat!(env!("OUT_DIR"), "/console-project-scopes.json"));
const ORGANIZATION_SCOPES: &str = include_str!(concat!(env!("OUT_DIR"), "/console-organization-scopes.json"));
const OAUTH_PROVIDERS: &str = include_str!(concat!(env!("OUT_DIR"), "/console-oauth2-providers.json"));
const VERSIONS: &str = include_str!(concat!(env!("OUT_DIR"), "/console-sdk-versions.json"));

pub(crate) enum Route {
    Variables,
    Resources,
    Catalogue { field: &'static str, data: &'static str },
    EmailTemplate(String),
    Alerts(alerts::Route),
    Versions,
    Redirect(redirects::Route),
}

impl Route {
    pub fn lookup(method: &Method, path: &str) -> Option<Self> {
        if let Some(route) = alerts::Route::lookup(method, path) {
            return Some(Self::Alerts(route));
        }
        if *method != Method::Get {
            return None;
        }
        if let Some(template) = templates::lookup(path) {
            return Some(Self::EmailTemplate(template));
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

    pub async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        match self {
            Self::Redirect(route) => route.respond(request, env).await,
            Self::Alerts(route) => route.respond(request, env).await,
            Self::EmailTemplate(template) => templates::respond(request, env, &template).await,
            Self::Versions => {
                let mut data: Map<String, Value> = serde_json::from_str(VERSIONS)?;
                data.insert("server".to_owned(), http::API_VERSION.into());
                web_headers(http::json_response(&data)?, request)
            }
            Self::Catalogue { field, data } => {
                if let Access::Denied(denial) = require_console(request, env, Scope::Public).await? {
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
                let user = match require_console(request, env, Scope::Account).await? {
                    Access::Granted { session: Some(user), .. } => user,
                    Access::Granted { .. } => return Denial::Unauthorized.response(),
                    Access::Denied(Denial::Scope { .. } | Denial::ScopeActor { .. }) => {
                        // The reference console routes are declared with
                        // `projects.read`: a console project key that holds it
                        // is the server-side path, while a browser keeps using
                        // the console session above. Every other denial (blocked
                        // user, disabled API, tenant mismatch) stays as is.
                        match require_console(request, env, Scope::ProjectsRead).await? {
                            Access::Granted { key_digest: Some(key), .. } => {
                                if matches!(route, Self::Variables) {
                                    return variables(env);
                                }
                                return resource(request, env, &key).await;
                            }
                            Access::Denied(denial) => return denial.response(),
                            Access::Granted { .. } => return Denial::Unauthorized.response(),
                        }
                    }
                    Access::Denied(denial) => return denial.response(),
                };
                if matches!(route, Self::Variables) {
                    variables(env)
                } else {
                    resource(request, env, &user.user_id).await
                }
            }
        }
    }
}

/// The console project's own support routes (variables, resource availability,
/// the alert links and the public catalogues) always act on `console`. A
/// request in admin mode that still names the console project is not managing
/// another project: the reference resolves it with the console session and the
/// caller's own scopes, never through an organization grant. The shared admin
/// path only knows how to authorize a *managed* project, and its grant
/// predicate excludes the console project, so this one case is resolved here.
fn admin_on_console(request: &Request) -> Result<bool> {
    Ok(access::request_project(request)? == "console" && access::admin_mode(request, "console")?)
}

/// The console project switches a console request must have enabled, in the
/// order the reference checks them: the `console` service and then REST.
async fn console_gates(env: &Env, scope: Scope) -> Result<Option<Denial>> {
    #[derive(Deserialize)]
    struct Settings {
        rest_enabled: u8,
        account_enabled: u8,
        services: String,
    }

    let db = env.d1("PLATFORM")?;
    let Some(settings) = db
        .prepare("SELECT rest_enabled, account_enabled, services FROM platform_projects WHERE id='console'")
        .first::<Settings>(None)
        .await?
    else {
        return Ok(Some(Denial::ProjectNotFound));
    };
    if matches!(scope, Scope::Account | Scope::AccountMfa) && settings.account_enabled == 0 {
        return Ok(Some(Denial::ServiceDisabled));
    }
    let services: Value = serde_json::from_str(&settings.services)?;
    if services["console"] == false {
        return Ok(Some(Denial::ServiceDisabled));
    }
    Ok((settings.rest_enabled == 0).then_some(Denial::ApiDisabled))
}

/// Authorizes a console route. Outside admin mode this is the shared check; in
/// admin mode on the console project it is the ordinary console session, so the
/// Console's own support routes keep working when a client sets `mode=admin`.
async fn require_console(request: &Request, env: &Env, scope: Scope) -> Result<Access> {
    if !admin_on_console(request)? {
        // The public console routes (email templates, scope and provider
        // catalogues, alert links) sit in the reference `api` group with the
        // `public` scope, not in the `console` group whose init refuses another
        // project (Modules/Console/Http/Init/API.php). They act on whichever
        // project the request names, where a guest holds `public`
        // (Templates/Email/Get.php, Scopes/*/XList.php).
        if matches!(scope, Scope::Public) && access::request_project(request)? != "console" {
            return access::require(request, env, scope).await;
        }
        return access::require_project(request, env, scope, "console").await;
    }
    if let Some(denial) = console_gates(env, scope).await? {
        return Ok(Access::Denied(denial));
    }
    let db = env.d1("PLATFORM")?;
    match crate::project::console_session(request, &db).await? {
        Ok(user) => Ok(Access::Granted { project: "console".to_owned(), session: Some(user), key_digest: None }),
        Err(Denial::Unauthorized) if matches!(scope, Scope::Public) => {
            Ok(Access::Granted { project: "console".to_owned(), session: None, key_digest: None })
        }
        // An authenticated console route names `projects.read`; without a
        // session the caller is a guest, exactly as in the default path.
        Err(Denial::Unauthorized) => Ok(Access::Denied(Denial::Scope { names: scope.names(), role: "guests" })),
        Err(denial) => Ok(Access::Denied(denial)),
    }
}

/// The headers the reference Console web group adds to every page it serves.
pub(crate) fn web_headers(mut response: Response, request: &Request) -> Result<Response> {
    let url = request.url()?;
    let mut uri = url.path().to_owned();
    if let Some(query) = url.query() {
        uri.push('?');
        uri.push_str(query);
    }
    let headers = response.headers_mut();
    headers.set("X-Frame-Options", "SAMEORIGIN")?;
    headers.set("X-XSS-Protection", &format!("1; mode=block; report=/v1/xss?url={}", php_urlencode(&uri)))?;
    headers.set("X-UA-Compatible", "IE=Edge")?;
    Ok(response)
}

/// PHP `urlencode`, which the reference uses when it builds the XSS report URL.
pub(crate) fn php_urlencode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.') {
            encoded.push(char::from(byte));
        } else if byte == b' ' {
            encoded.push('+');
        } else {
            encoded.push('%');
            encoded.push_str(&format!("{byte:02X}"));
        }
    }
    encoded
}

/// PHP `http_build_query` over the parsed query string, which the reference applies
/// to every redirect. The console keeps the parameters it is given, re-encoded.
pub(crate) fn php_query(query: Option<&str>) -> Vec<(String, String)> {
    enum Slot {
        Scalar(String),
        Array(Vec<(String, String)>),
    }

    let Some(query) = query.filter(|query| !query.is_empty()) else { return Vec::new() };
    let Ok(url) = worker::Url::parse(&format!("http://query.invalid/?{query}")) else { return Vec::new() };
    let mut order: Vec<String> = Vec::new();
    let mut slots: Vec<(String, Slot)> = Vec::new();
    for (raw_key, raw_value) in url.query_pairs() {
        let key = raw_key.into_owned();
        let value = raw_value.into_owned();
        if let Some((base, index)) =
            key.split_once('[').and_then(|(base, tail)| tail.strip_suffix(']').map(|index| (php_name(base), index)))
        {
            let position = slots.iter().position(|(name, _)| *name == base).unwrap_or_else(|| {
                order.push(base.clone());
                slots.push((base.clone(), Slot::Array(Vec::new())));
                slots.len() - 1
            });
            if !matches!(slots[position].1, Slot::Array(..)) {
                slots[position].1 = Slot::Array(Vec::new());
            }
            let Slot::Array(entries) = &mut slots[position].1 else { continue };
            let index = if index.is_empty() {
                entries
                    .iter()
                    .filter_map(|(key, _)| key.parse::<usize>().ok())
                    .max()
                    .map_or(0, |index| index + 1)
                    .to_string()
            } else {
                php_name(index)
            };
            entries.push((index, value));
            continue;
        }
        let key = php_name(&key);
        if let Some((_, slot)) = slots.iter_mut().find(|(name, _)| *name == key) {
            *slot = Slot::Scalar(value);
        } else {
            order.push(key.clone());
            slots.push((key, Slot::Scalar(value)));
        }
    }
    let mut result = Vec::new();
    for name in order {
        let Some((_, slot)) = slots.iter().find(|(candidate, _)| *candidate == name) else { continue };
        match slot {
            Slot::Scalar(value) => result.push((name, value.clone())),
            Slot::Array(entries) => {
                for (index, value) in entries {
                    result.push((format!("{name}[{index}]"), value.clone()));
                }
            }
        }
    }
    result
}

fn php_name(value: &str) -> String {
    value.replace(['.', ' '], "_")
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
        "_APP_REVIEWS_ENABLED":value("_APP_REVIEWS_SECRET") != "",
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

#[cfg(test)]
mod tests {
    use super::{php_query, php_urlencode};

    #[test]
    fn builds_the_reference_query_string() {
        assert_eq!(
            php_query(Some("redirect=%2Fconsole&space=a+b")),
            vec![("redirect".to_owned(), "/console".to_owned()), ("space".to_owned(), "a b".to_owned())]
        );
        assert_eq!(php_query(Some("a=1&a=2")), vec![("a".to_owned(), "2".to_owned())]);
        assert_eq!(
            php_query(Some("a[]=1&a[]=2&b=3")),
            vec![
                ("a[0]".to_owned(), "1".to_owned()),
                ("a[1]".to_owned(), "2".to_owned()),
                ("b".to_owned(), "3".to_owned()),
            ]
        );
        assert_eq!(php_query(Some("a.b=1")), vec![("a_b".to_owned(), "1".to_owned())]);
        assert_eq!(
            php_query(Some("a[3]=1&a[]=2&a[foo]=3&a[]=4")),
            vec![
                ("a[3]".to_owned(), "1".to_owned()),
                ("a[4]".to_owned(), "2".to_owned()),
                ("a[foo]".to_owned(), "3".to_owned()),
                ("a[5]".to_owned(), "4".to_owned()),
            ]
        );
        assert_eq!(php_query(None), Vec::<(String, String)>::new());
    }

    #[test]
    fn encodes_the_xss_report_url_like_php() {
        assert_eq!(php_urlencode("/login?a=b c"), "%2Flogin%3Fa%3Db+c");
        assert_eq!(php_urlencode("a~b"), "a%7Eb");
    }
}

async fn resource(request: &Request, env: &Env, actor: &str) -> Result<Response> {
    let db = env.d1("PLATFORM")?;
    let now = Date::now().as_millis();
    let limit =
        match Reservation::acquire(env, &db, "console", "", Kind::ConsoleResource(actor), false, now as i64).await? {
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
    if value.chars().count() > 256 {
        return invalid_parameter("value", "Value must be a valid string and no longer than 256 chars");
    }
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
