use serde::Serialize;
use serde_json::json;
use worker::{Env, Headers, Request, Response, Result, Url};

use crate::compat;
use crate::observability::{ErrorCategory, REQUEST_ID_HEADER, Timer, error_log};

pub const API_VERSION: &str = "2.7.2";

pub fn registered_redirect(value: &str, hosts: &[String]) -> Option<Url> {
    if value.len() > 2048 {
        return None;
    }
    // Url::parse normalizes backslashes and accepts an empty userinfo marker,
    // while the reference rejects both before it validates the host. Check the
    // raw authority so an accepted redirect stays the URL the browser sees.
    if !normalized_authority(value) {
        return None;
    }
    let url = Url::parse(value).ok()?;
    if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let host = url.host_str()?;
    hosts.iter().any(|allowed| matches_host(allowed, host)).then_some(url)
}

fn normalized_authority(value: &str) -> bool {
    let Some((_, rest)) = value.split_once("://") else { return false };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    !authority.is_empty() && !authority.bytes().any(|byte| byte.is_ascii_control() || matches!(byte, b'\\' | b'@'))
}

fn matches_host(allowed: &str, host: &str) -> bool {
    if allowed.eq_ignore_ascii_case(host) {
        return true;
    }
    let Some(base) = allowed.strip_prefix("*.").filter(|base| !base.is_empty()) else { return false };
    host.len() > base.len() + 1
        && host.as_bytes()[host.len() - base.len() - 1] == b'.'
        && host.as_bytes()[host.len() - base.len()..].eq_ignore_ascii_case(base.as_bytes())
}

pub fn json_response(data: &impl Serialize) -> Result<Response> {
    let mut response = Response::from_json(data)?;
    response.headers_mut().set("Content-Type", "application/json; charset=UTF-8")?;
    Ok(response)
}

/// Negotiates `X-Appwrite-Response-Format` for a route handler.
///
/// `handle_request` negotiates the same value for the `X-Appwrite-Warning` header; a handler
/// re-reads it because Cloudflare's `Request` carries no extensions.
pub fn format_plan(request: &Request, env: &Env) -> Result<compat::Plan> {
    let header = request.headers().get("x-appwrite-response-format")?;
    let default = env.var("_APP_SYSTEM_RESPONSE_FORMAT").ok().map(|value| value.to_string());
    Ok(compat::Plan::negotiate(header.as_deref(), default.as_deref(), API_VERSION))
}

/// Serializes `data` after applying the response filters `selection` carries.
///
/// `model` is the reference model name (`project`, `userList`, `migration`, …). With no
/// requested format the selection is empty and the body is serialized exactly as
/// [`json_response`] does.
pub fn json_response_shaped(
    selection: compat::Selection,
    model: &str,
    context: &compat::Context<'_>,
    data: &impl Serialize,
) -> Result<Response> {
    if !selection.shapes_response() {
        return json_response(data);
    }
    let mut value = serde_json::to_value(data)?;
    compat::shape_response_selected(selection, model, &mut value, context);
    json_response(&value)
}

/// The `general_query_invalid` response a request-filter rejection maps to.
pub fn request_error(error: compat::RequestError) -> Result<Response> {
    match error {
        compat::RequestError::InvalidQuery(message) => error(400, "general_query_invalid", &message),
    }
}

pub fn route_not_found() -> Result<Response> {
    error(
        404,
        "general_route_not_found",
        "Route not found. Please ensure the endpoint is configured correctly and that the API route is valid for this SDK version. Refer to the API docs for more details.",
    )
}

pub fn error(status: u16, kind: &str, message: &str) -> Result<Response> {
    // A wrong internal status must not turn into a runtime exception with a
    // stack trace; the reference only publishes 4xx/5xx error bodies.
    let status = if (400..=599).contains(&status) { status } else { 500 };
    let mut response = json_response(&json!({
        "message": message,
        "code": status,
        "type": kind,
        "version": API_VERSION
    }))?
    .with_status(status);
    let headers = response.headers_mut();
    headers.set("cache-control", "no-cache, no-store, must-revalidate")?;
    headers.set("expires", "0")?;
    headers.set("pragma", "no-cache")?;
    Ok(response)
}

/// Emits the one structured line a 5xx response gets; other statuses are
/// silent. This is the only place in the request path that writes an error to
/// the console, so a response dispatched once cannot be logged twice.
pub fn log_server_error(
    route: &str,
    method: &str,
    status: u16,
    request_id: &str,
    timer: Timer,
    category: ErrorCategory,
) {
    let duration_ms = timer.elapsed_ms(worker::Date::now().as_millis());
    if let Some(line) = server_error_line(route, method, status, request_id, duration_ms, category) {
        // One pre-formatted argument: a `{` or `}` in a future field is data,
        // never a format placeholder.
        worker::console_error!("{line}");
    }
}

