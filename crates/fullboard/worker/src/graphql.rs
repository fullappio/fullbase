mod limits;
mod schema;
mod transport;

use std::{collections::BTreeMap, sync::Arc};

use async_graphql::{
    Request as GraphRequest,
    parser::types::{DocumentOperations, OperationType},
};
use futures_util::lock::Mutex;
use serde_json::{Map, Value};
use worker::{
    Date, Env, Headers, Method, Request, RequestInit, Response, Result, Url, d1::D1Type, js_sys::Reflect,
    send::SendWrapper, wasm_bindgen::JsValue, web_sys,
};

use crate::{
    access::{self, Access, Scope},
    account::abuse::{Kind, Reservation},
    http,
};

use self::schema::Route;

const MAX_INPUT: usize = 512_000;
const MAX_OUTPUT: usize = 4_000_000;
const MAX_UPLOAD: usize = 20_000_000;

/// Appwrite's `general_feature_unsupported` message. A field whose REST route
/// is not ported to this worker must fail with a reference error rather than a
/// fabricated payload or the router's `general_route_not_found` detail.
const UNSUPPORTED: &str = "This feature is not supported with your current configuration.";

/// The reference's `project_not_found` message for the ping route.
const PROJECT_NOT_FOUND: &str = "Project with the requested ID could not be found. Please check the value of the X-Appwrite-Project header to ensure the correct project ID is being used.";

pub fn matches(request: &Request) -> bool {
    matches!(request.method(), Method::Get | Method::Post)
        && matches!(request.path().as_str(), "/v1/graphql" | "/v1/graphql/mutation")
}

pub async fn respond(request: &mut Request, env: &Env) -> Result<Response> {
    if request.method() == Method::Get && request.path() != "/v1/graphql" {
        return http::error(404, "general_route_not_found", "Route not found.");
    }
    let access = access::require(request, env, Scope::Graphql).await?;
    let (project, trusted) = match access {
        Access::Granted { project, key_digest, .. } => (project, key_digest.is_some()),
        Access::Denied(denial) => return denial.response(),
    };
    // A console session in admin mode acts on the project named by the outer
    // request. The reference keeps that mode for every resolver: the REST
    // handler the field dispatches to authorizes the console administrator
    // against the target project. Without this, the inner request runs in
    // default mode and the console cookie no longer names a project session.
    let mode = if access::admin_mode(request, &project)? {
        if project == "console" {
            return http::error(400, "general_bad_request", "Admin mode is not allowed for console project");
        }
        "admin"
    } else {
        "default"
    };
    let kind =
        Kind::Graphql(if request.path() == "/v1/graphql/mutation" { "graphql-mutation-ip" } else { "graphql-ip" });
    let ip = request.headers().get("cf-connecting-ip")?.unwrap_or_else(|| "0.0.0.0".to_owned());
    let reservation = match Reservation::acquire(
        env,
        &env.d1("PLATFORM")?,
        &project,
        &ip,
        kind,
        trusted,
        Date::now().as_millis() as i64,
    )
    .await?
    {
        Ok(reservation) => reservation,
        Err(response) => return Ok(response),
    };
    let config = schema::Config::new(env);
    let source = request.url()?;
    let get = request.method() == Method::Get;
    let (wire, uploads) = match transport::read(request, &source).await? {
        Ok(payload) => payload,
        Err(response) => return Ok(response),
    };
    let mut operations = match transport::batch(wire, config.max_batch)? {
        Ok(operations) => operations,
        Err(response) => return Ok(response),
    };
    if get && operations.iter_mut().any(is_write) {
        let mut response =
            http::error(405, "graphql_method_unsupported", "GET requests only support GraphQL query operations.")?;
        response.headers_mut().set("Allow", "POST")?;
        return Ok(response);
    }
    let input = Arc::new(ResolverContext::new(request, env, source, project, mode, uploads)?);
    let schema = schema::compiled(&config)?;
    let mut results = Vec::with_capacity(operations.len());
    for mut operation in operations {
        if let Some(error) = limits::check(&mut operation, &config) {
            results.push(async_graphql::Response::from_errors(vec![error]));
            continue;
        }
        let operation = operation.data(Arc::clone(&input));
        results.push(schema.execute(operation).await);
    }
    let effects = input.effects.lock().await;
    // A handler that writes its own response (binary download, 204 delete,
    // redirect) replaces the GraphQL envelope, as the reference does when the
    // resolver response is already sent.
    if let Some(sent) = &effects.sent {
        let body = if sent.body.is_empty() {
            worker::ResponseBody::Empty
        } else {
            worker::ResponseBody::Body(sent.body.clone())
        };
        let mut response = Response::from_body(body)?.with_status(sent.status);
        for (name, value) in &sent.headers {
            response.headers_mut().append(name, value)?;
        }
        for cookie in effects.cookies.values() {
            response.headers_mut().append("Set-Cookie", cookie)?;
        }
        if let Some(value) = &effects.fallback {
            response.headers_mut().set("X-Fallback-Cookies", value)?;
        }
        if effects.private {
            response.headers_mut().set("Cache-Control", "private, no-store")?;
        }
        reservation.headers(&mut response)?;
        return Ok(response);
    }
    let mut values = results.iter().map(envelope).collect::<Result<Vec<_>>>()?;
    let mut response =
        if values.len() == 1 { http::json_response(&values[0])? } else { http::json_response(&mut values)? };
    for cookie in effects.cookies.values() {
        response.headers_mut().append("Set-Cookie", cookie)?;
    }
    if let Some(value) = &effects.fallback {
        response.headers_mut().set("X-Fallback-Cookies", value)?;
    }
    if effects.private {
        response.headers_mut().set("Cache-Control", "private, no-store")?;
    }
    reservation.headers(&mut response)?;
    Ok(response)
}

