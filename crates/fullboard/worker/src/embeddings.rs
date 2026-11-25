//! `POST /v1/embeddings/text`: text embeddings from the configured Appwrite
//! embedding service.
//!
//! The reference authorises the route with the `embeddings.write` scope
//! (console admins, project API keys and signed-in project users) and proxies
//! the request to the `appwrite-embedding` container, which the Compose stack
//! keeps behind the `embedding` profile. `_APP_EMBEDDING` defaults to
//! `enabled`; any other value answers the reference service-disabled error
//! before the provider is reached.
//!
//! `_APP_EMBEDDING_PROVIDER` selects where vectors come from:
//!
//! - `appwrite` (default) calls the Appwrite embedding endpoint
//!   (`_APP_EMBEDDING_ENDPOINT`, default `http://appwrite-embedding:3000/embed`)
//!   with `_APP_EMBEDDING_TIMEOUT` in milliseconds. Every batch is posted with
//!   `{"model", "texts"}` and answered with `{"embeddings", "tokens",
//!   "total_duration"}`. The last two are not part of the response: the
//!   reference exposes them only through usage metrics, and this Worker does
//!   not record usage for this route.
//! - `local` answers from a deterministic generator: FNV-1a over the model and
//!   text seeds a xorshift stream, so the same text always yields the same
//!   vector of the model's dimension. It needs no container, network or
//!   credential, which is what local development and the proofs use. It is not
//!   a semantic model; use `appwrite` for real similarity search.
//!
//! Any other provider name answers an explicit `501 general_service_unsupported`
//! instead of silently falling back: a deployment that names a provider this
//! runtime has no adapter for must not appear to embed.
//!
//! Texts are validated like the reference: a required array of at most
//! `_APP_LIMIT_DATABASE_BATCH` (default 100) strings, each non-blank in the
//! Unicode sense. The whitelist is exactly `nomic-embed-text` and
//! `all-minilm`. The provider is called in chunks of `APP_EMBEDDING_BATCH_LIMIT`
//! (100); a failed chunk contributes one error entry per text, and a request
//! whose texts all failed answers `503 general_embedding_unavailable`. A
//! provider answer whose vector count does not match the batch's text count is
//! a failed chunk, as the reference's embedder raises there. A provider
//! `text_too_long` error answers `400 general_embedding_text_too_long` with the
//! text's index in the request. Nothing from the input texts, the provider
//! error body or the optional API key is logged.

use serde_json::{Map, Value, json};
use worker::wasm_bindgen::JsCast;
use worker::{AbortSignal, Env, Fetch, Headers, Method, Request, RequestInit, Response, Result, d1::D1Type};

use crate::{
    access::{self, Access, Denial, Scope},
    account::{self, invalid_parameter},
    http, origin,
    project::console_proof,
};

/// The reference's `APP_EMBEDDING_BATCH_LIMIT`: texts per provider request,
/// independent of the request-wide limit a plan may raise.
const PROVIDER_BATCH: usize = 100;
/// The reference server's body budget for this route. A request larger than
/// this is refused before it reaches the provider.
const MAX_BODY: usize = 8 * 1024 * 1024;
/// A provider answer larger than this is treated as a failed batch instead of
/// being buffered without bound.
const MAX_PROVIDER_BODY: usize = 32 * 1024 * 1024;
const DEFAULT_ENDPOINT: &str = "http://appwrite-embedding:3000/embed";
const DEFAULT_TIMEOUT_MS: u64 = 30_000;
/// The adapter retries twice, with exponential backoff.
const PROVIDER_RETRIES: u32 = 2;
const RETRY_DELAY_MS: u64 = 500;
const SCOPE: &[&str] = &["embeddings.write"];
const ERROR_TEXT: &str = "Error while generating embedding";

#[derive(Clone, Copy)]
struct Model {
    name: &'static str,
    dimension: usize,
}

