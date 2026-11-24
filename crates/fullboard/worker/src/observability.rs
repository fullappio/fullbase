//! Request correlation and redacted error logging for the Worker.
//!
//! Everything here is pure: no `worker` runtime type is imported, so the same
//! code compiles for wasm32 and for host-side unit tests. The caller supplies
//! the clock (`worker::Date::now()`), the console sink (`worker::console_error!`)
//! and the header values; see `docs/observability-code.md` for the exact wiring
//! in `lib.rs`/`http.rs`.
//!
//! Logging rules enforced by this module:
//!
//! - The structured error line contains only a route, a method, a status, a
//!   request id, a duration and a fixed error category. It never accepts a
//!   message, an error `Display`, a header value, a body, a query value or a
//!   user-controlled parameter.
//! - A request id is echoed only when it matches the restricted id shape;
//!   otherwise a fresh random id is generated.
//! - Routes lose their query string and fragment, and unsafe characters are
//!   removed before they reach the JSON line.

// The redaction and placeholder helpers are the module's contract: the fetch
// wiring uses the id and error-line functions, while `redact_text` and the
// `redact_*` placeholders are consumed by free-text call sites landing in
// parallel. Unit tests exercise all of them; remove this allow once every
// helper has a non-test caller.
#![allow(dead_code)]

use std::fmt::Write;

use serde::Serialize;

/// Incoming correlation header. Cloudflare leaves it untouched.
pub const REQUEST_ID_HEADER: &str = "x-request-id";
/// Cloudflare edge request identifier, used when the client sent no safe id.
pub const CF_RAY_HEADER: &str = "cf-ray";
/// Fallback used when no safe incoming id exists and generation fails.
pub const UNKNOWN_REQUEST_ID: &str = "req_unknown";
/// Placeholder for an opaque secret that has no useful public representation.
pub const REDACTED: &str = "[redacted]";
/// Placeholder for a token, API key or session secret.
pub const REDACTED_TOKEN: &str = "[redacted-token]";
/// Placeholder for an email address.
pub const REDACTED_EMAIL: &str = "[redacted-email]";
/// Placeholder for a phone number.
pub const REDACTED_PHONE: &str = "[redacted-phone]";
/// Placeholder for a URL that could not be reduced to a safe value.
pub const REDACTED_URL: &str = "[redacted-url]";

/// Shortest accepted client id. A single log-safe character is still safe to
/// echo; validity is about characters and bounds, not entropy.
pub const REQUEST_ID_MIN_LEN: usize = 1;
/// Longest accepted client id, in bytes.
pub const REQUEST_ID_MAX_LEN: usize = 128;

const GENERATED_REQUEST_ID_BYTES: usize = 16;
const MAX_ROUTE_LEN: usize = 256;
const MAX_URL_LEN: usize = 256;
const MAX_TEXT_LEN: usize = 512;
const MAX_WORD_LEN: usize = 96;

/// A fixed, closed set of error classes. Using an enum instead of a string is
/// what keeps accidental secrets out of the `error_category` field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCategory {
    /// Unexpected handler failure.
    Internal,
    /// D1 or another database operation failed.
    Database,
    /// R2 or another object-storage operation failed.
    Storage,
    /// Queue production or delivery failed.
    Queue,
    /// A remote provider failed.
    Upstream,
    /// A deadline elapsed.
    Timeout,
}

impl ErrorCategory {
    /// Stable wire value, also used by the JSON serializer.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Internal => "internal",
            Self::Database => "database",
            Self::Storage => "storage",
            Self::Queue => "queue",
            Self::Upstream => "upstream",
            Self::Timeout => "timeout",
        }
    }
}

/// Wall-clock timer expressed in milliseconds since the Unix epoch.
///
/// `std::time::Instant` is not available on `wasm32-unknown-unknown` in the
/// Workers runtime, so callers pass `worker::Date::now().as_millis()` at the
/// start and at the end of the request. The subtraction saturates: a clock that
/// moves backwards reports `0`, never a huge unsigned duration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timer {
    started_ms: u64,
}

impl Timer {
    /// Starts a timer at an absolute epoch millisecond value.
    pub const fn start(started_ms: u64) -> Self {
        Self { started_ms }
    }

    /// Milliseconds elapsed up to `now_ms`, saturating at `0`.
    pub const fn elapsed_ms(self, now_ms: u64) -> u64 {
        now_ms.saturating_sub(self.started_ms)
    }
}

