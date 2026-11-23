use serde::Serialize;
use serde_json::json;
use worker::{Response, Result, Url};

pub const API_VERSION: &str = "2.7.2";

pub fn registered_redirect(value: &str, hosts: &[String]) -> Option<Url> {
    if value.len() > 2048 {
        return None;
    }
    let url = Url::parse(value).ok()?;
    let host = url.host_str()?;
    if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    hosts
        .iter()
        .any(|allowed| {
            allowed == host
                || allowed.strip_prefix("*.").is_some_and(|base| {
                    host.strip_suffix(base).is_some_and(|prefix| prefix.len() >= 2 && prefix.ends_with('.'))
                })
        })
        .then_some(url)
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
