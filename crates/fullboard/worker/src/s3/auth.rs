//! AWS Signature V4 verification for the S3 gateway.
//!
//! Mirrors `Appwrite\Platform\Modules\S3\Auth\SignatureV4`: the AWS access key
//! ID is the Appwrite project ID and the secret is a standard project API key
//! secret. Project keys are stored sealed at rest, so every candidate secret is
//! opened with `project-api-key` associated data before its signing key is
//! derived.

use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDateTime, Utc};
use hmac::{Hmac, KeyInit, Mac};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use sha2_11::Sha256 as HmacSha256;
use worker::{
    Date, Env, Request, Result,
    d1::{D1Database, D1Type},
};

use super::{Failure, access_denied, query_pairs};
use crate::auth_secrets;

const MAX_CLOCK_SKEW: i64 = 900;
const MAX_PRESIGNED_EXPIRY: u64 = 604_800;
const PURPOSE: &str = "project-api-key";
const AUTH_PARAMETERS: [&str; 6] =
    ["X-Amz-Algorithm", "X-Amz-Credential", "X-Amz-Date", "X-Amz-Expires", "X-Amz-Signature", "X-Amz-SignedHeaders"];

#[derive(Deserialize)]
struct KeyRow {
    id: String,
    sealed_secret: String,
    scopes: String,
    expires_at_ms: Option<i64>,
}

struct Secret {
    scopes: Vec<String>,
    expires_at_ms: Option<i64>,
    secret: String,
}

/// The key that signed a request. `presigned` requests carry no payload hash
/// in the canonical request, so their body is not signature-bound.
pub(crate) struct Verified {
    pub presigned: bool,
}

/// The project named by a SigV4 credential, used when no project header or
/// query parameter names one. Presigned URLs carry it in `X-Amz-Credential`.
pub(crate) fn credential_project(request: &Request, raw_query: &str) -> String {
    let authorization = request.headers().get("authorization").ok().flatten().unwrap_or_default();
    if let Some(rest) = authorization.split_once("Credential=").map(|(_, rest)| rest) {
        let end = rest.find(|character: char| character.is_whitespace() || character == ',').unwrap_or(rest.len());
        return rest[..end].split('/').next().unwrap_or_default().to_owned();
    }
    for (name, value) in query_pairs(raw_query) {
        if name == "X-Amz-Credential" {
            return value.split('/').next().unwrap_or_default().to_owned();
        }
    }
    String::new()
}

