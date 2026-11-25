//! Site deployment screenshots.
//!
//! A site deployment's preview picture is captured on demand and then served
//! from R2. The route lives on the site's own host, next to the preview
//! authorization route, so the browser can only ever be pointed at the site it
//! is asked to photograph:
//!
//! ```text
//! GET|HEAD /_appwrite/screenshots/{light|dark}.{png|jpg|jpeg}[?width=&height=]
//! ```
//!
//! The capture uses the `BROWSER` binding when the deployment has one. Cloudflare
//! exposes Browser Run either as a binding with a `quickAction` method or as a
//! service binding that speaks HTTP; both shapes are accepted. A deployment
//! without that binding answers the documented capability error,
//! **501 `general_service_unsupported`**, and never probes the site first, so
//! the fallback is deterministic.
//!
//! Captures are written under `site-screenshots/<project>/<site>/<deployment>/`
//! in the `SITES` bucket. The object carries its own metadata (project, site,
//! deployment, theme, dimensions, format, capture time) and the deployment
//! document's `screenshotLight`/`screenshotDark` field names the object, which
//! is the same field the import and activation paths already preserve. Cached
//! objects are served without invoking the browser and answer conditional
//! requests with an `ETag`.
//!
//! # Limits and URL policy
//!
//! The target is always the site root on the rule's own hostname, never a URL
//! supplied by the caller. The host must be a syntactically valid public name:
//! IP literals and the usual private suffixes (`localhost`, `.local`,
//! `.internal`, `.home.arpa`, `.lan`) are refused before the browser is called.
//! Explicit non-HTTP(S) schemes and ports other than 80/443 are refused too.
//! Workers cannot resolve DNS, so a public name whose answer becomes a private
//! address at connect time is the same residual risk documented for the avatar
//! screenshot path; the browser service owns its own egress policy.
//!
//! A capture is bounded by a 15 s navigation timeout, a 25 s wall-clock check
//! and a 10 MiB response limit. Width and height are constrained to
//! 320..=1920 and 180..=1080 CSS pixels. Returned bytes must carry a PNG or JPEG
//! signature and report dimensions no larger than 8192×8192.

use std::{collections::HashMap, net::IpAddr};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use worker::{
    Bucket, Date, Env, Headers, HttpMetadata, Method, Request, RequestInit, RequestRedirect, Response, Result, Url,
    d1::{D1Database, D1Type},
    js_sys,
    wasm_bindgen::{JsCast, JsValue, prelude::wasm_bindgen},
    wasm_bindgen_futures::JsFuture,
};

use super::DomainDeployment;
use crate::http;

const PREFIX: &str = "/_appwrite/screenshots/";
const BINDING: &str = "BROWSER";
const BINDING_ENDPOINT: &str = "https://browser/screenshot";
const DEFAULT_WIDTH: u32 = 1280;
const DEFAULT_HEIGHT: u32 = 720;
const MIN_WIDTH: u32 = 320;
const MAX_WIDTH: u32 = 1920;
const MIN_HEIGHT: u32 = 180;
const MAX_HEIGHT: u32 = 1080;
const MAX_IMAGE_PIXELS: u64 = 8192 * 8192;
const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
const CAPTURE_TIMEOUT_MS: u64 = 15_000;
const CAPTURE_DEADLINE_MS: u64 = 25_000;
const CACHE_SECONDS: u32 = 86_400;
const EDGE_CACHE_SECONDS: u32 = 604_800;
const DEVICE_SCALE_FACTOR: f64 = 1.5;
const JPEG_QUALITY: u8 = 85;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Theme {
    Light,
    Dark,
}

impl Theme {
    fn name(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    fn field(self) -> &'static str {
        match self {
            Self::Light => "screenshotLight",
            Self::Dark => "screenshotDark",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Png,
    Jpeg,
}

impl Format {
    fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
        }
    }

    fn media_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
        }
    }

    /// The value the Browser Run `screenshotOptions.type` field expects.
    fn quick_action_type(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpeg",
        }
    }
}

#[derive(Clone, Copy)]
struct Capture {
    theme: Theme,
    format: Format,
    width: u32,
    height: u32,
}

/// The screenshot route's path prefix. Paths outside the prefix are ordinary
/// deployment assets and are left to `read_asset`.
pub(super) fn matches(path: &str) -> bool {
    path == "/_appwrite/screenshots" || path.starts_with(PREFIX)
}

