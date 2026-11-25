//! Sanitization for anything that may reach a log line.
//!
//! Two levels are provided:
//!
//! - [`redact_header`] / [`loggable_header`] / [`redact_headers`] for header
//!   values. They are default-deny: a header is logged only when it is on a
//!   short diagnostic allowlist, and every credential-bearing header is
//!   replaced before its value is inspected.
//! - [`redact_text`] for free text. It removes whole header values, URLs,
//!   `key=value` pairs with a credential key, emails, phone numbers and
//!   token-shaped words, then strips characters that could break the JSON line
//!   or inject a new one.
//!
//! The functions are total: they never return an error and never reproduce a
//! redacted value in any form (no prefix, suffix, length or hash).

use std::collections::BTreeMap;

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

const MAX_ROUTE_LEN: usize = 256;
const MAX_URL_LEN: usize = 256;
const MAX_TEXT_LEN: usize = 512;
const MAX_WORD_LEN: usize = 96;

/// Header names whose *value* must never be logged, even truncated.
///
/// This list is matched case-insensitively against the whole header name. It
/// contains both the credential channels (`Authorization`, `Cookie`) and the
/// Appwrite-specific fallback cookie set (`X-Fallback-Cookies`), which carries
/// the same session credentials as `Set-Cookie` for non-browser SDKs.
const SENSITIVE_HEADERS: [&str; 16] = [
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "x-fallback-cookies",
    "x-appwrite-session",
    "x-appwrite-jwt",
    "x-appwrite-key",
    "x-api-key",
    "api-key",
    "cf-access-jwt-assertion",
    "x-auth-token",
    "x-amz-security-token",
    "x-goog-api-key",
    "stripe-signature",
    "x-hub-signature-256",
];

/// Headers that are safe to log after [`redact_text`]. Everything else is
/// denied, so a new credential header does not leak because it was added after
/// this list was written.
const LOGGABLE_HEADERS: [&str; 13] = [
    "accept",
    "accept-encoding",
    "accept-language",
    "cache-control",
    "cf-ray",
    "content-length",
    "content-type",
    "origin",
    "referer",
    "user-agent",
    "x-appwrite-request-id",
    "x-appwrite-response-format",
    "x-request-id",
];

/// True when the header carries a credential, a session or a signing secret.
pub fn is_sensitive_header(name: &str) -> bool {
    let name = name.trim().to_ascii_lowercase();
    SENSITIVE_HEADERS.contains(&name.as_str())
        || name.ends_with("-token")
        || name.ends_with("-key")
        || name.ends_with("-secret")
        || name.ends_with("-password")
        || name.ends_with("-signature")
}

/// Returns a placeholder for a sensitive header and the sanitized value for a
/// diagnostic header. An unknown header is denied too: it may carry a secret
/// that this module does not know about yet.
pub fn loggable_header(name: &str, value: &str) -> String {
    let name = name.trim().to_ascii_lowercase();
    if value.trim().is_empty() {
        return String::new();
    }
    if is_sensitive_header(&name) {
        return REDACTED_TOKEN.to_owned();
    }
    if LOGGABLE_HEADERS.contains(&name.as_str()) {
        return redact_text(value);
    }
    REDACTED.to_owned()
}

/// Alias that reads as the operation it performs at a call site:
/// `redact_header("Set-Cookie", value)` is `[redacted-token]`.
pub fn redact_header(name: &str, value: &str) -> String {
    loggable_header(name, value)
}

/// A default-denied copy of a header set, keyed by lowercase name.
///
/// Repeated names (multiple `Set-Cookie` values) collapse into the redacted
/// placeholder, which is the point: no value survives and no count is exposed.
pub fn redact_headers<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    for (name, value) in pairs {
        let name = name.trim().to_ascii_lowercase();
        if name.is_empty() {
            continue;
        }
        headers.insert(name.clone(), loggable_header(&name, value));
    }
    headers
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
/// A line that names a credential header (`Cookie:`, `Set-Cookie:`,
/// `Authorization:`, `X-Fallback-Cookies:`, …) keeps only the header name; the
/// rest of that line is replaced. This is what stops a cookie jar or a fallback
/// cookie JSON object whose pairs would otherwise survive whitespace splitting.
///
/// The remaining text is split on whitespace (which also removes newlines and
/// tabs, preventing log injection), then URLs, `key=value` credentials,
/// `Authorization`/`Bearer` credentials, emails, phone numbers (including
/// spaced forms) and token-shaped words are replaced. Ordinary words survive
/// after unsafe characters are removed.
pub fn redact_text(value: &str) -> String {
    let value = redact_header_lines(value);
    let value = redact_phones(&value);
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

/// Drops the value of every credential header that appears in a line of text.
///
/// The scan is byte-oriented on an ASCII-lowercased copy, so indexes stay on
/// `char` boundaries. A header name must sit on a word boundary and be followed
/// by `:`; prose such as "authorization failed" is therefore untouched by this
/// pass (the word-level pass still redacts the value after the marker).
fn redact_header_lines(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for (index, line) in value.split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
        }
        match sensitive_header_end(line) {
            Some(end) => {
                out.push_str(&line[..end]);
                out.push(' ');
                out.push_str(REDACTED_TOKEN);
            }
            None => out.push_str(line),
        }
    }
    out
}

