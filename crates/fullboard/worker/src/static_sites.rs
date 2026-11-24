mod delivery;
mod preview;

use percent_encoding::percent_decode_str;
use serde::Deserialize;
use worker::{
    Date, Env, Method, Request, Response, Result, Url,
    d1::{D1Database, D1Type},
};

use crate::{
    compute_catalog::Kind,
    compute_runtime::{self, DomainDeployment},
    http,
    project::site_logs,
    site_paths,
};

const NOT_FOUND: &str = include_str!("../../../../app/views/general/404.phtml");
const ALLOW: &str = "GET, HEAD, OPTIONS";

#[derive(Deserialize)]
struct Asset {
    path: String,
    directory: u8,
    sha256: String,
    size: u64,
    modified_at: i64,
    content_type: String,
}

pub(crate) async fn respond(request: &Request, env: &Env, db: &D1Database, url: &Url, host: &str) -> Result<Response> {
    if let Some(response) = compute_runtime::force_https(request, env, url)? {
        return Ok(response);
    }
    let Some(site) = compute_runtime::resolve_domain(db, host, Kind::Site).await? else {
        return compute_runtime::deployment_missing();
    };
    let private = site.trigger != "manual";
    if private {
        if request.method() == Method::Get && url.path() == "/_appwrite/authorize" {
            return preview::exchange(env, db, url, &site.project_id).await;
        }
        if !preview::authorized(request, env, db, &site.project_id).await? {
            return preview::redirect_to_console(env, url, &site.project_id);
        }
    }
    let mut response = serve(request, env, db, url, &site, private).await?;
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
    branded: bool,
) -> Result<Response> {
    if site.enabled == 0 {
        return http::error(404, "site_not_found", "Site with the requested ID could not be found.");
    }
    if let Some(response) = compute_runtime::unavailable_status(&site.status)? {
        return Ok(response);
    }
    let began_at = Date::now().as_millis();
    let mut response = if site.adapter == "static" {
        let Some(asset_set) = site.asset_set.as_deref() else {
            return http::error(503, "general_service_unavailable", "The static deployment is awaiting its assets.");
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
        Lookup::File(Some(asset)) => {
            let namespace = site.object_namespace.as_deref().filter(|value| !value.is_empty()).unwrap_or(asset_set);
            delivery::send(request, env, &asset, site, namespace, branded).await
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
    File(Option<Asset>),
}

impl Mount<'_> {
    async fn lookup(&self, path: &str, url: &Url) -> Result<Lookup> {
        let fallback = fallback_path(&self.site.fallback_file).filter(|path| !site_paths::withheld(path));
        let fallback = fallback.as_deref();
        let index = if path.is_empty() { "index.html".to_owned() } else { format!("{path}/index.html") };
        let clean = format!("{path}.html");
        let paths = [path, index.as_str(), clean.as_str(), fallback.unwrap_or_default()];
        let candidates = self
            .db
            .prepare(
                "SELECT path,directory,sha256,size,modified_at,content_type FROM platform_site_assets
             WHERE project_id=?1 AND deployment_id=?2 AND asset_set=?3 AND path IN (?4,?5,?6,?7)",
            )
            .bind_refs(
                [self.site.project_id.as_str(), &self.site.deployment_id, self.asset_set]
                    .into_iter()
                    .chain(paths)
                    .map(D1Type::Text)
                    .collect::<Vec<_>>()
                    .iter(),
            )?
            .all()
            .await?
            .results::<Asset>()?;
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
        Ok(Lookup::File(
            chosen
                .and_then(|index| candidates.into_iter().nth(index))
                .filter(|asset| site_paths::valid_path(&asset.path) && !site_paths::withheld(&asset.path)),
        ))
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
