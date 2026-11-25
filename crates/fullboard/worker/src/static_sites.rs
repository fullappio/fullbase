mod delivery;
mod preview;
mod screenshots;

use percent_encoding::percent_decode_str;
use serde::Deserialize;
use serde_json::Value;
use worker::{
    Date, Env, Method, Request, Response, Result, Url,
    d1::{D1Database, D1Type},
    js_sys::Reflect,
    wasm_bindgen::JsValue,
};

use crate::{
    compute_catalog::Kind,
    compute_runtime::{self, DomainDeployment},
    cors::Cors,
    jwt::Keys,
    origin::{self, Origin},
    project::site_logs,
    site_paths,
};

const NOT_FOUND: &str = include_str!("../../../../app/views/general/404.phtml");
const ALLOW: &str = "GET, HEAD, OPTIONS";

#[derive(Clone, Deserialize)]
struct Asset {
    path: String,
    directory: u8,
    sha256: String,
    size: u64,
    modified_at: i64,
    content_type: String,
}

/// One published document plus the precompressed variants the build shipped
/// next to it (`<path>.br`, `<path>.gz`). A variant is served byte-for-byte, so
/// its `Content-Type` comes from the identity asset and its validators are its
/// own.
struct Served {
    asset: Asset,
    br: Option<Asset>,
    gzip: Option<Asset>,
}

impl Served {
    fn representation(&self, encoding: Option<&str>) -> &Asset {
        match encoding {
            Some("br") => self.br.as_ref().unwrap_or(&self.asset),
            Some("gzip") => self.gzip.as_ref().unwrap_or(&self.asset),
            _ => &self.asset,
        }
    }

    fn vary(&self) -> bool {
        self.br.is_some() || self.gzip.is_some()
    }
}

#[derive(Deserialize)]
struct SiteConfig {
    id: String,
    name: String,
    source_sequence: String,
    blocks: String,
    platform_hosts: String,
}

impl SiteConfig {
    fn empty(project: &str) -> Self {
        Self {
            id: project.to_owned(),
            name: project.to_owned(),
            source_sequence: String::new(),
            blocks: "[]".to_owned(),
            platform_hosts: "[]".to_owned(),
        }
    }
}