/// Verifies the request signature and returns the scopes of the key that
/// signed it. `Failure` values become S3 `AccessDenied` responses.
pub(crate) async fn verify(
    env: &Env,
    db: &D1Database,
    request: &Request,
    raw_query: &str,
    selected_project: &str,
    required_scopes: &[&str],
) -> Result<std::result::Result<Verified, Failure>> {
    let authorization = request.headers().get("authorization")?.unwrap_or_default();
    let query_authentication = match query_authentication(raw_query) {
        Ok(parameters) => parameters,
        Err(message) => return Ok(Err(access_denied(message))),
    };

    if !authorization.is_empty() && query_authentication.is_some() {
        return Ok(Err(access_denied("Multiple AWS Signature V4 authentication methods were provided.")));
    }

    let (credential, signed_headers, signature, date, presigned) = if let Some(parameters) = &query_authentication {
        if parameters.get("X-Amz-Algorithm").map(String::as_str) != Some("AWS4-HMAC-SHA256") {
            return Ok(Err(access_denied("Unsupported AWS Signature V4 algorithm.")));
        }
        (
            split_credential(parameters.get("X-Amz-Credential").cloned().unwrap_or_default()),
            split_signed_headers(parameters.get("X-Amz-SignedHeaders").cloned().unwrap_or_default()),
            parameters.get("X-Amz-Signature").cloned().unwrap_or_default(),
            parameters.get("X-Amz-Date").cloned().unwrap_or_default(),
            true,
        )
    } else {
        if !authorization.starts_with("AWS4-HMAC-SHA256 ") {
            return Ok(Err(access_denied("Missing AWS Signature V4 authentication.")));
        }
        let parts = parse_authorization(&authorization);
        (
            split_credential(parts.get("Credential").cloned().unwrap_or_default()),
            split_signed_headers(parts.get("SignedHeaders").cloned().unwrap_or_default()),
            parts.get("Signature").cloned().unwrap_or_default(),
            request
                .headers()
                .get("x-amz-date")?
                .filter(|value| !value.is_empty())
                .or(request.headers().get("date")?)
                .unwrap_or_default(),
            false,
        )
    };

    if credential.len() != 5
        || credential[1].is_empty()
        || credential[2].is_empty()
        || credential[3] != "s3"
        || credential[4] != "aws4_request"
    {
        return Ok(Err(access_denied("Invalid AWS Signature V4 credential scope.")));
    }
    let credential_project = credential[0].as_str();
    if credential_project.is_empty() {
        return Ok(Err(access_denied("Missing AWS credential project ID.")));
    }
    if credential_project != selected_project {
        return Ok(Err(access_denied("AWS credential project ID does not belong to the selected project.")));
    }

    let mut sorted_signed_headers = signed_headers.clone();
    sorted_signed_headers.sort();
    sorted_signed_headers.dedup();
    if signature.is_empty()
        || date.is_empty()
        || !is_sha256_hex(&signature)
        || !signed_headers.iter().any(|header| header == "host")
        || (!presigned && !signed_headers.iter().any(|header| header == "x-amz-content-sha256"))
        || signed_headers != sorted_signed_headers
    {
        return Ok(Err(access_denied("Incomplete AWS Signature V4 authentication.")));
    }

    if let Err(message) = verify_signed_headers_present(request, &signed_headers) {
        return Ok(Err(access_denied(message)));
    }
    if let Err(message) = verify_signed_amz_headers(request, &signed_headers) {
        return Ok(Err(access_denied(message)));
    }

    // A header-signed request must bind its payload without reading it: the
    // canonical payload line is the declared SHA-256 hash. Any literal token
    // (`UNSIGNED-PAYLOAD`, `STREAMING-*`) leaves the body open to substitution,
    // and an empty value would force the body to be hashed before the caller
    // is authenticated.
    if !presigned {
        let payload = request.headers().get("x-amz-content-sha256")?.unwrap_or_default().to_lowercase();
        if !is_sha256_hex(&payload) {
            return Ok(Err(access_denied(
                "A header-authenticated request must sign a SHA-256 x-amz-content-sha256 payload hash.",
            )));
        }
    }

    if presigned {
        if let Err(message) = validate_presigned_date(&date, &credential[1], query_authentication.as_ref()) {
            return Ok(Err(access_denied(message)));
        }
    } else if let Err(message) = validate_date(&date, &credential[1]) {
        return Ok(Err(access_denied(message)));
    }

    let scope = credential[1..].join("/");
    let secrets = key_secrets(env, db, credential_project).await?;
    let mut methods = vec![request.method().to_string().to_uppercase()];
    if methods[0] == "GET" && matches!(operation(raw_query).as_str(), "HeadObject" | "HeadBucket") {
        methods.push("HEAD".to_owned());
    }

    for method in methods {
        let canonical = canonical_request(request, raw_query, &signed_headers, presigned, &method)?;
        let string_to_sign =
            format!("AWS4-HMAC-SHA256\n{date}\n{scope}\n{}", format!("{:x}", Sha256::digest(canonical.as_bytes())));
        for secret in &secrets {
            let signing_key = signing_key(&secret.secret, &credential[1], &credential[2], &credential[3]);
            let expected = hex_encode(&hmac_sha256(signing_key.as_slice(), string_to_sign.as_bytes()));
            if !constant_time_eq(expected.as_bytes(), signature.as_bytes()) {
                continue;
            }
            if secret.expires_at_ms.is_some_and(|expiry| expiry < Date::now().as_millis() as i64) {
                return Ok(Err(access_denied("Invalid or expired API key.")));
            }
            if !required_scopes.iter().all(|required| secret.scopes.iter().any(|scope| scope == required)) {
                return Ok(Err(access_denied("API key is missing required S3 storage scopes.")));
            }
            return Ok(Ok(Verified { presigned }));
        }
    }

    Ok(Err(access_denied("Signature does not match.")))
}