fn sensitive_header_end(line: &str) -> Option<usize> {
    let lower = line.to_ascii_lowercase();
    for name in SENSITIVE_HEADERS {
        let mut from = 0;
        while let Some(offset) = lower[from..].find(name) {
            let start = from + offset;
            let end = start + name.len();
            let boundary = start == 0
                || !lower.as_bytes()[start - 1].is_ascii_alphanumeric()
                    && !matches!(lower.as_bytes()[start - 1], b'-' | b'_');
            if boundary {
                let after = lower[end..].trim_start();
                if after.starts_with(':') {
                    let colon = end + (lower[end..].len() - after.len());
                    return Some(colon + 1);
                }
            }
            from = end;
        }
    }
    None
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

fn redact_word(word: &str) -> String {
    if word.contains("://") || word.starts_with('/') {
        return redact_url(word);
    }
    if let Some(rendered) = redact_assignment(word) {
        return rendered;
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

/// Redacts the value of a single `key=value` word while keeping the key.
///
/// Handles `&`-separated pairs (`foo=bar&token=secret`), a quoted or braced
/// JSON value (`data={"a":1}`) and a bare assignment. Returns `None` when the
/// word is not an assignment (a long base64 token ending in `=` is left to
/// [`is_token`] instead of being mistaken for a key).
fn redact_assignment(word: &str) -> Option<String> {
    if !word.contains('=') {
        return None;
    }
    let mut rendered = String::with_capacity(word.len());
    let mut redacted = false;
    for (index, pair) in word.split('&').enumerate() {
        if index > 0 {
            rendered.push('&');
        }
        let Some((key, value)) = pair.split_once('=') else { return None };
        let clean_key = key
            .trim_matches(|character: char| !character.is_ascii_alphanumeric() && character != '_' && character != '-');
        let clean_value = value.trim_matches(['"', '\'', '}', ';', ',']);
        let key_is_safe = !clean_key.is_empty()
            && clean_key.len() <= 48
            && clean_key.chars().all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-'));
        if !key_is_safe || (clean_value.is_empty() && value.is_empty()) {
            return None;
        }
        if clean_value.is_empty() {
            push_log_safe(&mut rendered, pair, MAX_WORD_LEN);
            continue;
        }
        if is_secret_key(clean_key) {
            rendered.push_str(clean_key);
            rendered.push('=');
            rendered.push_str(REDACTED);
            redacted = true;
        } else if is_email(clean_value) {
            rendered.push_str(clean_key);
            rendered.push('=');
            rendered.push_str(REDACTED_EMAIL);
            redacted = true;
        } else if is_phone(clean_value) {
            rendered.push_str(clean_key);
            rendered.push('=');
            rendered.push_str(REDACTED_PHONE);
            redacted = true;
        } else if is_token(clean_value) {
            rendered.push_str(clean_key);
            rendered.push('=');
            rendered.push_str(REDACTED_TOKEN);
            redacted = true;
        } else {
            push_log_safe(&mut rendered, key, MAX_WORD_LEN);
            rendered.push('=');
            push_log_safe(&mut rendered, value, MAX_WORD_LEN);
        }
    }
    redacted.then_some(rendered)
}

/// The word before a credential value, such as `Authorization:` or `Bearer`.
fn is_secret_marker(word: &str) -> bool {
    let marker = word.trim_matches(|character: char| !character.is_ascii_alphanumeric() && character != '-');
    matches!(
        marker.to_ascii_lowercase().as_str(),
        "bearer" | "basic" | "authorization" | "cookie" | "set-cookie" | "x-fallback-cookies"
    )
}

/// Returns the key of a `key=value` or `key:value` pair when the key names a
/// credential. The caller replaces the whole word, including every
/// `&`/`,`/`;`-separated pair, so a nested JSON object cannot hide a second
/// credential behind an innocuous first key.
fn secret_assignment(word: &str) -> Option<&str> {
    let mut found = None;
    for (index, byte) in word.bytes().enumerate() {
        if !matches!(byte, b'=' | b':') {
            continue;
        }
        let before = &word[..index];
        let key_end = before
            .trim_end_matches(|character: char| !character.is_ascii_alphanumeric() && !matches!(character, '_' | '-'))
            .len();
        let key_start = before[..key_end]
            .rfind(|character: char| !character.is_ascii_alphanumeric() && !matches!(character, '_' | '-'))
            .map(|position| position + 1)
            .unwrap_or(0);
        let key = &before[key_start..key_end];
        let rest = word[index + 1..].trim_start();
        let rest = rest.strip_prefix(['"', '\'']).unwrap_or(rest);
        let value_end = rest
            .find(|character: char| matches!(character, '&' | ',' | ';' | '}' | '"' | '\''))
            .unwrap_or(rest.len());
        if !rest[..value_end].trim().is_empty() && is_secret_key(key) {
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
            | "api-key"
            | "key"
            | "authorization"
            | "cookie"
            | "cookies"
            | "set-cookie"
            | "x-fallback-cookies"
            | "fallback_cookies"
            | "fallback-cookies"
            | "session"
            | "sessionid"
            | "signature"
            | "code"
            | "jwt"
            | "credential"
            | "credentials"
            | "otp"
            | "pin"
    ) || key.starts_with("a_session")
        || key.starts_with("session_")
        || key.ends_with("_session")
        || key.ends_with("-session")
        || key.ends_with("_token")
        || key.ends_with("-token")
        || key.ends_with("_secret")
        || key.ends_with("-secret")
        || key.ends_with("_key")
        || key.ends_with("-key")
        || key.ends_with("_password")
        || key.ends_with("-password")
        || key.ends_with("_signature")
        || key.ends_with("-signature")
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
    let long_base64 = candidate.len() >= 32 && candidate.ends_with('=');
    (long_base64
        || candidate.len() >= 32
            && candidate.chars().any(|character| character.is_ascii_digit())
            && candidate.chars().any(|character| character.is_ascii_alphabetic()))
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
        for raw in ["abc.def.ghi", "a@b.com", "+33612345678", "secret", "Bearer"] {
            assert!(!redacted.contains(raw), "{raw:?} leaked in {redacted:?}");
        }
        assert!(redacted.contains("Authorization:"));
        assert!(redacted.contains(REDACTED_TOKEN));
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
    fn redacts_a_credential_hidden_behind_another_json_key() {
        let redacted = redact_text("{\"name\":\"x\",\"token\":\"secret\"}");
        assert!(!redacted.contains("secret"), "{redacted:?}");
        assert!(redacted.contains("token=[redacted]"), "{redacted:?}");
    }

    #[test]
    fn redacts_cookie_header_lines() {
        for text in [
            "Cookie: a_session_project=secret-cookie; other=secret-other",
            "Set-Cookie: a_session_project=secret-cookie; Path=/; HttpOnly; Secure",
            "X-Fallback-Cookies: {\"a_session_project\":\"secret-cookie\"}",
            "x-fallback-cookies: {a_session_project: secret-cookie}",
        ] {
            let redacted = redact_text(text);
            assert!(redacted.contains(REDACTED_TOKEN), "{redacted:?}");
            for raw in ["secret-cookie", "secret-other", "a_session_project", "Path=/"] {
                assert!(!redacted.contains(raw), "{raw:?} leaked in {redacted:?}");
            }
        }
    }

    #[test]
    fn redacts_authorization_header_lines() {
        for text in [
            "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.signature",
            "authorization: Basic dXNlcjpwYXNzd29yZA==",
            "Proxy-Authorization: raw-secret-value",
            "X-Appwrite-Key: standard_deadbeef",
            "X-Appwrite-JWT: eyJhbGciOiJIUzI1NiJ9.e30.sig",
        ] {
            let redacted = redact_text(text);
            assert!(redacted.contains(REDACTED_TOKEN), "{redacted:?}");
            for raw in ["eyJhbGci", "dXNlcj", "raw-secret-value", "standard_deadbeef", "e30"] {
                assert!(!redacted.contains(raw), "{raw:?} leaked in {redacted:?}");
            }
        }
    }

    #[test]
    fn redacts_cookie_values_outside_a_header_line() {
        let redacted = redact_text("request carried a_session_console=secret-cookie and continued");
        assert!(!redacted.contains("secret-cookie"), "{redacted:?}");
        assert!(redacted.contains("a_session_console=[redacted]"), "{redacted:?}");
        assert!(redacted.contains("continued"), "{redacted:?}");
    }

    #[test]
    fn redacts_email_and_phone_assignments() {
        let redacted = redact_text("email=person@example.com&phone=+33612345678&name=ada");
        assert!(!redacted.contains("person@example.com"), "{redacted:?}");
        assert!(!redacted.contains("+33612345678"), "{redacted:?}");
        assert!(redacted.contains("email=[redacted-email]"), "{redacted:?}");
        assert!(redacted.contains("phone=[redacted-phone]"), "{redacted:?}");
        assert!(redacted.contains("name=ada"), "{redacted:?}");
    }

    #[test]
    fn keeps_ordinary_key_value_pairs() {
        assert_eq!(redact_text("status=ok&mode=admin"), "status=ok&mode=admin");
        assert_eq!(redact_text("data={\"a\":1}"), "data={a:1}");
    }

    #[test]
    fn sensitive_headers_never_return_their_value() {
        let secrets = [
            ("authorization", "Bearer secret-authorization"),
            ("Authorization", "Basic c2VjcmV0"),
            ("cookie", "a_session=secret-cookie"),
            ("Set-Cookie", "a_session=secret-set-cookie; HttpOnly"),
            ("X-Fallback-Cookies", "{\"a_session\":\"secret-fallback\"}"),
            ("x-appwrite-key", "standard_secret-key"),
            ("x-appwrite-jwt", "eyJhbGciOiJIUzI1NiJ9.e30.sig"),
            ("x-appwrite-session", "secret-session"),
            ("x-api-key", "secret-api-key"),
            ("X-Auth-Token", "secret-auth-token"),
            ("Stripe-Signature", "t=1,v1=secret-signature"),
            ("x-custom-secret", "secret-custom"),
        ];
        for (name, value) in secrets {
            let rendered = loggable_header(name, value);
            assert_eq!(rendered, REDACTED_TOKEN, "{name}");
            assert!(!rendered.contains("secret"), "{name}");
            assert!(is_sensitive_header(name), "{name}");
        }
    }

    #[test]
    fn unknown_headers_are_denied_by_default() {
        assert_eq!(loggable_header("x-unknown-credential", "secret-value"), REDACTED);
        assert_eq!(loggable_header("", "secret-value"), REDACTED);
        assert_eq!(loggable_header("x-unknown-credential", ""), "");
    }

    #[test]
    fn diagnostic_headers_are_sanitized_not_dropped() {
        assert_eq!(loggable_header("content-type", "application/json"), "application/json");
        assert_eq!(loggable_header("cf-ray", "8c1f2a3b4c5d6e7f-CDG"), "8c1f2a3b4c5d6e7f-CDG");
        assert_eq!(
            loggable_header("referer", "https://example.com/v1/x?token=secret#frag"),
            "https://example.com/v1/x"
        );
        assert_eq!(loggable_header("user-agent", "curl/8.0 (secret@example.com)"), "curl/8.0 ([redacted-email])");
    }

    #[test]
    fn redact_headers_builds_a_default_denied_copy() {
        let headers = redact_headers([
            ("Cookie", "a_session=secret-cookie"),
            ("X-Fallback-Cookies", "{\"a_session\":\"secret-fallback\"}"),
            ("Content-Type", "application/json"),
            ("X-Unknown", "secret-unknown"),
        ]);
        assert_eq!(headers["cookie"], REDACTED_TOKEN);
        assert_eq!(headers["x-fallback-cookies"], REDACTED_TOKEN);
        assert_eq!(headers["content-type"], "application/json");
        assert_eq!(headers["x-unknown"], REDACTED);
        let serialized = serde_json::to_string(&headers).expect("headers serialize");
        for raw in ["secret-cookie", "secret-fallback", "secret-unknown"] {
            assert!(!serialized.contains(raw), "{raw:?} leaked in {serialized:?}");
        }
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
        assert_eq!(redact_token("req_0123456789abcdef0123456789abcdef"), REDACTED_TOKEN);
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

    #[test]
    fn a_corpus_of_secrets_never_survives() {
        let corpus = [
            ("Cookie: a_session_console=1f2e3d4c5b6a", "1f2e3d4c5b6a"),
            ("Set-Cookie: a_session_console=1f2e3d4c5b6a; Path=/", "1f2e3d4c5b6a"),
            ("X-Fallback-Cookies: {\"a_session_console\":\"1f2e3d4c5b6a\"}", "1f2e3d4c5b6a"),
            ("Authorization: Bearer 1f2e3d4c5b6a", "1f2e3d4c5b6a"),
            ("x-appwrite-key: standard_1f2e3d4c5b6a", "standard_1f2e3d4c5b6a"),
            ("token=1f2e3d4c5b6a&email=ada@example.com", "1f2e3d4c5b6a"),
            ("call +33 6 12 34 56 78", "+33 6 12 34 56 78"),
            ("https://user:pw@example.com/v1/x?code=1f2e3d4c5b6a#frag", "1f2e3d4c5b6a"),
            ("eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.c2lnbmF0dXJl", "eyJhbGciOiJIUzI1NiJ9"),
            ("ghp_1f2e3d4c5b6a69788796a5b4c3d2e1f0a9b8", "ghp_1f2e3d4c5b6a69788796a5b4c3d2e1f0a9b8"),
        ];
        for (text, secret) in corpus {
            let redacted = redact_text(text);
            assert!(!redacted.contains(secret), "{secret:?} leaked in {redacted:?}");
        }
    }
}