#[derive(Deserialize)]
struct RuleOwner {
    project_id: String,
    resource_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InternalKeyClaims {
    purpose: String,
    project_id: String,
    #[serde(default)]
    project_sequence: Option<Value>,
    #[serde(default)]
    hostname: String,
    #[serde(default)]
    deployment_id: String,
    #[serde(default)]
    preview_auth_disabled: bool,
    #[serde(default)]
    banner_disabled: bool,
    #[serde(default)]
    deployment_status_ignored: bool,
    #[serde(default)]
    hostname_override: bool,
    #[serde(default)]
    project_check_disabled: bool,
    iat: u64,
    exp: u64,
    #[serde(default)]
    nbf: Option<u64>,
}

struct InternalKey {
    preview_auth_disabled: bool,
    banner_disabled: bool,
    deployment_status_ignored: bool,
}

pub(crate) async fn respond(request: &Request, env: &Env, db: &D1Database, url: &Url, host: &str) -> Result<Response> {
    let resolved = compute_runtime::resolve_domain(db, host, Kind::Site).await?;
    if let Some(mut response) = compute_runtime::force_https(request, env, url)? {
        match &resolved {
            Some(site) => {
                let config = site_config(db, &site.project_id).await?;
                site_headers(request, env, host, &config, &mut response)?;
            }
            None => Cors::site(None).apply(&mut response, request, false)?,
        }
        return Ok(response);
    }
    let Some(site) = resolved else {
        let owner = rule_owner(db, host).await?;
        let config = match owner.as_ref() {
            Some(owner) => site_config(db, &owner.project_id).await?,
            None => SiteConfig::empty(host),
        };
        let resource = owner.as_ref().and_then(|owner| owner.resource_id.as_deref());
        let mut response = error_page(
            request,
            env,
            &config,
            404,
            "deployment_not_found",
            "Deployment with the requested ID could not be found.",
            resource,
            None,
        )?;
        site_headers(request, env, host, &config, &mut response)?;
        return Ok(response);
    };

    let config = site_config(db, &site.project_id).await?;
    let key = internal_key(request, env, &site, &config, host);
    let private = site.trigger != "manual";
    let authorize = private && request.method() == Method::Get && url.path() == "/_appwrite/authorize";
    let mut response = if authorize {
        preview::exchange(env, db, url, &site.project_id).await?
    } else if private && !key.as_ref().is_some_and(|key| key.preview_auth_disabled) {
        if preview::authorized(request, env, db, &site.project_id).await? {
            let branded = !key.as_ref().is_some_and(|key| key.banner_disabled);
            let ignore_status = key.as_ref().is_some_and(|key| key.deployment_status_ignored);
            serve(request, env, db, url, &site, &config, host, branded, ignore_status).await?
        } else {
            preview::redirect_to_console(env, url, &site.project_id)?
        }
    } else {
        let branded = private && !key.as_ref().is_some_and(|key| key.banner_disabled);
        let ignore_status = key.as_ref().is_some_and(|key| key.deployment_status_ignored);
        serve(request, env, db, url, &site, &config, host, branded, ignore_status).await?
    };
    site_headers(request, env, host, &config, &mut response)?;
    if private {
        preview::private_cache_headers(&mut response)?;
    }
    Ok(response)
}

async fn serve(
    request: &Request,
    env: &Env,
    db: &D1Database,
    url: &Url,
    site: &DomainDeployment,
    config: &SiteConfig,
    host: &str,
    branded: bool,
    ignore_status: bool,
) -> Result<Response> {
    if site.enabled == 0 {
        return error_page(
            request,
            env,
            config,
            404,
            "site_not_found",
            "Site with the requested ID could not be found.",
            Some(&site.resource_id),
            Some(&site.deployment_id),
        );
    }
    if resource_blocked(config, &site.resource_id) {
        return error_page(
            request,
            env,
            config,
            403,
            "general_resource_blocked",
            "Access to this resource is blocked.",
            Some(&site.resource_id),
            Some(&site.deployment_id),
        );
    }
    if !ignore_status && let Some((kind, message)) = deployment_error(&site.status) {
        return error_page(
            request,
            env,
            config,
            400,
            kind,
            message,
            Some(&site.resource_id),
            Some(&site.deployment_id),
        );
    }
    let began_at = Date::now().as_millis();
    let mut response = if screenshots::matches(url.path()) {
        screenshots::respond(request, env, db, url, site, host).await?
    } else if site.adapter == "static" {
        let Some(asset_set) = site.asset_set.as_deref() else {
            return error_page(
                request,
                env,
                config,
                503,
                "general_service_unavailable",
                "The static deployment is awaiting its assets.",
                Some(&site.resource_id),
                Some(&site.deployment_id),
            );
        };
        read_asset(request, env, db, url, site, asset_set, branded).await?
    } else {
        site.execution(Kind::Site).fetch(request, env, db).await?
    };
    let target = site_logs::Target {
        project: &site.project_id,
        site: &site.resource_id,
        site_sequence: &site.resource_sequence,
        deployment: &site.deployment_id,
    };
    if let Err(error) = target.append(db, request, url, &mut response, began_at).await {
        worker::console_error!("Unable to store the static site's request log: {error}");
    }
    Ok(response)
}

async fn read_asset(
    request: &Request,
    env: &Env,
    db: &D1Database,
    url: &Url,
    site: &DomainDeployment,
    asset_set: &str,
    branded: bool,
) -> Result<Response> {
    let method = request.method();
    if !matches!(method, Method::Get | Method::Head | Method::Options) {
        let mut response = Response::empty()?.with_status(405);
        response.headers_mut().set("Allow", ALLOW)?;
        cache_headers(&mut response)?;
        return Ok(response);
    }
    if method == Method::Options {
        let mut response = Response::empty()?.with_status(204);
        response.headers_mut().set("Allow", ALLOW)?;
        response.headers_mut().set("Accept-Ranges", "bytes")?;
        cache_headers(&mut response)?;
        return Ok(response);
    }
    let Some(path) = request_path(url.path()) else {
        return not_found(method);
    };
    if !path.is_empty() && (!site_paths::valid_path(&path) || site_paths::withheld(&path)) {
        return not_found(method);
    }
    let mount = Mount { db, site, asset_set };
    match mount.lookup(&path, url).await? {
        Lookup::Directory(location) => redirect(&location, 308),
        Lookup::File(Some(served)) => {
            let namespace = site.object_namespace.as_deref().filter(|value| !value.is_empty()).unwrap_or(asset_set);
            let banner = branded && served.asset.content_type.starts_with("text/html");
            if branded {
                worker::console_log!(
                    "static preview {} branded={branded} type={} banner={banner}",
                    served.asset.path,
                    served.asset.content_type
                );
            }
            // The preview banner is appended as plain bytes, so a branded HTML
            // response always uses the identity representation.
            let encoding = if banner { None } else { preferred_encoding(request, &served) };
            delivery::send(request, env, &served, encoding, site, namespace, branded).await
        }
        Lookup::File(None) => not_found(method),
    }
}

struct Mount<'a> {
    db: &'a D1Database,
    site: &'a DomainDeployment,
    asset_set: &'a str,
}

