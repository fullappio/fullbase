mod delivery;
mod preview;

use percent_encoding::percent_decode_str;
use serde::Deserialize;
use worker::{
    Date, Env, Method, Request, Response, Result, Url,
    d1::{D1Database, D1Type},
};

use crate::{http, origin, project::site_logs, site_paths};

const NOT_FOUND: &str = include_str!("../../../../app/views/general/404.phtml");
const ALLOW: &str = "GET, HEAD, OPTIONS";

#[derive(Deserialize)]
struct Site {
    project_id: String,
    site_id: String,
    site_sequence: String,
    deployment_id: String,
    trigger: String,
    enabled: u8,
    status: String,
    adapter: String,
    fallback_file: String,
    asset_set: Option<String>,
}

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
    if url.scheme() != "https" && origin::variable(env, "_APP_OPTIONS_ROUTER_FORCE_HTTPS").as_deref() == Some("enabled")
    {
        if request.method() != Method::Get {
            return http::error(
                426,
                "general_protocol_unsupported",
                "Method unsupported over HTTP. Please use HTTPS instead.",
            );
        }
        let mut secure = url.clone();
        secure
            .set_scheme("https")
            .map_err(|_| worker::Error::RustError("could not construct HTTPS site URL".into()))?;
        return redirect(secure.as_str(), 302);
    }
    let site = db.prepare(
        "SELECT rule.project_id,r.id AS site_id,r.source_sequence AS site_sequence,d.id AS deployment_id,
                coalesce(json_extract(rule.document,'$.trigger'),'') AS trigger,r.enabled,
                d.status,d.adapter,d.fallback_file,published.asset_set
         FROM platform_proxy_rules rule
         JOIN platform_projects project ON project.id=rule.project_id
         JOIN platform_compute_deployments pinned
           ON pinned.project_id=rule.project_id AND pinned.id=json_extract(rule.document,'$.deploymentId')
             AND pinned.resource_kind='site' AND pinned.resource_id=json_extract(rule.document,'$.deploymentResourceId')
             AND (nullif(json_extract(rule.metadata,'$.deploymentInternalId'),'') IS NULL
                  OR CAST(json_extract(rule.metadata,'$.deploymentInternalId') AS TEXT)=pinned.source_sequence)
         JOIN platform_compute_resources r
           ON (r.project_id,r.kind,r.id,r.source_sequence)
            =(pinned.project_id,pinned.resource_kind,pinned.resource_id,pinned.resource_sequence)
         LEFT JOIN platform_compute_deployments active
           ON (active.project_id,active.resource_kind,active.resource_id,active.resource_sequence,active.id)
            =(r.project_id,r.kind,r.id,r.source_sequence,r.active_deployment_id)
         JOIN platform_compute_deployments d ON d.project_id=rule.project_id AND d.id=CASE
            WHEN json_extract(rule.document,'$.trigger')='manual' AND pinned.status<>'ready'
                 AND active.status='ready' THEN active.id ELSE pinned.id END
         LEFT JOIN platform_site_publications published ON published.project_id=d.project_id AND published.deployment_id=d.id
         WHERE rule.domain=?1 AND json_extract(rule.document,'$.type')='deployment'
           AND json_extract(rule.document,'$.deploymentResourceType')='site'
           AND (nullif(json_extract(rule.metadata,'$.deploymentResourceInternalId'),'') IS NULL
                OR CAST(json_extract(rule.metadata,'$.deploymentResourceInternalId') AS TEXT)=r.source_sequence)
           AND rule.route_enabled=1
           AND (rule.edge_valid_until_ms IS NULL OR rule.edge_valid_until_ms>unixepoch('subsec')*1000)
           AND coalesce(json_extract(project.services,'$.proxy')<>0,1)"
    ).bind_refs([&D1Type::Text(host)])?.first::<Site>(None).await?;
    let Some(site) = site else {
        return http::error(404, "deployment_not_found", "Deployment with the requested ID could not be found.");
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
    site: &Site,
    branded: bool,
) -> Result<Response> {
    if site.enabled == 0 {
        return http::error(404, "site_not_found", "Site with the requested ID could not be found.");
    }
    match site.status.as_str() {
        "ready" => (),
        "failed" => {
            return http::error(
                400,
                "build_failed",
                "Build with the requested ID failed. Please check the logs for more information.",
            );
        }
        "canceled" => return http::error(400, "build_canceled", "Build with the requested ID has been canceled."),
        _ => {
            return http::error(
                400,
                "build_not_ready",
                "Build with the requested ID is building and not ready for execution.",
            );
        }
    }
    if site.adapter != "static" {
        return http::error(
            501,
            "general_service_unavailable",
            "Cloudflare deployment execution is not available for this rule.",
        );
    }
    let Some(asset_set) = site.asset_set.as_deref() else {
        return http::error(503, "general_service_unavailable", "The static deployment is awaiting its assets.");
    };
    let began_at = Date::now().as_millis();
    let mut response = read_asset(request, env, db, url, site, asset_set, branded).await?;
    let target = site_logs::Target {
        project: &site.project_id,
        site: &site.site_id,
        site_sequence: &site.site_sequence,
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
    site: &Site,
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
    if site_paths::withheld(&path) {
        return not_found(method);
    }
    let mount = Mount { db, site, asset_set };
    match mount.lookup(&path, url).await? {
        Lookup::Directory(location) => redirect(&location, 308),
        Lookup::File(Some(asset)) => delivery::send(request, env, &asset, site, asset_set, branded).await,
        Lookup::File(None) => not_found(method),
    }
}

struct Mount<'a> {
    db: &'a D1Database,
    site: &'a Site,
    asset_set: &'a str,
}

enum Lookup {
    Directory(String),
    File(Option<Asset>),
}

impl Mount<'_> {
    async fn lookup(&self, path: &str, url: &Url) -> Result<Lookup> {
        let index = if path.is_empty() { "index.html".to_owned() } else { format!("{path}/index.html") };
        let clean = format!("{path}.html");
        let paths = [path, index.as_str(), clean.as_str(), self.site.fallback_file.as_str()];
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
        let folder = path.is_empty() || candidates.iter().any(|asset| asset.path == path && asset.directory != 0);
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
        let chosen = chosen.or_else(|| {
            let fallback = self.site.fallback_file.as_str();
            (!fallback.is_empty() && !site_paths::withheld(fallback)).then(|| file(fallback)).flatten()
        });
        Ok(Lookup::File(chosen.and_then(|index| candidates.into_iter().nth(index))))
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