fn envelope(result: &async_graphql::Response) -> Result<Value> {
    let mut value = serde_json::to_value(result)?;
    // graphql-php omits the key entirely when execution produced no data.
    if let Some(object) = value.as_object_mut()
        && object.get("data").is_some_and(Value::is_null)
    {
        object.remove("data");
    }
    Ok(value)
}

fn is_write(request: &mut GraphRequest) -> bool {
    let name = request.operation_name.clone();
    let Ok(doc) = request.parsed_query() else { return false };
    let operation = match &doc.operations {
        DocumentOperations::Single(operation) if name.is_none() => Some(operation),
        DocumentOperations::Multiple(ops) => match name {
            Some(name) => ops.get(name.as_str()),
            None if ops.len() == 1 => ops.values().next(),
            None => None,
        },
        _ => None,
    };
    operation.is_some_and(|operation| operation.node.ty != OperationType::Query)
}

#[derive(Default)]
struct Effects {
    cookies: BTreeMap<String, String>,
    fallback: Option<String>,
    private: bool,
    sent: Option<Sent>,
}

struct Sent {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

struct ResolverContext {
    env: Env,
    target: Url,
    project: String,
    /// `admin` when the outer request carried the console's admin mode, as the
    /// reference replays every field under that same mode.
    mode: &'static str,
    headers: Vec<(String, String)>,
    cf: SendWrapper<JsValue>,
    uploads: BTreeMap<String, transport::Upload>,
    effects: Mutex<Effects>,
}

impl ResolverContext {
    fn new(
        request: &Request,
        env: &Env,
        mut target: Url,
        project: String,
        mode: &'static str,
        uploads: BTreeMap<String, transport::Upload>,
    ) -> Result<Self> {
        target.set_path("/");
        target.set_query(None);
        target.set_fragment(None);
        let headers = request
            .headers()
            .entries()
            .filter(|(name, _)| {
                !matches!(
                    name.as_str(),
                    "content-type" | "content-length" | "transfer-encoding" | "x-appwrite-source" | "x-sdk-graphql"
                )
            })
            .collect();
        let cf = Reflect::get(request.inner().as_ref(), &JsValue::from_str("cf"))?;
        Ok(Self {
            env: env.clone(),
            target,
            project,
            mode,
            headers,
            cf: SendWrapper::new(cf),
            uploads,
            effects: Mutex::new(Effects::default()),
        })
    }