/// Parses the route and its bounded query parameters.
pub(super) fn lookup(url: &Url) -> std::result::Result<Capture, Response> {
    let tail = url.path().strip_prefix(PREFIX).unwrap_or_default();
    if tail.is_empty() || tail.contains('/') {
        return Err(invalid("theme"));
    }
    let Some((theme, extension)) = tail.rsplit_once('.') else {
        return Err(invalid("theme"));
    };
    let theme = match theme {
        "light" => Theme::Light,
        "dark" => Theme::Dark,
        _ => return Err(invalid("theme")),
    };
    let format = match extension {
        "png" => Format::Png,
        "jpg" | "jpeg" => Format::Jpeg,
        _ => return Err(invalid("format")),
    };
    let mut capture = Capture { theme, format, width: DEFAULT_WIDTH, height: DEFAULT_HEIGHT };
    for (name, value) in url.query_pairs() {
        match name.as_ref() {
            "width" => capture.width = dimension(&value, MIN_WIDTH, MAX_WIDTH, "width")?,
            "height" => capture.height = dimension(&value, MIN_HEIGHT, MAX_HEIGHT, "height")?,
            _ => return Err(invalid(&name)),
        }
    }
    Ok(capture)
}

pub(super) async fn respond(
    request: &Request,
    env: &Env,
    db: &D1Database,
    url: &Url,
    site: &DomainDeployment,
    host: &str,
) -> Result<Response> {
    let capture = match lookup(url) {
        Ok(capture) => capture,
        Err(response) => return Ok(response),
    };
    if !matches!(request.method(), Method::Get | Method::Head) {
        let mut response = Response::empty()?.with_status(405);
        response.headers_mut().set("Allow", "GET, HEAD")?;
        return Ok(response);
    }
    let target = match destination(url, host) {
        Ok(target) => target,
        Err(response) => return Ok(response),
    };
    let key = object_key(site, capture);
    let bucket = env.bucket("SITES")?;
    if let Some(response) = cached(request, &bucket, &key, capture).await? {
        return Ok(response);
    }
    let browser = match browser(env) {
        Ok(browser) => browser,
        Err(response) => return Ok(response),
    };
    let began_at = Date::now().as_millis();
    let captured = match capture_image(request, browser, &target, capture).await? {
        Ok(bytes) => bytes,
        Err(response) => return Ok(response),
    };
    if Date::now().as_millis().saturating_sub(began_at) > CAPTURE_DEADLINE_MS {
        return Ok(unavailable("The screenshot service did not finish within 25 seconds."));
    }
    let (kind, width, height) = match image_info(&captured) {
        Some(info) if info.1 <= 8192 && info.2 <= 8192 && u64::from(info.1) * u64::from(info.2) <= MAX_IMAGE_PIXELS => {
            info
        }
        _ => return Ok(unavailable("The screenshot service returned an unsupported image.")),
    };
    if kind != capture.format {
        return Ok(unavailable("The screenshot service returned an image in the wrong format."));
    }
    let captured_at = Date::now().as_millis();
    let mut metadata = HashMap::with_capacity(8);
    metadata.insert("projectId".to_owned(), site.project_id.clone());
    metadata.insert("siteId".to_owned(), site.resource_id.clone());
    metadata.insert("deploymentId".to_owned(), site.deployment_id.clone());
    metadata.insert("theme".to_owned(), capture.theme.name().to_owned());
    metadata.insert("width".to_owned(), width.to_string());
    metadata.insert("height".to_owned(), height.to_string());
    metadata.insert("format".to_owned(), capture.format.extension().to_owned());
    metadata.insert("capturedAt".to_owned(), captured_at.to_string());
    bucket
        .put(key.clone(), captured.clone())
        .http_metadata(HttpMetadata {
            content_type: Some(capture.format.media_type().to_owned()),
            content_language: None,
            content_disposition: None,
            content_encoding: None,
            cache_control: Some(format!("public, max-age={CACHE_SECONDS}")),
            cache_expiry: None,
        })
        .custom_metadata(metadata)
        .execute()
        .await?;
    if let Err(error) = remember(db, site, capture.theme, &key).await {
        worker::console_error!("Unable to record the site screenshot metadata: {error}");
    }
    let etag = etag(&captured);
    image_response(request, captured, capture, &etag)
}

/// The deployment's screenshot field names the stored object, reusing the
/// metadata contract import and activation already preserve.
async fn remember(db: &D1Database, site: &DomainDeployment, theme: Theme, key: &str) -> Result<()> {
    let sql = format!(
        "UPDATE platform_compute_deployments SET document=json_set(document,'$.{}',?4)
         WHERE project_id=?1 AND resource_kind='site' AND resource_id=?2 AND id=?3",
        theme.field()
    );
    db.prepare(&sql)
        .bind_refs([
            D1Type::Text(&site.project_id),
            D1Type::Text(&site.resource_id),
            D1Type::Text(&site.deployment_id),
            D1Type::Text(key),
        ])?
        .run()
        .await?;
    Ok(())
}

