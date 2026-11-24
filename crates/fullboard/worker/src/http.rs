use serde::Serialize;
use serde_json::json;
use worker::{Response, Result, Url};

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
