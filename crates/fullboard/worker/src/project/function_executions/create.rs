use std::time::Duration;

use chrono::Timelike;
use futures_util::{
    StreamExt,
    future::{Either, select},
};
use serde::Deserialize;
use serde_json::{Value, json};
use worker::{
    Date, Delay, Env, Headers, Method, Request, RequestInit, Response, ResponseBody, Result,
    d1::{D1Database, D1Type},
    wasm_bindgen::JsValue,
};

use super::{GRANTED, Grant, MEMBER_ACTIVE, jobs, private_json, public_headers};
use crate::{
    access::Denial,
    account::{input_with_limit, invalid_parameter},
    collections::decode_id,
    compute_runtime::{self, Deployment},
    http, identifiers, permissions,
};

pub(super) const LIMIT: usize = 10 * 1024 * 1024;
const REQUEST_HEADERS: &[&str] = &["content-type", "agent", "content-length", "host", "x-appwrite-client-ip"];
pub(super) const RESPONSE_HEADERS: &[&str] = &["content-type", "content-length"];

/// The allowlisted response headers an execution records. The Open Runtimes
/// server answers a buffered response with its `content-length`, which the
/// executor passes on and the reference stores
/// (FUNCTION_ALLOWLIST_HEADERS_RESPONSE); a Worker `Response` built from a
/// body does not expose that header, so it is derived from the body read.
pub(super) fn recorded_headers(headers: &Headers, body: &str) -> Vec<Value> {
    let mut recorded = public_headers(headers, RESPONSE_HEADERS);
    if !recorded
        .iter()
        .any(|header| header["name"].as_str().is_some_and(|name| name.eq_ignore_ascii_case("content-length")))
    {
        recorded.push(json!({"name":"content-length","value":body.len().to_string()}));
    }
    recorded
}
const EXECUTE: &str = "r.enabled=1 AND EXISTS (
      SELECT 1 FROM json_each(r.execute_roles) configured_role
      JOIN json_each(?2,'$.roles') role ON role.value=configured_role.value
    ) AND (json_extract(?2,'$.guest')=1 OR ";

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    body: Option<String>,
    path: Option<String>,
    method: Option<String>,
    headers: Option<Value>,
    #[serde(rename = "async")]
    asynchronous: Option<Value>,
    scheduled_at: Option<String>,
}

#[derive(Deserialize)]
struct Function {
    source_sequence: String,
    enabled: u8,
    execute_roles: String,
    revision: String,
    version: Option<String>,
    deployment: Option<String>,
    deployment_sequence: Option<String>,
    status: Option<String>,
}