fn object_key(site: &DomainDeployment, capture: Capture) -> String {
    format!(
        "site-screenshots/{}/{}/{}/{}-{}x{}.{}",
        site.project_id,
        site.resource_id,
        site.deployment_id,
        capture.theme.name(),
        capture.width,
        capture.height,
        capture.format.extension()
    )
}

/// The site root on the rule's host. `url` supplies the scheme only; a preview
/// router host in the request must never replace the rule's hostname.
fn destination(url: &Url, host: &str) -> std::result::Result<Url, Response> {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if !public_host(&host) {
        return Err(http::error(
            400,
            "general_argument_invalid",
            "Site screenshots require a public site hostname.",
        )
        .expect("a fixed error response always builds"));
    }
    let scheme = url.scheme();
    if !matches!(scheme, "http" | "https") {
        return Err(invalid("host"));
    }
    let target = Url::parse(&format!("{scheme}://{host}/")).map_err(|_| invalid("host"))?;
    if target.host_str() != Some(host.as_str())
        || !target.username().is_empty()
        || target.password().is_some()
        || target.port().is_some()
        || target.path() != "/"
        || target.query().is_some()
        || target.fragment().is_some()
    {
        return Err(invalid("host"));
    }
    Ok(target)
}

fn public_host(host: &str) -> bool {
    if host.is_empty()
        || host.len() > 253
        || !host.contains('.')
        || host.parse::<IpAddr>().is_ok()
        || host.bytes().any(|byte| byte.is_ascii_control() || matches!(byte, b'@' | b'/' | b'\\' | b'?' | b'#'))
    {
        return false;
    }
    if matches!(host, "localhost")
        || [".localhost", ".local", ".internal", ".home.arpa", ".lan", ".intranet"]
            .iter()
            .any(|suffix| host.ends_with(suffix))
    {
        return false;
    }
    host.split('.').all(|label| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    })
}

async fn cached(
    request: &Request,
    bucket: &Bucket,
    key: &str,
    capture: Capture,
) -> Result<Option<Response>> {
    let Some(object) = bucket.head(key).await? else {
        return Ok(None);
    };
    let etag = object.http_etag();
    if not_modified(request, &etag)? {
        let mut response = Response::empty()?.with_status(304);
        response.headers_mut().set("ETag", &etag)?;
        cache_headers(&mut response)?;
        return Ok(Some(response));
    }
    let mut response = if request.method() == Method::Head {
        Response::empty()?
    } else {
        let Some(object) = bucket.get(key).execute().await? else {
            return Ok(None);
        };
        let Some(body) = object.body() else {
            return Ok(None);
        };
        Response::from_stream(body.stream()?)?
    };
    response.headers_mut().set("Content-Type", capture.format.media_type())?;
    response.headers_mut().set("Content-Length", &object.size().to_string())?;
    response.headers_mut().set("ETag", &etag)?;
    cache_headers(&mut response)?;
    Ok(Some(response))
}

fn not_modified(request: &Request, etag: &str) -> Result<bool> {
    Ok(request
        .headers()
        .get("If-None-Match")?
        .is_some_and(|value| value.split(',').map(str::trim).any(|tag| tag == etag || tag.strip_prefix("W/") == Some(etag))))
}

fn image_response(request: &Request, bytes: Vec<u8>, capture: Capture, etag: &str) -> Result<Response> {
    let length = bytes.len();
    let mut response = if request.method() == Method::Head {
        Response::empty()?
    } else {
        Response::from_bytes(bytes)?
    };
    response.headers_mut().set("Content-Type", capture.format.media_type())?;
    response.headers_mut().set("Content-Length", &length.to_string())?;
    response.headers_mut().set("ETag", etag)?;
    cache_headers(&mut response)?;
    Ok(response)
}

fn etag(bytes: &[u8]) -> String {
    format!("\"{:x}\"", Sha256::digest(bytes))
}

fn cache_headers(response: &mut Response) -> Result<()> {
    response
        .headers_mut()
        .set("Cache-Control", &format!("public, max-age={CACHE_SECONDS}, stale-while-revalidate={EDGE_CACHE_SECONDS}"))?;
    response.headers_mut().set("CDN-Cache-Control", &format!("public, max-age={EDGE_CACHE_SECONDS}"))?;
    response.headers_mut().set("X-Content-Type-Options", "nosniff")?;
    Ok(())
}