enum Lookup {
    Directory(String),
    File(Option<Served>),
}

impl Mount<'_> {
    async fn lookup(&self, path: &str, url: &Url) -> Result<Lookup> {
        let fallback = fallback_path(&self.site.fallback_file).filter(|path| !site_paths::withheld(path));
        let fallback = fallback.as_deref();
        let index = if path.is_empty() { "index.html".to_owned() } else { format!("{path}/index.html") };
        let clean = format!("{path}.html");
        // Every candidate also asks for its precompressed siblings so a request
        // can settle on the representation its `Accept-Encoding` allows.
        let mut names = [path, index.as_str(), clean.as_str(), fallback.unwrap_or_default()]
            .into_iter()
            .filter(|name| !name.is_empty())
            .flat_map(|name| [name.to_owned(), format!("{name}.br"), format!("{name}.gz")])
            .collect::<Vec<_>>();
        names.sort();
        names.dedup();
        let placeholders = (4..4 + names.len()).map(|index| format!("?{index}")).collect::<Vec<_>>().join(",");
        let query = format!(
            "SELECT path,directory,sha256,size,modified_at,content_type FROM platform_site_assets
             WHERE project_id=?1 AND deployment_id=?2 AND asset_set=?3 AND path IN ({placeholders})"
        );
        let binds = [self.site.project_id.as_str(), self.site.deployment_id.as_str(), self.asset_set]
            .into_iter()
            .chain(names.iter().map(String::as_str))
            .map(D1Type::Text)
            .collect::<Vec<_>>();
        let candidates = self.db.prepare(&query).bind_refs(binds.iter())?.all().await?.results::<Asset>()?;
        let file = |name: &str| candidates.iter().position(|asset| asset.path == name && asset.directory == 0);
        let indexed = candidates.iter().any(|asset| asset.path == index && asset.directory == 0);
        let folder =
            path.is_empty() || indexed || candidates.iter().any(|asset| asset.path == path && asset.directory != 0);
        if folder && !url.path().ends_with('/') {
            // Generate a root-relative, single-authority redirect even for requests with repeated slashes.
            let trailing = format!("/{}/", url.path().trim_matches('/'));
            let location = url.query().map_or_else(|| trailing.clone(), |query| format!("{trailing}?{query}"));
            return Ok(Lookup::Directory(location));
        }
        let chosen = if folder {
            file(&index)
        } else if url.path().ends_with('/') {
            None
        } else {
            file(path).or_else(|| file(&clean))
        };
        let chosen = chosen.or_else(|| fallback.and_then(file));
        let Some(asset) = chosen
            .and_then(|index| candidates.get(index))
            .filter(|asset| site_paths::valid_path(&asset.path) && !site_paths::withheld(&asset.path))
        else {
            return Ok(Lookup::File(None));
        };
        let variant = |suffix: &str| {
            let path = format!("{}.{suffix}", asset.path);
            candidates
                .iter()
                .find(|candidate| {
                    candidate.path == path
                        && candidate.directory == 0
                        && site_paths::valid_path(&candidate.path)
                        && !site_paths::withheld(&candidate.path)
                })
                .cloned()
        };
        Ok(Lookup::File(Some(Served { asset: asset.clone(), br: variant("br"), gzip: variant("gz") })))
    }
}