    async fn execute(&self, route: &Route, arguments: Map<String, Value>) -> async_graphql::Result<Value> {
        // `/v1/ping` is registered by the reference in `app/controllers`
        // rather than a module, so the worker's REST dispatcher has no arm for
        // it. The field mutates only the project's ping counter and writes a
        // plain-text body, which is exactly what a handler-written response
        // looks like to this adapter.
        if route.path == "/v1/ping" {
            return self.ping().await;
        }
        let mut request =
            self.request(route, &arguments).map_err(|_| async_graphql::Error::new("Invalid request parameters."))?;
        // The console project is the one admin surface where a route names a
        // project other than the GraphQL caller's; the REST handler still
        // authorizes that target. Every other route must stay inside the
        // project selected by the outer request.
        if self.project != "console"
            && crate::project::request_target(&request).map_err(|_| internal())? != self.project
        {
            return Err(async_graphql::Error::new("The requested route does not belong to this project."));
        }
        let mut response = crate::dispatch_rest(&mut request, &self.env).await.map_err(|_| internal())?;
        let status = response.status_code();
        let content = response.headers().get("content-type").map_err(|_| internal())?.unwrap_or_default();
        let cookies = response.headers().get_all("Set-Cookie").map_err(|_| internal())?;
        let fallback = response.headers().get("X-Fallback-Cookies").map_err(|_| internal())?;
        let cache = response.headers().get("Cache-Control").map_err(|_| internal())?;
        if !cookies.is_empty() || fallback.is_some() || cache.is_some() {
            let mut effects = self.effects.lock().await;
            if status < 400
                && cache.as_deref().is_some_and(|value| {
                    value.split(',').map(str::trim).any(|directive| {
                        directive.eq_ignore_ascii_case("private") || directive.eq_ignore_ascii_case("no-store")
                    })
                })
            {
                effects.private = true;
            }
            for cookie in cookies {
                if let Some((name, _)) = cookie.split_once('=') {
                    effects.cookies.insert(name.to_owned(), cookie);
                }
            }
            if fallback.is_some() {
                effects.fallback = fallback;
            }
        }
        if status == 204 || (300..400).contains(&status) || (status < 300 && !content.starts_with("application/json")) {
            let body = transport::response_bytes(&mut response, MAX_OUTPUT).await.map_err(|_| internal())?;
            let headers = response.headers().entries().collect();
            self.effects.lock().await.sent.get_or_insert(Sent { status, headers, body });
            return Ok(Value::Null);
        }
        if content.starts_with("application/json") {
            let data = transport::response_json(&mut response, MAX_OUTPUT).await.map_err(|_| internal())?;
            if !(200..400).contains(&status) {
                // The REST route does not exist in this build: refuse the
                // field with the reference's unsupported error, never with a
                // fabricated payload.
                if data["type"] == "general_route_not_found" {
                    return Err(async_graphql::Error::new(UNSUPPORTED));
                }
                let message = data["message"].as_str().unwrap_or("An internal server error occurred.");
                return Err(async_graphql::Error::new(message));
            }
            return Ok(data);
        }
        Err(internal())
    }