/// Resolves a request id from incoming headers, generating one when neither is
/// safe. This is the function a fetch handler calls once per request.
pub fn request_id(x_request_id: Option<&str>, cf_ray: Option<&str>) -> String {
    incoming_request_id(x_request_id, cf_ray).unwrap_or_else(new_request_id)
}

/// Returns the first safe incoming correlation id.
///
/// `X-Request-Id` wins because it is the caller's explicit correlation value.
/// `CF-Ray` is the fallback because Cloudflare assigns it at the edge and it is
/// already shown in Workers Logs. Invalid values are ignored, never sanitized
/// into something that looks trusted.
pub fn incoming_request_id(x_request_id: Option<&str>, cf_ray: Option<&str>) -> Option<String> {
    if let Some(value) = x_request_id.map(str::trim).filter(|value| is_safe_request_id(value)) {
        return Some(value.to_owned());
    }
    cf_ray.map(str::trim).filter(|value| is_safe_cf_ray(value)).map(str::to_owned)
}

/// A client-supplied id is accepted only when it is a bounded, log-safe token.
///
/// The allowed alphabet is ASCII alphanumeric plus `-`, `_`, `.` and `:`. That
/// excludes whitespace, quotes, control characters, slashes, `%`, `=` and `&`,
/// so an id cannot forge a JSON field or smuggle a query fragment into a log.
pub fn is_safe_request_id(value: &str) -> bool {
    (REQUEST_ID_MIN_LEN..=REQUEST_ID_MAX_LEN).contains(&value.len())
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
}

/// Accepts a Cloudflare `CF-Ray` value (`16 hex digits`, `-`, `3 uppercase
/// alphanumeric colo characters`). Anything else is ignored rather than logged.
pub fn is_safe_cf_ray(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 20
        && bytes[16] == b'-'
        && bytes[..16].iter().all(u8::is_ascii_hexdigit)
        && bytes[17..].iter().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
}

/// Generates a correlation id with 128 bits of entropy from the runtime CSPRNG.
///
/// `getrandom` uses the Workers Web Crypto backend through the crate's
/// `wasm_js` feature. A CSPRNG failure is not actionable in the request path, so
/// it degrades to a constant id instead of panicking or failing the request;
/// correlation is lost, but the response is still served and the error line
/// still says which request could not be correlated.
pub fn new_request_id() -> String {
    let mut bytes = [0u8; GENERATED_REQUEST_ID_BYTES];
    if getrandom::fill(&mut bytes).is_err() {
        return UNKNOWN_REQUEST_ID.to_owned();
    }
    let mut id = String::with_capacity(4 + GENERATED_REQUEST_ID_BYTES * 2);
    id.push_str("req_");
    for byte in bytes {
        write!(&mut id, "{byte:02x}").expect("String writes cannot fail");
    }
    id
}

/// True for the only statuses that get a structured error line: 5xx.
pub fn is_server_error(status: u16) -> bool {
    (500..=599).contains(&status)
}

/// Builds the structured error line, or `None` when the status is not 5xx.
///
/// The field order is part of the contract and is asserted by the unit tests:
///
/// ```json
/// {"event":"http_error","route":"/v1/health","method":"GET","status":503,"request_id":"req_0123","duration_ms":42,"error_category":"upstream"}
/// ```
///
/// Inputs are sanitized again here, even when the caller already used
/// [`redact_route`] and [`request_id`], so a direct call cannot leak a query
/// string, a malformed id or an unsafe method.
pub fn error_log(
    route: &str,
    method: &str,
    status: u16,
    request_id: &str,
    duration_ms: u64,
    category: ErrorCategory,
) -> Option<String> {
    if !is_server_error(status) {
        return None;
    }
    let route = redact_route(route);
    let method = safe_method(method);
    let request_id = safe_request_id(request_id);
    let event = ErrorEvent {
        event: "http_error",
        route: &route,
        method,
        status,
        request_id,
        duration_ms,
        error_category: category,
    };
    serde_json::to_string(&event).ok()
}

#[derive(Debug, Serialize)]
struct ErrorEvent<'a> {
    event: &'static str,
    route: &'a str,
    method: &'a str,
    status: u16,
    request_id: &'a str,
    duration_ms: u64,
    error_category: ErrorCategory,
}