fn split_credential(value: String) -> Vec<String> {
    value.split('/').map(str::to_owned).collect()
}

fn split_signed_headers(value: String) -> Vec<String> {
    value.split(';').map(|header| header.trim().to_lowercase()).filter(|header| !header.is_empty()).collect()
}

fn parse_authorization(authorization: &str) -> BTreeMap<String, String> {
    let mut parts = BTreeMap::new();
    for part in authorization["AWS4-HMAC-SHA256 ".len()..].split(',') {
        let (name, value) = part.trim().split_once('=').unwrap_or((part.trim(), ""));
        parts.insert(name.to_owned(), value.to_owned());
    }
    parts
}

/// The six query parameters of a presigned URL, or `None` when the request is
/// header-signed. Partial or duplicate sets fail like the reference.
fn query_authentication(raw_query: &str) -> std::result::Result<Option<BTreeMap<String, String>>, &'static str> {
    let mut parameters = BTreeMap::new();
    let mut present = false;
    for (name, value) in query_pairs(raw_query) {
        if !AUTH_PARAMETERS.contains(&name.as_str()) {
            continue;
        }
        present = true;
        if parameters.contains_key(&name) {
            return Err("Duplicate AWS Signature V4 authentication parameter.");
        }
        parameters.insert(name, value);
    }
    if !present {
        return Ok(None);
    }
    if AUTH_PARAMETERS.iter().any(|name| !parameters.contains_key(*name)) {
        return Err("Incomplete AWS Signature V4 query authentication.");
    }
    Ok(Some(parameters))
}

/// Every header the client signed must exist on the request: a name that the
/// runtime dropped would otherwise be signed as an empty value and could be
/// reintroduced by a proxy. `accept-encoding` is normalized by intermediary
/// caches, so the preserved original counts as present.
fn verify_signed_headers_present(
    request: &Request,
    signed_headers: &[String],
) -> std::result::Result<(), &'static str> {
    let headers = request.headers();
    for header in signed_headers {
        let present = if header == "accept-encoding" {
            headers.has("accept-encoding").unwrap_or(false)
                || headers.has("fastly-orig-accept-encoding").unwrap_or(false)
        } else {
            headers.has(header).unwrap_or(false)
        };
        if !present {
            return Err("A header in SignedHeaders is missing from the request.");
        }
    }
    Ok(())
}

/// Every `x-amz-*` header but the content hash must be covered by the
/// signature, so a proxy cannot inject an instruction the client did not sign.
fn verify_signed_amz_headers(request: &Request, signed_headers: &[String]) -> std::result::Result<(), &'static str> {
    let headers = request.headers();
    for (name, _) in headers.entries() {
        let name = name.to_lowercase();
        if name.starts_with("x-amz-") && name != "x-amz-content-sha256" && !signed_headers.contains(&name) {
            return Err("There were headers present in the request which were not signed.");
        }
    }
    Ok(())
}

/// A header-signed request must bind its payload. `x-amz-content-sha256` is
/// required in `SignedHeaders` for that form, so an empty value still hashes
/// the body in the canonical request. `UNSIGNED-PAYLOAD` and every
/// `STREAMING-*` form only place a literal token in the canonical request, so
/// the chunked body stays open to substitution within the clock window; both
/// are refused without keyed chunk-signature verification.
pub(crate) fn verify_payload(request: &Request, body: &[u8]) -> std::result::Result<(), &'static str> {
    let expected = request.headers().get("x-amz-content-sha256").ok().flatten().unwrap_or_default().to_lowercase();
    if !is_sha256_hex(&expected) || format!("{:x}", Sha256::digest(body)) != expected {
        return Err("Payload hash does not match x-amz-content-sha256.");
    }
    Ok(())
}

