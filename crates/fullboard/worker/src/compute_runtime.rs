use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use worker::{
    Date, Env, Headers, Method, Request, RequestInit, Response, Result, Url,
    d1::{D1Database, D1Type},
    js_sys::{Array, Function, Object, Promise, Reflect, Uint8Array},
    wasm_bindgen::{JsCast, JsValue, closure::Closure},
    wasm_bindgen_futures::JsFuture,
};

use crate::{
    compute_catalog::Kind,
    http, identifiers, origin,
    project::{compute_variables, function_executions, keys},
    static_sites::{self, error_view},
    worker_bundle::{self, Bundle, Module},
};

pub(crate) mod catalog;
mod gateway;
mod metadata;

pub use gateway::{runtime_gateway_request, runtime_gateway_route};

pub(crate) struct Deployment<'a> {
    pub project: &'a str,
    pub kind: &'a str,
    pub resource: &'a str,
    pub resource_sequence: &'a str,
    pub id: &'a str,
    pub sequence: &'a str,
}

#[derive(Deserialize)]
pub(crate) struct DomainDeployment {
    pub project_id: String,
    pub resource_id: String,
    pub resource_sequence: String,
    pub deployment_id: String,
    pub deployment_sequence: String,
    pub trigger: String,
    pub enabled: u8,
    pub status: String,
    pub adapter: String,
    pub fallback_file: String,
    pub asset_set: Option<String>,
    pub object_namespace: Option<String>,
    execute_roles: String,
    blocks: String,
}

impl DomainDeployment {
    pub fn execution(&self, kind: Kind) -> Deployment<'_> {
        Deployment {
            project: &self.project_id,
            kind: kind.name(),
            resource: &self.resource_id,
            resource_sequence: &self.resource_sequence,
            id: &self.deployment_id,
            sequence: &self.deployment_sequence,
        }
    }
}

pub(crate) async fn resolve_domain(db: &D1Database, host: &str, kind: Kind) -> Result<Option<DomainDeployment>> {
    db.prepare(
        "SELECT rule.project_id,r.id AS resource_id,r.source_sequence AS resource_sequence,
                d.id AS deployment_id,d.source_sequence AS deployment_sequence,
                coalesce(json_extract(rule.document,'$.trigger'),'') AS trigger,r.enabled,
                r.execute_roles,d.status,d.adapter,d.fallback_file,published.asset_set,assets.object_namespace,
                CAST(coalesce(json_extract(project.project_metadata,'$.blocks'),'[]') AS TEXT) AS blocks
         FROM platform_proxy_rules rule
         JOIN platform_projects project ON project.id=rule.project_id
         JOIN platform_compute_deployments pinned
           ON pinned.project_id=rule.project_id AND pinned.id=json_extract(rule.document,'$.deploymentId')
             AND pinned.resource_kind=?2 AND pinned.resource_id=json_extract(rule.document,'$.deploymentResourceId')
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
         LEFT JOIN platform_site_asset_sets assets
           ON (assets.project_id,assets.deployment_id,assets.digest)=(published.project_id,published.deployment_id,published.asset_set)
         WHERE rule.domain=?1 AND json_extract(rule.document,'$.type')='deployment'
           AND json_extract(rule.document,'$.deploymentResourceType')=?2
           AND (nullif(json_extract(rule.metadata,'$.deploymentResourceInternalId'),'') IS NULL
                OR CAST(json_extract(rule.metadata,'$.deploymentResourceInternalId') AS TEXT)=r.source_sequence)
           AND rule.route_enabled=1
           AND (rule.edge_valid_until_ms IS NULL OR rule.edge_valid_until_ms>unixepoch('subsec')*1000)
           AND coalesce(json_extract(project.services,'$.proxy')<>0,1)"
    ).bind_refs([&D1Type::Text(host),&D1Type::Text(kind.name())])?.first(None).await
}

