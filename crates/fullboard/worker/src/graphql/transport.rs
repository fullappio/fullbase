use std::collections::{BTreeMap, BTreeSet};

use async_graphql::Request as GraphRequest;
use futures_util::StreamExt;
use serde_json::{Map, Value, json};
use worker::{
    FormEntry, Method, Request, RequestInit, Response, Result, Url,
    js_sys::{Array, Uint8Array},
    web_sys,
};

use crate::{http, identifiers};

use super::{MAX_INPUT, MAX_UPLOAD, schema::Route};

const MAX_UPLOAD_FIELDS: usize = 10;

pub(super) struct Upload {
    name: String,
    content: String,
    bytes: Vec<u8>,
}

type Uploads = BTreeMap<String, Upload>;
type Parsed = Result<std::result::Result<(Value, Uploads), Response>>;

pub(super) async fn read(request: &mut Request, url: &Url) -> Parsed {
    if request.method() == Method::Get {
        let mut query = Map::new();
        for (name, value) in url.query_pairs() {
            match name.as_ref() {
                "query" | "operationName" => {
                    if value.len() > MAX_INPUT {
                        return oversized();
                    }
                    if name.as_ref() == "operationName" && value.is_empty() {
                        continue;
                    }
                    query.insert(name.into_owned(), Value::String(value.into_owned()));
                }
                "variables" if !value.is_empty() => {
                    if value.len() > MAX_INPUT {
                        return oversized();
                    }
                    query.insert("variables".into(), serde_json::from_str(&value).unwrap_or(Value::Null));
                }
                _ => {}
            }
        }
        return Ok(Ok((Value::Object(query), Uploads::new())));
    }

    let content = request.headers().get("content-type")?.unwrap_or_default();
    let media = content.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    let sdk = request.headers().get("x-sdk-graphql")?.as_deref() == Some("true");
    let multipart = media == "multipart/form-data";
    let limit = if multipart { MAX_UPLOAD + MAX_INPUT } else { MAX_INPUT };
    if request
        .headers()
        .get("content-length")?
        .and_then(|value| value.parse::<usize>().ok())
        .is_some_and(|size| size > limit)
    {
        return oversized();
    }
    if request.inner().body().is_none() {
        return Ok(Ok((Value::Null, Uploads::new())));
    }
    let mut bytes = Vec::new();
    let mut stream = request.stream()?;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if chunk.len() > limit - bytes.len() {
            return oversized();
        }
        bytes.extend_from_slice(&chunk);
    }
    if multipart {
        return multipart_read(url, &content, bytes).await;
    }
    if media == "application/graphql" {
        return match String::from_utf8(bytes) {
            Ok(source) => Ok(Ok((json!({"query":source}), Uploads::new()))),
            Err(_) => invalid("Invalid GraphQL document encoding."),
        };
    }
    if media == "application/x-www-form-urlencoded" {
        let mut source = url.clone();
        let Ok(body) = String::from_utf8(bytes) else {
            return invalid("Invalid GraphQL form body.");
        };
        source.set_query(Some(&body));
        let mut payload = Map::new();
        for (key, value) in source.query_pairs() {
            match key.as_ref() {
                "query" | "operationName" => {
                    if value.is_empty() && key.as_ref() == "operationName" {
                        continue;
                    }
                    payload.insert(key.into_owned(), Value::String(value.into_owned()));
                }
                "variables" => {
                    payload.insert("variables".into(), serde_json::from_str(&value).unwrap_or(Value::Null));
                }
                _ => {}
            }
        }
        return Ok(Ok((Value::Object(payload), Uploads::new())));
    }
    let mut payload = if bytes.is_empty() {
        Value::Null
    } else if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
        value
    } else {
        return invalid("Invalid JSON object");
    };
    if sdk {
        payload = payload.get_mut("query").map(Value::take).unwrap_or(Value::Null);
        if !(payload.is_array() || payload.is_object() || payload.is_null()) {
            return invalid(
                "The query must be a JSON object or an array of JSON objects, such as {\"query\": \"...\", \"variables\": {}}.",
            );
        }
    }
    Ok(Ok((payload, Uploads::new())))
}

fn oversized() -> Parsed {
    Ok(Err(http::error(413, "general_payload_too_large", "The request body exceeds the allowed size")?))
}

fn invalid(message: &str) -> Parsed {
    Ok(Err(http::error(400, "general_argument_invalid", message)?))
}

pub(super) fn batch(wire: Value, max: usize) -> Result<std::result::Result<Vec<GraphRequest>, Response>> {
    let values = match wire {
        Value::Array(values) => values,
        Value::Null => Vec::new(),
        value => vec![value],
    };
    let missing = || http::error(400, "graphql_no_query", "Param \"query\" is not optional.");
    if values.is_empty() {
        return Ok(Err(missing()?));
    }
    if values.len() > max {
        return Ok(Err(http::error(400, "graphql_too_many_queries", "Too many queries.")?));
    }
    let mut operations = Vec::with_capacity(values.len());
    for mut item in values {
        if item.get("query").and_then(Value::as_str).is_none_or(|query| query.is_empty() || query == "0") {
            return Ok(Err(missing()?));
        }
        // Null is valid in the PHP transport and means variables were omitted.
        if let Some(object) = item.as_object_mut()
            && object.get("variables").is_some_and(Value::is_null)
        {
            object.remove("variables");
        }
        match serde_json::from_value(item) {
            Ok(request) => operations.push(request),
            Err(_) => {
                return Ok(Err(http::error(400, "general_argument_invalid", "Invalid GraphQL request arguments.")?));
            }
        }
    }
    Ok(Ok(operations))
}