fn validate_presigned_date(
    date: &str,
    credential_date: &str,
    parameters: Option<&BTreeMap<String, String>>,
) -> std::result::Result<(), &'static str> {
    let expires = parameters.and_then(|parameters| parameters.get("X-Amz-Expires")).map(String::as_str).unwrap_or("");
    if expires.is_empty() || !expires.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("Invalid AWS Signature V4 presigned URL expiry.");
    }
    let Ok(expires) = expires.parse::<u64>() else {
        return Err("Invalid AWS Signature V4 presigned URL expiry.");
    };
    if expires == 0 || expires > MAX_PRESIGNED_EXPIRY {
        return Err("AWS Signature V4 presigned URL expiry is outside the allowed range.");
    }

    let timestamp = parse_timestamp(date).ok_or("Invalid AWS Signature V4 timestamp.")?;
    if timestamp.format("%Y%m%d").to_string() != credential_date {
        return Err("AWS Signature V4 credential date does not match request timestamp.");
    }
    let now = Date::now().as_millis() as i64 / 1000;
    let signed_at = timestamp.timestamp();
    if signed_at - now > MAX_CLOCK_SKEW {
        return Err("AWS Signature V4 timestamp is outside the allowed time window.");
    }
    if now > signed_at.saturating_add(expires as i64) {
        return Err("AWS Signature V4 presigned URL has expired.");
    }
    Ok(())
}

fn validate_date(date: &str, credential_date: &str) -> std::result::Result<(), &'static str> {
    let timestamp = parse_timestamp(date).ok_or("Invalid AWS Signature V4 timestamp.")?;
    if timestamp.format("%Y%m%d").to_string() != credential_date {
        return Err("AWS Signature V4 credential date does not match request timestamp.");
    }
    let now = Date::now().as_millis() as i64 / 1000;
    if (now - timestamp.timestamp()).abs() > MAX_CLOCK_SKEW {
        return Err("AWS Signature V4 timestamp is outside the allowed time window.");
    }
    Ok(())
}

fn parse_timestamp(value: &str) -> Option<DateTime<Utc>> {
    if let Ok(naive) = NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%SZ") {
        return Some(DateTime::from_naive_utc_and_offset(naive, Utc));
    }
    DateTime::parse_from_rfc2822(value)
        .or_else(|_| DateTime::parse_from_rfc3339(value))
        .or_else(|_| DateTime::parse_from_str(value, "%a, %d %b %Y %H:%M:%S GMT"))
        .ok()
        .map(|timestamp| timestamp.with_timezone(&Utc))
}

async fn key_secrets(env: &Env, db: &D1Database, project: &str) -> Result<Vec<Secret>> {
    let rows = db
        .prepare(
            "SELECT id, sealed_secret, scopes, expires_at_ms FROM platform_project_keys
             WHERE project_id = ?1 AND ephemeral = 0 AND id IS NOT NULL AND sealed_secret IS NOT NULL
             ORDER BY rowid",
        )
        .bind_refs([&D1Type::Text(project)])?
        .all()
        .await?
        .results::<KeyRow>()?;

    let mut secrets = Vec::new();
    for row in rows {
        // A key that cannot be opened (wrong instance key, truncated row) keeps
        // its secret out of reach, exactly like a project without that key.
        let Ok(secret) = auth_secrets::open(env, project, "", PURPOSE, &row.id, &row.sealed_secret) else {
            continue;
        };
        secrets.push(Secret {
            scopes: serde_json::from_str(&row.scopes).unwrap_or_default(),
            expires_at_ms: row.expires_at_ms,
            secret,
        });
    }
    Ok(secrets)
}

fn operation(raw_query: &str) -> String {
    for (name, value) in query_pairs(raw_query) {
        if name == "x-id" {
            return value;
        }
    }
    String::new()
}