pub(crate) async fn function_domain(
    request: &Request,
    env: &Env,
    db: &D1Database,
    url: &Url,
    host: &str,
) -> Result<Response> {
    if let Some(response) = force_https(request, env, url)? {
        return Ok(response);
    }
    // Router errors answer the reference's HTML error view off the API paths
    // (general.php `router()` throws with `view: $errorView`).
    let Some(deployment) = resolve_domain(db, host, Kind::Function).await? else {
        return static_sites::missing_deployment(request, env, db, host).await;
    };
    if deployment.enabled == 0 {
        return error_view::router_error(
            request,
            env,
            404,
            "function_not_found",
            "Function with the requested ID could not be found.",
            &[],
        )
        .await;
    }
    if blocked(&deployment) {
        return error_view::router_error(
            request,
            env,
            403,
            "general_resource_blocked",
            "Access to this resource is blocked.",
            &[],
        )
        .await;
    }
    if let Some((kind, message)) = unavailable_status(&deployment.status) {
        let ctas = static_sites::build_ctas(
            env,
            kind,
            &deployment.project_id,
            "functions",
            &deployment.resource_id,
            &deployment.deployment_id,
        );
        return error_view::router_error(request, env, 400, kind, message, &ctas).await;
    }
    let roles: Vec<String> = serde_json::from_str(&deployment.execute_roles)?;
    if !roles.iter().any(|role| matches!(role.as_str(), "any" | "guests")) {
        // general.php:416-421
        let settings = error_view::Cta {
            label: "View settings".to_owned(),
            url: format!(
                "{}/projects/{}/functions/{}/settings",
                static_sites::console_url(env),
                deployment.project_id,
                deployment.resource_id
            ),
        };
        return error_view::router_error(
            request,
            env,
            401,
            "function_execute_permission_missing",
            "To execute function using domain, execute permissions must include \"any\" or \"guests\".",
            &[settings],
        )
        .await;
    }
    deployment.execution(Kind::Function).fetch(request, env, db).await
}

pub(crate) fn force_https(request: &Request, env: &Env, url: &Url) -> Result<Option<Response>> {
    if url.scheme() == "https" || origin::variable(env, "_APP_OPTIONS_ROUTER_FORCE_HTTPS").as_deref() != Some("enabled")
    {
        return Ok(None);
    }
    if request.method() != Method::Get {
        return http::error(
            426,
            "general_protocol_unsupported",
            "Method unsupported over HTTP. Please use HTTPS instead.",
        )
        .map(Some);
    }
    let mut secure = url.clone();
    secure
        .set_scheme("https")
        .map_err(|_| worker::Error::RustError("could not construct HTTPS deployment URL".into()))?;
    let mut response = Response::empty()?.with_status(302);
    response.headers_mut().set("Location", secure.as_str())?;
    response.headers_mut().set("CDN-Cache-Control", "no-store")?;
    Ok(Some(response))
}

pub(crate) fn deployment_missing() -> Result<Response> {
    http::error(404, "deployment_not_found", "Deployment with the requested ID could not be found.")
}

/// Mirrors `getIsResourceBlocked()` on the router: a project-level block hides
/// the deployment from its domain, before the build state or execute roles are
/// consulted.
fn blocked(deployment: &DomainDeployment) -> bool {
    serde_json::from_str::<Vec<String>>(&deployment.blocks).unwrap_or_default().iter().any(|entry| {
        let entry = entry.trim();
        let resource = deployment.resource_id.as_str();
        matches!(entry, "*" | "all" | "function" | "functions")
            || entry == resource
            || entry == format!("functions:{resource}")
            || entry == format!("function:{resource}")
            || entry == format!("functions/{resource}")
            || entry == format!("function/{resource}")
            || entry == format!("functions.{resource}")
    })
}

/// The error type and message of a deployment that cannot serve (errors.php).
pub(crate) fn unavailable_status(status: &str) -> Option<(&'static str, &'static str)> {
    match status {
        "ready" => None,
        "failed" => {
            Some(("build_failed", "Build with the requested ID failed. Please check the logs for more information."))
        }
        "canceled" => Some(("build_canceled", "Build with the requested ID has been canceled.")),
        _ => Some(("build_not_ready", "Build with the requested ID is building and not ready for execution.")),
    }
}

#[derive(Deserialize)]
struct PublishedBundle {
    digest: String,
    byte_length: u32,
    r2_key: Option<String>,
}