/// The line [`log_server_error`] prints, built without a runtime call so the
/// seven-field contract stays testable on the host.
pub fn server_error_line(
    route: &str,
    method: &str,
    status: u16,
    request_id: &str,
    duration_ms: u64,
    category: ErrorCategory,
) -> Option<String> {
    error_log(route, method, status, request_id, duration_ms, category)
}

/// The correlation header every response carries, success or error, so a
/// client can tie the answer to the structured line that names the same id.
pub fn request_id_header(request_id: &str) -> (&'static str, &str) {
    (REQUEST_ID_HEADER, request_id)
}

/// Adds the correlation header to a response.
///
/// A response produced by a subrequest carries an immutable `Headers` object:
/// the realtime and MQTT Durable Object upgrades and the function domain
/// forward do. A direct write fails there, so the fallback rebuilds the
/// response around a mutable copy of the same headers and body. Status,
/// websocket and body encoding travel with the builder, so an upgrade keeps
/// its socket.
pub fn with_request_id(mut response: Response, request_id: &str) -> Result<Response> {
    let (name, value) = request_id_header(request_id);
    if response.headers_mut().set(name, value).is_ok() {
        return Ok(response);
    }
    let headers = mutable_headers(response.headers(), name, value)?;
    let (builder, body) = response.into_parts();
    Ok(builder.with_headers(headers).body(body))
}

/// A mutable copy of an immutable header set, with the correlation header set.
/// `entries()` joins repeated `Set-Cookie` values into one string, so those are
/// read back one by one; a browser cannot split a joined cookie.
fn mutable_headers(headers: &Headers, name: &str, value: &str) -> Result<Headers> {
    let copy = Headers::new();
    for (key, existing) in headers.entries() {
        if !key.eq_ignore_ascii_case("set-cookie") {
            copy.append(&key, &existing)?;
        }
    }
    for cookie in headers.get_all("set-cookie")? {
        copy.append("set-cookie", &cookie)?;
    }
    copy.set(name, value)?;
    Ok(copy)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "proof-request-0001";

    #[test]
    fn server_error_line_has_the_seven_field_contract() {
        let line = server_error_line("/v1/health/geo", "GET", 500, ID, 7, ErrorCategory::Internal)
            .expect("500 is a server error");
        assert_eq!(
            line,
            concat!(
                r#"{"event":"http_error","route":"/v1/health/geo","method":"GET","status":500,"#,
                r#""request_id":"proof-request-0001","duration_ms":7,"error_category":"internal"}"#
            )
        );
        let fields: serde_json::Value = serde_json::from_str(&line).expect("valid JSON");
        assert_eq!(fields.as_object().expect("object").len(), 7);
        assert_eq!(fields["event"], "http_error");
        assert_eq!(fields["route"], "/v1/health/geo");
        assert_eq!(fields["method"], "GET");
        assert_eq!(fields["status"], 500);
        assert_eq!(fields["request_id"], ID);
        assert_eq!(fields["error_category"], "internal");
    }

    #[test]
    fn server_error_line_is_silent_below_500() {
        for status in [100, 200, 201, 204, 301, 400, 401, 403, 404, 429, 499] {
            assert_eq!(
                server_error_line("/v1/health", "GET", status, ID, 1, ErrorCategory::Internal),
                None,
                "{status}"
            );
        }
        for status in [500, 502, 503, 504, 599] {
            assert!(
                server_error_line("/v1/health", "GET", status, ID, 1, ErrorCategory::Internal).is_some(),
                "{status}"
            );
        }
    }

    #[test]
    fn server_error_line_drops_query_values_and_unsafe_ids() {
        let line = server_error_line(
            "/v1/account/sessions?token=synthetic-secret&email=proof%40example.test#frag",
            "POST",
            503,
            "bad id with spaces",
            0,
            ErrorCategory::Internal,
        )
        .expect("503 is a server error");
        let fields: serde_json::Value = serde_json::from_str(&line).expect("valid JSON");
        assert_eq!(fields["route"], "/v1/account/sessions");
        assert_eq!(fields["request_id"], "req_unknown");
        for raw in ["synthetic-secret", "proof%40example.test", "bad id with spaces", "?"] {
            assert!(!line.contains(raw), "{raw:?} leaked in {line:?}");
        }
    }

    #[test]
    fn success_and_error_share_the_request_id_header() {
        let id = crate::observability::request_id(Some("proof-success-0001"), None);
        let (name, value) = request_id_header(&id);
        assert_eq!(name, "x-request-id");
        assert_eq!(value, "proof-success-0001");

        // The 5xx line carries the exact value the same response header will
        // carry; the status only decides whether the line exists.
        let line = server_error_line("/v1/health/geo", "GET", 500, value, 3, ErrorCategory::Internal)
            .expect("500 is a server error");
        let fields: serde_json::Value = serde_json::from_str(&line).expect("valid JSON");
        assert_eq!(fields["request_id"], value);
        assert_eq!(request_id_header(&id), (name, value));
    }
}