fn canonical_request(
    request: &Request,
    raw_query: &str,
    signed_headers: &[String],
    presigned: bool,
    method: &str,
) -> Result<String> {
    let headers = request.headers();
    let mut canonical_headers = BTreeMap::new();
    for header in signed_headers {
        let value = if header == "accept-encoding" && headers.has("fastly-orig-accept-encoding")? {
            headers.get("fastly-orig-accept-encoding")?.unwrap_or_default()
        } else {
            headers.get(header)?.unwrap_or_default()
        };
        canonical_headers.insert(header.clone(), collapse_whitespace(value.trim()));
    }

    let payload_hash = if presigned {
        "UNSIGNED-PAYLOAD".to_owned()
    } else {
        headers.get("x-amz-content-sha256")?.unwrap_or_default()
    };

    Ok(canonical_document(method, &canonical_uri(request), raw_query, &canonical_headers, presigned, &payload_hash))
}

/// The canonical request document shared by the verifier and the AWS test
/// vectors: method, URI, query, signed headers, the signed-header list and the
/// bound payload hash.
fn canonical_document(
    method: &str,
    uri: &str,
    raw_query: &str,
    canonical_headers: &BTreeMap<String, String>,
    presigned: bool,
    payload_hash: &str,
) -> String {
    let mut header_lines = String::new();
    for (name, value) in canonical_headers {
        header_lines.push_str(name);
        header_lines.push(':');
        header_lines.push_str(value);
        header_lines.push('\n');
    }
    let signed = canonical_headers.keys().map(String::as_str).collect::<Vec<_>>().join(";");
    format!("{method}\n{uri}\n{}\n{header_lines}\n{signed}\n{payload_hash}", canonical_query(raw_query, presigned))
}

fn canonical_uri(request: &Request) -> String {
    let path = request.path();
    if path.is_empty() { "/".to_owned() } else { path }
}

fn canonical_query(raw_query: &str, presigned: bool) -> String {
    let mut pairs = Vec::new();
    for (key, value) in query_pairs(raw_query) {
        if presigned && key == "X-Amz-Signature" {
            continue;
        }
        pairs.push((uri_encode(&key), uri_encode(&value)));
    }
    pairs.sort();
    pairs.into_iter().map(|(key, value)| format!("{key}={value}")).collect::<Vec<_>>().join("&")
}

/// `rawurlencode`: unreserved bytes stay literal, everything else is `%XX`.
fn uri_encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => encoded.push(*byte as char),
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

fn collapse_whitespace(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn hmac_sha256(key: &[u8], value: &[u8]) -> Vec<u8> {
    let mut hmac = Hmac::<HmacSha256>::new_from_slice(key).expect("HMAC accepts keys of any size");
    hmac.update(value);
    hmac.finalize().into_bytes().to_vec()
}

/// Lowercase hex, the form an AWS `Signature`/`X-Amz-Signature` uses.
fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(&mut encoded, "{byte:02x}").expect("String writes cannot fail");
    }
    encoded
}

