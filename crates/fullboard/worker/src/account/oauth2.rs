use percent_encoding::percent_decode_str;
use serde_json::{Map, Value};
use std::borrow::Cow;
use worker::{Env, Method, Request, Response, Result, Url, url::form_urlencoded};

use crate::{origin, project::oauth_provider_ids};

use super::{body_bytes, input_named_fields, invalid_parameter};

pub(super) mod apple;
pub(super) mod complete;
pub(super) use complete::provider::{inline_token_photo, profile_photo};
mod pkce;
pub(super) mod start;
pub(super) mod transport;
pub(crate) use start::prune;

const CALLBACK: &str = "/v1/account/sessions/oauth2/callback/";
const SESSION: &str = "/v1/account/sessions/oauth2";
const CACHE_CONTROL: &str = "no-store, no-cache, must-revalidate, max-age=0";
const CALLBACK_FIELDS: [(&str, usize); 5] =
    [("code", 2048), ("state", 2560), ("error", 2048), ("error_description", 2048), ("device_id", 256)];

fn form_component(value: &str) -> String {
    let encoded = form_urlencoded::Serializer::new(String::new()).append_pair("", value).finish();
    encoded.strip_prefix('=').unwrap_or_default().to_owned()
}

pub(super) fn vipps_credentials(client: &str, secret: &str) -> String {
    let encode = |value| form_component(value).replace('*', "%2A");
    format!("{}:{}", encode(client), encode(secret))
}

fn decode_state<'a>(provider: &str, state: &'a str) -> Cow<'a, str> {
    if pkce::encodes_state(provider) {
        return Cow::Owned(pkce::decode_state(state).unwrap_or_default());
    }
    if matches!(provider, "yahoo" | "yandex") && state.contains("&quot;") {
        if serde_json::from_str::<Value>(state).is_err() {
            return Cow::Owned(html_entities(state));
        }
    }
    if provider != "amazon" || state.starts_with('{') {
        return Cow::Borrowed(state);
    }
    let decoded = html_entities(state).replace('+', " ");
    Cow::Owned(percent_decode_str(&decoded).decode_utf8_lossy().into_owned())
}

fn html_entities(value: &str) -> String {
    let mut decoded = String::with_capacity(value.len());
    let mut rest = value;
    while let Some((prefix, suffix)) = rest.split_once('&') {
        decoded.push_str(prefix);
        let entity = suffix
            .as_bytes()
            .iter()
            .take(13)
            .position(|byte| *byte == b';')
            .map(|end| (&suffix[..end], &suffix[end + 1..]));
        let character = entity.and_then(|(entity, _)| match entity {
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "nbsp" => Some('\u{a0}'),
            entity if entity.starts_with("#x") || entity.starts_with("#X") => {
                u32::from_str_radix(&entity[2..], 16).ok().and_then(char::from_u32)
            }
            entity if entity.starts_with('#') => entity[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        });
        if let (Some(character), Some((_, tail))) = (character, entity) {
            decoded.push(character);
            rest = tail;
        } else {
            decoded.push('&');
            rest = suffix;
        }
    }
    decoded.push_str(rest);
    decoded
}

pub(super) fn hosted_gitlab(settings: &Value) -> bool {
    settings["endpoint"]
        .as_str()
        .is_none_or(|endpoint| endpoint.is_empty() || endpoint.trim_end_matches('/') == "https://gitlab.com")
}

pub(super) fn microsoft_endpoint(settings: &Value, operation: &str) -> Option<Url> {
    let tenant = settings["tenantID"].as_str().filter(|tenant| {
        !matches!(*tenant, "" | "." | "..")
            && tenant.len() <= 256
            && tenant.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
    })?;
    let mut endpoint = Url::parse("https://login.microsoftonline.com/").expect("Microsoft OAuth2 origin");
    endpoint.path_segments_mut().ok()?.clear().extend([tenant, "oauth2", "v2.0", operation]);
    Some(endpoint)
}

pub(crate) struct Callback<'a> {
    provider: &'a str,
    project: &'a str,
}

