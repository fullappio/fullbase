use serde::Serialize;
use serde_json::json;
use worker::{Env, Headers, Request, Response, ResponseBody, Result, Url};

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
pub fn request_error(failure: compat::RequestError) -> Result<Response> {
    match failure {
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

/// Whether a handler failure is D1 refusing work under load (`D1 DB is overloaded`,
/// a full request queue): a transient capacity condition, not a server bug.
pub fn overloaded(failure: &worker::Error) -> bool {
    let text = failure.to_string();
    text.contains("D1 DB is overloaded") || text.contains("Too many requests queued")
}

/// The answer to [`overloaded`]: 503 with `Retry-After`, so clients back off
/// instead of retrying a 500 at once. The reference has no equivalent state (its
/// database pool queues), so this is a deliberate divergence (LIM-94).
pub fn overload_response() -> Result<Response> {
    let mut response =
        error(503, "general_service_unavailable", "The service is temporarily overloaded. Please retry the request.")?;
    response.headers_mut().set("Retry-After", "2")?;
    Ok(response)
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

/// The reference renders every model datetime through `DateTime::formatTz()`
/// (`Y-m-d\TH:i:s.vP`), so a UTC stamp reads `+00:00`. The Worker stores the
/// `Z` form `Date.prototype.toISOString()`, SQLite `strftime` and the importers
/// write; only the wire form changes, so stored rows, indexes and keyset cursors
/// keep comparing the text they always did.
pub(crate) fn wire_datetime(value: &str) -> Option<String> {
    utc_stem(value, "Z").map(|stem| format!("{stem}+00:00"))
}

/// The stored `Z` form of a wire stamp a client sends back, for a filter that
/// compares stored text.
pub(crate) fn stored_datetime(value: &str) -> Option<String> {
    utc_stem(value, "+00:00").map(|stem| format!("{stem}Z"))
}

/// `YYYY-MM-DDTHH:MM:SS` with an optional `.fraction`, followed by `zone`.
fn utc_stem<'a>(value: &'a str, zone: &str) -> Option<&'a str> {
    const SHAPE: &[u8; 19] = b"0000-00-00T00:00:00";
    let stem = value.strip_suffix(zone)?;
    let bytes = stem.as_bytes();
    let (fixed, fraction) = bytes.split_at_checked(SHAPE.len())?;
    let fixed = fixed.iter().zip(SHAPE).all(|(byte, shape)| match shape {
        b'0' => byte.is_ascii_digit(),
        _ => byte == shape,
    });
    let fraction = match fraction {
        [] => true,
        [b'.', digits @ ..] => (1..=9).contains(&digits.len()) && digits.iter().all(u8::is_ascii_digit),
        _ => false,
    };
    (fixed && fraction).then_some(stem)
}

/// The system keys every reference model renders as a datetime. A record
/// attribute key cannot start with `$`, so these never name client data.
const WIRE_DATETIME_KEYS: [&str; 2] = ["\"$createdAt\":\"", "\"$updatedAt\":\""];

/// Rewrites the `$createdAt`/`$updatedAt` values of a compact JSON body to the
/// reference's `+00:00` form, at any depth: top-level models, list items,
/// nested related rows, transaction staging and GraphQL envelopes alike.
///
/// The match is structural. A key is matched only right after `{` or `,`, and
/// inside a JSON string every `"` is escaped, so text a client stored can never
/// look like one of these keys. Values that are not a `Z` stamp stay as they are.
fn wire_datetimes(body: &[u8]) -> Option<Vec<u8>> {
    let mut output: Option<Vec<u8>> = None;
    let mut copied = 0;
    let mut cursor = 0;
    while let Some(offset) = body[cursor..].windows(2).position(|pair| pair == b"\"$") {
        let start = cursor + offset;
        cursor = start + 2;
        if start == 0 || !matches!(body[start - 1], b'{' | b',') {
            continue;
        }
        let Some(key) = WIRE_DATETIME_KEYS.iter().find(|key| body[start..].starts_with(key.as_bytes())) else {
            continue;
        };
        let value_start = start + key.len();
        let Some(length) = body[value_start..].iter().position(|byte| *byte == b'"') else { break };
        let value_end = value_start + length;
        let Some(wire) = std::str::from_utf8(&body[value_start..value_end]).ok().and_then(wire_datetime) else {
            continue;
        };
        let output = output.get_or_insert_with(|| Vec::with_capacity(body.len() + 64));
        output.extend_from_slice(&body[copied..value_start]);
        output.extend_from_slice(wire.as_bytes());
        copied = value_end;
        cursor = value_end;
    }
    output.map(|mut output| {
        output.extend_from_slice(&body[copied..]);
        output
    })
}

/// Applies [`wire_datetimes`] to a buffered JSON response, the one boundary
/// every REST and GraphQL answer leaves through. Status, headers and the rest
/// of the body are kept byte for byte; streams and other media types pass.
pub fn wire_response_datetimes(response: Response) -> Result<Response> {
    let json = response
        .headers()
        .get("content-type")?
        .is_some_and(|value| value.trim_start().to_ascii_lowercase().starts_with("application/json"));
    if !json {
        return Ok(response);
    }
    let ResponseBody::Body(bytes) = response.body() else { return Ok(response) };
    let Some(rewritten) = wire_datetimes(bytes) else { return Ok(response) };
    let mut response = response;
    // A body rewritten here is longer than one a handler may have measured.
    if response.headers().has("content-length")? {
        let length = rewritten.len().to_string();
        if response.headers_mut().set("content-length", &length).is_err() {
            let headers = mutable_headers(response.headers(), "content-length", &length)?;
            response = response.with_headers(headers);
        }
    }
    let (builder, _) = response.into_parts();
    Ok(builder.body(ResponseBody::Body(rewritten)))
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

/// Request-body limits and parsing shared by the HTTP actions.
///
/// The reference decodes `application/json` itself and leaves every other media
/// type to Swoole's form parser
/// (`packages/http/src/Adapter/Swoole/Request.php::generateInput`), so the two
/// rules that matter are reproduced exactly:
///
/// - JSON is recognised by media type only, after the parameters are dropped.
///   The charset is informational because `json_decode` always expects UTF-8.
/// - Every other media type is a form. A body that is neither is refused before
///   any handler validation runs.
///
/// The limit constants name the route families that already enforce them; a
/// handler passes the limit of the family it belongs to. The stream is capped
/// while it is read, so a missing or lying `Content-Length` cannot buffer an
/// unbounded body, and a declared length that disagrees with the bytes read is
/// refused instead of being trusted.
#[allow(dead_code)]
pub(crate) mod request {
    use std::io::Write;

    use futures_util::StreamExt;
    use serde::de::DeserializeOwned;
    use serde_json::Value;
    use worker::{FormData, Headers, Method, Request, RequestInit, Response, Result, js_sys::Uint8Array};

    use super::error;

    /// `Http::COMPRESSION_MIN_SIZE_DEFAULT` in the reference.
    pub(crate) const COMPRESSION_MIN_SIZE: usize = 1024;

    /// The default budget of a REST action (`account::input`, `project/*`).
    pub(crate) const API_LIMIT: usize = 16_384;
    /// `PATCH /v1/account/prefs` (`account/users/update.rs`).
    pub(crate) const ACCOUNT_PREFERENCES_LIMIT: usize = 66_560;
    /// Project labels and preferences (`project/metadata.rs`).
    pub(crate) const PROJECT_METADATA_LIMIT: usize = 512 * 1024;
    /// Email template updates (`project/templates.rs`).
    pub(crate) const EMAIL_TEMPLATE_LIMIT: usize = 10 * 1024 * 1024 + 16_384;
    /// `POST /v1/embeddings/text` (`embeddings.rs`).
    pub(crate) const EMBEDDINGS_LIMIT: usize = 8 * 1024 * 1024;
    /// GraphQL transport (`graphql.rs`, `graphql/transport.rs`).
    pub(crate) const GRAPHQL_LIMIT: usize = 512_000;
    pub(crate) const GRAPHQL_UPLOAD_LIMIT: usize = 20_000_000 + 512_000;
    /// A single storage upload (`storage/files/upload.rs`).
    pub(crate) const STORAGE_UPLOAD_LIMIT: usize = 20_000_000 + 65_536;
    /// One 5 MiB storage chunk (`upload_range.rs`).
    pub(crate) const STORAGE_CHUNK_LIMIT: usize = 5 * 1024 * 1024 + 65_536;
    /// An avatar photo (`avatars/photo.rs`).
    pub(crate) const AVATAR_LIMIT: usize = 5_000_000 + 65_536;
    /// A function or site deployment part (`project/compute/uploads.rs`).
    pub(crate) const COMPUTE_UPLOAD_LIMIT: usize = 32 * 1024 * 1024;
    /// One S3 `PUT Object` (`s3.rs::MAX_PUT_BYTES`).
    pub(crate) const S3_OBJECT_LIMIT: usize = 32 * 1024 * 1024;

    /// The route family a body belongs to. The names match the owning module,
    /// not a URL prefix, so a new route can pick its family explicitly.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Family {
        Api,
        AccountPreferences,
        ProjectMetadata,
        EmailTemplate,
        Embeddings,
        Graphql,
        GraphqlUpload,
        StorageUpload,
        StorageChunk,
        Avatar,
        ComputeUpload,
        S3Object,
    }

    impl Family {
        pub(crate) fn limit(self) -> usize {
            match self {
                Self::Api => API_LIMIT,
                Self::AccountPreferences => ACCOUNT_PREFERENCES_LIMIT,
                Self::ProjectMetadata => PROJECT_METADATA_LIMIT,
                Self::EmailTemplate => EMAIL_TEMPLATE_LIMIT,
                Self::Embeddings => EMBEDDINGS_LIMIT,
                Self::Graphql => GRAPHQL_LIMIT,
                Self::GraphqlUpload => GRAPHQL_UPLOAD_LIMIT,
                Self::StorageUpload => STORAGE_UPLOAD_LIMIT,
                Self::StorageChunk => STORAGE_CHUNK_LIMIT,
                Self::Avatar => AVATAR_LIMIT,
                Self::ComputeUpload => COMPUTE_UPLOAD_LIMIT,
                Self::S3Object => S3_OBJECT_LIMIT,
            }
        }

        /// The family a path belongs to. `content_range` selects the 5 MiB chunk
        /// budget on a storage upload; multipart selects the GraphQL upload
        /// budget because a file part is as large as a storage upload.
        pub(crate) fn of(path: &str, media: &MediaType, content_range: bool) -> Self {
            if path == "/v1/account/prefs" {
                Self::AccountPreferences
            } else if path == "/v1/embeddings/text" {
                Self::Embeddings
            } else if path == "/v1/graphql" || path.starts_with("/v1/graphql/") {
                if media.is_multipart() { Self::GraphqlUpload } else { Self::Graphql }
            } else if path.starts_with("/v1/project/templates/email") {
                Self::EmailTemplate
            } else if path == "/v1/project/labels" || path == "/v1/project/prefs" {
                Self::ProjectMetadata
            } else if path.starts_with("/v1/storage/buckets/") && path.contains("/files") {
                if content_range { Self::StorageChunk } else { Self::StorageUpload }
            } else if path.starts_with("/v1/avatars/") {
                Self::Avatar
            } else if (path.starts_with("/v1/functions/") || path.starts_with("/v1/sites/"))
                && path.contains("/deployments")
            {
                Self::ComputeUpload
            } else if path.starts_with("/v1/s3/") {
                Self::S3Object
            } else {
                Self::Api
            }
        }
    }

    /// A parsed `Content-Type`. Parameters are parsed, not discarded, so the
    /// multipart boundary and the charset can be inspected separately.
    #[derive(Debug, Default, Clone, PartialEq, Eq)]
    pub(crate) struct MediaType {
        media: String,
        charset: Option<String>,
        boundary: Option<String>,
    }

    impl MediaType {
        pub(crate) fn parse(value: &str) -> Self {
            let mut parameters = value.split(';');
            let media = parameters.next().unwrap_or_default().trim().to_ascii_lowercase();
            let mut parsed = Self { media, ..Self::default() };
            for parameter in parameters {
                let Some((name, raw)) = parameter.split_once('=') else { continue };
                let value = unquote(raw.trim());
                match name.trim().to_ascii_lowercase().as_str() {
                    "charset" => parsed.charset = Some(value.to_ascii_lowercase()),
                    "boundary" => parsed.boundary = Some(value.to_owned()),
                    _ => {}
                }
            }
            parsed
        }

        pub(crate) fn media(&self) -> &str {
            &self.media
        }

        pub(crate) fn charset(&self) -> Option<&str> {
            self.charset.as_deref()
        }

        pub(crate) fn boundary(&self) -> Option<&str> {
            self.boundary.as_deref()
        }

        /// The reference's exact JSON media type. `application/vnd.api+json`
        /// and `application/json-patch+json` are not accepted, because
        /// `generateInput()` compares the bare type to `application/json`.
        pub(crate) fn is_json(&self) -> bool {
            self.media == "application/json"
        }

        pub(crate) fn is_form(&self) -> bool {
            self.media == "application/x-www-form-urlencoded"
        }

        pub(crate) fn is_multipart(&self) -> bool {
            self.media == "multipart/form-data"
        }
    }

    fn unquote(value: &str) -> &str {
        value.strip_prefix('"').and_then(|value| value.strip_suffix('"')).unwrap_or(value)
    }

    /// A body that cannot be read as declared. Every variant becomes a JSON
    /// error, never a runtime exception with a stack trace.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum BodyError {
        InvalidLength,
        UnsupportedFraming,
        ConflictingFraming,
        TooLarge,
        Mismatch,
        Unreadable,
    }

    impl BodyError {
        pub(crate) fn response(self) -> Result<Response> {
            match self {
                Self::TooLarge => error(413, "general_payload_too_large", "The request body exceeds the allowed size"),
                Self::InvalidLength => error(400, "general_argument_invalid", "Invalid `content-length` header"),
                Self::UnsupportedFraming => error(400, "general_argument_invalid", "Unsupported transfer encoding"),
                Self::ConflictingFraming => {
                    error(400, "general_argument_invalid", "Conflicting request framing headers")
                }
                Self::Mismatch => {
                    error(400, "general_argument_invalid", "The request body does not match the Content-Length header")
                }
                Self::Unreadable => error(400, "general_argument_invalid", "The request body could not be read"),
            }
        }
    }

    /// Resolve the framing headers without reading the body.
    ///
    /// A `Transfer-Encoding` and a `Content-Length` on the same request is the
    /// request-smuggling shape; the runtime normally refuses it, and the Worker
    /// refuses it again here. Only `chunked` (a length the stream decides) and
    /// `identity` (no transfer coding) are understood.
    pub(crate) fn declared_length(headers: &Headers) -> Result<std::result::Result<Option<u64>, BodyError>> {
        let transfer = headers.get("transfer-encoding")?.unwrap_or_default();
        Ok(frame(&headers.get_all("content-length")?, &transfer))
    }

    /// The pure half of [`declared_length`], testable without a runtime.
    pub(crate) fn frame(
        content_length: &[String],
        transfer_encoding: &str,
    ) -> std::result::Result<Option<u64>, BodyError> {
        let codings =
            transfer_encoding.split(',').map(str::trim).filter(|coding| !coding.is_empty()).collect::<Vec<_>>();
        let chunked = codings.iter().any(|coding| coding.eq_ignore_ascii_case("chunked"));
        if !codings.is_empty() && !(codings.len() == 1 && (chunked || codings[0].eq_ignore_ascii_case("identity"))) {
            return Err(BodyError::UnsupportedFraming);
        }
        if content_length.is_empty() {
            return Ok(None);
        }
        if content_length.len() > 1 {
            return Err(BodyError::InvalidLength);
        }
        let raw = content_length[0].trim();
        if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(BodyError::InvalidLength);
        }
        let Some(length) = raw.parse::<u64>().ok() else {
            return Err(BodyError::InvalidLength);
        };
        if chunked {
            return Err(BodyError::ConflictingFraming);
        }
        Ok(Some(length))
    }

    /// Read a body up to `limit`.
    ///
    /// The declared length is checked before a byte is read, the stream is
    /// checked chunk by chunk (so `Transfer-Encoding: chunked` and a missing
    /// header are bounded too), and the final size must equal the declared one.
    pub(crate) async fn read(request: &mut Request, limit: usize) -> Result<std::result::Result<Vec<u8>, Response>> {
        let declared = match declared_length(request.headers())? {
            Ok(length) => length,
            Err(error) => return Ok(Err(error.response()?)),
        };
        if declared.is_some_and(|length| length > limit as u64) {
            return Ok(Err(BodyError::TooLarge.response()?));
        }
        if request.inner().body().is_none() {
            return Ok(match declared {
                None | Some(0) => Ok(Vec::new()),
                Some(_) => Err(BodyError::Mismatch.response()?),
            });
        }
        let mut data = Vec::new();
        // The runtime can refuse the stream itself when the framing headers do
        // not match the bytes on the wire; that is a client error, not a 500.
        let mut stream = match request.stream() {
            Ok(stream) => stream,
            Err(_) => return Ok(Err(BodyError::Unreadable.response()?)),
        };
        while let Some(chunk) = stream.next().await {
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(_) => return Ok(Err(BodyError::Unreadable.response()?)),
            };
            if chunk.len() > limit - data.len() {
                return Ok(Err(BodyError::TooLarge.response()?));
            }
            data.extend_from_slice(&chunk);
        }
        if let Some(length) = declared
            && length != data.len() as u64
        {
            return Ok(Err(BodyError::Mismatch.response()?));
        }
        Ok(Ok(data))
    }

    /// Read an `application/json` body into `T`.
    ///
    /// A different media type is `general_argument_invalid` with the reference
    /// message; a malformed or empty body is the same type with `Invalid JSON
    /// object`, matching `account::input_with_limit`. Duplicate object keys keep
    /// the last value, which is what `json_decode(..., true)` does.
    pub(crate) async fn json<T: DeserializeOwned>(
        request: &mut Request,
        limit: usize,
    ) -> Result<std::result::Result<T, Response>> {
        let media = MediaType::parse(&request.headers().get("content-type")?.unwrap_or_default());
        if !media.is_json() {
            return Ok(Err(expected_json()?));
        }
        let bytes = match read(request, limit).await? {
            Ok(bytes) => bytes,
            Err(response) => return Ok(Err(response)),
        };
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Ok(Err(invalid_json()?));
        }
        Ok(match serde_json::from_slice(&bytes) {
            Ok(value) => Ok(value),
            Err(_) => Err(invalid_json()?),
        })
    }

    pub(crate) async fn json_value(
        request: &mut Request,
        limit: usize,
    ) -> Result<std::result::Result<Value, Response>> {
        json(request, limit).await
    }

    /// Read a urlencoded or multipart body and hand it to the runtime parser.
    ///
    /// A multipart body is scanned first so the part count, the header block
    /// and each part size are bounded before `FormData` materialises anything.
    /// Field lookup through [`FormData`] follows the reference's last-value
    /// rule for `input_named_fields`; a handler that needs duplicate semantics
    /// asks for `get_all`.
    pub(crate) async fn form(request: &mut Request, limit: usize) -> Result<std::result::Result<FormData, Response>> {
        let content_type = request.headers().get("content-type")?.unwrap_or_default();
        let media = MediaType::parse(&content_type);
        if !(media.is_form() || media.is_multipart()) {
            return Ok(Err(expected_form()?));
        }
        let boundary = if media.is_multipart() {
            match media.boundary() {
                Some(boundary) if super::multipart::valid_boundary(boundary) => Some(boundary.to_owned()),
                _ => return Ok(Err(invalid_form()?)),
            }
        } else {
            None
        };
        let bytes = match read(request, limit).await? {
            Ok(bytes) => bytes,
            Err(response) => return Ok(Err(response)),
        };
        if let Some(boundary) = boundary {
            let limits = super::multipart::Limits::bounded(limit);
            if let Err(problem) = super::multipart::parse(&bytes, &boundary, limits) {
                return Ok(Err(match problem {
                    super::multipart::Error::PartTooLarge | super::multipart::Error::TooManyParts => {
                        BodyError::TooLarge.response()?
                    }
                    _ => invalid_form()?,
                }));
            }
        }
        let headers = Headers::new();
        headers.set("Content-Type", &content_type)?;
        let mut init = RequestInit::new();
        init.with_method(Method::Post).with_headers(headers).with_body(Some(Uint8Array::from(bytes.as_slice()).into()));
        let url = request.url()?;
        let mut parser = Request::new_with_init(url.as_str(), &init)?;
        Ok(match parser.form_data().await {
            Ok(form) => Ok(form),
            Err(_) => Err(invalid_form()?),
        })
    }

    /// Whether an `Accept` header admits a JSON response.
    ///
    /// The API always answers JSON and never produces `406`, exactly like the
    /// reference. This reports the client's preference for the proof and for a
    /// future `406` if one is ever wanted; an absent or empty header accepts
    /// JSON, and `q=0` removes a range.
    pub(crate) fn accepts_json(header: &str) -> bool {
        let header = header.trim();
        if header.is_empty() {
            return true;
        }
        header.split(',').any(|range| {
            let mut pieces = range.split(';');
            let media = pieces.next().unwrap_or_default().trim().to_ascii_lowercase();
            if media.is_empty() {
                return false;
            }
            let mut quality = 1.0_f32;
            for parameter in pieces {
                let Some((name, value)) = parameter.split_once('=') else { continue };
                if name.trim().eq_ignore_ascii_case("q") {
                    quality = value.trim().parse::<f32>().unwrap_or(0.0);
                }
            }
            if !(0.0..=1.0).contains(&quality) {
                quality = 0.0;
            }
            quality > 0.0
                && (media == "application/json"
                    || media == "application/*"
                    || media == "*/*"
                    || media.ends_with("+json"))
        })
    }

    /// Whether the client accepts a gzip response. An explicit `gzip` wins over
    /// `*`; `q=0` disables the encoding.
    pub(crate) fn gzip_acceptable(header: &str) -> bool {
        let mut gzip = None;
        let mut wildcard = None;
        for token in header.split(',') {
            let mut pieces = token.split(';');
            let name = pieces.next().unwrap_or_default().trim().to_ascii_lowercase();
            if name.is_empty() {
                continue;
            }
            let mut quality = 1.0_f32;
            for parameter in pieces {
                let Some((key, value)) = parameter.split_once('=') else { continue };
                if key.trim().eq_ignore_ascii_case("q") {
                    quality = value.trim().parse::<f32>().unwrap_or(0.0);
                }
            }
            if !(0.0..=1.0).contains(&quality) {
                quality = 0.0;
            }
            match name.as_str() {
                "gzip" => gzip = Some(quality),
                "*" => wildcard = Some(quality),
                _ => {}
            }
        }
        gzip.or(wildcard).is_some_and(|quality| quality > 0.0)
    }

    /// The reference's compressible media types (`Response::$compressible`).
    pub(crate) fn compressible(media: &MediaType) -> bool {
        let value = media.media();
        value.starts_with("text/")
            || value.ends_with("+json")
            || matches!(
                value,
                "application/json"
                    | "application/xml"
                    | "application/rss+xml"
                    | "application/xhtml+xml"
                    | "application/javascript"
                    | "application/x-javascript"
                    | "application/x-protobuf"
                    | "image/svg+xml"
                    | "image/x-icon"
                    | "image/vnd.microsoft.icon"
                    | "application/wasm"
                    | "font/ttf"
                    | "font/otf"
                    | "font/x-woff"
                    | "font/woff"
                    | "font/woff2"
                    | "application/vnd.ms-fontobject"
            )
    }

    /// Compress a response the way the reference does when edge compression is
    /// not the one answering.
    ///
    /// Conditions match `Response::send()`: no existing `Content-Encoding`, a
    /// compressible type, a body over 1 KiB and a client that accepts `gzip`.
    /// `Vary: Accept-Encoding` and `X-Utopia-Compression` are added so a cache
    /// and a client see the same decision the reference makes.
    pub(crate) async fn compress(mut response: Response, accept_encoding: &str) -> Result<Response> {
        let media = MediaType::parse(&response.headers().get("content-type")?.unwrap_or_default());
        if !compressible(&media) || !gzip_acceptable(accept_encoding) {
            return Ok(response);
        }
        if response.headers().get("content-encoding")?.is_some() {
            return Ok(response);
        }
        if let Some(length) = response.headers().get("content-length")?.and_then(|value| value.parse::<usize>().ok())
            && length <= COMPRESSION_MIN_SIZE
        {
            return Ok(response);
        }
        let bytes = response.bytes().await?;
        let mut headers = response.headers().clone();
        let body = if bytes.len() <= COMPRESSION_MIN_SIZE {
            bytes
        } else {
            let compressed = gzip(&bytes)?;
            headers.set("Content-Encoding", "gzip")?;
            headers.set("X-Utopia-Compression", "true")?;
            append_vary(&mut headers)?;
            compressed
        };
        headers.set("Content-Length", &body.len().to_string())?;
        let (builder, _) = response.into_parts();
        Ok(builder.with_headers(headers).fixed(body))
    }

    fn append_vary(headers: &mut Headers) -> Result<()> {
        let vary = headers.get("Vary")?.unwrap_or_default();
        if !vary.split(',').map(str::trim).any(|value| value.eq_ignore_ascii_case("accept-encoding")) {
            let value = if vary.is_empty() { "Accept-Encoding".to_owned() } else { format!("{vary}, Accept-Encoding") };
            headers.set("Vary", &value)?;
        }
        Ok(())
    }

    fn gzip(bytes: &[u8]) -> Result<Vec<u8>> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(bytes).map_err(|error| worker::Error::RustError(format!("gzip failed: {error}")))?;
        encoder.finish().map_err(|error| worker::Error::RustError(format!("gzip failed: {error}")))
    }

    pub(crate) fn expected_json() -> Result<Response> {
        error(400, "general_argument_invalid", "Expected a JSON request body")
    }

    pub(crate) fn invalid_json() -> Result<Response> {
        error(400, "general_argument_invalid", "Invalid JSON object")
    }

    fn expected_form() -> Result<Response> {
        error(400, "general_argument_invalid", "Expected a form request body")
    }

    fn invalid_form() -> Result<Response> {
        error(400, "general_argument_invalid", "Invalid form data")
    }
}