fn signing_key(secret: &str, date: &str, region: &str, service: &str) -> Vec<u8> {
    let k_date = hmac_sha256(format!("AWS4{secret}").as_bytes(), date.as_bytes());
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, service.as_bytes());
    hmac_sha256(&k_service, b"aws4_request")
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter().zip(right).fold(0u8, |difference, (left, right)| difference | (left ^ right)) == 0
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use sha2::{Digest, Sha256};

    use super::{
        canonical_document, canonical_query, constant_time_eq, hex_encode, hmac_sha256, is_sha256_hex, signing_key,
        uri_encode,
    };

    /// The access key and secret of every published AWS SigV4 example.
    const AWS_SECRET: &str = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
    const EMPTY_PAYLOAD: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    fn signature(canonical: &str, date: &str) -> String {
        let scope = format!("{date}/us-east-1/s3/aws4_request");
        let string_to_sign =
            format!("AWS4-HMAC-SHA256\n{date}T000000Z\n{scope}\n{}", hex_encode(&Sha256::digest(canonical.as_bytes())));
        hex_encode(&hmac_sha256(&signing_key(AWS_SECRET, date, "us-east-1", "s3"), string_to_sign.as_bytes()))
    }

    /// AWS S3 API reference, "Example: GET Object".
    #[test]
    fn aws_s3_header_signed_get_vector() {
        let headers = BTreeMap::from([
            ("host".to_owned(), "examplebucket.s3.amazonaws.com".to_owned()),
            ("range".to_owned(), "bytes=0-9".to_owned()),
            ("x-amz-content-sha256".to_owned(), EMPTY_PAYLOAD.to_owned()),
            ("x-amz-date".to_owned(), "20130524T000000Z".to_owned()),
        ]);
        let canonical = canonical_document("GET", "/test.txt", "", &headers, false, EMPTY_PAYLOAD);
        assert_eq!(
            canonical,
            "GET\n/test.txt\n\nhost:examplebucket.s3.amazonaws.com\nrange:bytes=0-9\n\
             x-amz-content-sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\n\
             x-amz-date:20130524T000000Z\n\nhost;range;x-amz-content-sha256;x-amz-date\n\
             e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            signature(&canonical, "20130524"),
            "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
    }

    /// AWS S3 API reference, "Example: GET Object with a presigned URL".
    #[test]
    fn aws_s3_presigned_get_vector() {
        let raw_query = "X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20130524%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date=20130524T000000Z&X-Amz-Expires=86400&X-Amz-SignedHeaders=host";
        assert_eq!(
            canonical_query(raw_query, true),
            "X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20130524%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date=20130524T000000Z&X-Amz-Expires=86400&X-Amz-SignedHeaders=host"
        );
        let headers = BTreeMap::from([("host".to_owned(), "examplebucket.s3.amazonaws.com".to_owned())]);
        let canonical = canonical_document("GET", "/test.txt", raw_query, &headers, true, "UNSIGNED-PAYLOAD");
        assert_eq!(
            signature(&canonical, "20130524"),
            "aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404"
        );
    }

    #[test]
    fn signature_comparison_use_equal_length_lowercase_hex() {
        let computed = hex_encode(&hmac_sha256(b"key", b"message"));
        assert_eq!(computed.len(), 64, "the computed HMAC is hex-encoded before comparison");
        assert!(is_sha256_hex(&computed));
        assert!(constant_time_eq(computed.as_bytes(), computed.as_bytes()));
        let mut tampered = computed.clone().into_bytes();
        tampered[0] = if tampered[0] == b'0' { b'1' } else { b'0' };
        assert!(!constant_time_eq(computed.as_bytes(), &tampered), "a single changed nibble fails");
        assert!(!constant_time_eq(&hmac_sha256(b"key", b"message"), computed.as_bytes()), "raw bytes never equal hex");
        assert!(!is_sha256_hex(&computed.to_uppercase()), "AWS signatures are lowercase hex");
    }

    #[test]
    fn query_authentication_rejects_duplicates_and_partial_sets() {
        assert_eq!(
            super::query_authentication("X-Amz-Date=a&X-Amz-Date=b"),
            Err("Duplicate AWS Signature V4 authentication parameter.")
        );
        assert_eq!(
            super::query_authentication("X-Amz-Date=a"),
            Err("Incomplete AWS Signature V4 query authentication.")
        );
        assert_eq!(super::query_authentication("prefix=docs"), Ok(None));
    }

    #[test]
    fn canonical_query_reserved_characters() {
        assert_eq!(uri_encode("a b/c+d"), "a%20b%2Fc%2Bd");
        assert_eq!(uri_encode("a-._~"), "a-._~");
        assert_eq!(canonical_query("prefix=docs%2F&list-type=2", false), "list-type=2&prefix=docs%2F");
    }
}