impl Deployment<'_> {
    pub async fn fetch(&self, request: &Request, env: &Env, db: &D1Database) -> Result<Response> {
        let bundle = match self.prepare(env, db).await? {
            Ok(bundle) => bundle,
            Err(response) => return error_view::convert(request, env, response).await,
        };
        let id = identifiers::unique()?;
        // The router hands the executor the request body of a domain call
        // (app/controllers/general.php: `body` of createExecution). The shared
        // `&Request` is read through a clone, which tees its stream.
        let body = if matches!(request.method(), Method::Get | Method::Head) {
            String::new()
        } else {
            request.clone()?.text().await.unwrap_or_default()
        };
        let mut config = RequestInit::new();
        config.with_method(request.method()).with_headers(request.headers().clone());
        let mut forwarded = Request::new_with_init(request.url()?.as_str(), &config)?;
        forwarded_request(&mut forwarded, &id, "http", "")?;
        let started = Date::now().as_millis();
        let mut response = run(env, db, self, bundle, &mut forwarded, &body).await?;
        if self.kind == "function" {
            match function_executions::append_domain(db, self, &id, &forwarded, &response, started).await {
                Ok(_) => (),
                Err(error) => worker::console_error!("Unable to store the function execution: {error}"),
            }
        }
        if response.status_code() >= 400 && request.method() != Method::Head {
            response = self.branded_error(env, response).await?;
        }
        Ok(response)
    }

    /// general.php:756-768: an error status the deployment answered with an
    /// empty body is replaced by the branded error page, titled by the
    /// deployment's project. Any other body is kept as answered.
    async fn branded_error(&self, env: &Env, mut response: Response) -> Result<Response> {
        let status = response.status_code();
        let headers = response.headers().clone();
        let body = response.bytes().await?;
        if !body.is_empty() {
            return Ok(Response::from_bytes(body)?.with_status(status).with_headers(headers));
        }
        let title = format!("{} - Error", error_view::project_name(env, self.project).await);
        let view = error_view::ErrorView {
            title: &title,
            kind: "proxy_error_override",
            code: status,
            message: "",
            ctas: &[],
            development: false,
        };
        let page = error_view::render(&view, &error_view::Host::from_env(env))?;
        let length = page.len();
        let mut branded = Response::from_bytes(page.into_bytes())?.with_status(status).with_headers(headers);
        branded.headers_mut().set("Content-Type", "text/html")?;
        branded.headers_mut().set("Content-Length", &length.to_string())?;
        Ok(branded)
    }

    pub async fn prepare(&self, env: &Env, db: &D1Database) -> Result<std::result::Result<Bundle, Response>> {
        // The reference boot catalog drops runtimes missing from the active
        // version/architecture profile. A deployment still pointing at one keeps
        // its artifact but no longer executes.
        let runtime = db
            .prepare(
                "SELECT coalesce(nullif(json_extract(r.document,'$.runtime'),''),
                                  nullif(json_extract(r.document,'$.buildRuntime'),''),'') AS runtime
                 FROM platform_compute_resources r JOIN platform_compute_deployments d
                   ON (d.project_id,d.resource_kind,d.resource_id,d.resource_sequence)=
                      (r.project_id,r.kind,r.id,r.source_sequence)
                 WHERE (r.project_id,r.kind,r.id,r.source_sequence,d.id,d.source_sequence)
                    =(?1,?2,?3,?4,?5,?6) AND d.status='ready'",
            )
            .bind_refs(
                [self.project, self.kind, self.resource, self.resource_sequence, self.id, self.sequence]
                    .map(D1Type::Text)
                    .iter(),
            )?
            .first::<String>(Some("runtime"))
            .await?;
        if let Some(runtime) = runtime
            && !runtime.is_empty()
            && !catalog::supported(env, &runtime)
        {
            return Ok(Err(http::error(
                404,
                "function_runtime_unsupported",
                &format!(r#"Runtime "{runtime}" is not supported"#),
            )?));
        }
        let selected = db
            .prepare(
                "SELECT digest,byte_length,r2_key FROM platform_compute_worker_bundles
             WHERE (project_id,resource_kind,resource_id,resource_sequence,deployment_id,deployment_sequence)
                =(?1,?2,?3,?4,?5,?6)",
            )
            .bind_refs(
                [self.project, self.kind, self.resource, self.resource_sequence, self.id, self.sequence]
                    .map(D1Type::Text)
                    .iter(),
            )?
            .first::<PublishedBundle>(None)
            .await?;
        let Some(selected) = selected else {
            return Ok(Err(http::error(
                501,
                "general_service_unavailable",
                "The deployment does not have a compatible Worker bundle.",
            )?));
        };
        let key = selected.r2_key.unwrap_or_else(|| {
            worker_bundle::object_key(self.project, self.kind, self.resource, self.id, &selected.digest)
        });
        let object = env.bucket("BUILDS")?.get(key).execute().await?;
        let Some(object) = object.filter(|object| object.size() == u64::from(selected.byte_length)) else {
            return Ok(Err(unavailable()?));
        };
        let Some(body) = object.body() else { return Ok(Err(unavailable()?)) };
        let bytes = body.bytes().await?;
        if format!("{:x}", Sha256::digest(&bytes)) != selected.digest {
            return Ok(Err(unavailable()?));
        }
        Ok(Ok(Bundle::parse(&bytes).map_err(worker::Error::RustError)?))
    }
}

