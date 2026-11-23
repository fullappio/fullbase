use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use worker::{
    Env, Headers, Request, Response, Result,
    d1::{D1Database, D1Type},
    js_sys::{Array, Function, Object, Promise, Reflect, Uint8Array},
    wasm_bindgen::{JsCast, JsValue},
    wasm_bindgen_futures::JsFuture,
};

use crate::{
    http, identifiers,
    worker_bundle::{self, Bundle, Module},
};

pub(crate) struct Deployment<'a> {
    pub project: &'a str,
    pub kind: &'a str,
    pub resource: &'a str,
    pub resource_sequence: &'a str,
    pub id: &'a str,
    pub sequence: &'a str,
}

#[derive(Deserialize)]
struct PublishedBundle {
    digest: String,
    byte_length: u32,
}

impl Deployment<'_> {
    pub async fn fetch(&self, request: &Request, env: &Env, db: &D1Database) -> Result<Response> {
        let selected = db.prepare(
            "SELECT digest,byte_length FROM platform_compute_worker_bundles
             WHERE (project_id,resource_kind,resource_id,resource_sequence,deployment_id,deployment_sequence)
                =(?1,?2,?3,?4,?5,?6)"
        ).bind_refs(
            [self.project,self.kind,self.resource,self.resource_sequence,self.id,self.sequence].map(D1Type::Text).iter()
        )?.first::<PublishedBundle>(None).await?;
        let Some(selected) = selected else {
            return http::error(501, "general_service_unavailable", "The deployment does not have a compatible Worker bundle.");
        };
        let key = worker_bundle::object_key(self.project, self.kind, self.resource, self.id, &selected.digest);
        let object = env.bucket("BUILDS")?.get(key).execute().await?;
        let Some(object) = object.filter(|object| object.size() == u64::from(selected.byte_length)) else {
            return unavailable();
        };
        let Some(body) = object.body() else { return unavailable() };
        let bytes = body.bytes().await?;
        if format!("{:x}", Sha256::digest(&bytes)) != selected.digest {
            return unavailable();
        }
        let bundle = Bundle::parse(&bytes).map_err(worker::Error::RustError)?;
        let id = identifiers::unique()?;
        let forwarded = forwarded_request(request, &id)?;
        let Ok(mut response) = invoke(env, bundle, &forwarded).await else {
            return http::error(502, "general_service_unavailable", "The deployment Worker did not return a response.");
        };
        if self.kind == "function" {
            response.headers_mut().set("X-Appwrite-Execution-Id", &id)?;
        }
        response.headers_mut().set("CDN-Cache-Control", "no-store")?;
        Ok(response)
    }
}

fn unavailable() -> Result<Response> {
    http::error(503, "general_service_unavailable", "The deployment Worker bundle is unavailable.")
}

fn forwarded_request(request: &Request, execution: &str) -> Result<Request> {
    let mut forwarded = request.clone_mut()?;
    let headers = forwarded.headers_mut()?;
    let reserved = headers.keys().filter(|key| key.starts_with("x-appwrite-")).collect::<Vec<_>>();
    for name in reserved {
        headers.delete(&name)?;
    }
    if let Some(cookies) = headers.get("Cookie")? {
        let cookies = cookies
            .split(';')
            .map(str::trim)
            .filter(|pair| {
                pair.split_once('=').is_some_and(|(name, _)| name.trim() != "a_jwt_console" && !name.trim().starts_with("a_session_"))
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
    headers.set("X-Appwrite-Trigger", "http")?;
    Ok(forwarded)
}

async fn invoke(env: &Env, bundle: Bundle, request: &Request) -> Result<Response> {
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
    set(&code, "compatibilityDate", &JsValue::from_str("2026-11-19"))?;
    set(&code, "compatibilityFlags", &flags)?;
    set(&code, "mainModule", &JsValue::from(bundle.main_module))?;
    set(&code, "modules", &modules)?;
    set(&code, "globalOutbound", &JsValue::NULL)?;
    let binding = Reflect::get(env, &JsValue::from_str("COMPUTE_LOADER"))?;
    let worker = method(&binding, "load")?.call1(&binding, &code)?;
    let entrypoint = method(&worker, "getEntrypoint")?.call0(&worker)?;
    let pending = method(&entrypoint, "fetch")?.call1(&entrypoint, request.inner())?;
    let returned = JsFuture::from(Promise::resolve(&pending)).await?;
    let response = Response::from(returned.dyn_into::<web_sys::Response>().map_err(worker::Error::from)?);
    let headers = Headers::new();
    for (name, value) in response.headers().entries() {
        if !name.starts_with("x-appwrite-") {
            headers.append(&name, &value)?;
        }
    }
    Ok(response.with_headers(headers))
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