/// Reduces a route to a bounded, single-line value and drops the query string
/// and fragment. A missing route becomes `/` so the JSON shape stays stable.
pub fn redact_route(value: &str) -> String {
    let path = value.split(['?', '#']).next().unwrap_or_default().trim();
    let mut route = String::with_capacity(path.len().min(MAX_ROUTE_LEN));
    push_url_path(&mut route, path, MAX_ROUTE_LEN);
    if route.is_empty() { "/".to_owned() } else { route }
}

/// Redacts a URL for logging.
///
/// Removes the query string and fragment entirely (the values are never kept,
/// not even truncated), removes userinfo (`user:password@`), drops unsafe
/// characters, and replaces token-shaped path segments. The scheme, host and
/// ordinary route segments remain readable for diagnosis.
pub fn redact_url(value: &str) -> String {
    let value = value.trim();
    if value.is_empty() {
        return REDACTED_URL.to_owned();
    }
    let end = value.find(['?', '#']).unwrap_or(value.len());
    let base = &value[..end];
    let mut url = String::with_capacity(base.len().min(MAX_URL_LEN));
    let Some((scheme, rest)) = base.split_once("://") else {
        push_url_path(&mut url, base, MAX_URL_LEN);
        return if url.is_empty() { REDACTED_URL.to_owned() } else { url };
    };
    push_log_safe(&mut url, scheme, MAX_URL_LEN);
    url.push_str("://");
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let path = &rest[authority_end..];
    match authority.rsplit_once('@') {
        Some((_, host)) => {
            url.push_str("[redacted]@");
            push_log_safe(&mut url, host, MAX_URL_LEN);
        }
        None => push_log_safe(&mut url, authority, MAX_URL_LEN),
    }
    push_url_path(&mut url, path, MAX_URL_LEN);
    if url.is_empty() { REDACTED_URL.to_owned() } else { url }
}

/// Placeholder for a known secret. The value is deliberately not inspected or
/// reproduced in any form; empty input stays empty so missing fields are clear.
pub fn redact_token(value: &str) -> String {
    placeholder(value, REDACTED_TOKEN)
}

/// Placeholder for an email address. The local part and domain are not kept.
pub fn redact_email(value: &str) -> String {
    placeholder(value, REDACTED_EMAIL)
}

/// Placeholder for a phone number. No digits are kept.
pub fn redact_phone(value: &str) -> String {
    placeholder(value, REDACTED_PHONE)
}

/// Best-effort redaction for free text that is about to be logged.
///
/// Splits on whitespace (which also removes newlines and tabs, preventing log
/// injection), then replaces URLs, `key=value` secrets, `Authorization`/`Bearer`
/// credentials, emails, phone numbers (including spaced forms) and token-shaped
/// words. Ordinary words survive after unsafe characters are removed.
pub fn redact_text(value: &str) -> String {
    let value = redact_phones(value);
    let mut out = String::with_capacity(value.len().min(MAX_TEXT_LEN));
    let mut redact_next = false;
    for word in value.split_whitespace() {
        let marker = is_secret_marker(word);
        let rendered = if redact_next && marker {
            // Keep the scheme word (`Bearer`, `Basic`) so the redacted value is
            // still readable; the following credential is replaced.
            word.to_owned()
        } else if redact_next {
            REDACTED_TOKEN.to_owned()
        } else {
            redact_word(word)
        };
        if !out.is_empty() {
            if out.chars().count() >= MAX_TEXT_LEN {
                break;
            }
            out.push(' ');
        }
        push_log_safe(&mut out, &rendered, MAX_TEXT_LEN);
        redact_next = marker;
    }
    if out.is_empty() { REDACTED.to_owned() } else { out }
}

/// Replaces phone-shaped runs before whitespace tokenization, so formats with
/// spaces (`+33 6 12 34 56 78`, `(555) 123-4567`) are covered as one value.
fn redact_phones(value: &str) -> String {
    let characters: Vec<char> = value.chars().collect();
    let mut out = String::with_capacity(value.len());
    let mut index = 0;
    while index < characters.len() {
        let character = characters[index];
        let boundary = index == 0 || !characters[index - 1].is_alphanumeric();
        if boundary && (character.is_ascii_digit() || matches!(character, '+' | '(')) {
            let mut end = index;
            while end < characters.len()
                && end - index < 40
                && (characters[end].is_ascii_digit() || matches!(characters[end], '+' | '-' | '.' | '(' | ')' | ' '))
            {
                end += 1;
            }
            while end > index && !characters[end - 1].is_ascii_digit() && characters[end - 1] != ')' {
                end -= 1;
            }
            let candidate: String = characters[index..end].iter().collect();
            if is_phone(&candidate) && !looks_like_date(&candidate) {
                out.push_str(REDACTED_PHONE);
                index = end;
                continue;
            }
        }
        out.push(character);
        index += 1;
    }
    out
}