pub(crate) async fn run(
    env: &Env,
    db: &D1Database,
    deployment: &Deployment<'_>,
    bundle: Bundle,
    request: &mut Request,
    body: &str,
) -> Result<Response> {
    let mut variables = match compute_variables(env, db, deployment).await {
        Ok(variables) => variables,
        Err(error) => {
            worker::console_error!("compute variables failed: {error}");
            return Err(error);
        }
    };
    let origin = match metadata::api_origin(env) {
        Ok(origin) => origin,
        Err(error) => {
            worker::console_error!("compute api origin failed: {error}");
            return Err(error);
        }
    };
    match metadata::extend_environment(db, deployment, &origin, &mut variables).await {
        Ok(true) => {}
        Ok(false) => {
            return http::error(
                404,
                "function_runtime_unsupported",
                "This function uses the retired v2 runtime contract. Redeploy it on a v5 runtime.",
            );
        }
        Err(error) => {
            worker::console_error!("compute environment failed: {error}");
            return Err(error);
        }
    }
    let key = match keys::issue_runtime(env, db, deployment).await {
        Ok(key) => key,
        Err(error) => {
            worker::console_error!("compute runtime key failed: {error}");
            return Err(error);
        }
    };
    // Build the request the guest sees exactly once, with the runtime key and
    // the body. Header mutation after a body is attached makes workerd treat
    // the body as used when the Request crosses into the dynamic worker.
    let mut headers = request.headers().clone();
    if let Err(error) = headers.set("x-appwrite-key", &key) {
        worker::console_error!("compute request key injection failed: {error}");
        return Err(error);
    }
    let mut config = RequestInit::new();
    config.with_method(request.method()).with_headers(headers);
    if !body.is_empty() {
        config.with_body(Some(JsValue::from_str(body)));
    }
    let authorized = match Request::new_with_init(request.url()?.as_str(), &config) {
        Ok(authorized) => authorized,
        Err(error) => {
            worker::console_error!("compute request rebuild failed: {error}");
            return Err(error);
        }
    };
    let Some(gateway) = Reflect::get(env, &JsValue::from_str("APPWRITE_RUNTIME_GATEWAY"))
        .ok()
        .and_then(|binding| binding.dyn_into::<Function>().ok())
    else {
        // The wrapper in `entry.mjs` owns this binding. Missing it means the
        // execution backend is not reachable, not that the guest failed.
        return executor_unavailable();
    };
    let worker_id = guest_worker_id(deployment, &origin, &variables)?;
    let outbound = gateway.call2(&JsValue::UNDEFINED, &origin.into(), &deployment.project.into())?;
    match invoke(env, &worker_id, variables, bundle, &authorized, outbound).await {
        Ok(response) => Ok(response),
        // The reference settles a thrown guest on a 500 and keeps the failure; it never reports success.
        Err(error) => {
            worker::console_error!("compute guest invocation failed: {error}");
            http::error(500, "general_server_error", "An internal server error occurred.")
        }
    }
}