impl<'a> Callback<'a> {
    pub(crate) fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        if !matches!(method, Method::Get | Method::Post) {
            return None;
        }
        let tail = path.strip_prefix(CALLBACK)?;
        let (provider, project) = tail.split_once('/')?;
        (!provider.is_empty() && !project.is_empty() && !project.contains('/')).then_some(Self { provider, project })
    }

    pub(super) async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        let provider = percent_decode_str(self.provider).decode_utf8().unwrap_or_default();
        let project = percent_decode_str(self.project).decode_utf8().unwrap_or_default();
        if !oauth_provider_ids().iter().any(|id| id == provider.as_ref()) {
            return invalid_parameter(
                "provider",
                &format!("Value must be one of ({})", oauth_provider_ids().join(", ")),
            );
        }
        if project.is_empty() || project.chars().count() > 1024 {
            return invalid_parameter("projectId", "Value must be a valid string and no longer than 1024 chars");
        }
        let mut params = match callback_params(request).await? {
            Ok(params) => params,
            Err(response) => return Ok(response),
        };
        if let Some(response) = validate_fields(&params)? {
            return Ok(response);
        }
        params.shift_remove("projectId");
        params.insert("project".into(), Value::String(project.into_owned()));
        let mut destination = request_origin(request, env)?;
        destination.set_path(&format!("{SESSION}/{provider}/redirect"));
        {
            let mut query = destination.query_pairs_mut();
            for (key, value) in params {
                append_param(&mut query, &key, value);
            }
        }
        redirect(destination.as_str())
    }
}

fn validate_fields(params: &Map<String, Value>) -> Result<Option<Response>> {
    for (field, limit) in CALLBACK_FIELDS {
        if params.get(field).is_some_and(|value| !value.as_str().is_some_and(|text| text.chars().count() <= limit)) {
            return invalid_parameter(field, &format!("Value must be a valid string and no longer than {limit} chars"))
                .map(Some);
        }
    }
    Ok(None)
}

async fn callback_params(request: &mut Request) -> Result<std::result::Result<Map<String, Value>, Response>> {
    if request.method() == Method::Get {
        return Ok(Ok(query_params(&request.url()?)));
    }
    if request.inner().body().is_none() {
        return Ok(Ok(Map::new()));
    }
    let content_type = request.headers().get("content-type")?.unwrap_or_default();
    let media = content_type.split(';').next().unwrap_or_default().trim();
    if media.eq_ignore_ascii_case("multipart/form-data") {
        return input_named_fields(
            request,
            &["code", "state", "error", "error_description", "device_id", "user", "id_token", "session_state", "iss"],
            16_384,
        )
        .await;
    }
    let bytes = match body_bytes(request, 16_384).await? {
        Ok(bytes) => bytes,
        Err(response) => return Ok(Err(response)),
    };
    if media.eq_ignore_ascii_case("application/x-www-form-urlencoded") {
        return Ok(Ok(form_urlencoded::parse(&bytes)
            .map(|(key, value)| (key.into_owned(), Value::String(value.into_owned())))
            .collect()));
    }
    if media.eq_ignore_ascii_case("application/json") {
        return Ok(Ok(serde_json::from_slice(&bytes).unwrap_or_default()));
    }
    Ok(Ok(Map::new()))
}

fn query_params(url: &Url) -> Map<String, Value> {
    url.query_pairs().map(|(key, value)| (key.into_owned(), Value::String(value.into_owned()))).collect()
}

fn append_param(query: &mut form_urlencoded::Serializer<'_, worker::url::UrlQuery<'_>>, key: &str, value: Value) {
    match value {
        Value::Null => (),
        Value::String(text) => {
            query.append_pair(key, &text);
        }
        Value::Bool(value) => {
            query.append_pair(key, if value { "1" } else { "0" });
        }
        Value::Number(number) => {
            query.append_pair(key, &number.to_string());
        }
        Value::Array(items) => {
            for (index, item) in items.into_iter().enumerate() {
                append_param(query, &format!("{key}[{index}]"), item);
            }
        }
        Value::Object(fields) => {
            for (name, field) in fields {
                append_param(query, &format!("{key}[{name}]"), field);
            }
        }
    }
}

fn request_origin(request: &Request, env: &Env) -> Result<Url> {
    let mut url = request.url()?;
    let scheme =
        if origin::variable(env, "_APP_OPTIONS_FORCE_HTTPS").as_deref() == Some("disabled") { "http" } else { "https" };
    url.set_scheme(scheme).map_err(|()| worker::Error::RustError("invalid OAuth2 callback scheme".to_owned()))?;
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

fn redirect(destination: &str) -> Result<Response> {
    let mut response = Response::empty()?.with_status(301);
    let headers = response.headers_mut();
    headers.set("Location", destination)?;
    headers.set("Cache-Control", CACHE_CONTROL)?;
    headers.set("Pragma", "no-cache")?;
    Ok(response)
}