async fn multipart_read(url: &Url, content_type: &str, bytes: Vec<u8>) -> Parsed {
    let mut init = RequestInit::new();
    init.with_method(Method::Post);
    init.headers.set("content-type", content_type)?;
    init.with_body(Some(Uint8Array::from(bytes.as_slice()).into()));
    drop(bytes);
    let mut request = Request::new_with_init(url.as_str(), &init)?;
    let invalid_form = || invalid("Invalid GraphQL multipart request.");
    let Ok(form) = request.form_data().await else { return invalid_form() };
    let (Some(ops), Some(map)) = (form.get_field("operations"), form.get_field("map")) else { return invalid_form() };
    if ops.len().saturating_add(map.len()) > MAX_INPUT {
        return oversized();
    }
    let (Ok(mut payload), Ok(mapping)) =
        (serde_json::from_str::<Value>(&ops), serde_json::from_str::<BTreeMap<String, Vec<String>>>(&map))
    else {
        return invalid_form();
    };
    if mapping.len() > MAX_UPLOAD_FIELDS {
        return oversized();
    }
    let mut uploads = BTreeMap::new();
    let mut destinations = BTreeSet::new();
    let mut total = 0usize;
    for (uploaded, paths) in mapping {
        let Some(FormEntry::File(file)) = form.get(&uploaded) else { return invalid_form() };
        total = total.saturating_add(file.size());
        if total > MAX_UPLOAD || paths.is_empty() || paths.len() > MAX_UPLOAD_FIELDS {
            return oversized();
        }
        let token = identifiers::mutation_token()?;
        for path in paths {
            if !destinations.insert(path.clone()) {
                return invalid_form();
            }
            let Some(destination) = file_location(&mut payload, &path) else { return invalid_form() };
            if !destination.is_null() {
                return invalid_form();
            }
            *destination = Value::String(token.clone());
        }
        uploads.insert(token, Upload { name: file.name(), content: file.type_(), bytes: file.bytes().await? });
    }
    Ok(Ok((payload, uploads)))
}

fn file_location<'a>(payload: &'a mut Value, path: &str) -> Option<&'a mut Value> {
    let mut steps = path.split('.');
    let first = steps.next()?;
    let operation = if payload.is_array() {
        let index = first.parse::<usize>().ok()?;
        if steps.next()? != "variables" {
            return None;
        }
        payload.get_mut(index)?
    } else {
        if first != "variables" {
            return None;
        }
        payload
    };
    let mut value = operation.get_mut("variables")?;
    let first = steps.next()?;
    value = value.get_mut(first)?;
    for step in steps {
        value = if value.is_array() { value.get_mut(step.parse::<usize>().ok()?)? } else { value.get_mut(step)? };
    }
    Some(value)
}

pub(super) fn upload_body(route: &Route, args: &Map<String, Value>, uploads: &Uploads) -> Result<web_sys::FormData> {
    let form = web_sys::FormData::new()?;
    for (name, value) in args {
        if route.args.get(name).is_some_and(|argument| argument.graphql_type.trim_end_matches('!') == "InputFile")
            && !value.is_null()
        {
            let file = value
                .as_str()
                .and_then(|token| uploads.get(token))
                .ok_or_else(|| worker::Error::RustError("InputFile requires a mapped multipart upload".into()))?;
            let content = Array::of1(&Uint8Array::from(file.bytes.as_slice()));
            let properties = web_sys::BlobPropertyBag::new();
            properties.set_type(&file.content);
            let blob = web_sys::Blob::new_with_u8_array_sequence_and_options(&content, &properties)?;
            form.append_with_blob_and_filename(name, &blob, &file.name)?;
        } else {
            let mut values = Vec::new();
            query_argument(&mut |key, value| values.push((key.to_owned(), value.to_owned())), name, value);
            for (name, value) in values {
                form.append_with_str(&name, &value)?;
            }
        }
    }
    Ok(form)
}

pub(super) fn query_argument(append: &mut impl FnMut(&str, &str), key: &str, value: &Value) {
    match value {
        Value::Null => {}
        Value::String(text) => append(key, text),
        Value::Array(items) => {
            for item in items {
                query_argument(append, &format!("{key}[]"), item);
            }
        }
        value => append(key, &value.to_string()),
    }
}

pub(super) async fn response_json(response: &mut Response, limit: usize) -> Result<Value> {
    Ok(serde_json::from_slice(&response_bytes(response, limit).await?)?)
}

pub(super) async fn response_bytes(response: &mut Response, limit: usize) -> Result<Vec<u8>> {
    match response.body() {
        worker::ResponseBody::Body(bytes) => {
            if bytes.len() > limit {
                return Err(worker::Error::RustError("GraphQL REST result exceeds the size limit".into()));
            }
            return Ok(bytes.to_vec());
        }
        worker::ResponseBody::Empty => return Ok(Vec::new()),
        worker::ResponseBody::Stream(_) => {}
    }
    let mut size = 0usize;
    let mut bytes = Vec::new();
    let mut stream = response.stream()?;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        size = size.saturating_add(chunk.len());
        if size > limit {
            return Err(worker::Error::RustError("GraphQL REST result exceeds the size limit".into()));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