fn request_path(raw: &str) -> Option<String> {
    let mut parts = Vec::new();
    for part in raw.split('/').filter(|part| !part.is_empty()) {
        let part = percent_decode_str(part).decode_utf8().ok()?;
        if !site_paths::valid_component(&part) {
            return None;
        }
        parts.push(part);
    }
    Some(parts.join("/"))
}

/// Choose the precompressed representation the client accepts. Brotli wins
/// over gzip when both are allowed; an absent or `identity`-only header keeps
/// the stored document.
fn preferred_encoding(request: &Request, served: &Served) -> Option<&'static str> {
    if !served.vary() {
        return None;
    }
    // Cloudflare overwrites the request's `Accept-Encoding` with `br, gzip` and
    // keeps the client's value in `cf.clientAcceptEncoding`, so negotiate with
    // that; otherwise an identity-only client is served a compressed variant.
    let header = client_accept_encoding(request)
        .unwrap_or_else(|| request.headers().get("Accept-Encoding").ok().flatten().unwrap_or_default());
    if served.br.is_some() && accepts_encoding(&header, "br") {
        Some("br")
    } else if served.gzip.is_some() && accepts_encoding(&header, "gzip") {
        Some("gzip")
    } else {
        None
    }
}

fn accepts_encoding(header: &str, coding: &str) -> bool {
    let mut wildcard = None;
    for entry in header.split(',') {
        let mut parameters = entry.split(';');
        let name = parameters.next().unwrap_or_default().trim();
        let quality = parameters
            .filter_map(|parameter| parameter.trim().split_once('='))
            .find(|(name, _)| name.trim().eq_ignore_ascii_case("q"))
            .and_then(|(_, value)| value.trim().parse::<f32>().ok())
            .unwrap_or(1.0);
        if name.eq_ignore_ascii_case(coding) {
            return quality > 0.0;
        }
        if name == "*" {
            wildcard = Some(quality);
        }
    }
    wildcard.is_some_and(|quality| quality > 0.0)
}

/// The client's original `Accept-Encoding`, which Cloudflare preserves in the
/// request's `cf` object after replacing the header with `br, gzip`.
fn client_accept_encoding(request: &Request) -> Option<String> {
    let cf = Reflect::get(request.inner().as_ref(), &JsValue::from_str("cf")).ok()?;
    Reflect::get(&cf, &JsValue::from_str("clientAcceptEncoding"))
        .ok()?
        .as_string()
        .filter(|value| !value.is_empty())
}