/// A four-digit year followed by month and day is a date, not a phone, even
/// when a following clock value pushes the digit count into the phone range.
fn looks_like_date(candidate: &str) -> bool {
    let mut groups = candidate.split(|character: char| !character.is_ascii_digit());
    let (Some(year), Some(month), Some(day)) = (groups.next(), groups.next(), groups.next()) else { return false };
    year.len() == 4 && month.len() <= 2 && day.len() <= 2 && candidate.contains('-')
}

fn placeholder(value: &str, marker: &str) -> String {
    if value.trim().is_empty() { String::new() } else { marker.to_owned() }
}

fn safe_method(value: &str) -> &'static str {
    for method in ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "CONNECT", "TRACE", "REPORT"] {
        if value.trim().eq_ignore_ascii_case(method) {
            return method;
        }
    }
    "UNKNOWN"
}

fn safe_request_id(value: &str) -> &str {
    let value = value.trim();
    if is_safe_request_id(value) { value } else { UNKNOWN_REQUEST_ID }
}

fn redact_word(word: &str) -> String {
    if word.contains("://") || word.starts_with('/') {
        return redact_url(word);
    }
    if let Some(key) = secret_assignment(word) {
        return format!("{key}=[redacted]");
    }
    if is_email(word) {
        return redact_email(word);
    }
    if is_phone(word) {
        return redact_phone(word);
    }
    if is_token(word) {
        return redact_token(word);
    }
    if word.chars().count() > MAX_WORD_LEN {
        return REDACTED.to_owned();
    }
    let mut out = String::with_capacity(word.len().min(MAX_WORD_LEN));
    push_log_safe(&mut out, word, MAX_WORD_LEN);
    out
}

/// The word before a credential value, such as `Authorization:` or `Bearer`.
fn is_secret_marker(word: &str) -> bool {
    let marker = word.trim_matches(|character: char| !character.is_ascii_alphanumeric() && character != '-');
    matches!(marker.to_ascii_lowercase().as_str(), "bearer" | "basic" | "authorization" | "cookie" | "set-cookie")
}

/// Returns the key of a `key=value` pair when the key names a credential.
/// The caller replaces the whole word, including every `&`-separated pair.
fn secret_assignment(word: &str) -> Option<&str> {
    let mut found = None;
    for pair in word.split('&') {
        let Some((key, value)) = pair.split_once('=').or_else(|| pair.split_once(':')) else { continue };
        let key = key
            .trim_matches(|character: char| !character.is_ascii_alphanumeric() && character != '_' && character != '-');
        if !value.trim_matches(['"', '\'']).is_empty() && is_secret_key(key) {
            found = Some(key);
        }
    }
    found
}

fn is_secret_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    matches!(
        key.as_str(),
        "token"
            | "access_token"
            | "refresh_token"
            | "id_token"
            | "secret"
            | "client_secret"
            | "password"
            | "passwd"
            | "apikey"
            | "api_key"
            | "key"
            | "authorization"
            | "cookie"
            | "set-cookie"
            | "session"
            | "sessionid"
            | "signature"
            | "code"
            | "jwt"
    ) || key.ends_with("_token")
        || key.ends_with("-token")
        || key.ends_with("_secret")
        || key.ends_with("-secret")
        || key.ends_with("_key")
        || key.ends_with("-key")
        || key.ends_with("_password")
}

fn is_email(word: &str) -> bool {
    let candidate = word.trim_matches(|character: char| {
        !character.is_alphanumeric() && !matches!(character, '@' | '.' | '_' | '%' | '+' | '-')
    });
    let Some((local, domain)) = candidate.split_once('@') else { return false };
    let domain = domain.trim_end_matches('.');
    !local.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && candidate
            .chars()
            .all(|character| character.is_alphanumeric() || matches!(character, '@' | '.' | '_' | '%' | '+' | '-'))
}