/// A bounded multipart reader.
///
/// `FormData` materialises every part before a handler can inspect it, so a
/// request with thousands of parts or a part bigger than the route budget costs
/// memory first and fails second. This scanner enforces the RFC 7578 structure
/// and the three caps before the runtime parser runs. It also gives the proof a
/// pure implementation to check the parser copies against.
#[allow(dead_code)]
pub(crate) mod multipart {
    /// RFC 2046 caps a boundary at 70 characters; browsers use far less.
    pub(crate) const MAX_BOUNDARY: usize = 70;
    /// A form with more parts than this is not a browser upload.
    pub(crate) const MAX_PARTS: usize = 100;
    /// The header block of one part.
    pub(crate) const MAX_HEADER_BYTES: usize = 8 * 1024;

    #[derive(Debug, Clone, Copy)]
    pub(crate) struct Limits {
        pub max_parts: usize,
        pub part_bytes: usize,
        pub total_bytes: usize,
    }

    impl Limits {
        pub(crate) fn bounded(total: usize) -> Self {
            Self { max_parts: MAX_PARTS, part_bytes: total, total_bytes: total }
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Error {
        Boundary,
        Truncated,
        TooManyParts,
        PartTooLarge,
        HeaderTooLarge,
        Malformed,
    }

    #[derive(Debug, PartialEq, Eq)]
    pub(crate) struct Part<'a> {
        pub name: String,
        pub filename: Option<String>,
        pub content_type: Option<String>,
        pub body: &'a [u8],
    }