enum Browser {
    QuickAction(JsValue),
    Service(worker::Fetcher),
}

/// Finds the configured browser binding without assuming which shape the
/// deployment registered. A Browser Run binding exposes `quickAction`; a
/// service binding is a `Fetcher`. Anything else is a configuration error and
/// answers the same capability error as a missing binding.
fn browser(env: &Env) -> std::result::Result<Browser, Response> {
    let root: JsValue = env.clone().into();
    let Ok(binding) = js_sys::Reflect::get(&root, &JsValue::from_str(BINDING)) else {
        return Err(no_binding());
    };
    if binding.is_undefined() || binding.is_null() {
        return Err(no_binding());
    }
    if let Ok(action) = js_sys::Reflect::get(&binding, &JsValue::from_str("quickAction"))
        && action.is_function()
    {
        return Ok(Browser::QuickAction(binding));
    }
    if let Ok(service) = env.service(BINDING) {
        return Ok(Browser::Service(service));
    }
    Err(http::error(
        501,
        "general_service_unsupported",
        "Site screenshot generation is unavailable: the BROWSER binding is not a browser-rendering or fetch binding.",
    )
    .expect("a fixed error response always builds"))
}

fn no_binding() -> Response {
    http::error(
        501,
        "general_service_unsupported",
        "Site screenshot generation is unavailable: no browser binding is configured (BROWSER).",
    )
    .expect("a fixed error response always builds")
}

fn unavailable(message: &str) -> Response {
    http::error(503, "general_service_unavailable", message).expect("a fixed error response always builds")
}

fn invalid(field: &str) -> Response {
    http::error(400, "general_argument_invalid", &format!("Invalid `{field}` param."))
        .expect("a fixed error response always builds")
}

fn dimension(value: &str, min: u32, max: u32, field: &str) -> std::result::Result<u32, Response> {
    let parsed = value.parse::<u32>().map_err(|_| invalid(field))?;
    if !(min..=max).contains(&parsed) {
        return Err(http::error(
            400,
            "general_argument_invalid",
            &format!("Invalid `{field}` param: Value must be between {min} and {max}."),
        )
        .expect("a fixed error response always builds"));
    }
    Ok(parsed)
}

/// Request headers a private preview needs so the browser loads the deployment
/// instead of the Console gate. Only the reference's internal key headers are
/// forwarded, each bounded and printable.
fn capture_headers(request: &Request) -> Result<Map<String, Value>> {
    let mut headers = Map::new();
    for name in ["x-appwrite-key", "x-appwrite-hostname", "x-appwrite-project"] {
        let Some(value) = request.headers().get(name)? else {
            continue;
        };
        if value.is_empty()
            || value.len() > 4096
            || !value.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
        {
            continue;
        }
        headers.insert(name.to_owned(), Value::String(value));
    }
    Ok(headers)
}

/// PNG rejects `quality`; JPEG uses the reference preview quality.
fn screenshot_options(capture: Capture) -> Value {
    match capture.format {
        Format::Png => json!({"type": capture.format.quick_action_type(), "fullPage": false}),
        Format::Jpeg => {
            json!({"type": capture.format.quick_action_type(), "fullPage": false, "quality": JPEG_QUALITY})
        }
    }
}

async fn capture_image(
    request: &Request,
    browser: Browser,
    target: &Url,
    capture: Capture,
) -> Result<std::result::Result<Vec<u8>, Response>> {
    let headers = capture_headers(request)?;
    let response = match browser {
        Browser::QuickAction(binding) => quick_action(&binding, target, capture, &headers).await,
        Browser::Service(service) => service_capture(&service, target, capture, &headers).await,
    };
    let mut response = match response {
        Ok(response) => response,
        Err(response) => return Ok(Err(response)),
    };
    let status = response.status_code();
    if (300..400).contains(&status) {
        return Ok(Err(unavailable("The screenshot service redirected the request.")));
    }
    if !(200..300).contains(&status) {
        return Ok(Err(unavailable("The screenshot service rejected the request.")));
    }
    let Some(bytes) = read_limited(&mut response, MAX_IMAGE_BYTES).await? else {
        return Ok(Err(unavailable("The screenshot service returned an image larger than 10 MiB.")));
    };
    if bytes.is_empty() {
        return Ok(Err(unavailable("The screenshot service returned no image.")));
    }
    Ok(Ok(bytes))
}