pub(super) async fn respond(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant<'_>,
    raw_function: &str,
    privileged: bool,
) -> Result<Response> {
    let Some(function_id) = decode_id(raw_function) else {
        return invalid_parameter("functionId", "Value is not a valid identifier");
    };
    let input: Input = if request.inner().body().is_none() {
        Input::default()
    } else {
        match input_with_limit(request, 6 * LIMIT + 65_536).await? {
            Ok(input) => input,
            Err(response) => return Ok(response),
        }
    };
    let asynchronous = match &input.asynchronous {
        None => false,
        Some(value) if value == true || value == 1 || value == "true" || value == "1" => true,
        Some(value) if value == false || value == 0 || value == "false" || value == "0" => false,
        _ => return invalid_parameter("async", "Value must be a valid boolean"),
    };
    if !asynchronous && input.scheduled_at.is_some() {
        return http::error(
            400,
            "general_bad_request",
            "Scheduled executions must run asynchronously. Set scheduledAt to a future date, or set async to true.",
        );
    }
    let scheduled = match input.scheduled_at.as_deref() {
        Some(value) => match chrono::DateTime::parse_from_rfc3339(value) {
            Ok(date)
                if date.second() == 0
                    && date.nanosecond() == 0
                    && date.timestamp_millis() >= Date::now().as_millis() as i64 + 60_000 =>
            {
                Some(date)
            }
            _ => {
                return http::error(
                    400,
                    "general_bad_request",
                    "Execution schedule must be a valid date, and at least 1 minute from now",
                );
            }
        },
        None => None,
    };
    let Some(method) = parse_method(input.method.as_deref().unwrap_or("POST")) else {
        return invalid_parameter("method", "Value must be a valid HTTP method");
    };
    let path = input.path.as_deref().unwrap_or("/");
    if path.len() > 2048
        || !path.starts_with('/')
        || path.starts_with("//")
        || path.contains(['\\', '#'])
        || path.chars().any(char::is_control)
    {
        return invalid_parameter("path", "Value must be a relative HTTP path");
    }
    let body = input.body.as_deref().unwrap_or("");
    if body.len() > LIMIT || (!body.is_empty() && matches!(method, Method::Get | Method::Head)) {
        return invalid_parameter("body", "Body exceeds the execution limit or the method does not accept a body");
    }
    let Some(headers) = request_headers(input.headers)? else {
        return invalid_parameter("headers", "Header names or values are invalid or exceed the execution limits");
    };
    let Some(function) = db
        .prepare(
            "SELECT r.source_sequence,r.enabled,r.execute_roles,r.revision,
                json_extract(r.document,'$.version') AS version,
                d.id AS deployment,d.source_sequence AS deployment_sequence,d.status
         FROM platform_compute_resources r LEFT JOIN platform_compute_deployments d
           ON (d.project_id,d.resource_kind,d.resource_id,d.resource_sequence,d.id)=
              (r.project_id,r.kind,r.id,r.source_sequence,r.active_deployment_id)
         WHERE r.project_id=?1 AND r.id=?2 AND r.kind='function'",
        )
        .bind_refs([grant.project, function_id.as_ref()].map(D1Type::Text).iter())?
        .first::<Function>(None)
        .await?
        // Execution is gated by `enabled` for every caller, including a project
        // key: a disabled function must not run. The privileged flag only
        // bypasses the execute-role check below.
        .filter(|function| function.enabled == 1)
    else {
        return http::error(404, "function_not_found", "Function with the requested ID could not be found.");
    };
    // fullbase runs only the v5 contract; a v2 function (only an old import could store
    // one) is refused here rather than recorded as an execution that never ran.
    if function.version.as_deref() == Some("v2") {
        return http::error(
            404,
            "function_runtime_unsupported",
            "This function uses the retired v2 runtime contract. Redeploy it on a v5 runtime.",
        );
    }
    let (Some(deployment_id), Some(deployment_sequence)) = (&function.deployment, &function.deployment_sequence) else {
        return http::error(
            404,
            "deployment_not_found",
            "Deployment not found. Create a deployment before trying to execute a function",
        );
    };
    if function.status.as_deref() != Some("ready") {
        return http::error(
            400,
            "build_not_ready",
            "Build with the requested ID is building and not ready for execution.",
        );
    }
    let proof: Value = serde_json::from_str(grant.proof)?;
    if !privileged {
        let roles: Vec<String> = serde_json::from_str(&function.execute_roles)?;
        if !proof["roles"]
            .as_array()
            .is_some_and(|caller| roles.iter().any(|role| caller.iter().any(|item| item == role)))
        {
            return Denial::Unauthorized.response();
        }
    }
    let deployment = Deployment {
        project: grant.project,
        kind: "function",
        resource: &function_id,
        resource_sequence: &function.source_sequence,
        id: deployment_id,
        sequence: deployment_sequence,
    };
    let bundle = match deployment.prepare(env, db).await? {
        Ok(bundle) => bundle,
        Err(response) => return Ok(response),
    };
    let id = identifiers::unique()?;
    let caller = proof["member"].as_str().unwrap_or_default();
    let trigger = if scheduled.is_some() { "schedule" } else { "http" };
    let mut request = runtime_request(method.clone(), path, headers, &id, trigger, caller)?;
    let began = Date::now().as_millis();
    let stamp = timestamp(began)?;
    let acl = if caller.is_empty() { Vec::new() } else { vec![permissions::format("read", &format!("user:{caller}"))] };
    let mut document = json!({
        "$id":id,"$createdAt":stamp,"$updatedAt":stamp,"$permissions":acl,
        "resourceId":function_id,"resourceType":"functions","deploymentId":deployment_id,"trigger":trigger,
        "status":if scheduled.is_some() {"scheduled"} else if asynchronous {"waiting"} else {"processing"},
        "requestMethod":method.to_string(),"requestPath":path,
        "requestHeaders":public_headers(request.headers(),REQUEST_HEADERS),
        "responseStatusCode":0,"responseHeaders":[],"responseBody":"","logs":"","errors":"","duration":0.0,
        "scheduledAt":scheduled.map(|date| date.to_rfc3339_opts(chrono::SecondsFormat::Millis,false))
    });
    let scopes = grant.scopes()?;
    let processing = document.to_string();
    let reserve = db.prepare(format!(
        "INSERT INTO platform_function_executions(project_id,function_id,function_sequence,id,created_at_ms,source_order,response)
         SELECT r.project_id,r.id,r.source_sequence,?5,?6,?6*1000,?7
         FROM platform_compute_resources r JOIN platform_compute_deployments d
           ON (d.project_id,d.resource_kind,d.resource_id,d.resource_sequence,d.id)=
              (r.project_id,r.kind,r.id,r.source_sequence,r.active_deployment_id)
         WHERE r.project_id=?1 AND r.kind='function' AND r.id=?4 AND r.revision=?8
           AND d.id=?9 AND d.source_sequence=?10 AND d.status='ready'
           AND ({GRANTED} OR ({EXECUTE}{MEMBER_ACTIVE}))) RETURNING id"
    )).bind_refs([
        D1Type::Text(grant.project),D1Type::Text(grant.proof),D1Type::Text(&scopes),D1Type::Text(&function_id),
        D1Type::Text(&id),D1Type::Real(began as f64),D1Type::Text(&processing),D1Type::Text(&function.revision),
        D1Type::Text(deployment_id),D1Type::Text(deployment_sequence)
    ].iter())?;
    if asynchronous {
        let input = jobs::JobInput {
            method: method.to_string(),
            path: path.to_owned(),
            body: body.to_owned(),
            headers: request.headers().entries().filter(|(name, _)| !name.starts_with("x-appwrite-")).collect(),
            user: caller.to_owned(),
            trigger: trigger.to_owned(),
        };
        let due = scheduled.map_or(began as i64, |date| date.timestamp_millis());
        if !jobs::insert(env, db, reserve, grant, &id, due, &input).await? {
            return Denial::Unauthorized.response();
        }
        if due <= began as i64 {
            jobs::announce(env, grant.project, &id).await;
        }
        return Ok(private_json(&document)?.with_status(202));
    }
    let persisted = reserve.first::<String>(Some("id")).await?;
    if persisted.is_none() {
        return Denial::Unauthorized.response();
    }
    let task = async {
        let mut response = compute_runtime::run(env, db, &deployment, bundle, &mut request, body).await?;
        let body = response_text(&mut response).await?;
        Ok::<_, worker::Error>((response, body))
    };
    let (outcome, timeout) = match select(Box::pin(task), Box::pin(Delay::from(Duration::from_secs(30)))).await {
        Either::Left((outcome, _)) => (outcome.ok(), false),
        Either::Right(_) => (None, true),
    };
    let now = Date::now().as_millis();
    let stamp = timestamp(now)?;
    if let Some((response, _)) = &outcome {
        worker::console_log!("compute execution response status {}", response.status_code());
    } else {
        worker::console_log!("compute execution produced no response (timeout={timeout})");
    }
    let status = outcome.as_ref().map_or(500, |(response, _)| response.status_code());
    document["status"] = if status >= 500 { "failed" } else { "completed" }.into();
    document["responseStatusCode"] = status.into();
    document["duration"] = (now.saturating_sub(began) as f64 / 1000.0).into();
    document["$updatedAt"] = stamp.as_str().into();
    if let Some((response, body)) = &outcome {
        document["responseHeaders"] = json!(recorded_headers(response.headers(), body));
    }
    persist_result(db, grant, &function_id, &id, &stamp, &document).await?;
    if timeout {
        return http::error(
            408,
            "function_synchronous_timeout",
            "Synchronous function execution timed out. Use asynchronous execution instead, or ensure the execution duration doesn't exceed 30 seconds.",
        );
    }
    let mut headers = Vec::new();
    if let Some((response, body)) = outcome {
        headers.extend(
            response
                .headers()
                .entries()
                .filter(|(name, _)| !name.starts_with("x-appwrite-"))
                .map(|(name, value)| json!({"name":name,"value":value})),
        );
        document["responseBody"] = body.into();
    }
    headers.push(json!({"name":"x-appwrite-execution-id","value":id}));
    document["responseHeaders"] = headers.into();
    Ok(private_json(&document)?.with_status(201))
}