/// Contiguous phone number: 10 to 15 digits, optional leading `+`, and only
/// `-`, `.`, `(`, `)` and spaces as separators. Dates (8 digits) and Unix
/// seconds (10 digits, no separators) are redacted too; over-redaction is
/// preferred. `redact_phones` evaluates spaced runs before word splitting.
fn is_phone(word: &str) -> bool {
    let candidate = word
        .trim_matches(|character: char| !character.is_alphanumeric() && !matches!(character, '+' | '-' | '(' | ')'));
    if candidate.is_empty()
        || !candidate
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'+' | b'-' | b'(' | b')' | b'.' | b' '))
    {
        return false;
    }
    let digits = candidate.bytes().filter(u8::is_ascii_digit).count();
    (10..=15).contains(&digits)
}

fn is_token(word: &str) -> bool {
    let candidate = word.trim_matches(|character: char| {
        !character.is_ascii_alphanumeric() && !matches!(character, '.' | '_' | '-' | '+' | '/' | '=')
    });
    if candidate.is_empty() {
        return false;
    }
    let lower = candidate.to_ascii_lowercase();
    const PREFIXES: [&str; 12] =
        ["sk-", "sk_", "pk_", "rk_", "ghp_", "gho_", "ghs_", "github_pat_", "xoxb-", "xoxp-", "akia", "asia"];
    if PREFIXES.iter().any(|prefix| lower.starts_with(prefix)) {
        return true;
    }
    if lower.starts_with("eyj") && candidate.matches('.').count() >= 2 {
        return true;
    }
    candidate.len() >= 32
        && candidate.chars().any(|character| character.is_ascii_digit())
        && candidate.chars().any(|character| character.is_ascii_alphabetic())
        && candidate
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '+' | '/' | '='))
}

fn push_url_path(out: &mut String, path: &str, max_chars: usize) {
    for (index, segment) in path.split('/').enumerate() {
        if index > 0 {
            push_log_safe(out, "/", max_chars);
        }
        if is_token(segment) || segment.chars().count() > MAX_WORD_LEN {
            push_log_safe(out, REDACTED_TOKEN, max_chars);
        } else {
            push_log_safe(out, segment, max_chars);
        }
    }
}

fn push_log_safe(out: &mut String, value: &str, max_chars: usize) {
    let used = out.chars().count();
    if used >= max_chars {
        return;
    }
    let mut remaining = max_chars - used;
    for character in value.chars() {
        if remaining == 0 {
            break;
        }
        if !is_log_safe(character) {
            continue;
        }
        out.push(character);
        remaining -= 1;
    }
}