async fn service_capture(
    service: &worker::Fetcher,
    target: &Url,
    capture: Capture,
    headers: &Map<String, Value>,
) -> std::result::Result<Response, Response> {
    let mut options = Map::new();
    options.insert("url".to_owned(), json!(target.as_str()));
    options.insert("theme".to_owned(), json!(capture.theme.name()));
    options.insert("headers".to_owned(), Value::Object(headers.clone()));
    options.insert(
        "viewport".to_owned(),
        json!({"width": capture.width, "height": capture.height, "deviceScaleFactor": DEVICE_SCALE_FACTOR}),
    );
    options.insert("screenshotOptions".to_owned(), screenshot_options(capture));
    options.insert(
        "gotoOptions".to_owned(),
        json!({"waitUntil": "load", "timeout": CAPTURE_TIMEOUT_MS}),
    );
    // A service that honours this cannot follow the page to a host this worker
    // never validated. A service that ignores it owns the same egress policy
    // documented for the avatar screenshot path.
    options.insert("allowRedirects".to_owned(), json!(false));
    let headers = Headers::new();
    if headers.set("Content-Type", "application/json").is_err() {
        return Err(unavailable("The screenshot service is unavailable."));
    }
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_redirect(RequestRedirect::Manual)
        .with_headers(headers)
        .with_body(Some(JsValue::from_str(&Value::Object(options).to_string())));
    match service.fetch(BINDING_ENDPOINT, Some(init)).await {
        Ok(response) => Ok(response),
        Err(_) => Err(unavailable("The screenshot service is unavailable.")),
    }
}

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(method, catch, js_name = quickAction)]
    fn run_quick_action(this: &JsValue, action: &str, options: JsValue)
    -> std::result::Result<js_sys::Promise, JsValue>;
}

async fn quick_action(
    binding: &JsValue,
    target: &Url,
    capture: Capture,
    headers: &Map<String, Value>,
) -> std::result::Result<Response, Response> {
    let mut options = Map::new();
    options.insert("url".to_owned(), json!(target.as_str()));
    options.insert("screenshotOptions".to_owned(), screenshot_options(capture));
    options.insert(
        "viewport".to_owned(),
        json!({"width": capture.width, "height": capture.height, "deviceScaleFactor": DEVICE_SCALE_FACTOR}),
    );
    options.insert(
        "gotoOptions".to_owned(),
        json!({"waitUntil": "load", "timeout": CAPTURE_TIMEOUT_MS}),
    );
    if !headers.is_empty() {
        options.insert("setExtraHTTPHeaders".to_owned(), Value::Object(headers.clone()));
    }
    let options = js_sys::JSON::parse(&Value::Object(options).to_string())
        .map_err(|_| unavailable("The screenshot service is unavailable."))?;
    let promise = run_quick_action(binding, "screenshot", options)
        .map_err(|_| unavailable("The screenshot service is unavailable."))?;
    let value = JsFuture::from(promise)
        .await
        .map_err(|_| unavailable("The screenshot service is unavailable."))?;
    let response: web_sys::Response = value
        .dyn_into()
        .map_err(|_| unavailable("The screenshot service returned no image."))?;
    Ok(Response::from(response))
}

async fn read_limited(response: &mut Response, limit: usize) -> Result<Option<Vec<u8>>> {
    let Ok(mut stream) = response.stream() else {
        let body = response.bytes().await?;
        return Ok((body.len() <= limit).then_some(body));
    };
    let mut body = Vec::new();
    while let Some(chunk) = futures_util::StreamExt::next(&mut stream).await {
        let Ok(chunk) = chunk else { return Ok(None) };
        if body.len() + chunk.len() > limit {
            return Ok(None);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Some(body))
}

fn image_info(bytes: &[u8]) -> Option<(Format, u32, u32)> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        if bytes.len() < 24 || &bytes[12..16] != b"IHDR" {
            return None;
        }
        let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
        let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
        return (width > 0 && height > 0).then_some((Format::Png, width, height));
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        let mut index = 2;
        while index + 9 < bytes.len() {
            if bytes[index] != 0xff {
                index += 1;
                continue;
            }
            let marker = bytes[index + 1];
            if matches!(marker, 0xd8 | 0x01 | 0xd0..=0xd7) {
                index += 2;
                continue;
            }
            let length = usize::from(u16::from_be_bytes([bytes[index + 2], bytes[index + 3]]));
            if length < 2 || index + 2 + length > bytes.len() {
                return None;
            }
            if matches!(marker, 0xc0..=0xcf) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) {
                let height = u32::from(u16::from_be_bytes([bytes[index + 5], bytes[index + 6]]));
                let width = u32::from(u16::from_be_bytes([bytes[index + 7], bytes[index + 8]]));
                return (width > 0 && height > 0).then_some((Format::Jpeg, width, height));
            }
            index += 2 + length;
        }
    }
    None
}