/// Resolve a user-configured fallback file the way the reference joins it below
/// the document root: leading and repeated separators are harmless, `..` and
/// separators inside a component are refused instead of escaping the build.
fn fallback_path(value: &str) -> Option<String> {
    let mut parts = Vec::new();
    for part in value.split('/') {
        match part {
            "" | "." => continue,
            ".." => return None,
            _ if site_paths::valid_component(part) => parts.push(part),
            _ => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

async fn site_config(db: &D1Database, project: &str) -> Result<SiteConfig> {
    let config = db
        .prepare(
            "SELECT id,coalesce(nullif(display_name,''),id) AS name,
                    CAST(coalesce(json_extract(project_metadata,'$.sourceSequence'),'') AS TEXT) AS source_sequence,
                    CAST(coalesce(json_extract(project_metadata,'$.blocks'),'[]') AS TEXT) AS blocks,
                    platform_hosts
             FROM platform_projects WHERE id=?1",
        )
        .bind_refs([&D1Type::Text(project)])?
        .first::<SiteConfig>(None)
        .await?;
    Ok(config.unwrap_or_else(|| SiteConfig::empty(project)))
}

async fn rule_owner(db: &D1Database, host: &str) -> Result<Option<RuleOwner>> {
    db.prepare(
        "SELECT project_id,json_extract(document,'$.deploymentResourceId') AS resource_id
         FROM platform_proxy_rules WHERE domain=?1 LIMIT 1",
    )
    .bind_refs([&D1Type::Text(host)])?
    .first(None)
    .await
}

fn resource_blocked(config: &SiteConfig, resource: &str) -> bool {
    serde_json::from_str::<Vec<String>>(&config.blocks)
        .unwrap_or_default()
        .iter()
        .any(|entry| blocks_resource(entry, resource))
}

fn blocks_resource(entry: &str, resource: &str) -> bool {
    let entry = entry.trim();
    matches!(entry, "*" | "all" | "site" | "sites")
        || entry == resource
        || entry == format!("sites:{resource}")
        || entry == format!("site:{resource}")
        || entry == format!("sites/{resource}")
        || entry == format!("site/{resource}")
        || entry == format!("sites.{resource}")
}

fn internal_key(
    request: &Request,
    env: &Env,
    site: &DomainDeployment,
    config: &SiteConfig,
    host: &str,
) -> Option<InternalKey> {
    let raw = request.headers().get("x-appwrite-key").ok().flatten()?;
    let (kind, token) = raw.split_once('_')?;
    if !matches!(kind, "ephemeral" | "dynamic") {
        return None;
    }
    let claims = Keys::accepted(env)
        .verify(token, 16_384)
        .and_then(|payload| serde_json::from_slice::<InternalKeyClaims>(&payload).ok())?;
    let now = Date::now().as_millis() / 1_000;
    if claims.purpose != "key"
        || claims.hostname.is_empty()
        || claims.deployment_id.is_empty()
        || claims.hostname != host
        || claims.deployment_id != site.deployment_id
        || claims.iat > now
        || claims.nbf.is_some_and(|time| time > now)
        || claims.exp <= now
        || claims.exp > claims.iat.saturating_add(86_400)
    {
        return None;
    }
    if !claims.project_check_disabled {
        if claims.project_id != site.project_id {
            return None;
        }
        if let Some(value) = &claims.project_sequence {
            let claimed = sequence_claim(value)?;
            if !config.source_sequence.is_empty() && config.source_sequence != claimed {
                return None;
            }
        }
    }
    Some(InternalKey {
        preview_auth_disabled: claims.preview_auth_disabled,
        banner_disabled: claims.banner_disabled,
        deployment_status_ignored: claims.deployment_status_ignored,
    })
}

/// The rule host a bound internal key may override for a screenshot worker
/// pointed at an internal router. The key must carry `hostnameOverride` and be
/// issued for exactly that host, like the reference's `previewHostname`.
pub(crate) async fn preview_hostname(request: &Request, env: &Env, db: &D1Database) -> Option<String> {
    let query = request.url().ok().and_then(|url| {
        url.query_pairs().filter(|(name, _)| name == "appwrite-hostname").last().map(|(_, value)| value.into_owned())
    });
    let host = query.unwrap_or_else(|| request.headers().get("x-appwrite-hostname").ok().flatten().unwrap_or_default());
    if host.is_empty() {
        return None;
    }
    if origin::variable(env, "_APP_ENV").as_deref() == Some("development") {
        return Some(host);
    }
    let raw = request.headers().get("x-appwrite-key").ok().flatten()?;
    let (kind, token) = raw.split_once('_')?;
    if !matches!(kind, "ephemeral" | "dynamic") {
        return None;
    }
    let claims = Keys::accepted(env)
        .verify(token, 16_384)
        .and_then(|payload| serde_json::from_slice::<InternalKeyClaims>(&payload).ok())?;
    let now = Date::now().as_millis() / 1_000;
    if claims.purpose != "key"
        || !claims.hostname_override
        || claims.hostname != host
        || claims.iat > now
        || claims.nbf.is_some_and(|time| time > now)
        || claims.exp <= now
        || claims.exp > claims.iat.saturating_add(86_400)
    {
        return None;
    }
    if !claims.project_check_disabled {
        let project = crate::access::request_project(request).ok()?;
        if claims.project_id != project {
            return None;
        }
        if let Some(value) = &claims.project_sequence {
            let claimed = sequence_claim(value)?;
            let stored = db
                .prepare(
                    "SELECT CAST(coalesce(json_extract(project_metadata,'$.sourceSequence'),'') AS TEXT)
                            AS source_sequence FROM platform_projects WHERE id=?1",
                )
                .bind_refs([&D1Type::Text(&project)])
                .ok()?
                .first::<String>(Some("source_sequence"))
                .await
                .ok()
                .flatten();
            if stored.is_some_and(|stored| !stored.is_empty() && stored != claimed) {
                return None;
            }
        }
    }
    Some(host)
}

fn sequence_claim(value: &Value) -> Option<String> {
    match value {
        Value::String(sequence) => Some(sequence.clone()),
        Value::Number(sequence) if sequence.is_i64() || sequence.is_u64() => Some(sequence.to_string()),
        _ => None,
    }
}

fn deployment_error(status: &str) -> Option<(&'static str, &'static str)> {
    match status {
        "ready" => None,
        "failed" => Some(("build_failed", "An error occurred during the build process.")),
        "canceled" => Some(("build_canceled", "This build was canceled and won't be deployed.")),
        _ => Some(("build_not_ready", "The page will update after the build completes.")),
    }
}

fn site_headers(request: &Request, env: &Env, host: &str, config: &SiteConfig, response: &mut Response) -> Result<()> {
    let Some(raw) = request.headers().get("Origin")? else {
        return Cors::site(None).apply(response, request, false);
    };
    let origin = Origin::parse(&raw);
    let mut hosts = origin::deployment_hosts(env, &request.url()?);
    hosts.extend(serde_json::from_str::<Vec<String>>(&config.platform_hosts).unwrap_or_default());
    hosts.push(host.to_owned());
    if request.method() == Method::Options
        && let Some(origin_host) = origin.host()
    {
        hosts.push(origin_host.to_owned());
    }
    let reflect = (!origin.is_empty() && origin.can_reflect(&hosts, false)).then(|| origin.header_value());
    Cors::site(reflect).apply(response, request, false)
}

fn error_page(
    request: &Request,
    env: &Env,
    config: &SiteConfig,
    status: u16,
    kind: &str,
    message: &str,
    resource: Option<&str>,
    deployment: Option<&str>,
) -> Result<Response> {
    let (label, message, label_class, simple) = error_copy(kind, status, message);
    let mut buttons = Vec::new();
    if let Some(resource) = resource.filter(|resource| !resource.is_empty()) {
        let console = origin::variable(env, "_APP_CONSOLE_URL").unwrap_or_else(|| origin::default_console_url(env));
        let base = console.trim_end_matches('/');
        let site = format!("{base}/projects/{}/sites/{resource}", config.id);
        let deployments = format!("{site}/deployments");
        let logs = deployment
            .filter(|deployment| !deployment.is_empty())
            .map(|deployment| format!("{deployments}/{deployment}"));
        match kind {
            "deployment_not_found" => buttons.push(("View deployments".to_owned(), deployments, "bordered-button")),
            "build_failed" => {
                if let Some(logs) = logs {
                    buttons.push(("View logs".to_owned(), logs, "bordered-button"));
                }
            }
            "build_not_ready" => {
                buttons.push(("Reload".to_owned(), "/".to_owned(), "bordered-button"));
                if let Some(logs) = logs {
                    buttons.push(("View logs".to_owned(), logs, "button"));
                }
            }
            "build_canceled" => buttons.push(("View deployments".to_owned(), deployments, "bordered-button")),
            _ => (),
        }
    }
    let title = format!("{} - Error", config.name);
    let class = if simple { "large-error" } else { "small-error" };
    let mut body = String::with_capacity(4096);
    body.push_str("<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"UTF-8\">\n");
    body.push_str("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">\n<title>");
    body.push_str(&escape(&title));
    body.push_str(
        "</title>\n<style>\n\
:root{--font-family-sansSerif:-apple-system,BlinkMacSystemFont,\"Segoe UI\",Roboto,Helvetica,Arial,sans-serif;--font-family-monospace:ui-monospace,SFMono-Regular,Menlo,Monaco,Consolas,\"Liberation Mono\",monospace}\n\
*{margin:0;padding:0;box-sizing:border-box}body{background:#FFFFFF;color:#2D2D31;font-family:var(--font-family-sansSerif)}\n\
.main{display:flex;min-height:100vh;width:100vw;align-items:center;justify-content:center}\n\
.content{margin-left:auto;margin-right:auto;max-width:400px;padding:24px}\n\
span{padding:2px 6px;border-radius:6px;background:rgba(0,0,0,.06);color:#56565C;text-align:center;font-size:14px;line-height:140%}\n\
h1{color:#2D2D31;text-align:center;font-size:20px;font-weight:400;line-height:140%;margin:8px 0 20px}\n\
.content.large-error h1{font-size:32px}.center{display:flex;justify-content:center;gap:8px;flex-wrap:wrap}\n\
button{border-radius:8px;font-family:inherit;font-size:14px;font-weight:500;line-height:140%;padding:6px 10px;cursor:pointer;border:1px solid #D8D8DB;background:#FFFFFF;color:#56565C}\n\
.warning{background:rgba(254,124,67,.16);color:#61250A}.error{background:rgba(255,69,58,.16);color:#B31212}\n\
.type{padding:2px 6px;border-radius:6px;border:1px solid #EDEDF0;background:#FAFAFB;color:#56565C;font-family:var(--font-family-monospace);font-size:12px}\n\
a{text-decoration:none}@media (prefers-color-scheme:dark){body{background:#1D1D21;color:#EDEDF0}h1{color:#EDEDF0}button{background:#1D1D21;color:#C3C3C6;border-color:#414146}.type{background:#19191C;color:#C3C3C6;border-color:#414146}}\n\
</style>\n</head>\n<body><div class=\"main\"><div id=\"views-error\" class=\"content ",
    );
    body.push_str(class);
    body.push_str("\"><div class=\"center\"><span class=\"");
    body.push_str(label_class);
    body.push_str("\">");
    body.push_str(&escape(&label));
    body.push_str("</span></div><h1>");
    body.push_str(&escape(&message));
    body.push_str("</h1>");
    if !kind.is_empty() {
        body.push_str("<div class=\"center\"><span class='type'>");
        body.push_str(&escape(kind));
        body.push_str("</span></div>");
    }
    body.push_str("<div class=\"center\" style=\"margin-top: 20px;\">");
    for (text, url, class) in buttons {
        body.push_str("<a href=\"");
        body.push_str(&escape(&url));
        body.push_str("\"><button class=\"");
        body.push_str(class);
        body.push_str("\">");
        body.push_str(&escape(&text));
        body.push_str("</button></a>");
    }
    body.push_str("</div></div></div></body>\n</html>\n");
    let mut response = if request.method() == Method::Head {
        Response::empty()?
    } else {
        Response::from_bytes(body.clone().into_bytes())?
    }
    .with_status(status);
    response.headers_mut().set("Content-Type", "text/html; charset=utf-8")?;
    response.headers_mut().set("Content-Length", &body.len().to_string())?;
    response.headers_mut().set("Cache-Control", "no-cache, no-store, must-revalidate")?;
    response.headers_mut().set("Expires", "0")?;
    response.headers_mut().set("Pragma", "no-cache")?;
    Ok(response)
}

fn error_copy(kind: &str, status: u16, message: &str) -> (String, String, &'static str, bool) {
    match kind {
        "function_execute_permission_missing" => {
            ("Execution not permitted".to_owned(), message.to_owned(), "warning", true)
        }
        "build_not_ready" => (
            "Deployment is still building".to_owned(),
            "The page will update after the build completes.".to_owned(),
            "warning",
            true,
        ),
        "build_failed" => (
            "Deployment build failed".to_owned(),
            "An error occurred during the build process.".to_owned(),
            "error",
            true,
        ),
        "rule_not_found" => {
            ("Nothing is here yet".to_owned(), "This page is empty, but you can make it yours.".to_owned(), "", true)
        }
        "deployment_not_found" => (
            "No active deployments".to_owned(),
            "This page is empty, activate a deployment to make it live.".to_owned(),
            "",
            true,
        ),
        "build_canceled" => (
            "Deployment build canceled".to_owned(),
            "This build was canceled and won't be deployed.".to_owned(),
            "",
            true,
        ),
        "general_route_not_found" => {
            ("Page not found".to_owned(), "The page you're looking for doesn't exist.".to_owned(), "", true)
        }
        _ => (format!("Error {status}"), message.to_owned(), "", false),
    }
}

fn escape(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

fn not_found(method: Method) -> Result<Response> {
    let mut response =
        if method == Method::Head { Response::empty()? } else { Response::from_bytes(NOT_FOUND.as_bytes().to_vec())? }
            .with_status(404);
    response.headers_mut().set("Content-Type", "text/html; charset=utf-8")?;
    response.headers_mut().set("Content-Length", &NOT_FOUND.len().to_string())?;
    cache_headers(&mut response)?;
    Ok(response)
}

fn redirect(location: &str, code: u16) -> Result<Response> {
    let mut response = Response::empty()?.with_status(code);
    response.headers_mut().set("Location", location)?;
    cache_headers(&mut response)?;
    Ok(response)
}

fn cache_headers(response: &mut Response) -> Result<()> {
    response.headers_mut().set("Cache-Control", "public, max-age=0, must-revalidate")?;
    response.headers_mut().set("CDN-Cache-Control", "no-store")?;
    Ok(())
}

/// A published name that carries a content hash cannot change inside a
/// deployment, so its bytes are safe to cache immutably. Everything else keeps
/// the reference's revalidating policy.
fn cache_headers_for(response: &mut Response, path: &str) -> Result<()> {
    if immutable(path) {
        response.headers_mut().set("Cache-Control", "public, max-age=31536000, immutable")?;
        response.headers_mut().set("CDN-Cache-Control", "public, max-age=31536000, immutable")?;
        Ok(())
    } else {
        cache_headers(response)
    }
}

fn immutable(path: &str) -> bool {
    path.split('/').any(|part| part == "immutable" || hash(part)) || path.rsplit('/').next().is_some_and(hash_named)
}

fn hash_named(name: &str) -> bool {
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    stem.split(['.', '-', '_', '~']).any(hash)
}

fn hash(token: &str) -> bool {
    (8..=64).contains(&token.len())
        && token.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        && token.bytes().any(|byte| byte.is_ascii_digit())
        && token.bytes().any(|byte| byte.is_ascii_alphabetic())
}