    /// Parse a `multipart/form-data` body without copying a part body.
    pub(crate) fn parse<'a>(body: &'a [u8], boundary: &str, limits: Limits) -> Result<Vec<Part<'a>>, Error> {
        if !valid_boundary(boundary) {
            return Err(Error::Boundary);
        }
        if body.len() > limits.total_bytes {
            return Err(Error::PartTooLarge);
        }
        let delimiter = [b"--".as_slice(), boundary.as_bytes()].concat();
        let mut cursor = first_delimiter(body, &delimiter)?;
        let mut parts = Vec::new();
        loop {
            let Some(rest) = body.get(cursor..) else { return Err(Error::Truncated) };
            if rest.starts_with(b"--") {
                return Ok(parts);
            }
            while matches!(body.get(cursor).copied(), Some(b' ' | b'\t')) {
                cursor += 1;
            }
            let Some(rest) = body.get(cursor..) else { return Err(Error::Truncated) };
            if !rest.starts_with(b"\r\n") {
                return Err(Error::Malformed);
            }
            cursor += 2;
            let (headers, body_start) = header_block(body, cursor)?;
            let (name, filename) = disposition(&headers)?;
            let content_type = header(&headers, "content-type").map(str::to_owned);
            let (end, next) = next_delimiter(body, body_start, &delimiter)?;
            let part = &body[body_start..end];
            if part.len() > limits.part_bytes {
                return Err(Error::PartTooLarge);
            }
            if parts.len() >= limits.max_parts {
                return Err(Error::TooManyParts);
            }
            parts.push(Part { name, filename, content_type, body: part });
            cursor = next;
        }
    }

    /// RFC 2046 `bcharsnospace` plus inner spaces, bounded to 70 bytes.
    pub(crate) fn valid_boundary(boundary: &str) -> bool {
        !boundary.is_empty()
            && boundary.len() <= MAX_BOUNDARY
            && !boundary.starts_with(' ')
            && !boundary.ends_with(' ')
            && boundary.bytes().all(|byte| {
                byte.is_ascii_alphanumeric()
                    || matches!(
                        byte,
                        b'\'' | b'(' | b')' | b'+' | b'_' | b',' | b'-' | b'.' | b'/' | b':' | b'=' | b'?' | b' '
                    )
            })
    }

    fn first_delimiter(body: &[u8], delimiter: &[u8]) -> Result<usize, Error> {
        let index = if body.starts_with(delimiter) {
            0
        } else {
            let mut line = b"\r\n".to_vec();
            line.extend_from_slice(delimiter);
            find(body, &line).map(|hit| hit + 2).ok_or(Error::Boundary)?
        };
        Ok(index + delimiter.len())
    }

    /// Find the CRLF-prefixed delimiter that ends the part. A body may contain
    /// the delimiter text without the leading CRLF, or a longer token that
    /// starts with it; both stay part of the body.
    fn next_delimiter(body: &[u8], from: usize, delimiter: &[u8]) -> Result<(usize, usize), Error> {
        let mut search = from;
        while let Some(hit) = body.get(search..).and_then(|rest| find(rest, b"\r\n")) {
            let line = search + hit;
            let after = line + 2;
            if body.get(after..).is_some_and(|rest| rest.starts_with(delimiter)) {
                let mut cursor = after + delimiter.len();
                let Some(rest) = body.get(cursor..) else { return Err(Error::Truncated) };
                if rest.starts_with(b"--") {
                    let after = cursor + 2;
                    if body.get(after..).is_none_or(|rest| rest.is_empty() || rest.starts_with(b"\r\n")) {
                        // Point at the close delimiter so the caller's loop
                        // sees `--` and stops, ignoring any epilogue.
                        return Ok((line, cursor));
                    }
                } else {
                    while matches!(body.get(cursor).copied(), Some(b' ' | b'\t')) {
                        cursor += 1;
                    }
                    if body.get(cursor..).is_some_and(|rest| rest.starts_with(b"\r\n")) {
                        // Point at the CRLF that ends the delimiter line: the
                        // caller's loop consumes it before the next part's
                        // headers, exactly as it does after the first delimiter.
                        return Ok((line, cursor));
                    }
                }
            }
            search = after;
        }
        Err(Error::Truncated)
    }

    fn header_block(body: &[u8], mut cursor: usize) -> Result<(Vec<(String, String)>, usize), Error> {
        let start = cursor;
        let mut headers = Vec::new();
        loop {
            let Some(end) = body.get(cursor..).and_then(|rest| find(rest, b"\r\n")) else {
                return Err(Error::Truncated);
            };
            if end == 0 {
                return Ok((headers, cursor + 2));
            }
            if cursor + end - start > MAX_HEADER_BYTES {
                return Err(Error::HeaderTooLarge);
            }
            headers.push(header_line(&body[cursor..cursor + end])?);
            cursor += end + 2;
        }
    }

    fn header_line(line: &[u8]) -> Result<(String, String), Error> {
        let line = std::str::from_utf8(line).map_err(|_| Error::Malformed)?;
        if line.starts_with(' ') || line.starts_with('\t') {
            // Obsolete line folding; no browser sends it.
            return Err(Error::Malformed);
        }
        let (name, value) = line.split_once(':').ok_or(Error::Malformed)?;
        let name = name.trim();
        if name.is_empty() || !name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')) {
            return Err(Error::Malformed);
        }
        Ok((name.to_ascii_lowercase(), value.trim().to_owned()))
    }

    fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
        headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }

    fn disposition(headers: &[(String, String)]) -> Result<(String, Option<String>), Error> {
        let value = header(headers, "content-disposition").ok_or(Error::Malformed)?;
        let mut segments = parameters(value).into_iter();
        if !segments.next().unwrap_or_default().trim().eq_ignore_ascii_case("form-data") {
            return Err(Error::Malformed);
        }
        let mut name = None;
        let mut filename = None;
        let mut extended = None;
        for segment in segments {
            let Some((key, raw)) = segment.split_once('=') else { continue };
            match key.trim().to_ascii_lowercase().as_str() {
                "name" => name = Some(parameter(raw.trim())?),
                "filename" => filename = Some(parameter(raw.trim())?),
                "filename*" => extended = Some(parameter(raw.trim())?),
                _ => {}
            }
        }
        let name = name.filter(|value| !value.is_empty()).ok_or(Error::Malformed)?;
        let filename =
            filename.filter(|value| !value.is_empty()).or_else(|| extended.as_deref().and_then(extended_filename));
        Ok((name, filename))
    }

    /// Split a header value on the `;` separators outside quoted strings, so a
    /// quoted `filename="a;b.txt"` stays one parameter (RFC 7578 section 4.2
    /// uses the RFC 2183 quoted-string syntax).
    fn parameters(value: &str) -> Vec<&str> {
        let mut segments = Vec::new();
        let (mut start, mut quoted, mut escaped) = (0, false, false);
        for (index, byte) in value.bytes().enumerate() {
            if escaped {
                escaped = false;
            } else if quoted && byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = !quoted;
            } else if byte == b';' && !quoted {
                segments.push(&value[start..index]);
                start = index + 1;
            }
        }
        segments.push(&value[start..]);
        segments
    }

    /// A quoted or token parameter. Backslash escapes are removed; CR, LF and
    /// NUL are refused so a header cannot smuggle a second value.
    fn parameter(raw: &str) -> Result<String, Error> {
        let value = if let Some(inner) = raw.strip_prefix('"') {
            let Some(inner) = inner.strip_suffix('"') else { return Err(Error::Malformed) };
            let mut output = String::new();
            let mut escaped = false;
            for character in inner.chars() {
                if escaped {
                    output.push(character);
                    escaped = false;
                } else if character == '\\' {
                    escaped = true;
                } else {
                    output.push(character);
                }
            }
            if escaped {
                return Err(Error::Malformed);
            }
            output
        } else {
            raw.to_owned()
        };
        if value.len() > 1024 || value.chars().any(|character| matches!(character, '\r' | '\n' | '\0')) {
            return Err(Error::Malformed);
        }
        Ok(value)
    }

    /// RFC 5987 `charset'language'value` for `filename*`.
    fn extended_filename(raw: &str) -> Option<String> {
        let mut pieces = raw.splitn(3, '\'');
        let charset = pieces.next()?;
        let _language = pieces.next()?;
        let value = pieces.next()?;
        if !(charset.eq_ignore_ascii_case("utf-8") || charset.eq_ignore_ascii_case("iso-8859-1")) {
            return None;
        }
        let bytes = value.as_bytes();
        let mut output = Vec::with_capacity(bytes.len());
        let mut index = 0;
        while index < bytes.len() {
            if bytes[index] == b'%' {
                let digits = bytes.get(index + 1..index + 3)?;
                let digits = std::str::from_utf8(digits).ok()?;
                output.push(u8::from_str_radix(digits, 16).ok()?);
                index += 3;
            } else {
                output.push(bytes[index]);
                index += 1;
            }
        }
        String::from_utf8(output).ok()
    }

    fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        if needle.is_empty() || needle.len() > haystack.len() {
            return None;
        }
        haystack.windows(needle.len()).position(|window| window == needle)
    }
}