fn is_log_safe(character: char) -> bool {
    !character.is_control()
        && !matches!(
            character,
            '"' | '\\'
                | '<'
                | '>'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "req_0123456789abcdef0123456789abcdef";

    #[test]
    fn accepts_safe_request_ids() {
        let longest = "a".repeat(REQUEST_ID_MAX_LEN);
        for value in ["a", "req_0123456789abcdef", "abc-123.def:456", "9f1c2d3e4b5a6978", longest.as_str()] {
            assert!(is_safe_request_id(value), "{value:?}");
        }
    }

    #[test]
    fn rejects_unsafe_request_ids() {
        let too_long = "a".repeat(REQUEST_ID_MAX_LEN + 1);
        for value in [
            "",
            "has space",
            "line\nbreak",
            "quote\"value",
            "back\\slash",
            "query?value",
            "percent%20value",
            "token=value",
            "caf\u{e9}",
            too_long.as_str(),
        ] {
            assert!(!is_safe_request_id(value), "{value:?}");
        }
    }

    #[test]
    fn accepts_only_well_formed_cf_rays() {
        assert!(is_safe_cf_ray("8c1f2a3b4c5d6e7f-CDG"));
        assert!(is_safe_cf_ray("0000000000000000-IAD"));
        for value in [
            "",
            "8c1f2a3b4c5d6e7f",
            "8c1f2a3b4c5d6e7f-cdg",
            "8c1f2a3b4c5d6e7f-CDG-extra",
            "zc1f2a3b4c5d6e7f-CDG",
            "8c1f2a3b4c5d6e7f-C",
            "8c1f2a3b4c5d6e7f-CDG1",
        ] {
            assert!(!is_safe_cf_ray(value), "{value:?}");
        }
    }

    #[test]
    fn incoming_ids_prefer_x_request_id_then_cf_ray() {
        assert_eq!(incoming_request_id(Some(ID), Some("8c1f2a3b4c5d6e7f-CDG")), Some(ID.to_owned()));
        assert_eq!(
            incoming_request_id(Some("bad id"), Some("8c1f2a3b4c5d6e7f-CDG")),
            Some("8c1f2a3b4c5d6e7f-CDG".to_owned())
        );
        assert_eq!(incoming_request_id(Some("bad id"), Some("bad-ray")), None);
        assert_eq!(incoming_request_id(None, None), None);
        assert_eq!(incoming_request_id(Some("  abc12345  "), None), Some("abc12345".to_owned()));
    }

    #[test]
    fn request_id_falls_back_to_generated_value() {
        let generated = request_id(Some("bad id"), Some("bad-ray"));
        assert!(is_safe_request_id(&generated), "{generated}");
        assert!(generated.starts_with("req_"));
        assert_eq!(generated.len(), 4 + GENERATED_REQUEST_ID_BYTES * 2);
        assert_ne!(generated, new_request_id());
    }

    #[test]
    fn timer_saturates_and_ignores_backwards_clock() {
        let timer = Timer::start(1_000);
        assert_eq!(timer.elapsed_ms(1_042), 42);
        assert_eq!(timer.elapsed_ms(1_000), 0);
        assert_eq!(timer.elapsed_ms(999), 0);
        assert_eq!(Timer::start(0).elapsed_ms(u64::MAX), u64::MAX);
    }

    #[test]
    fn redacts_url_query_fragment_and_userinfo() {
        assert_eq!(
            redact_url("https://user:password@example.com/v1/users/123?token=secret&email=a@b.com#frag"),
            "https://[redacted]@example.com/v1/users/123"
        );
        assert_eq!(redact_url("/v1/health?probe=secret#frag"), "/v1/health");
        assert_eq!(redact_url("example.com/v1/health?x=1"), "example.com/v1/health");
        assert_eq!(redact_url(""), REDACTED_URL);
        assert_eq!(redact_url("https://example.com"), "https://example.com");
    }

    #[test]
    fn redacts_token_shaped_path_segments() {
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.signature";
        let url = format!("https://example.com/v1/recovery/{jwt}?code=secret");
        let redacted = redact_url(&url);
        assert!(!redacted.contains(jwt));
        assert!(redacted.contains(REDACTED_TOKEN));
        assert!(!redacted.contains("secret"));
        let route = redact_route(&format!("/v1/recovery/{jwt}?code=secret"));
        assert!(!route.contains(jwt));
        assert!(route.contains(REDACTED_TOKEN));
    }

    #[test]
    fn redacts_free_text_secrets() {
        let text = "Authorization: Bearer abc.def.ghi failed for a@b.com +33612345678 token=secret";
        let redacted = redact_text(text);
        for raw in ["abc.def.ghi", "a@b.com", "+33612345678", "secret"] {
            assert!(!redacted.contains(raw), "{raw:?} leaked in {redacted:?}");
        }
        assert!(redacted.contains("Authorization:"));
        assert!(redacted.contains("Bearer"));
        assert!(redacted.contains(REDACTED_TOKEN));
        assert!(redacted.contains(REDACTED_EMAIL));
        assert!(redacted.contains(REDACTED_PHONE));
        assert!(redacted.contains("token=[redacted]"));
    }

    #[test]
    fn redacts_json_pairs_and_unicode_emails() {
        let redacted = redact_text("{\"token\":\"secret\"} josé@example.com /v1/reset?code=abc");
        for raw in ["secret", "josé@example.com", "abc"] {
            assert!(!redacted.contains(raw), "{raw:?} leaked in {redacted:?}");
        }
        assert!(redacted.contains("token=[redacted]"));
        assert!(redacted.contains(REDACTED_EMAIL));
        assert!(redacted.contains("/v1/reset"));
    }

    #[test]
    fn long_unrecognized_words_are_not_partially_logged() {
        let word = "a".repeat(200);
        assert_eq!(redact_text(&word), REDACTED);
        let url = format!("https://example.com/{}", "b".repeat(200));
        let redacted = redact_url(&url);
        assert!(!redacted.contains("bbbb"), "{redacted:?}");
        assert!(redacted.contains(REDACTED_TOKEN));
    }

    #[test]
    fn redacts_known_secret_values_without_reproducing_them() {
        assert_eq!(redact_token(ID), REDACTED_TOKEN);
        assert_eq!(redact_email("a@b.com"), REDACTED_EMAIL);
        assert_eq!(redact_phone("+33612345678"), REDACTED_PHONE);
        assert_eq!(redact_token(""), "");
    }

    #[test]
    fn phone_like_values_are_bounded_to_real_numbers() {
        for value in ["+33612345678", "336-123-4567", "(336)123-4567", "0612345678", "+33 6 12 34 56 78"] {
            assert!(is_phone(value), "{value:?}");
        }
        for value in ["2026-11-24", "123456789", "1234567890123456", "abc1234567890"] {
            assert!(!is_phone(value), "{value:?}");
        }
    }

    #[test]
    fn redacts_spaced_phone_formats_and_preserves_dates() {
        assert_eq!(redact_text("call +33 6 12 34 56 78 now"), "call [redacted-phone] now");
        assert_eq!(redact_text("(555) 123-4567"), REDACTED_PHONE);
        let dated = redact_text("at 2026-11-24 12:34:56");
        assert!(!dated.contains(REDACTED_PHONE), "{dated:?}");
        assert!(dated.contains("2026-11-24"));
    }

    #[test]
    fn server_error_log_is_emitted_only_for_5xx() {
        assert!(is_server_error(500));
        assert!(is_server_error(599));
        assert!(!is_server_error(499));
        assert!(!is_server_error(600));
        assert_eq!(error_log("/v1/health", "GET", 404, ID, 12, ErrorCategory::Internal), None);
        assert!(error_log("/v1/health", "GET", 500, ID, 12, ErrorCategory::Internal).is_some());
    }

    #[test]
    fn error_log_has_a_stable_json_shape() {
        let line = error_log("/v1/health", "get", 503, ID, 42, ErrorCategory::Upstream).expect("5xx");
        assert_eq!(
            line,
            r#"{"event":"http_error","route":"/v1/health","method":"GET","status":503,"request_id":"req_0123456789abcdef0123456789abcdef","duration_ms":42,"error_category":"upstream"}"#
        );
        let value: serde_json::Value = serde_json::from_str(&line).expect("valid JSON");
        assert_eq!(value["event"], "http_error");
        assert_eq!(value["route"], "/v1/health");
        assert_eq!(value["method"], "GET");
        assert_eq!(value["status"], 503);
        assert_eq!(value["request_id"], ID);
        assert_eq!(value["duration_ms"], 42);
        assert_eq!(value["error_category"], "upstream");
        assert_eq!(value.as_object().expect("object").len(), 7);
    }

    #[test]
    fn error_log_sanitizes_every_field_it_echoes() {
        let line = error_log(
            "/v1/users?token=secret#frag",
            "GET\ninjected",
            500,
            "bad id with spaces",
            0,
            ErrorCategory::Internal,
        )
        .expect("5xx");
        let value: serde_json::Value = serde_json::from_str(&line).expect("valid JSON");
        assert_eq!(value["route"], "/v1/users");
        assert_eq!(value["method"], "UNKNOWN");
        assert_eq!(value["request_id"], UNKNOWN_REQUEST_ID);
        assert!(!line.contains("secret"));
        assert!(!line.contains("injected"));
    }

    #[test]
    fn all_error_categories_have_stable_wire_values() {
        for (category, expected) in [
            (ErrorCategory::Internal, "internal"),
            (ErrorCategory::Database, "database"),
            (ErrorCategory::Storage, "storage"),
            (ErrorCategory::Queue, "queue"),
            (ErrorCategory::Upstream, "upstream"),
            (ErrorCategory::Timeout, "timeout"),
        ] {
            assert_eq!(category.as_str(), expected);
            assert_eq!(serde_json::to_string(&category).expect("category"), format!("\"{expected}\""));
        }
    }

    #[test]
    fn redaction_removes_log_injection_characters() {
        let redacted = redact_text("line\nbreak\ttab \"quote\" <tag> back\\slash \u{202E}spoof \u{200B}zero");
        assert!(!redacted.contains('\n'));
        assert!(!redacted.contains('\t'));
        assert!(!redacted.contains('"'));
        assert!(!redacted.contains('<'));
        assert!(!redacted.contains('\\'));
        assert!(!redacted.contains('\u{202E}'));
        assert!(!redacted.contains('\u{200B}'));
    }
}