pub(super) fn parse_method(value: &str) -> Option<Method> {
    match value {
        "GET" => Some(Method::Get),
        "POST" => Some(Method::Post),
        "PUT" => Some(Method::Put),
        "PATCH" => Some(Method::Patch),
        "DELETE" => Some(Method::Delete),
        "OPTIONS" => Some(Method::Options),
        "HEAD" => Some(Method::Head),
        _ => None,
    }
}

pub(super) fn runtime_request(
    method: Method,
    path: &str,
    headers: Headers,
    id: &str,
    trigger: &str,
    user: &str,
) -> Result<Request> {
    // Headers are applied while the request has no body: workerd marks a
    // body-backed Request as used when it is reconstructed for header changes.
    // The body is attached once, after the runtime key, by `compute_runtime::run`.
    let mut config = RequestInit::new();
    config.with_method(method).with_headers(headers);
    let mut request = Request::new_with_init(&format!("https://function.invalid{path}"), &config)?;
    compute_runtime::forwarded_request(&mut request, id, trigger, user)?;
    Ok(request)
}

fn request_headers(value: Option<Value>) -> Result<Option<Headers>> {
    let headers = Headers::new();
    let fields = match value {
        None | Some(Value::Null) => return Ok(Some(headers)),
        Some(Value::Array(values)) if values.is_empty() => return Ok(Some(headers)),
        Some(Value::Object(fields)) if fields.len() <= 100 => fields,
        _ => return Ok(None),
    };
    let mut size = 0;
    for (name, value) in fields {
        if !name.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
            || !name.as_bytes().last().is_some_and(u8::is_ascii_alphanumeric)
            || !name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            || name.to_ascii_lowercase().starts_with("x-appwrite-")
        {
            return Ok(None);
        }
        let value = match value {
            Value::String(text) => text,
            Value::Number(number) => number.to_string(),
            Value::Bool(true) => "1".to_owned(),
            Value::Bool(false) | Value::Null => String::new(),
            _ => return Ok(None),
        };
        size += name.len() + value.len();
        if size >= 16_384
            || value.chars().any(|c| c != '\t' && c.is_ascii_control())
            || headers.set(&name, &value).is_err()
        {
            return Ok(None);
        }
    }
    Ok(Some(headers))
}