#[cfg(test)]
mod tests {
    use super::request;
    use super::*;

    const ID: &str = "proof-request-0001";

    #[test]
    fn only_d1_overload_is_a_capacity_answer() {
        let saturated = worker::Error::RustError(
            "D1: D1Error { cause: JsValue(Error: D1 DB is overloaded. Too many resources consumed within a 10 second window.) }"
                .to_owned(),
        );
        assert!(overloaded(&saturated));
        assert!(overloaded(&worker::Error::RustError("D1_ERROR: Too many requests queued.".to_owned())));
        assert!(!overloaded(&worker::Error::RustError("D1_ERROR: no such table: platform_users".to_owned())));
    }

    #[test]
    fn datetimes_use_the_reference_offset_on_the_wire_only() {
        assert_eq!(wire_datetime("2026-02-01T00:00:00.000Z").as_deref(), Some("2026-02-01T00:00:00.000+00:00"));
        assert_eq!(wire_datetime("2026-02-01T00:00:00Z").as_deref(), Some("2026-02-01T00:00:00+00:00"));
        assert_eq!(stored_datetime("2026-02-01T00:00:00.000+00:00").as_deref(), Some("2026-02-01T00:00:00.000Z"));
        for value in [
            "",
            "Z",
            "2026-02-01",
            "2026-02-01T00:00:00.000+00:00",
            "2026-02-01 00:00:00.000Z",
            "x2026-02-01T00:00:00Z",
        ] {
            assert_eq!(wire_datetime(value), None, "{value}");
        }
        assert_eq!(stored_datetime("2026-02-01T00:00:00.000+02:00"), None);
    }