const MODELS: [Model; 2] =
    [Model { name: "nomic-embed-text", dimension: 768 }, Model { name: "all-minilm", dimension: 384 }];

/// Where embedding vectors come from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Provider {
    /// The Appwrite embedding service behind `_APP_EMBEDDING_ENDPOINT`.
    Appwrite,
    /// A deterministic generator for local development and proofs.
    Local,
}

pub fn matches(path: &str) -> bool {
    path == "/v1/embeddings/text"
}

pub async fn respond(request: &mut Request, env: &Env) -> Result<Response> {
    if request.method() != Method::Post {
        return http::route_not_found();
    }
    if let Err(response) = authorize(request, env).await? {
        return Ok(response);
    }
    if !embedding_enabled(env) {
        return http::error(
            403,
            "general_service_disabled",
            "The requested service is disabled. You can enable the service from the Appwrite console.",
        );
    }
    let provider = match provider(env)? {
        Ok(provider) => provider,
        Err(response) => return Ok(response),
    };

    let body = match json_body(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    let texts = match texts(&body, text_limit(env)) {
        Ok(texts) => texts,
        Err(response) => return Ok(response),
    };
    let model = match model(&body) {
        Ok(model) => model,
        Err(response) => return Ok(response),
    };

    let endpoint = setting(env, "EMBEDDING_ENDPOINT").unwrap_or_else(|| DEFAULT_ENDPOINT.to_owned());
    let timeout = setting(env, "EMBEDDING_TIMEOUT")
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(DEFAULT_TIMEOUT_MS)
        .clamp(1, u64::from(u32::MAX));
    let api_key = setting(env, "EMBEDDING_API_KEY");

    let mut results = Vec::with_capacity(texts.len());
    let mut errors = 0;
    for (position, batch) in texts.chunks(PROVIDER_BATCH).enumerate() {
        let embedded = match provider {
            Provider::Local => Ok(local_vectors(model, batch)),
            Provider::Appwrite => embed(&endpoint, timeout, api_key.as_deref(), model, batch).await,
        };
        match embedded {
            Ok(vectors) => {
                for vector in vectors {
                    results.push(embedding(model, vector, ""));
                }
            }
            Err(Failure::TextTooLong { index, tokens, limit }) => {
                let index = position * PROVIDER_BATCH + index;
                return http::error(
                    400,
                    "general_embedding_text_too_long",
                    &format!(
                        "Text at index {index} has {tokens} tokens, but {} accepts up to {limit}. Split it into smaller chunks and try again.",
                        model.name
                    ),
                );
            }
            Err(Failure::Unavailable) => {
                errors += batch.len();
                for _ in batch {
                    results.push(embedding(model, Vec::new(), ERROR_TEXT));
                }
            }
        }
    }

    if errors > 0 && errors == texts.len() {
        return http::error(
            503,
            "general_embedding_unavailable",
            "The embedding service could not generate embeddings for this request. Please try again later.",
        );
    }
    http::json_response(&json!({
        "total": results.len(),
        "embeddings": results,
    }))
}

/// Authorises the route the way the reference does: console admin mode with a
/// console membership on the project, a standard project key holding
/// `embeddings.write`, or a signed-in project user (the reference's `users`
/// role carries the scope). Guests hold no such scope.
async fn authorize(request: &Request, env: &Env) -> Result<std::result::Result<(), Response>> {
    let project = access::request_project(request)?;
    let db = env.d1("PLATFORM")?;
    if access::admin_mode(request, &project)? {
        if db
            .prepare("SELECT 1 AS present FROM platform_projects WHERE id=?1")
            .bind_refs([D1Type::Text(&project)].iter())?
            .first::<u8>(Some("present"))
            .await?
            .is_none()
        {
            return Ok(Err(Denial::ProjectNotFound.response()?));
        }
        let (_, user) = match console_proof(request, &db).await? {
            Ok(proof) => proof,
            Err(denial) => return Ok(Err(denial.response()?)),
        };
        let member = db
            .prepare(
                "SELECT 1 AS allowed FROM platform_projects p
                 JOIN platform_memberships m
                   ON (m.project_id,m.team_id)=('console',json_extract(p.project_metadata,'$.teamId'))
                 WHERE p.id=?1 AND m.user_id=?2 AND m.confirmed=1
                   AND EXISTS (SELECT 1 FROM json_each(m.roles) role
                     WHERE role.value IN ('owner','admin','developer')
                        OR role.value IN ('project-'||p.id||'-owner','project-'||p.id||'-admin',
                                          'project-'||p.id||'-developer'))",
            )
            .bind_refs([D1Type::Text(&project), D1Type::Text(&user)].iter())?
            .first::<u8>(Some("allowed"))
            .await?;
        return Ok(if member == Some(1) { Ok(()) } else { Err(Denial::Unauthorized.response()?) });
    }

    match access::require_project(request, env, Scope::Public, &project).await? {
        Access::Granted { project, session, key_digest } => {
            let permitted = match (&key_digest, &session) {
                (Some(digest), _) => access::key_scopes(&db, &project, digest)
                    .await?
                    .is_some_and(|scopes| scopes.iter().any(|name| SCOPE.contains(&name.as_str()))),
                (None, Some(_)) => true,
                (None, None) => false,
            };
            if permitted {
                Ok(Ok(()))
            } else {
                let role = if key_digest.is_some() {
                    "applications"
                } else if session.is_some() {
                    "users"
                } else {
                    "guests"
                };
                Ok(Err(Denial::Scope { names: SCOPE, role }.response()?))
            }
        }
        Access::Denied(denial) => Ok(Err(denial.response()?)),
    }
}

/// Reads the JSON body, treating an absent or empty one as `{}` like the
/// reference's parameter parser.
async fn json_body(request: &mut Request) -> Result<std::result::Result<Map<String, Value>, Response>> {
    if request.inner().body().is_none() || request.headers().get("content-length")?.as_deref() == Some("0") {
        return Ok(Ok(Map::new()));
    }
    match account::input_with_limit::<Value>(request, MAX_BODY).await? {
        Ok(Value::Object(fields)) => Ok(Ok(fields)),
        Ok(Value::Array(items)) if items.is_empty() => Ok(Ok(Map::new())),
        Ok(_) => Ok(Err(http::error(400, "general_argument_invalid", "Invalid JSON object")?)),
        Err(response) => Ok(Err(response)),
    }
}

fn text_limit(env: &Env) -> usize {
    origin::variable(env, "_APP_LIMIT_DATABASE_BATCH")
        .and_then(|value| value.parse::<isize>().ok())
        .map_or(100, |value| value.max(1) as usize)
}

fn texts(body: &Map<String, Value>, limit: usize) -> std::result::Result<Vec<String>, Response> {
    let Some(value) = body.get("texts") else {
        return Err(
            http::error(400, "general_argument_invalid", "Param \"texts\" is not optional.").expect("valid error")
        );
    };
    let invalid = || {
        invalid_parameter(
            "texts",
            &format!(
                "Value must a valid array no longer than {limit} items and Value must be a valid string and at least 1 chars and not be blank"
            ),
        )
        .expect("valid error")
    };
    let Value::Array(items) = value else { return Err(invalid()) };
    if items.len() > limit {
        return Err(invalid());
    }
    let mut texts = Vec::with_capacity(items.len());
    for item in items {
        let Value::String(text) = item else { return Err(invalid()) };
        if is_blank(text) {
            return Err(invalid());
        }
        texts.push(text.clone());
    }
    Ok(texts)
}

fn model(body: &Map<String, Value>) -> std::result::Result<Model, Response> {
    let name = match body.get("model") {
        None | Some(Value::Null) => MODELS[0].name,
        Some(Value::String(name)) => name.as_str(),
        Some(_) => return Err(invalid_model()),
    };
    MODELS.iter().copied().find(|model| model.name == name).ok_or_else(invalid_model)
}

fn invalid_model() -> Response {
    invalid_parameter("model", "Value must be one of (nomic-embed-text, all-minilm)").expect("valid error")
}

fn embedding(model: Model, vector: Vec<f64>, error: &str) -> Value {
    json!({
        "model": model.name,
        "dimension": model.dimension,
        "embedding": vector,
        "error": error,
    })
}

/// `preg_match('/[^\p{Z}\p{Cf}\s]/u', $value) !== 1`: only Unicode separators,
/// format characters and whitespace. `char::is_whitespace` covers `\s` and
/// `\p{Z}`; the ranges below are the Unicode `Cf` characters JSON can carry.
fn is_blank(value: &str) -> bool {
    value.chars().all(|character| character.is_whitespace() || is_format(character))
}

fn is_format(character: char) -> bool {
    matches!(
        character as u32,
        0x00AD
            | 0x0600..=0x0605
            | 0x061C
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x180E
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
            | 0xE0020..=0xE007F
    )
}

/// `_APP_EMBEDDING` defaults to `enabled`; any other value (an empty one
/// included) closes the route, as the reference's strict comparison does.
fn embedding_enabled(env: &Env) -> bool {
    ["_APP_EMBEDDING", "APP_EMBEDDING"]
        .into_iter()
        .find_map(|name| env.var(name).ok().map(|value| value.to_string()))
        .is_none_or(|value| value == "enabled")
}

/// Reads a setting under the Worker (`APP_*`) or reference (`_APP_*`) prefix.
fn setting(env: &Env, name: &str) -> Option<String> {
    [format!("_APP_{name}"), format!("APP_{name}")]
        .into_iter()
        .find_map(|key| env.var(&key).ok().map(|value| value.to_string()))
        .filter(|value| !value.is_empty())
}

/// `_APP_EMBEDDING_PROVIDER`: `appwrite` (the default, and what an unset value
/// means) or `local`. A name this runtime has no adapter for is an explicit
/// 501, never a silent fallback to the remote default.
fn provider(env: &Env) -> Result<std::result::Result<Provider, Response>> {
    let name = setting(env, "EMBEDDING_PROVIDER");
    match name.as_deref() {
        None | Some("appwrite") => Ok(Ok(Provider::Appwrite)),
        Some("local") => Ok(Ok(Provider::Local)),
        Some(name) => Ok(Err(http::error(
            501,
            "general_service_unsupported",
            &format!(
                "The configured embedding provider \"{name}\" is not available in this Worker runtime. Set _APP_EMBEDDING_PROVIDER to \"appwrite\" or \"local\", or remove it."
            ),
        )?)),
    }
}

/// Deterministic vectors for the local provider: FNV-1a over the model name and
/// text seeds an xorshift64 stream, so a text always maps to the same vector of
/// the model's dimension.
fn local_vectors(model: Model, texts: &[String]) -> Vec<Vec<f64>> {
    texts.iter().map(|text| local_vector(model, text)).collect()
}

fn local_vector(model: Model, text: &str) -> Vec<f64> {
    let mut state = fnv1a(model.name.as_bytes());
    state = fnv1a_from(state, text.as_bytes());
    if state == 0 {
        state = 0x9E37_79B9_7F4A_7C15;
    }
    let mut vector = Vec::with_capacity(model.dimension);
    for _ in 0..model.dimension {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        vector.push((state as f64 / u64::MAX as f64) * 2.0 - 1.0);
    }
    vector
}

fn fnv1a(bytes: &[u8]) -> u64 {
    fnv1a_from(0xCBF2_9CE4_8422_2325, bytes)
}

fn fnv1a_from(mut hash: u64, bytes: &[u8]) -> u64 {
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    hash
}

enum Failure {
    TextTooLong { index: usize, tokens: u64, limit: u64 },
    Unavailable,
}

/// One provider call, with the adapter's two retries on transport failures and
/// retryable statuses. A text-too-long answer is returned immediately: the
/// reference stops the request there instead of reporting per-text errors.
async fn embed(
    endpoint: &str,
    timeout: u64,
    api_key: Option<&str>,
    model: Model,
    texts: &[String],
) -> std::result::Result<Vec<Vec<f64>>, Failure> {
    let payload = json!({"model": model.name, "texts": texts}).to_string();
    let mut attempt = 0;
    loop {
        match call(endpoint, timeout, api_key, &payload).await {
            Call::Ready { status, body } if (200..300).contains(&status) => {
                return batch(&body, texts.len()).ok_or(Failure::Unavailable);
            }
            Call::Ready { status, body } => {
                if let Some(failure) = too_long(&body) {
                    return Err(failure);
                }
                let retryable = matches!(status, 408 | 409 | 429) || status >= 500;
                if !retryable || attempt >= PROVIDER_RETRIES {
                    return Err(Failure::Unavailable);
                }
            }
            Call::Transport => {
                if attempt >= PROVIDER_RETRIES {
                    return Err(Failure::Unavailable);
                }
            }
        }
        pause(RETRY_DELAY_MS * (1 << attempt)).await;
        attempt += 1;
    }
}

/// Waits between provider attempts. `worker::Delay` asserts that `setTimeout`
/// returns a number, which Miniflare's Node-backed global does not (it returns a
/// Timeout object), so the timer handle is ignored here.
async fn pause(milliseconds: u64) {
    let promise = worker::js_sys::Promise::new(&mut |resolve, _reject| {
        let global = worker::js_sys::global();
        let timer = worker::js_sys::Reflect::get(&global, &worker::wasm_bindgen::JsValue::from_str("setTimeout"))
            .ok()
            .and_then(|timer| timer.dyn_into::<worker::js_sys::Function>().ok());
        match timer {
            Some(timer) => {
                let milliseconds = worker::wasm_bindgen::JsValue::from_f64(milliseconds as f64);
                let _ = timer.call2(&global, resolve.as_ref(), &milliseconds);
            }
            None => {
                let _ = resolve.call0(&worker::wasm_bindgen::JsValue::NULL);
            }
        }
    });
    let _ = worker::wasm_bindgen_futures::JsFuture::from(promise).await;
}

enum Call {
    Ready { status: u16, body: Vec<u8> },
    Transport,
}

async fn call(endpoint: &str, timeout: u64, api_key: Option<&str>, payload: &str) -> Call {
    let headers = Headers::new();
    if headers.set("content-type", "application/json").is_err() {
        return Call::Transport;
    }
    if headers.set("accept", "application/json").is_err() {
        return Call::Transport;
    }
    if let Some(key) = api_key
        && headers.set("authorization", &format!("Bearer {key}")).is_err()
    {
        return Call::Transport;
    }
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_headers(headers)
        .with_body(Some(worker::wasm_bindgen::JsValue::from_str(payload)));
    let Ok(request) = Request::new_with_init(endpoint, &init) else {
        return Call::Transport;
    };
    let signal: AbortSignal = web_sys::AbortSignal::timeout_with_u32(timeout as u32).into();
    let Ok(mut response) = Fetch::Request(request).send_with_signal(&signal).await else {
        return Call::Transport;
    };
    let status = response.status_code();
    let Ok(body) = response.bytes().await else { return Call::Transport };
    if body.len() > MAX_PROVIDER_BODY {
        return Call::Transport;
    }
    Call::Ready { status, body }
}

/// The provider's `{"error": {"type": "text_too_long", "index", "tokens",
/// "limit"}}` answer, with the index inside the batch.
fn too_long(body: &[u8]) -> Option<Failure> {
    let json: Value = serde_json::from_slice(body).ok()?;
    let error = json.get("error")?.as_object()?;
    if error.get("type")?.as_str()? != "text_too_long" {
        return None;
    }
    Some(Failure::TextTooLong {
        index: usize::try_from(error.get("index")?.as_u64()?).ok()?,
        tokens: error.get("tokens")?.as_u64()?,
        limit: error.get("limit")?.as_u64()?,
    })
}

/// The provider answer, accepted only when it carries exactly one vector per
/// text in the batch: the reference embedder raises on a count mismatch, which
/// this route reports as a failed chunk rather than misaligned results.
fn batch(body: &[u8], expected: usize) -> Option<Vec<Vec<f64>>> {
    vectors(body).filter(|vectors| vectors.len() == expected)
}

/// Validates the provider answer the way the adapter does: an object with one
/// non-empty numeric vector per text, in order. Tokens and duration are not
/// part of the response.
fn vectors(body: &[u8]) -> Option<Vec<Vec<f64>>> {
    let json: Value = serde_json::from_slice(body).ok()?;
    if !json.is_object() {
        return None;
    }
    let rows = json.get("embeddings")?.as_array()?;
    let mut vectors = Vec::with_capacity(rows.len());
    for row in rows {
        let row = row.as_array()?;
        if row.is_empty() {
            return None;
        }
        let vector = row.iter().map(|value| value.as_f64()).collect::<Option<Vec<_>>>()?;
        vectors.push(vector);
    }
    Some(vectors)
}

#[cfg(test)]
mod tests {
    use super::{MODELS, batch, is_blank, local_vector, vectors};

    #[test]
    fn blank_uses_unicode_separators_and_format_characters() {
        for value in ["", " \t\n", "\u{00A0}", "\u{200B}", "\u{200D}", "\u{3000}", "\u{FEFF}"] {
            assert!(is_blank(value), "{value:?} is blank");
        }
        for value in ["hello", "  hello  ", "\u{00A0}x"] {
            assert!(!is_blank(value), "{value:?} is not blank");
        }
    }

    #[test]
    fn vectors_requires_one_non_empty_numeric_vector_per_text() {
        assert_eq!(vectors(br#"{"embeddings":[[0,1.5]]}"#), Some(vec![vec![0.0, 1.5]]));
        assert_eq!(vectors(br#"{"embeddings":[]}"#), Some(Vec::new()));
        assert_eq!(vectors(br#"{"embeddings":[[]]}"#), None);
        assert_eq!(vectors(br#"{"embeddings":[["x"]]}"#), None);
        assert_eq!(vectors(br#"{"embeddings":[[0]]"#), None);
        assert_eq!(vectors(br#"[]"#), None);
    }

    #[test]
    fn batch_requires_one_vector_per_text() {
        assert_eq!(batch(br#"{"embeddings":[[0],[1]]}"#, 2), Some(vec![vec![0.0], vec![1.0]]));
        assert_eq!(batch(br#"{"embeddings":[[0],[1]]}"#, 1), None);
        assert_eq!(batch(br#"{"embeddings":[[0]]}"#, 2), None);
        assert_eq!(batch(br#"{"embeddings":[]}"#, 0), Some(Vec::new()));
    }

    #[test]
    fn local_vectors_are_deterministic_and_model_sized() {
        for model in MODELS {
            let first = local_vector(model, "Appwrite helps developers build applications.");
            let second = local_vector(model, "Appwrite helps developers build applications.");
            let other = local_vector(model, "Find documents with semantic search.");
            assert_eq!(first.len(), model.dimension);
            assert_eq!(first, second, "{} must be deterministic", model.name);
            assert_ne!(first, other, "{} must separate texts", model.name);
            assert!(first.iter().all(|value| value.is_finite() && (-1.0..=1.0).contains(value)));
            assert!(first.iter().any(|value| *value != 0.0));
        }
    }
}