pub(super) async fn response_text(response: &mut Response) -> Result<String> {
    let mut bytes = Vec::new();
    match response.body() {
        ResponseBody::Empty => (),
        ResponseBody::Body(body) if body.len() <= LIMIT => bytes.extend_from_slice(body),
        ResponseBody::Body(_) => return Err("execution response exceeds the supported size".into()),
        ResponseBody::Stream(_) => {
            let mut stream = response.stream()?;
            while let Some(chunk) = stream.next().await {
                let chunk = chunk?;
                if bytes.len() + chunk.len() > LIMIT {
                    return Err("execution response exceeds the supported size".into());
                }
                bytes.extend_from_slice(&chunk);
            }
        }
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

async fn persist_result(
    db: &D1Database,
    grant: &Grant<'_>,
    function: &str,
    id: &str,
    stamp: &str,
    output: &Value,
) -> Result<()> {
    let encoded = output.to_string();
    let update = db
        .prepare(
            "UPDATE platform_function_executions SET response=?4 WHERE project_id=?1 AND function_id=?2 AND id=?3
          AND json_extract(response,'$.status')='processing' RETURNING id",
        )
        .bind_refs([grant.project, function, id, &encoded].map(D1Type::Text).iter())?;
    let event = format!("functions.{function}.executions.{id}.create");
    let outbox = db
        .prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT ?1,?2,?3,'','',?4,?5 WHERE changes()=1",
        )
        .bind_refs([grant.project, grant.actor, &event, &encoded, stamp].map(D1Type::Text).iter())?;
    let results = db.batch(vec![update, outbox]).await?;
    if results[0].results::<Value>()?.is_empty() {
        return Err("execution outcome could not be persisted".into());
    }
    Ok(())
}

pub(super) fn timestamp(time: u64) -> Result<String> {
    chrono::DateTime::from_timestamp_millis(time as i64)
        .map(|date| date.to_rfc3339_opts(chrono::SecondsFormat::Millis, false))
        .ok_or_else(|| "invalid execution timestamp".into())
}