/// The Dynamic Worker ID of one deployment in one environment.
///
/// Cloudflare bills each distinct Dynamic Worker once a day, and `load(code)` made a
/// new one for every call. `get` with this ID reuses one per deployment: it covers
/// everything the guest's code and environment are built from (the deployment and
/// its sequences, the API origin the gateway calls, every variable), so a redeploy
/// or a changed variable yields a new ID and an old environment is never reused.
/// No variable carries a per-call value: the call's trigger, caller and data reach
/// the guest in its request.
fn guest_worker_id(
    deployment: &Deployment<'_>,
    origin: &str,
    variables: &serde_json::Map<String, serde_json::Value>,
) -> Result<String> {
    let sorted: std::collections::BTreeMap<&String, &serde_json::Value> = variables.iter().collect();
    let mut hasher = Sha256::new();
    hasher.update(origin.as_bytes());
    hasher.update([0]);
    hasher.update(serde_json::to_vec(&sorted)?);
    let digest = hasher.finalize();
    let environment: String = digest.iter().take(16).map(|byte| format!("{byte:02x}")).collect();
    Ok(format!(
        "{}:{}:{}:{}:{}:{}:{environment}",
        deployment.kind,
        deployment.project,
        deployment.resource,
        deployment.resource_sequence,
        deployment.id,
        deployment.sequence
    ))
}

fn executor_unavailable() -> Result<Response> {
    http::error(503, "general_service_unavailable", "The compute execution backend is unavailable.")
}

fn unavailable() -> Result<Response> {
    http::error(503, "general_service_unavailable", "The deployment Worker bundle is unavailable.")
}

pub(crate) fn forwarded_request(forwarded: &mut Request, execution: &str, trigger: &str, user: &str) -> Result<()> {
    // The router reads the address before stripping the incoming Appwrite
    // headers; a client can never supply the value the guest receives.
    let client_ip = {
        let headers = forwarded.headers();
        match headers.get("cf-connecting-ip")? {
            Some(ip) if !ip.is_empty() => ip,
            _ => headers.get("x-real-ip")?.unwrap_or_default(),
        }
    };
    let headers = forwarded.headers_mut()?;
    let reserved = headers.keys().filter(|key| key.starts_with("x-appwrite-")).collect::<Vec<_>>();
    for name in reserved {
        headers.delete(&name)?;
    }
    headers.delete("x-fallback-cookies")?;
    // A domain request carries hop headers the guest must not see. The
    // reference exposes the client address only through X-Appwrite-Client-IP.
    headers.delete("x-not-forwarded")?;
    if let Some(cookies) = headers.get("Cookie")? {
        let cookies = cookies
            .split(';')
            .map(str::trim)
            .filter(|pair| {
                pair.split_once('=')
                    .is_some_and(|(name, _)| name.trim() != "a_jwt_console" && !name.trim().starts_with("a_session_"))
            })
            .collect::<Vec<_>>()
            .join("; ");
        if cookies.is_empty() {
            headers.delete("Cookie")?;
        } else {
            headers.set("Cookie", &cookies)?;
        }
    }
    headers.set("X-Appwrite-Execution-Id", execution)?;
    headers.set("X-Appwrite-Trigger", trigger)?;
    headers.set("X-Appwrite-User-Id", user)?;
    headers.set("X-Appwrite-User-JWT", "")?;
    headers.set("X-Appwrite-Client-IP", &client_ip)?;
    // The reference only fills these from a configured Geo database. Answering
    // the unconfigured shape keeps every guest read a string instead of null.
    headers.set("X-Appwrite-Country-Code", "")?;
    headers.set("X-Appwrite-Continent-Code", "")?;
    headers.set("X-Appwrite-Continent-EU", "false")?;
    Ok(())
}