    fn request(&self, route: &Route, arguments: &Map<String, Value>) -> Result<Request> {
        let mut url = self.target.clone();
        {
            let mut path =
                url.path_segments_mut().map_err(|_| worker::Error::RustError("invalid API origin".into()))?;
            path.clear();
            for segment in route.path.trim_start_matches('/').split('/') {
                let value = if let Some(name) = segment.strip_prefix(':') {
                    let name = route.argument(name);
                    path_argument(arguments.get(name)).ok_or("missing URL argument")?
                } else {
                    segment.to_owned()
                };
                if value.is_empty() || matches!(value.as_str(), "." | "..") || value.contains(['/', '\\']) {
                    return Err(worker::Error::RustError("invalid URL argument".into()));
                }
                path.push(&value);
            }
        }
        let method = Method::from(route.method.clone());
        let headers = Headers::new();
        for (name, value) in &self.headers {
            headers.append(name, value)?;
        }
        headers.set("x-appwrite-source", "graphql")?;

        let mut init = RequestInit::new();
        init.with_method(method.clone());
        if method == Method::Get {
            let mut query = url.query_pairs_mut();
            for (key, value) in arguments {
                transport::query_argument(
                    &mut |key, value| {
                        query.append_pair(key, value);
                    },
                    key,
                    value,
                );
            }
        } else if route.args.values().any(|argument| argument.graphql_type.contains("InputFile")) {
            let form = transport::upload_body(route, arguments, &self.uploads)?;
            init.with_body(Some(form.into()));
        } else {
            headers.set("content-type", "application/json")?;
            init.with_body(Some(serde_json::to_string(arguments)?.into()));
        }
        // Access to the outer GraphQL route has already selected the project
        // and the mode. The console's admin mode must survive into the REST
        // handler so it authorizes the administrator against this project.
        url.query_pairs_mut().append_pair("project", &self.project).append_pair("mode", self.mode);
        init.with_headers(headers);
        let options = web_sys::RequestInit::from(&init);
        if !self.cf.is_undefined() && !self.cf.is_null() {
            Reflect::set(options.as_ref(), &JsValue::from_str("cf"), &self.cf)?;
        }
        Ok(web_sys::Request::new_with_str_and_init(url.as_str(), &options)?.into())
    }

    /// The reference's `/v1/ping` action: the first ping stores the counter
    /// and timestamp, emits `projects.<id>.ping`, and every call answers the
    /// plain-text body the GraphQL resolver passes through unchanged.
    async fn ping(&self) -> async_graphql::Result<Value> {
        let db = self.env.d1("PLATFORM").map_err(|_| internal())?;
        if self.project == "console" {
            return Err(async_graphql::Error::new(PROJECT_NOT_FOUND));
        }
        let count = db
            .prepare(
                "SELECT coalesce(json_extract(project_metadata,'$.pingCount'),0) AS count
                 FROM platform_projects WHERE id=?1",
            )
            .bind_refs([&D1Type::Text(&self.project)].into_iter())
            .map_err(|_| internal())?
            .first::<i64>(Some("count"))
            .await
            .map_err(|_| internal())?;
        let Some(count) = count else { return Err(async_graphql::Error::new(PROJECT_NOT_FOUND)) };
        if count == 0 {
            let stamp = crate::account::iso(Date::now().as_millis() as i64).map_err(|_| internal())?;
            let event = format!("projects.{}.ping", self.project);
            let resource = format!("project/{}", self.project);
            db.batch(vec![
                db.prepare(
                    "UPDATE platform_projects
                     SET project_metadata=json_set(project_metadata,'$.pingCount',1,'$.pingedAt',?2)
                     WHERE id=?1",
                )
                .bind_refs([&D1Type::Text(&self.project), &D1Type::Text(&stamp)].into_iter())
                .map_err(|_| internal())?,
                db.prepare(
                    "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
                     SELECT ?1,'',?2,'',?3,
                            json_object('$id',id,'name',coalesce(display_name,''),'pingCount',1,'pingedAt',?4),?4
                     FROM platform_projects WHERE id=?1",
                )
                .bind_refs(
                    [
                        &D1Type::Text(&self.project),
                        &D1Type::Text(&event),
                        &D1Type::Text(&resource),
                        &D1Type::Text(&stamp),
                    ]
                    .into_iter(),
                )
                .map_err(|_| internal())?,
            ])
            .await
            .map_err(|_| internal())?;
        }
        self.effects.lock().await.sent.get_or_insert(Sent {
            status: 200,
            headers: vec![("content-type".to_owned(), "text/plain; charset=utf-8".to_owned())],
            body: b"Pong!".to_vec(),
        });
        Ok(Value::Null)
    }
}

/// A path segment is textual even when the GraphQL argument is an `Int` (the
/// video stream index) or another scalar: the reference interpolates the PHP
/// value into the route path.
fn path_argument(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(value) => Some(value.clone()),
        Value::Number(value) => Some(value.to_string()),
        Value::Bool(value) => Some(value.to_string()),
        _ => None,
    }
}

fn internal() -> async_graphql::Error {
    async_graphql::Error::new("An internal server error occurred.")
}