    #[test]
    fn body_rewrite_touches_only_system_datetime_keys() {
        let body = br#"{"$id":"a","$createdAt":"2026-02-01T00:00:00.000Z","note":"\"$createdAt\":\"2026-02-01T00:00:00.000Z\"","when":"2026-02-01T00:00:00.000Z","parent":{"$updatedAt":"2026-02-02T00:00:00.000Z","$createdAt":""},"rows":[{"$updatedAt":"2026-02-03T00:00:00.000+00:00"}]}"#;
        let rewritten = String::from_utf8(wire_datetimes(body).expect("rewritten")).expect("utf-8");
        assert_eq!(
            rewritten,
            r#"{"$id":"a","$createdAt":"2026-02-01T00:00:00.000+00:00","note":"\"$createdAt\":\"2026-02-01T00:00:00.000Z\"","when":"2026-02-01T00:00:00.000Z","parent":{"$updatedAt":"2026-02-02T00:00:00.000+00:00","$createdAt":""},"rows":[{"$updatedAt":"2026-02-03T00:00:00.000+00:00"}]}"#
        );
        assert!(wire_datetimes(br#"{"total":0,"rows":[]}"#).is_none());
        assert!(wire_datetimes(br#"["$createdAt","2026-02-01T00:00:00.000Z"]"#).is_none());
    }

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

    #[test]
    fn media_type_parsing_keeps_the_reference_rules() {
        let json = request::MediaType::parse("application/json; charset=UTF-8");
        assert!(json.is_json());
        assert_eq!(json.charset(), Some("utf-8"));
        assert!(!json.is_form());

        // The Worker compares media types case-insensitively; the reference
        // compares the raw type. Keep the lenient Worker rule, but never accept
        // a structured JSON type as the JSON transport.
        let mixed = request::MediaType::parse("Application/JSON; Charset=\"utf-8\"");
        assert!(mixed.is_json());
        assert_eq!(mixed.charset(), Some("utf-8"));
        assert!(!request::MediaType::parse("application/json-patch+json").is_json());
        assert!(!request::MediaType::parse("application/vnd.api+json").is_json());
        assert!(!request::MediaType::parse("text/plain").is_json());
        assert!(!request::MediaType::parse("").is_json());

        let multipart = request::MediaType::parse("multipart/form-data; boundary=----proof; charset=utf-8");
        assert!(multipart.is_multipart());
        assert_eq!(multipart.boundary(), Some("----proof"));
        assert!(!multipart.is_json());

        let form = request::MediaType::parse("application/x-www-form-urlencoded");
        assert!(form.is_form());
        assert!(!form.is_multipart());
    }

    #[test]
    fn route_families_name_their_documented_limits() {
        let json = request::MediaType::parse("application/json");
        let multipart = request::MediaType::parse("multipart/form-data; boundary=proof");
        let family = |path: &str, media: &request::MediaType, range| request::Family::of(path, media, range);

        assert_eq!(family("/v1/teams", &json, false), request::Family::Api);
        assert_eq!(family("/v1/teams", &json, false).limit(), 16_384);
        assert_eq!(family("/v1/account/prefs", &json, false), request::Family::AccountPreferences);
        assert_eq!(family("/v1/account/prefs", &json, false).limit(), 66_560);
        assert_eq!(family("/v1/project/labels", &json, false), request::Family::ProjectMetadata);
        assert_eq!(family("/v1/project/prefs", &json, false).limit(), 512 * 1024);
        assert_eq!(family("/v1/project/templates/email/verification/en", &json, false), request::Family::EmailTemplate);
        assert_eq!(family("/v1/embeddings/text", &json, false), request::Family::Embeddings);
        assert_eq!(family("/v1/embeddings/text", &json, false).limit(), 8 * 1024 * 1024);
        assert_eq!(family("/v1/graphql", &json, false), request::Family::Graphql);
        assert_eq!(family("/v1/graphql", &json, false).limit(), 512_000);
        assert_eq!(family("/v1/graphql", &multipart, false), request::Family::GraphqlUpload);
        assert_eq!(family("/v1/graphql", &multipart, false).limit(), 20_512_000);
        assert_eq!(family("/v1/storage/buckets/b/files", &multipart, false), request::Family::StorageUpload);
        assert_eq!(family("/v1/storage/buckets/b/files", &multipart, true), request::Family::StorageChunk);
        assert_eq!(family("/v1/storage/buckets/b/files", &multipart, true).limit(), 5_308_416);
        assert_eq!(family("/v1/avatars/photo", &multipart, false), request::Family::Avatar);
        assert_eq!(family("/v1/avatars/photo", &multipart, false).limit(), 5_065_536);
        assert_eq!(family("/v1/functions/f/deployments", &multipart, false), request::Family::ComputeUpload);
        assert_eq!(family("/v1/sites/s/deployments", &multipart, false).limit(), 33_554_432);
        assert_eq!(family("/v1/s3/bucket/key", &json, false), request::Family::S3Object);
        assert_eq!(family("/v1/s3/bucket/key", &json, false).limit(), 33_554_432);
    }

    #[test]
    fn framing_rejects_ambiguous_or_invalid_lengths() {
        use request::{BodyError, frame};

        assert_eq!(frame(&[], ""), Ok(None));
        assert_eq!(frame(&["0".to_owned()], ""), Ok(Some(0)));
        assert_eq!(frame(&["123".to_owned()], ""), Ok(Some(123)));
        assert_eq!(frame(&[" 12 ".to_owned()], ""), Ok(Some(12)));
        assert_eq!(frame(&["18446744073709551615".to_owned()], ""), Ok(Some(u64::MAX)));

        for invalid in ["", "+1", "-1", "1.0", "0x10", "1 1", "  ", "99999999999999999999"] {
            assert_eq!(frame(&[invalid.to_owned()], ""), Err(BodyError::InvalidLength), "{invalid:?}");
        }
        assert_eq!(
            frame(&["1".to_owned(), "1".to_owned()], ""),
            Err(BodyError::InvalidLength),
            "a repeated Content-Length is ambiguous"
        );

        assert_eq!(frame(&[], "chunked"), Ok(None));
        assert_eq!(frame(&[], "identity"), Ok(None));
        assert_eq!(frame(&["1".to_owned()], "identity"), Ok(Some(1)));
        assert_eq!(
            frame(&["1".to_owned()], "chunked"),
            Err(BodyError::ConflictingFraming),
            "Content-Length and Transfer-Encoding cannot both frame a body"
        );
        assert_eq!(frame(&[], "gzip"), Err(BodyError::UnsupportedFraming));
        assert_eq!(frame(&[], "gzip, chunked"), Err(BodyError::UnsupportedFraming));
        assert_eq!(frame(&[], "chunked, chunked"), Err(BodyError::UnsupportedFraming));
    }

    #[test]
    fn accept_negotiation_prefers_json_without_406() {
        for accepted in [
            "",
            "*/*",
            "application/*",
            "application/json",
            "APPLICATION/JSON;Q=0.1",
            "text/html, application/json;q=0.9",
            "application/json;q=0, */*;q=0.5",
            "application/vnd.api+json",
        ] {
            assert!(request::accepts_json(accepted), "{accepted:?}");
        }
        for refused in [
            "text/html",
            "application/xml",
            "application/json;q=0",
            "application/json;q=abc",
            "application/json;q=2",
            "image/png, text/plain",
        ] {
            assert!(!request::accepts_json(refused), "{refused:?}");
        }
    }

    #[test]
    fn compression_negotiation_matches_the_reference() {
        for accepted in ["gzip", "GZIP;q=0.5", "*", "br, gzip", "gzip;q=1, deflate"] {
            assert!(request::gzip_acceptable(accepted), "{accepted:?}");
        }
        for refused in ["", "identity", "gzip;q=0", "*;q=0", "gzip;q=0, *;q=1", "br"] {
            assert!(!request::gzip_acceptable(refused), "{refused:?}");
        }

        for compressible in ["application/json", "text/html; charset=utf-8", "application/vnd.api+json"] {
            assert!(request::compressible(&request::MediaType::parse(compressible)), "{compressible:?}");
        }
        for opaque in ["", "image/png", "application/octet-stream", "video/mp4"] {
            assert!(!request::compressible(&request::MediaType::parse(opaque)), "{opaque:?}");
        }
    }

    mod multipart_rules {
        use crate::http::multipart::{self, Error, Limits};

        fn form(boundary: &str, parts: &[(&str, Option<&str>, &str)]) -> Vec<u8> {
            let mut body = Vec::new();
            for (name, filename, content) in parts {
                body.extend_from_slice(
                    format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"").as_bytes(),
                );
                if let Some(filename) = filename {
                    body.extend_from_slice(format!("; filename=\"{filename}\"").as_bytes());
                }
                body.extend_from_slice(b"\r\n\r\n");
                body.extend_from_slice(content.as_bytes());
                body.extend_from_slice(b"\r\n");
            }
            body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
            body
        }

        #[test]
        fn parses_fields_and_files() {
            let body = form("proof", &[("fileId", None, "file-one"), ("file", Some("proof.txt"), "hello\r\nworld")]);
            let parts = multipart::parse(&body, "proof", Limits::bounded(1024)).expect("valid form");
            assert_eq!(parts.len(), 2);
            assert_eq!(parts[0].name, "fileId");
            assert_eq!(parts[0].filename, None);
            assert_eq!(parts[0].body, b"file-one");
            assert_eq!(parts[1].name, "file");
            assert_eq!(parts[1].filename.as_deref(), Some("proof.txt"));
            assert_eq!(parts[1].body, b"hello\r\nworld");
        }

        #[test]
        fn parses_a_part_content_type() {
            let body = b"--proof\r\nContent-Disposition: form-data; name=\"file\"; filename=\"x.txt\"\r\nContent-Type: text/plain\r\n\r\nhello\r\n--proof--\r\n".to_vec();
            let parts = multipart::parse(&body, "proof", Limits::bounded(1024)).expect("valid form");
            assert_eq!(parts[0].content_type.as_deref(), Some("text/plain"));
        }

        #[test]
        fn keeps_boundary_lookalikes_in_the_body() {
            let body = form("proof", &[("field", None, "a\r\n--proofX\r\nb")]);
            let parts = multipart::parse(&body, "proof", Limits::bounded(1024)).expect("valid form");
            assert_eq!(parts[0].body, b"a\r\n--proofX\r\nb");
        }

        #[test]
        fn allows_preamble_and_epilogue() {
            let mut body = b"this is a preamble\r\n".to_vec();
            body.extend_from_slice(&form("proof", &[("field", None, "value")]));
            body.extend_from_slice(b"epilogue");
            let parts = multipart::parse(&body, "proof", Limits::bounded(1024)).expect("valid form");
            assert_eq!(parts[0].body, b"value");
        }

        #[test]
        fn accepts_an_empty_part_body() {
            let body = form("proof", &[("field", None, "")]);
            let parts = multipart::parse(&body, "proof", Limits::bounded(1024)).expect("valid form");
            assert!(parts[0].body.is_empty());
        }

        #[test]
        fn rejects_a_truncated_body() {
            let mut body = form("proof", &[("field", None, "value")]);
            body.truncate(body.len() - 4);
            assert_eq!(multipart::parse(&body, "proof", Limits::bounded(1024)), Err(Error::Truncated));
        }

        #[test]
        fn rejects_the_wrong_boundary() {
            let body = form("proof", &[("field", None, "value")]);
            assert_eq!(multipart::parse(&body, "other", Limits::bounded(1024)), Err(Error::Boundary));
        }

        #[test]
        fn rejects_an_invalid_boundary() {
            for boundary in ["", "line\r\nbreak", "quote\"", "trailing "] {
                assert!(!multipart::valid_boundary(boundary), "{boundary:?}");
            }
            assert!(multipart::valid_boundary("----WebKitFormBoundaryXyz123"));
            assert!(multipart::valid_boundary("with space"));
            assert!(!multipart::valid_boundary(&"a".repeat(71)));
        }

        #[test]
        fn enforces_part_and_total_caps() {
            let body = form("proof", &[("field", None, "0123456789")]);
            let part = Limits { max_parts: 10, part_bytes: 5, total_bytes: 1024 };
            assert_eq!(multipart::parse(&body, "proof", part), Err(Error::PartTooLarge));
            let total = Limits { max_parts: 10, part_bytes: 1024, total_bytes: body.len() - 1 };
            assert_eq!(multipart::parse(&body, "proof", total), Err(Error::PartTooLarge));
        }

        #[test]
        fn enforces_the_part_count() {
            let parts = (0..3).map(|index| (format!("field{index}"), None, "x")).collect::<Vec<_>>();
            let borrowed =
                parts.iter().map(|(name, filename, content)| (name.as_str(), *filename, *content)).collect::<Vec<_>>();
            let body = form("proof", &borrowed);
            let limits = Limits { max_parts: 2, part_bytes: 1024, total_bytes: 1024 };
            assert_eq!(multipart::parse(&body, "proof", limits), Err(Error::TooManyParts));
        }

        #[test]
        fn rejects_obsolete_header_folding() {
            let body =
                b"--proof\r\nContent-Disposition: form-data; name=\"field\"\r\n folded\r\n\r\nvalue\r\n--proof--\r\n"
                    .to_vec();
            assert_eq!(multipart::parse(&body, "proof", Limits::bounded(1024)), Err(Error::Malformed));
        }

        #[test]
        fn rejects_a_missing_or_empty_name() {
            for disposition in ["form-data", "form-data; filename=\"x.txt\"", "form-data; name=\"\""] {
                let body = format!("--proof\r\nContent-Disposition: {disposition}\r\n\r\nvalue\r\n--proof--\r\n");
                assert_eq!(
                    multipart::parse(body.as_bytes(), "proof", Limits::bounded(1024)),
                    Err(Error::Malformed),
                    "{disposition:?}"
                );
            }
        }

        #[test]
        fn parses_quoted_and_extended_filenames() {
            let body = b"--proof\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a;b\\\"c.txt\"\r\n\r\nvalue\r\n--proof--\r\n".to_vec();
            let parts = multipart::parse(&body, "proof", Limits::bounded(1024)).expect("valid form");
            assert_eq!(parts[0].filename.as_deref(), Some("a;b\"c.txt"));

            let body = b"--proof\r\nContent-Disposition: form-data; name=\"file\"; filename*=UTF-8''caf%C3%A9.txt\r\n\r\nvalue\r\n--proof--\r\n".to_vec();
            let parts = multipart::parse(&body, "proof", Limits::bounded(1024)).expect("valid form");
            assert_eq!(parts[0].filename.as_deref(), Some("café.txt"));
        }

        #[test]
        fn rejects_lf_only_and_unbounded_headers() {
            let body = b"--proof\nContent-Disposition: form-data; name=\"field\"\n\nvalue\n--proof--\n".to_vec();
            assert_eq!(multipart::parse(&body, "proof", Limits::bounded(1024)), Err(Error::Malformed));

            let mut body = b"--proof\r\nContent-Disposition: form-data; name=\"field\"\r\n".to_vec();
            body.extend_from_slice(&vec![b'a'; multipart::MAX_HEADER_BYTES]);
            body.extend_from_slice(b"\r\n\r\nvalue\r\n--proof--\r\n");
            let limits = Limits { max_parts: 10, part_bytes: 100_000, total_bytes: 100_000 };
            assert_eq!(multipart::parse(&body, "proof", limits), Err(Error::HeaderTooLarge));
        }
    }
}
