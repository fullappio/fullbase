use worker::{Request, wasm_bindgen, wasm_bindgen::prelude::*, web_sys};

#[wasm_bindgen]
pub fn runtime_gateway_request(
    request: web_sys::Request,
    origin: &str,
    project: &str,
) -> Result<Option<web_sys::Request>, JsValue> {
    let request = Request::from(request);
    let url = request.url()?;
    let headers = request.headers();
    let selected = headers.get("X-Appwrite-Project")?;
    if project.is_empty()
        || url.origin().ascii_serialization() != origin
        || !url.username().is_empty()
        || url.password().is_some()
        || !url.path().starts_with("/v1/")
        || url.path() == "/v1/projects"
        || url.path().starts_with("/v1/projects/")
        || request.inner().method() == "CONNECT"
        || headers.has("Upgrade")?
        || headers.get("X-Appwrite-Mode")?.as_deref() == Some("admin")
        || selected.is_some_and(|id| id != project)
        || url
            .query_pairs()
            .any(|(key, value)| (key == "project" && value != project) || (key == "mode" && value == "admin"))
    {
        return Ok(None);
    }
    let mut forwarded = request.clone_mut()?;
    let headers = forwarded.headers_mut()?;
    headers.delete("Host")?;
    headers.set("X-Appwrite-Project", project)?;
    Ok(Some(web_sys::Request::new_with_request_and_init(forwarded.inner(), &redirect_policy())?))
}

fn redirect_policy() -> web_sys::RequestInit {
    let options = web_sys::RequestInit::new();
    options.set_redirect(web_sys::RequestRedirect::Manual);
    options
}