async fn invoke(
    env: &Env,
    worker_id: &str,
    variables: serde_json::Map<String, serde_json::Value>,
    bundle: Bundle,
    request: &Request,
    outbound: JsValue,
) -> Result<Response> {
    let python = bundle.is_python();
    let modules = Object::new();
    for (name, module) in bundle.modules {
        let descriptor = Object::new();
        let (kind, value) = match module {
            Module::Js(text) => ("js", JsValue::from(text)),
            Module::Cjs(text) => ("cjs", JsValue::from(text)),
            Module::Py(text) => ("py", JsValue::from(text)),
            Module::Text(text) => ("text", JsValue::from(text)),
            Module::Wasm(encoded) => {
                let bytes = STANDARD.decode(encoded).map_err(|error| worker::Error::RustError(error.to_string()))?;
                ("wasm", Uint8Array::from(bytes.as_slice()).buffer().into())
            }
        };
        set(&descriptor, kind, &value)?;
        set(&modules, &name, &descriptor)?;
    }
    let code = Object::new();
    let flags = Array::new();
    if bundle.node_compat {
        flags.push(&JsValue::from_str("nodejs_compat"));
    }
    if python {
        flags.push(&JsValue::from_str("python_workers"));
    }
    set(&code, "compatibilityDate", &JsValue::from_str("2026-11-19"))?;
    set(&code, "compatibilityFlags", &flags)?;
    set(&code, "mainModule", &JsValue::from(bundle.main_module))?;
    set(&code, "modules", &modules)?;
    set(&code, "globalOutbound", &outbound)?;
    if !variables.is_empty() {
        let bindings = worker::js_sys::JSON::parse(&serde_json::to_string(&variables)?)?;
        set(&code, "env", &bindings)?;
    }
    let Some(binding) = Reflect::get(env, &JsValue::from_str("COMPUTE_LOADER"))
        .ok()
        .filter(|binding| !binding.is_undefined() && !binding.is_null())
    else {
        return executor_unavailable();
    };
    // `get` starts this deployment's Dynamic Worker from `code` only when it is not
    // already running, and reuses it otherwise (see `guest_worker_id`).
    let provide = Closure::<dyn FnMut() -> JsValue>::new(move || -> JsValue { code.clone().into() });
    let worker = method(&binding, "get")?.call2(&binding, &JsValue::from_str(worker_id), provide.as_ref())?;
    let entrypoint = method(&worker, "getEntrypoint")?.call0(&worker)?;
    let pending = method(&entrypoint, "fetch")?.call1(&entrypoint, request.inner())?;
    let returned = JsFuture::from(Promise::resolve(&pending)).await?;
    // The loader asks for the code before the guest answers; it is not needed after.
    drop(provide);
    let web = returned.dyn_into::<web_sys::Response>().map_err(worker::Error::from)?;
    // A loader Response has immutable headers. Build one new web Response from
    // the original body stream and a mutable header copy; this keeps domain
    // streaming incremental and lets the worker add its routing headers.
    let status = web.status();
    let status_text = web.status_text();
    let stream = web.body();
    let original = Headers(web.headers());
    let mut headers = Headers::new();
    for (name, value) in original.entries() {
        if name.starts_with("x-appwrite-") && name != "x-appwrite-execution-id" {
            continue;
        }
        headers.append(&name, &value)?;
    }
    if let Some(execution) = request.headers().get("x-appwrite-execution-id")? {
        headers.set("X-Appwrite-Execution-Id", &execution)?;
    }
    headers.set("CDN-Cache-Control", "no-store")?;
    let init = web_sys::ResponseInit::new();
    init.set_status(status);
    init.set_status_text(&status_text);
    init.set_headers(headers.0.as_ref());
    let rebuilt = web_sys::Response::new_with_opt_readable_stream_and_init(stream.as_ref(), &init)
        .map_err(worker::Error::from)?;
    Ok(Response::from(rebuilt))
}

fn set(object: &Object, key: &str, value: &JsValue) -> Result<()> {
    if !Reflect::set(object, &JsValue::from_str(key), value)? {
        return Err(worker::Error::RustError("could not assign Worker bundle property".into()));
    }
    Ok(())
}

fn method(binding: &JsValue, name: &str) -> Result<Function> {
    Reflect::get(binding, &JsValue::from_str(name))?.dyn_into::<Function>().map_err(worker::Error::from)
}
