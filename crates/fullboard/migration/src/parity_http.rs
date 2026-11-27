use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufReader, Write};
use std::net::IpAddr;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::{Engine, engine::general_purpose::STANDARD};
use http::{HeaderMap, Request, Response, Uri, header::HeaderName};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use ureq::{Agent, Body, RequestExt};

use crate::{REFERENCE, Result};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    reference: String,
    scenarios: Vec<Scenario>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    id: String,
    contract_id: String,
    method: String,
    path: String,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    json_body: Option<Value>,
    text_body: Option<String>,
    multipart: Option<Multipart>,
    expected_body_sha256: Option<String>,
    expected_status: u16,
    concurrent_status: Option<u16>,
    await_status_ms: Option<u64>,
    #[serde(default)]
    await_expected_json: bool,
    #[serde(default)]
    compare_headers: Vec<String>,
    #[serde(default)]
    require_headers: Vec<String>,
    #[serde(default)]
    expect_headers: BTreeMap<String, Option<String>>,
    #[serde(default)]
    expect_location_query: BTreeMap<String, Option<String>>,
    #[serde(default)]
    expect_header_patterns: Vec<HeaderPattern>,
    #[serde(default)]
    expect_json: BTreeMap<String, Value>,
    #[serde(default)]
    expect_json_from_capture: BTreeMap<String, String>,
    /// Pointers whose value must differ from a value captured earlier on the same side, e.g. a
    /// `$updatedAt` an operation restamps; each side is compared with its own capture.
    #[serde(default)]
    expect_json_changed_from_capture: BTreeMap<String, String>,
    #[serde(default)]
    expect_json_patterns: BTreeMap<String, String>,
    #[serde(default)]
    expect_duration: Vec<DurationCheck>,
    #[serde(default)]
    normalize_json_pointers: Vec<String>,
    #[serde(default)]
    capture_json: BTreeMap<String, JsonCapture>,
    #[serde(default)]
    capture_header_json: BTreeMap<String, HeaderCapture>,
    #[serde(default)]
    headers_from_capture: BTreeMap<String, String>,
    #[serde(default)]
    body_from_capture: BTreeMap<String, String>,
    webauthn_fixture: Option<crate::webauthn_fixture::Fixture>,
    #[serde(default)]
    oidc_corrupt_signature: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Multipart {
    #[serde(default)]
    fields: BTreeMap<String, String>,
    file: Option<MultipartFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MultipartFile {
    field: String,
    filename: String,
    base64: String,
}

impl Multipart {
    const BOUNDARY: &str = "fullboard-local-parity-multipart";

    fn encode(&self) -> Result<Vec<u8>> {
        let mut body = Vec::new();
        for (name, value) in &self.fields {
            if !multipart_name(name) || value.contains(Self::BOUNDARY) {
                return Err("invalid multipart field in the fixture".into());
            }
            write!(body, "--{}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n", Self::BOUNDARY)?;
        }
        if let Some(file) = &self.file {
            if !multipart_name(&file.field) || !multipart_name(&file.filename) {
                return Err("invalid multipart file disposition in the fixture".into());
            }
            let bytes = STANDARD.decode(&file.base64)?;
            if bytes.windows(Self::BOUNDARY.len()).any(|window| window == Self::BOUNDARY.as_bytes()) {
                return Err("multipart file contains the fixture boundary".into());
            }
            write!(
                body,
                "--{}\r\nContent-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\nContent-Type: application/octet-stream\r\n\r\n",
                Self::BOUNDARY,
                file.field,
                file.filename
            )?;
            body.extend_from_slice(&bytes);
            body.extend_from_slice(b"\r\n");
        }
        write!(body, "--{}--\r\n", Self::BOUNDARY)?;
        Ok(body)
    }
}

fn multipart_name(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HeaderCapture {
    header: String,
    pointer: Option<String>,
    cookie: Option<String>,
    query: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum JsonCapture {
    Pointer(String),
    Query(JsonQueryCapture),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JsonQueryCapture {
    pointer: String,
    query: String,
}

impl JsonCapture {
    fn pointer(&self) -> &str {
        match self {
            Self::Pointer(pointer) => pointer,
            Self::Query(capture) => &capture.pointer,
        }
    }

    fn capture<'a>(&self, body: &'a Value) -> Option<&'a str> {
        let value = capture_value(body, self.pointer())?;
        match self {
            Self::Pointer(_) => Some(value),
            Self::Query(capture) => query_parameter(value, &capture.query),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HeaderPattern {
    header: String,
    pattern: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DurationCheck {
    start: String,
    end: String,
    seconds: u32,
    #[serde(default)]
    tolerance_ms: u32,
}

impl DurationCheck {
    fn matches(&self, body: &Value) -> bool {
        let timestamp = |pointer| {
            let value = body.pointer(pointer)?.as_str()?;
            chrono::DateTime::parse_from_rfc3339(value).ok()
        };
        let Some((start, end)) = timestamp(&self.start).zip(timestamp(&self.end)) else { return false };
        let expected = i64::from(self.seconds) * 1000;
        (end - start).num_milliseconds().abs_diff(expected) <= u64::from(self.tolerance_ms)
    }
}

type Captures = BTreeMap<String, String>;

pub fn append_scenario_ids(tests: &mut BTreeMap<String, Vec<String>>) -> Result<()> {
    for manifest in [
        include_str!("../scenarios/graphql.json"),
        include_str!("../scenarios/account-tokens.json"),
        include_str!("../scenarios/account-contact.json"),
        include_str!("../scenarios/account-lifecycle.json"),
        include_str!("../scenarios/account-devices.json"),
        include_str!("../scenarios/identities.json"),
        include_str!("../scenarios/email-login.json"),
        include_str!("../scenarios/email-tokens.json"),
        include_str!("../scenarios/presences.json"),
        include_str!("../scenarios/messaging-topics.json"),
        include_str!("../scenarios/messaging-targets.json"),
        include_str!("../scenarios/messaging-providers.json"),
        include_str!("../scenarios/messaging-message-read.json"),
        include_str!("../scenarios/messaging-message-write.json"),
        include_str!("../scenarios/project-policies.json"),
        include_str!("../scenarios/project-oauth2.json"),
        include_str!("../scenarios/oidc-mock.json"),
        include_str!("../scenarios/native-oidc.json"),
        include_str!("../scenarios/session-provider.json"),
        include_str!("../scenarios/session-refresh.json"),
        include_str!("../scenarios/oauth2-callback.json"),
        include_str!("../scenarios/oauth2-start.json"),
        include_str!("../scenarios/oauth2-return.json"),
        include_str!("../scenarios/oauth2-login.json"),
        include_str!("../scenarios/oauth2-mock.json"),
        include_str!("../scenarios/oauth2-fixed.json"),
        include_str!("../scenarios/oauth2-provider-start.json"),
        include_str!("../scenarios/oauth2-pkce-start.json"),
        include_str!("../scenarios/project-controls.json"),
        include_str!("../scenarios/project-keys.json"),
        include_str!("../scenarios/catalog-projects.json"),
        include_str!("../scenarios/database-families.json"),
        include_str!("../scenarios/collection-families.json"),
        include_str!("../scenarios/typed-records.json"),
        include_str!("../scenarios/bulk-records.json"),
        include_str!("../scenarios/record-upserts.json"),
        include_str!("../scenarios/record-filter-mutations.json"),
        include_str!("../scenarios/record-filter-operators.json"),
        include_str!("../scenarios/record-bulk-upserts.json"),
        include_str!("../scenarios/record-attribute-operators.json"),
        include_str!("../scenarios/record-nested-operators.json"),
        include_str!("../scenarios/database-list-cache.json"),
        include_str!("../scenarios/database-encryption.json"),
        include_str!("../scenarios/database-relationships.json"),
        include_str!("../scenarios/database-many-to-one.json"),
        include_str!("../scenarios/database-many-to-many.json"),
        include_str!("../scenarios/database-nested-relationships.json"),
        include_str!("../scenarios/database-transaction-relationships.json"),
        include_str!("../scenarios/database-transaction-nested-relationships.json"),
        include_str!("../scenarios/database-transaction-nested-updates.json"),
        include_str!("../scenarios/database-relationship-deletes.json"),
        include_str!("../scenarios/database-relationship-peer-events.json"),
        include_str!("../scenarios/database-relationship-cascades.json"),
        include_str!("../scenarios/database-schema-deletes.json"),
        include_str!("../scenarios/database-collection-deletes.json"),
        include_str!("../scenarios/database-transaction-encryption.json"),
        include_str!("../scenarios/storage-upload-policy.json"),
        include_str!("../scenarios/database-relationship-updates.json"),
        include_str!("../scenarios/database-relationship-oneway.json"),
        include_str!("../scenarios/database-relationship-select.json"),
        include_str!("../scenarios/database-transactions.json"),
        include_str!("../scenarios/database-transaction-mutations.json"),
        include_str!("../scenarios/record-numeric-changes.json"),
        include_str!("../scenarios/database-transaction-upserts.json"),
        include_str!("../scenarios/database-transaction-bulk-creates.json"),
        include_str!("../scenarios/database-transaction-queries.json"),
        include_str!("../scenarios/database-transaction-bulk-upserts.json"),
        include_str!("../scenarios/database-transaction-operations.json"),
        include_str!("../scenarios/database-transaction-dependent-upserts.json"),
        include_str!("../scenarios/database-transaction-dependent-numeric.json"),
        include_str!("../scenarios/database-transaction-operators.json"),
        include_str!("../scenarios/database-transaction-upsert-operators.json"),
        include_str!("../scenarios/console-bootstrap.json"),
        include_str!("../scenarios/project-platforms.json"),
        include_str!("../scenarios/http-origins.json"),
        include_str!("../scenarios/proxy-rules.json"),
        include_str!("../scenarios/proxy-compute-mutations.json"),
        include_str!("../scenarios/site-static.json"),
        include_str!("../scenarios/site-preview.json"),
        include_str!("../scenarios/site-logs.json"),
        include_str!("../scenarios/worker-runtime.json"),
        include_str!("../scenarios/runtimes.json"),
        include_str!("../scenarios/compute-descriptors.json"),
        include_str!("../scenarios/compute-variables.json"),
        include_str!("../scenarios/project-variables.json"),
        include_str!("../scenarios/compute-runtime-metadata.json"),
        include_str!("../scenarios/compute-runtime-api.json"),
        include_str!("../scenarios/runtime-keys.json"),
        include_str!("../scenarios/function-executions.json"),
        include_str!("../scenarios/function-sync.json"),
        include_str!("../scenarios/function-async.json"),
        include_str!("../scenarios/function-recurring.json"),
        include_str!("../scenarios/function-events.json"),
        include_str!("../scenarios/compute-catalog.json"),
        include_str!("../scenarios/compute-activation.json"),
        include_str!("../scenarios/compute-mutations.json"),
        include_str!("../scenarios/deployment-mutations.json"),
        include_str!("../scenarios/deployment-uploads.json"),
        include_str!("../scenarios/deployment-downloads.json"),
        include_str!("../scenarios/deployment-duplicates.json"),
        include_str!("../scenarios/legacy-deployment-downloads.json"),
        include_str!("../scenarios/native-build-uploads.json"),
        include_str!("../scenarios/native-build-results.json"),
        include_str!("../scenarios/native-build-cleanup.json"),
        include_str!("../scenarios/passkeys.json"),
        include_str!("../scenarios/session-jwt.json"),
        include_str!("../scenarios/teams.json"),
        include_str!("../scenarios/users.json"),
        include_str!("../scenarios/users-impersonation.json"),
        include_str!("../scenarios/account-mfa.json"),
        include_str!("../scenarios/account-session-invalidation.json"),
        include_str!("../scenarios/storage-acl.json"),
        include_str!("../scenarios/organization-keys.json"),
        include_str!("../scenarios/organization-transfers.json"),
        include_str!("../scenarios/database-relation-permissions.json"),
        // Service manifests added after the 2026-11-24 coverage audit. The manifest schema has no
        // description field, so the proof each one complements is recorded here:
        //   alerts-monitors.json    fixtures/alerts-proof.mjs (D1 monitor/alert statements)
        //   avatars.json            fixtures/avatars-proof.mjs (photo storage and rendering)
        //   migrations-jobs.json    fixtures/migrations-api-proof.mjs, fixtures/migrations-replay-proof.mjs
        //   notifications.json      fixtures/notifications-usage-proof.mjs (notifications half)
        //   reviews-reports.json    fixtures/reviews-proof.mjs
        //   usage.json              fixtures/notifications-usage-proof.mjs (usage half)
        //   vcs-installations.json  fixtures/vcs-proof.mjs
        //   videos.json             fixtures/videos-api-proof.mjs
        //   storage-file-tokens.json fixtures/storage-tokens-proof.mjs, scenarios/storage-acl.json
        include_str!("../scenarios/alerts-monitors.json"),
        include_str!("../scenarios/avatars.json"),
        include_str!("../scenarios/migrations-jobs.json"),
        include_str!("../scenarios/notifications.json"),
        include_str!("../scenarios/reviews-reports.json"),
        include_str!("../scenarios/usage.json"),
        include_str!("../scenarios/vcs-installations.json"),
        include_str!("../scenarios/videos.json"),
        include_str!("../scenarios/storage-file-tokens.json"),
    ] {
        let manifest: Manifest = serde_json::from_str(manifest)?;
        for scenario in manifest.scenarios {
            tests.entry(scenario.contract_id).or_default().push(scenario.id);
        }
    }
    Ok(())
}

#[derive(Serialize)]
struct Report<'a> {
    id: &'a str,
    contract_id: &'a str,
    state: &'static str,
    reference_status: u16,
    candidate_status: u16,
    differences: Vec<String>,
}

pub fn run(args: &[String], mut output: impl Write) -> Result<()> {
    let (reference, candidate, manifest, normalize_dev_errors) = match args {
        [reference, candidate, manifest] => (reference, candidate, manifest, false),
        [reference, candidate, manifest, flag] if flag == "--normalize-dev-errors" => {
            (reference, candidate, manifest, true)
        }
        _ => {
            return Err(
                "usage: fullboard-migration parity-http <http://loopback-a:port> <http://loopback-b:port> <manifest.json> [--normalize-dev-errors]"
                    .into(),
            );
        }
    };
    let reference = loopback_origin(reference)?;
    let candidate = loopback_origin(candidate)?;
    if reference == candidate {
        return Err("the comparison requires separate reference and candidate endpoints".into());
    }
    let manifest: Manifest = serde_json::from_reader(BufReader::new(File::open(manifest)?))?;
    if manifest.reference != REFERENCE {
        return Err("HTTP manifest reference differs from the frozen Git commit".into());
    }

    let mut ids = BTreeSet::new();
    let clock = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let campaign_clock = Captures::from([
        ("clock_unix".to_owned(), clock.to_string()),
        ("clock_plus_hour".to_owned(), (clock + 3600).to_string()),
    ]);
    let mut names = campaign_clock.clone();
    if manifest.scenarios.is_empty() {
        return Err("HTTP manifest contains no scenarios".into());
    }
    for scenario in &manifest.scenarios {
        if scenario.id.is_empty() || scenario.contract_id.is_empty() || !ids.insert(scenario.id.as_str()) {
            return Err("every HTTP scenario needs a distinct ID and a contract ID".into());
        }
        // Parse both requests before starting the sequence. The URI always
        // begins with a numeric loopback origin supplied on the command line.
        request(&reference, scenario, &names, RequestMode::Preflight)?;
        request(&candidate, scenario, &names, RequestMode::Preflight)?;
        for name in scenario.compare_headers.iter().chain(&scenario.require_headers) {
            HeaderName::from_bytes(name.as_bytes())?;
        }
        for (name, expected) in &scenario.expect_headers {
            HeaderName::from_bytes(name.as_bytes())?;
            if let Some(value) = expected {
                http::HeaderValue::from_str(value)?;
            }
        }
        if !(100..=599).contains(&scenario.expected_status)
            || scenario
                .concurrent_status
                .is_some_and(|status| !(100..=599).contains(&status) || status == scenario.expected_status)
            || scenario.await_status_ms.is_some_and(|time| {
                // Two minutes bound the wait: a scheduled function (`* * * * *`)
                // runs once a minute, so a shorter budget cannot always see it.
                scenario.method != "GET" || scenario.concurrent_status.is_some() || !(1..=120_000).contains(&time)
            })
            || scenario.await_expected_json && (scenario.await_status_ms.is_none() || scenario.expect_json.is_empty())
            || scenario
                .normalize_json_pointers
                .iter()
                .chain(scenario.expect_json_from_capture.keys())
                .chain(scenario.expect_json_changed_from_capture.keys())
                .chain(scenario.expect_json_patterns.keys())
                .chain(scenario.expect_duration.iter().flat_map(|check| [&check.start, &check.end]))
                .any(|pointer| !pointer.starts_with('/'))
            || scenario.expect_json.keys().any(|pointer| !pointer.is_empty() && !pointer.starts_with('/'))
            || [scenario.json_body.is_some(), scenario.text_body.is_some(), scenario.multipart.is_some()]
                .into_iter()
                .filter(|present| *present)
                .count()
                > 1
            || scenario.expected_body_sha256.as_ref().is_some_and(|digest| {
                digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            })
        {
            return Err(format!("scenario {}: invalid status, request body or JSON pointer", scenario.id).into());
        }
        if scenario
            .expect_json_from_capture
            .values()
            .chain(scenario.expect_json_changed_from_capture.values())
            .any(|value| !names.contains_key(value))
        {
            return Err(format!("scenario {}: response assertion uses an unavailable capture", scenario.id).into());
        }
        for pattern in scenario.expect_json_patterns.values() {
            Regex::new(pattern)?;
        }
        for check in &scenario.expect_header_patterns {
            HeaderName::from_bytes(check.header.as_bytes())?;
            Regex::new(&check.pattern)?;
        }
        for capture in scenario.capture_header_json.values() {
            HeaderName::from_bytes(capture.header.as_bytes())?;
            if !valid_cookie_capture(capture) {
                return Err(format!("scenario {}: invalid Set-Cookie capture", scenario.id).into());
            }
            if !valid_location_query_capture(capture) {
                return Err(format!("scenario {}: invalid Location query capture", scenario.id).into());
            }
        }
        if scenario
            .capture_json
            .values()
            .any(|capture| matches!(capture, JsonCapture::Query(capture) if !capture_name(&capture.query)))
        {
            return Err(format!("scenario {}: invalid JSON query capture", scenario.id).into());
        }
        for (name, pointer) in scenario
            .capture_json
            .iter()
            .map(|(name, capture)| (name, Some(capture.pointer())))
            .chain(scenario.capture_header_json.iter().map(|(name, capture)| (name, capture.pointer.as_deref())))
        {
            if !capture_name(name)
                || pointer.is_some_and(|pointer| !pointer.starts_with('/'))
                || names.insert(name.clone(), "value".to_owned()).is_some()
            {
                return Err(format!("scenario {}: invalid or duplicate capture", scenario.id).into());
            }
        }
    }

    let config = Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(30)))
        .build();
    let agent_a = Agent::new_with_config(config.clone());
    let agent_b = Agent::new_with_config(config);
    let mut passed = true;
    let mut captures_a = campaign_clock.clone();
    let mut captures_b = campaign_clock;
    for scenario in &manifest.scenarios {
        let report = match (
            request(&reference, scenario, &captures_a, RequestMode::Execute),
            request(&candidate, scenario, &captures_b, RequestMode::Execute),
        ) {
            (Ok(a), Ok(b)) => {
                compare(&agent_a, &agent_b, a, b, scenario, &mut captures_a, &mut captures_b, normalize_dev_errors)?
            }
            _ => Report {
                id: &scenario.id,
                contract_id: &scenario.contract_id,
                state: "blocked",
                reference_status: 0,
                candidate_status: 0,
                differences: vec!["captured request values unavailable or incompatible".to_owned()],
            },
        };
        passed &= report.state == "passed";
        crate::write_record(&mut output, &report)?;
    }
    output.flush()?;
    if !passed {
        return Err("HTTP parity scenarios diverged".into());
    }
    Ok(())
}

pub(super) fn loopback_origin(value: &str) -> Result<String> {
    let uri: Uri = value.parse()?;
    let Some(authority) = uri.authority() else {
        return Err("endpoint requires a numeric loopback host and explicit port".into());
    };
    let host = authority.host().trim_matches(['[', ']']);
    if uri.scheme_str() != Some("http")
        || uri.path() != "/"
        || uri.query().is_some()
        || authority.port_u16().filter(|port| *port != 0).is_none()
        || authority.as_str().contains('@')
        || !host.parse::<IpAddr>()?.is_loopback()
    {
        return Err("endpoint must be an HTTP origin on numeric loopback with an explicit port".into());
    }
    Ok(format!("http://{authority}"))
}

fn capture_name(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// RFC 6265 cookie names are HTTP tokens, so they may carry `-` and the other
/// token punctuation. Project IDs are part of Appwrite's OAuth2 cookie name
/// (`a_oauth2_<project>`), and project IDs are not restricted to capture names.
fn cookie_name(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

/// A Set-Cookie capture names one cookie and nothing else.
fn valid_cookie_capture(capture: &HeaderCapture) -> bool {
    capture.cookie.as_ref().is_none_or(|name| {
        capture.header.eq_ignore_ascii_case("Set-Cookie")
            && cookie_name(name)
            && capture.pointer.is_none()
            && capture.query.is_none()
    })
}

/// A Location query capture names one raw query parameter and nothing else.
fn valid_location_query_capture(capture: &HeaderCapture) -> bool {
    capture.query.as_ref().is_none_or(|name| {
        capture.header.eq_ignore_ascii_case("Location") && capture_name(name) && capture.pointer.is_none()
    })
}

/// A captured value that may be interpolated into a path or query. Plain
/// identifiers are the common case; a provider round-trips `redirect_uri` as
/// percent-encoded text, so complete `%XX` triplets are accepted too. Raw URL
/// delimiters, whitespace and lone `%` signs stay rejected, so the capture
/// cannot change the request's structure.
fn path_capture_value(value: &str) -> bool {
    if value.is_empty() || matches!(value, "." | "..") {
        return false;
    }
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            byte if byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b'~') => index += 1,
            b'%' if bytes.get(index + 1).is_some_and(u8::is_ascii_hexdigit)
                && bytes.get(index + 2).is_some_and(u8::is_ascii_hexdigit) =>
            {
                index += 3;
            }
            _ => return false,
        }
    }
    true
}

fn resolve_path(scenario: &Scenario, captures: &Captures) -> Result<String> {
    let mut result = String::new();
    let mut rest = scenario.path.as_str();
    while let Some((prefix, suffix)) = rest.split_once("{{") {
        let (name, remaining) = suffix.split_once("}}").ok_or("unterminated path capture")?;
        let value = captures.get(name).ok_or("path capture was not declared in an earlier scenario")?;
        if !path_capture_value(value) {
            return Err("captured path value is not URL-safe".into());
        }
        result.push_str(prefix);
        result.push_str(value);
        rest = remaining;
    }
    result.push_str(rest);
    Ok(result)
}

#[derive(Clone, Copy)]
enum RequestMode {
    /// Parse and shape-check the request against placeholder captures.
    Preflight,
    /// Build the request that is actually sent, with real capture values.
    Execute,
}

fn request(origin: &str, scenario: &Scenario, captures: &Captures, mode: RequestMode) -> Result<Request<Vec<u8>>> {
    let path = resolve_path(scenario, captures)?;
    if !path.starts_with('/') || path.starts_with("//") || path.contains(['#', '\\']) {
        return Err(format!("scenario {}: invalid request path", scenario.id).into());
    }
    let mut builder = Request::builder().method(scenario.method.as_bytes()).uri(format!("{origin}{path}"));
    let variables = scenario
        .headers_from_capture
        .iter()
        .map(|(header, name)| {
            captures
                .get(name)
                .map(|value| (header, value))
                .ok_or("header capture was not declared in an earlier scenario")
        })
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut header_names = BTreeSet::new();
    for (name, value) in scenario.headers.iter().chain(variables) {
        let parsed = HeaderName::from_bytes(name.as_bytes())?;
        if matches!(parsed.as_str(), "content-length" | "transfer-encoding") {
            return Err(format!("scenario {}: request framing headers are computed by the client", scenario.id).into());
        }
        if !header_names.insert(parsed.as_str().to_owned()) {
            return Err(format!("scenario {}: duplicate request header", scenario.id).into());
        }
        builder = builder.header(parsed, value.as_str());
    }
    if let Some(data) = &scenario.json_body {
        let mut data = data.clone();
        for (pointer, name) in &scenario.body_from_capture {
            if !pointer.starts_with('/') {
                return Err("body capture requires a JSON pointer to a field".into());
            }
            let source = captures.get(name).ok_or("body capture was not declared in an earlier scenario")?;
            let destination = data.pointer_mut(pointer).ok_or("body capture has no matching field")?;
            if !destination.is_null() && destination.as_str() != Some("") {
                return Err("body capture must replace a null or empty placeholder".into());
            }
            *destination = Value::String(source.clone());
        }
        if scenario.oidc_corrupt_signature {
            if path != "/v1/account/sessions/id-token"
                || scenario.method != "POST"
                || !scenario.body_from_capture.contains_key("/idToken")
            {
                return Err("OIDC negative control requires a captured ID token on the native sign-in route".into());
            }
            let token =
                data["idToken"].as_str().filter(|token| !token.is_empty()).ok_or("missing captured ID token")?;
            let start = token.rfind('.').map_or(0, |index| index + 1);
            let mut corrupted = token.as_bytes().to_vec();
            let first = corrupted.get_mut(start).ok_or("empty captured signature")?;
            *first = if *first == b'A' { b'B' } else { b'A' };
            data["idToken"] = Value::String(String::from_utf8(corrupted)?);
        }
        if let Some(fixture) = &scenario.webauthn_fixture {
            let destination = data
                .pointer_mut("/credential")
                .filter(|value| value.is_null())
                .ok_or("WebAuthn fixture requires a null credential field")?;
            match mode {
                RequestMode::Preflight => fixture.validate(captures)?,
                RequestMode::Execute => *destination = fixture.credential(captures)?,
            }
        }
        if !header_names.contains("content-type") {
            builder = builder.header("content-type", "application/json");
        }
        Ok(builder.body(serde_json::to_vec(&data)?)?)
    } else if !scenario.body_from_capture.is_empty()
        || scenario.webauthn_fixture.is_some()
        || scenario.oidc_corrupt_signature
    {
        Err("body capture requires a JSON request body".into())
    } else if let Some(data) = &scenario.text_body {
        Ok(builder.body(data.as_bytes().to_vec())?)
    } else if let Some(multipart) = &scenario.multipart {
        if header_names.contains("content-type") {
            return Err("multipart Content-Type is generated from the fixture".into());
        }
        Ok(builder
            .header("content-type", format!("multipart/form-data; boundary={}", Multipart::BOUNDARY))
            .body(multipart.encode()?)?)
    } else {
        Ok(builder.body(Vec::new())?)
    }
}

/// Remove the development-only diagnostics Appwrite appends to an error body.
/// `_APP_ENV=development` is required for the mock providers and the mock
/// password-breach validator, but `file`, `line` and `trace` are host paths and
/// stack frames that no other deployment reproduces. The functional error
/// fields (`message`, `code`, `type`, `version`) stay in the comparison.
fn strip_dev_error_fields(body: &mut Value) {
    if let Some(object) = body.as_object_mut() {
        if object.get("code").and_then(Value::as_u64).is_some_and(|code| code >= 400) {
            object.remove("file");
            object.remove("line");
            object.remove("trace");
        }
        // A development reference also writes the exception location into each
        // GraphQL error's `extensions`; a production one writes no extensions.
        if let Some(errors) = object.get_mut("errors").and_then(Value::as_array_mut) {
            for error in errors.iter_mut().filter_map(Value::as_object_mut) {
                if let Some(extensions) = error.get_mut("extensions").and_then(Value::as_object_mut) {
                    extensions.remove("file");
                    extensions.remove("line");
                    extensions.remove("trace");
                    if extensions.is_empty() {
                        error.remove("extensions");
                    }
                }
            }
        }
    }
    // A GraphQL batch answers one body per query.
    if let Some(items) = body.as_array_mut() {
        items.iter_mut().filter(|item| item.get("errors").is_some()).for_each(strip_dev_error_fields);
    }
}

/// The development-only and host-configured parts of the reference HTML error
/// page (`app/views/general/error.phtml`), removed from both sides before the
/// bytes are compared. A development reference lists the PHP exception's
/// stack frames after the `Error trace` header (host paths, line numbers and
/// arguments no other runtime reproduces), and each side links its calls to
/// action to its own configured console URL (`consoleUrl`, a harness value).
/// Everything else, the type, label, message, buttons and markup, stays in the
/// comparison. Any other body is returned unchanged.
fn normalize_error_page(body: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    const VIEW: &str = "<div id=\"views-error\"";
    const TRACE: &str = "<div class=\"trace-grid-header\">Error trace</div>";
    let Ok(text) = std::str::from_utf8(body) else {
        return std::borrow::Cow::Borrowed(body);
    };
    if !text.contains(VIEW) {
        return std::borrow::Cow::Borrowed(body);
    }
    let mut page = text.to_owned();
    if let Some(start) = page.find(TRACE).map(|index| index + TRACE.len())
        && let Some(end) = page.rfind("<script>").filter(|end| *end >= start)
    {
        page.replace_range(start..end, "");
    }
    let mut normalized = String::with_capacity(page.len());
    let mut rest = page.as_str();
    while let Some(index) = rest.find("<a href=\"") {
        let (head, tail) = rest.split_at(index + "<a href=\"".len());
        normalized.push_str(head);
        let end = tail.find('"').unwrap_or(tail.len());
        let target = &tail[..end];
        if target.starts_with("http://") || target.starts_with("https://") {
            normalized.push_str("{console}");
            if let Some(projects) = target.find("/projects/") {
                normalized.push_str(&target[projects..]);
            }
        } else {
            normalized.push_str(target);
        }
        rest = &tail[end..];
    }
    normalized.push_str(rest);
    std::borrow::Cow::Owned(normalized.into_bytes())
}

/// First few JSON pointers where two response bodies differ, for the report.
fn json_body_paths(left: &Value, right: &Value) -> Vec<String> {
    fn walk(left: &Value, right: &Value, path: &str, out: &mut Vec<String>) {
        if out.len() >= 8 {
            return;
        }
        match (left, right) {
            (Value::Object(left), Value::Object(right)) => {
                for key in left.keys().chain(right.keys().filter(|key| !left.contains_key(*key))) {
                    if out.len() >= 8 {
                        return;
                    }
                    let child = format!("{path}/{}", key.replace('~', "~0").replace('/', "~1"));
                    match (left.get(key), right.get(key)) {
                        (Some(left), Some(right)) => walk(left, right, &child, out),
                        _ => out.push(child),
                    }
                }
            }
            (Value::Array(left), Value::Array(right)) => {
                for index in 0..left.len().max(right.len()) {
                    if out.len() >= 8 {
                        return;
                    }
                    let child = format!("{path}/{index}");
                    match (left.get(index), right.get(index)) {
                        (Some(left), Some(right)) => walk(left, right, &child, out),
                        _ => out.push(child),
                    }
                }
            }
            (left, right) if left != right => out.push(path.to_owned()),
            _ => {}
        }
    }

    let mut paths = Vec::new();
    walk(left, right, "", &mut paths);
    paths
}

fn compare<'a>(
    agent_a: &Agent,
    agent_b: &Agent,
    reference: Request<Vec<u8>>,
    candidate: Request<Vec<u8>>,
    scenario: &'a Scenario,
    captures_a: &mut Captures,
    captures_b: &mut Captures,
    normalize_dev_errors: bool,
) -> Result<Report<'a>> {
    let (mut a, secondary_a) = exchange(agent_a, reference, scenario)
        .map_err(|_| format!("scenario {}: reference HTTP request failed", scenario.id))?;
    let (mut b, secondary_b) = exchange(agent_b, candidate, scenario)
        .map_err(|_| format!("scenario {}: candidate HTTP request failed", scenario.id))?;
    let mut differences = Vec::new();
    let reference_status = a.status().as_u16();
    let candidate_status = b.status().as_u16();
    if reference_status != scenario.expected_status || candidate_status != scenario.expected_status {
        differences.push(format!("expected HTTP {}", scenario.expected_status));
    }
    if let (Some(status), Some(mut left), Some(mut right)) = (scenario.concurrent_status, secondary_a, secondary_b) {
        if left.status().as_u16() != status || right.status().as_u16() != status {
            differences.push(format!("concurrent request expected HTTP {status}"));
        }
        let json = is_json(&left) && is_json(&right);
        let left = left.body_mut().read_to_vec()?;
        let right = right.body_mut().read_to_vec()?;
        let equivalent = if json {
            match (serde_json::from_slice::<Value>(&left), serde_json::from_slice::<Value>(&right)) {
                (Ok(mut left), Ok(mut right)) if normalize_dev_errors => {
                    strip_dev_error_fields(&mut left);
                    strip_dev_error_fields(&mut right);
                    left == right
                }
                (Ok(left), Ok(right)) => left == right,
                _ => false,
            }
        } else {
            left == right
        };
        if !equivalent {
            differences.push("concurrent response body".to_owned());
        }
    }
    for header in &scenario.compare_headers {
        if !same_header(a.headers(), b.headers(), header) {
            differences.push(format!("header {header}"));
        }
    }
    for header in &scenario.require_headers {
        if !a.headers().contains_key(header.as_str()) || !b.headers().contains_key(header.as_str()) {
            differences.push(format!("required header {header} missing"));
        }
    }
    for (name, expected) in &scenario.expect_headers {
        for headers in [a.headers(), b.headers()] {
            let mut values = headers.get_all(name.as_str()).iter();
            let matches = match expected {
                Some(expected) => {
                    values.next().is_some_and(|value| value.as_bytes() == expected.as_bytes())
                        && values.next().is_none()
                }
                None => values.next().is_none(),
            };
            if !matches {
                differences.push(format!("response header {name} did not match its expected value"));
                break;
            }
        }
    }
    if !scenario.expect_location_query.is_empty() {
        for headers in [a.headers(), b.headers()] {
            let uri = headers
                .get("location")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<Uri>().ok());
            let Some(uri) = uri else {
                differences.push("response Location URL missing or invalid".to_owned());
                break;
            };
            let query = form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()).collect::<Vec<_>>();
            for (name, expected) in &scenario.expect_location_query {
                let mut observed =
                    query.iter().filter(|(key, _)| key.as_ref() == name).map(|(_, value)| value.as_ref());
                if observed.next() != expected.as_deref() || observed.next().is_some() {
                    differences.push(format!("response Location parameter {name} did not match its expected value"));
                }
            }
        }
    }
    for check in &scenario.expect_header_patterns {
        let pattern = Regex::new(&check.pattern)?;
        if [a.headers(), b.headers()].iter().any(|headers| {
            !headers
                .get_all(check.header.as_str())
                .iter()
                .any(|value| value.to_str().is_ok_and(|value| pattern.is_match(value)))
        }) {
            differences.push(format!("response header {} did not match required pattern", check.header));
        }
    }
    let is_json_a = is_json(&a);
    let is_json_b = is_json(&b);
    let data_a = a.body_mut().read_to_vec()?;
    let data_b = b.body_mut().read_to_vec()?;
    dump_exchange(scenario, reference_status, &data_a, candidate_status, &data_b)?;
    if let Some(expected) = &scenario.expected_body_sha256
        && [&data_a, &data_b].iter().any(|body| format!("{:x}", Sha256::digest(body)) != *expected)
    {
        differences.push("response body differs from the expected SHA-256".to_owned());
    }
    let mut next_a = Captures::new();
    let mut next_b = Captures::new();
    for (name, capture) in &scenario.capture_header_json {
        match (header_capture(a.headers(), capture), header_capture(b.headers(), capture)) {
            (Some(left), Some(right)) => {
                next_a.insert(name.clone(), left);
                next_b.insert(name.clone(), right);
            }
            _ => differences.push(format!("header capture {name} missing or empty")),
        }
    }
    if is_json_a && is_json_b {
        let parsed_a = serde_json::from_slice::<Value>(&data_a);
        let parsed_b = serde_json::from_slice::<Value>(&data_b);
        if let (Ok(mut parsed_a), Ok(mut parsed_b)) = (parsed_a, parsed_b) {
            if normalize_dev_errors {
                strip_dev_error_fields(&mut parsed_a);
                strip_dev_error_fields(&mut parsed_b);
            }
            for (pointer, expected) in &scenario.expect_json {
                if parsed_a.pointer(pointer) != Some(expected) || parsed_b.pointer(pointer) != Some(expected) {
                    differences.push(format!("response JSON assertion at {pointer} failed"));
                }
            }
            for (pointer, name) in &scenario.expect_json_from_capture {
                let expected = captures_a.get(name).zip(captures_b.get(name));
                if !expected.is_some_and(|(left, right)| {
                    capture_value(&parsed_a, pointer) == Some(left.as_str())
                        && capture_value(&parsed_b, pointer) == Some(right.as_str())
                }) {
                    differences.push(format!("response JSON assertion against capture at {pointer} failed"));
                }
            }
            for (pointer, name) in &scenario.expect_json_changed_from_capture {
                let captured = captures_a.get(name).zip(captures_b.get(name));
                if !captured.is_some_and(|(left, right)| {
                    capture_value(&parsed_a, pointer).is_some_and(|value| value != left.as_str())
                        && capture_value(&parsed_b, pointer).is_some_and(|value| value != right.as_str())
                }) {
                    differences.push(format!("response JSON change against capture at {pointer} failed"));
                }
            }
            for (pointer, pattern) in &scenario.expect_json_patterns {
                let pattern = Regex::new(pattern)?;
                if [&parsed_a, &parsed_b].iter().any(|body| {
                    !expand_pointer(body, pointer).is_some_and(|pointers| {
                        !pointers.is_empty()
                            && pointers.iter().all(|pointer| {
                                body.pointer(pointer)
                                    .and_then(Value::as_str)
                                    .is_some_and(|value| pattern.is_match(value))
                            })
                    })
                }) {
                    differences.push(format!("response JSON pattern at {pointer} did not match"));
                }
            }
            for check in &scenario.expect_duration {
                if !check.matches(&parsed_a) || !check.matches(&parsed_b) {
                    differences.push(format!(
                        "duration from {} to {} differs from {}s",
                        check.start, check.end, check.seconds
                    ));
                }
            }
            for (name, capture) in &scenario.capture_json {
                let left = capture.capture(&parsed_a);
                let right = capture.capture(&parsed_b);
                match (left, right) {
                    (Some(left), Some(right)) => {
                        next_a.insert(name.clone(), left.to_owned());
                        next_b.insert(name.clone(), right.to_owned());
                    }
                    _ => differences.push(format!("capture {name} missing or empty")),
                }
            }
            for pattern in &scenario.normalize_json_pointers {
                let pointers = match (expand_pointer(&parsed_a, pattern), expand_pointer(&parsed_b, pattern)) {
                    (Some(left), Some(right)) if left == right && !left.is_empty() => left,
                    _ => {
                        differences.push(format!("normalization path {pattern} missing or changed type"));
                        continue;
                    }
                };
                for pointer in pointers {
                    match (parsed_a.pointer_mut(&pointer), parsed_b.pointer_mut(&pointer)) {
                        (Some(left), Some(right)) if value_kind(left) == value_kind(right) => {
                            *left = Value::Null;
                            *right = Value::Null;
                        }
                        _ => differences.push(format!("normalization path {pointer} missing or changed type")),
                    }
                }
            }
            if parsed_a != parsed_b {
                let paths = json_body_paths(&parsed_a, &parsed_b);
                differences.push(if paths.is_empty() {
                    "JSON body".to_owned()
                } else {
                    format!("JSON body differs at {}", paths.join(", "))
                });
            }
        } else {
            differences.push("invalid JSON body".to_owned());
        }
    } else if is_json_a != is_json_b
        || if normalize_dev_errors {
            normalize_error_page(&data_a) != normalize_error_page(&data_b)
        } else {
            data_a != data_b
        }
        || !scenario.normalize_json_pointers.is_empty()
        || !scenario.capture_json.is_empty()
        || !scenario.expect_json.is_empty()
        || !scenario.expect_json_from_capture.is_empty()
        || !scenario.expect_json_changed_from_capture.is_empty()
        || !scenario.expect_json_patterns.is_empty()
        || !scenario.expect_duration.is_empty()
    {
        differences.push("response body".to_owned());
    }
    if differences.is_empty() {
        captures_a.extend(next_a);
        captures_b.extend(next_b);
    } else {
        trace_failure(
            scenario,
            &differences,
            [(reference_status, a.headers(), &data_a), (candidate_status, b.headers(), &data_b)],
        )?;
    }
    Ok(Report {
        id: &scenario.id,
        contract_id: &scenario.contract_id,
        state: if differences.is_empty() { "passed" } else { "failed" },
        reference_status,
        candidate_status,
        differences,
    })
}

/// Writes both sides of a failed scenario to `$FULLBOARD_PARITY_TRACE_DIR/<id>.json`
/// when that variable names a directory. The report stores no bodies; this is a
/// local diagnostic for synthetic fixtures and is off unless the operator opts in.
fn trace_failure(scenario: &Scenario, differences: &[String], sides: [(u16, &HeaderMap, &Vec<u8>); 2]) -> Result<()> {
    let Some(dir) = std::env::var_os("FULLBOARD_PARITY_TRACE_DIR") else { return Ok(()) };
    let side = |(status, headers, body): (u16, &HeaderMap, &Vec<u8>)| {
        let headers = headers
            .iter()
            .map(|(name, value)| Value::from(format!("{name}: {}", String::from_utf8_lossy(value.as_bytes()))))
            .collect::<Vec<_>>();
        let body = serde_json::from_slice::<Value>(body)
            .unwrap_or_else(|_| Value::from(String::from_utf8_lossy(&body[..body.len().min(4096)]).into_owned()));
        serde_json::json!({"status": status, "headers": headers, "body": body})
    };
    let [reference, candidate] = sides;
    let trace = serde_json::json!({
        "id": scenario.id,
        "differences": differences,
        "reference": side(reference),
        "candidate": side(candidate),
    });
    let name: String =
        scenario.id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    std::fs::create_dir_all(&dir)?;
    std::fs::write(std::path::Path::new(&dir).join(format!("{name}.json")), serde_json::to_vec_pretty(&trace)?)?;
    Ok(())
}

/// Writes both response bodies of one scenario under `FULLBOARD_PARITY_DUMP_DIR` when that
/// variable names a directory. Diagnostic only: the comparison never reads these files.
fn dump_exchange(scenario: &Scenario, status_a: u16, data_a: &[u8], status_b: u16, data_b: &[u8]) -> Result<()> {
    let Some(dir) = std::env::var_os("FULLBOARD_PARITY_DUMP_DIR") else {
        return Ok(());
    };
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir)?;
    for (side, status, data) in [("reference", status_a, data_a), ("candidate", status_b, data_b)] {
        let mut file = File::create(dir.join(format!("{}.{side}", scenario.id)))?;
        writeln!(file, "{status}")?;
        file.write_all(data)?;
    }
    Ok(())
}

fn exchange(
    agent: &Agent,
    request: Request<Vec<u8>>,
    scenario: &Scenario,
) -> Result<(Response<Body>, Option<Response<Body>>)> {
    if let Some(milliseconds) = scenario.await_status_ms {
        // `await_status_ms` is the scenario's whole waiting budget. Every poll is
        // bounded by the budget that remains and no request starts after it, so a
        // single silent response cannot extend the wait the manifest declared.
        const MIN_POLL_TIMEOUT: Duration = Duration::from_secs(1);
        let until = Instant::now() + Duration::from_millis(milliseconds);
        let mut last = None;
        loop {
            let now = Instant::now();
            if last.is_some() && now >= until {
                return Ok((last.take().expect("checked above"), None));
            }
            let timeout = until.saturating_duration_since(now).max(MIN_POLL_TIMEOUT);
            let mut response = match request.clone().with_agent(agent).configure().timeout_global(Some(timeout)).run() {
                Ok(response) => response,
                // A poll that never answers within the declared window ends the
                // wait with the last state that was observed, so the scenario is
                // recorded instead of aborting the whole manifest.
                Err(ureq::Error::Timeout(_)) if last.is_some() => {
                    return Ok((last.take().expect("checked above"), None));
                }
                Err(error) => return Err(error.into()),
            };
            // Buffer the body before the request's global deadline can expire.
            // The comparison of one endpoint's response happens only after the
            // other endpoint has waited out its own poll budget, so a response
            // left on the socket would otherwise fail its body read with
            // `Timeout(Global)` long after the exchange succeeded here.
            let body = match response.body_mut().read_to_vec() {
                Ok(body) => body,
                Err(ureq::Error::Timeout(_)) if last.is_some() => {
                    return Ok((last.take().expect("checked above"), None));
                }
                Err(error) => return Err(error.into()),
            };
            *response.body_mut() = Body::builder().data(body);
            let mut ready = response.status().as_u16() == scenario.expected_status;
            if ready && scenario.await_expected_json {
                ready = is_json(&response);
                if ready {
                    let bytes = response.body_mut().read_to_vec()?;
                    ready = serde_json::from_slice::<Value>(&bytes).is_ok_and(|body| {
                        scenario.expect_json.iter().all(|(pointer, value)| body.pointer(pointer) == Some(value))
                    });
                    *response.body_mut() = Body::builder().data(bytes);
                }
            }
            if ready || Instant::now() >= until {
                return Ok((response, None));
            }
            last = Some(response);
            std::thread::sleep(Duration::from_millis(100).min(until.saturating_duration_since(Instant::now())));
        }
    }
    if scenario.concurrent_status.is_none() {
        return Ok((agent.run(request)?, None));
    }
    let (mut left, mut right) = std::thread::scope(|scope| -> Result<_> {
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let peer = std::sync::Arc::clone(&barrier);
        let second = request.clone();
        let task = scope.spawn(move || {
            peer.wait();
            agent.run(second)
        });
        barrier.wait();
        let first = agent.run(request)?;
        let second = task.join().map_err(|_| "concurrent request panicked")??;
        Ok((first, second))
    })?;
    if right.status().as_u16() == scenario.expected_status {
        std::mem::swap(&mut left, &mut right);
    }
    Ok((left, Some(right)))
}

fn header_capture(headers: &HeaderMap, capture: &HeaderCapture) -> Option<String> {
    if let Some(name) = &capture.cookie {
        return headers.get_all("set-cookie").iter().find_map(|header| {
            let pair = header.to_str().ok()?.split(';').next()?.trim();
            let (key, value) = pair.split_once('=')?;
            (key == name && !value.is_empty()).then(|| pair.to_owned())
        });
    }
    let value = headers.get(capture.header.as_str())?.to_str().ok()?;
    if let Some(name) = &capture.query {
        return query_parameter(value, name).map(str::to_owned);
    }
    let Some(pointer) = &capture.pointer else {
        return (!value.is_empty()).then(|| value.to_owned());
    };
    let value: Value = serde_json::from_str(value).ok()?;
    capture_value(&value, pointer).map(str::to_owned)
}

fn capture_value<'a>(body: &'a Value, pointer: &str) -> Option<&'a str> {
    body.pointer(pointer)?.as_str().filter(|value| !value.is_empty())
}

fn query_parameter<'a>(url: &'a str, name: &str) -> Option<&'a str> {
    let query = url.split_once('?')?.1.split('#').next()?;
    query.split('&').find_map(|parameter| {
        let (key, value) = parameter.split_once('=')?;
        (key == name && !value.is_empty()).then_some(value)
    })
}

/// The concrete pointers a manifest pointer names. A `*` segment stands for
/// every element of the array at that position, so a stamp both sides write
/// independently can be normalized (or pattern-checked) in each related row of
/// a long list. `None` when a `*` does not land on an array; a pointer without
/// `*` names itself.
fn expand_pointer(value: &Value, pointer: &str) -> Option<Vec<String>> {
    if !pointer.split('/').any(|segment| segment == "*") {
        return Some(vec![pointer.to_owned()]);
    }
    let mut prefixes = vec![String::new()];
    for segment in pointer.split('/').skip(1) {
        if segment == "*" {
            let mut next = Vec::new();
            for prefix in &prefixes {
                let items = value.pointer(prefix)?.as_array()?;
                next.extend((0..items.len()).map(|index| format!("{prefix}/{index}")));
            }
            prefixes = next;
        } else {
            for prefix in &mut prefixes {
                prefix.push('/');
                prefix.push_str(segment);
            }
        }
    }
    Some(prefixes)
}

fn value_kind(value: &Value) -> std::mem::Discriminant<Value> {
    std::mem::discriminant(value)
}

fn same_header(a: &HeaderMap, b: &HeaderMap, name: &str) -> bool {
    a.get_all(name).iter().eq(b.get_all(name).iter())
}

fn is_json(response: &Response<Body>) -> bool {
    response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|kind| kind.eq_ignore_ascii_case("application/json") || kind.ends_with("+json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_development_locations_from_graphql_errors() {
        let mut body = serde_json::json!({
            "errors": [{"message": "Row missing", "path": ["missing"],
                        "extensions": {"file": "/usr/src/code/x.php", "line": 380, "trace": []}}],
            "data": {"missing": null}
        });
        strip_dev_error_fields(&mut body);
        assert_eq!(
            body,
            serde_json::json!({"errors": [{"message": "Row missing", "path": ["missing"]}], "data": {"missing": null}})
        );
        let mut kept =
            serde_json::json!({"errors": [{"message": "x", "extensions": {"category": "graphql", "line": 1}}]});
        strip_dev_error_fields(&mut kept);
        assert_eq!(kept, serde_json::json!({"errors": [{"message": "x", "extensions": {"category": "graphql"}}]}));
    }

    #[test]
    fn wildcard_pointers_name_every_array_element() {
        let body = serde_json::json!({"rows": [{"stamp": "a"}, {"stamp": "b"}], "one": {"stamp": "c"}, "none": []});
        assert_eq!(expand_pointer(&body, "/one/stamp"), Some(vec!["/one/stamp".to_owned()]));
        assert_eq!(
            expand_pointer(&body, "/rows/*/stamp"),
            Some(vec!["/rows/0/stamp".to_owned(), "/rows/1/stamp".to_owned()])
        );
        assert_eq!(expand_pointer(&body, "/none/*/stamp"), Some(Vec::new()));
        assert_eq!(expand_pointer(&body, "/one/*/stamp"), None);
        assert_eq!(expand_pointer(&body, "/missing/*"), None);
        let nested = serde_json::json!({"a": [{"b": [1, 2]}, {"b": [3]}]});
        assert_eq!(
            expand_pointer(&nested, "/a/*/b/*"),
            Some(vec!["/a/0/b/0".to_owned(), "/a/0/b/1".to_owned(), "/a/1/b/0".to_owned()])
        );
    }

    fn header_capture(value: Value) -> HeaderCapture {
        serde_json::from_value(value).expect("header capture fixture")
    }

    #[test]
    fn set_cookie_capture_accepts_project_scoped_cookie_names() {
        // `a_oauth2_<project>` is what the reference sets; the project ID may
        // contain `-`, which is a valid RFC 6265 cookie-name character.
        for name in ["a_oauth2_parity-oauth-login-a", "a_oauth2_parity-oauth-refresh-a", "a_jwt_console"] {
            let capture = header_capture(serde_json::json!({"header": "Set-Cookie", "cookie": name}));
            assert!(valid_cookie_capture(&capture), "{name} should be a valid cookie capture");
        }
    }

    #[test]
    fn set_cookie_capture_rejects_malformed_names() {
        for name in ["", "a b", "a=b", "a;b", "a,b", "a\"b", "a\nb", "a/b", "a(b)"] {
            let capture = header_capture(serde_json::json!({"header": "Set-Cookie", "cookie": name}));
            assert!(!valid_cookie_capture(&capture), "{name:?} should be rejected");
        }
    }

    #[test]
    fn set_cookie_capture_requires_one_unambiguous_selector() {
        let wrong_header = header_capture(serde_json::json!({"header": "Location", "cookie": "a_oauth2_project"}));
        assert!(!valid_cookie_capture(&wrong_header));

        let pointer =
            header_capture(serde_json::json!({"header": "Set-Cookie", "cookie": "a_oauth2_project", "pointer": "/a"}));
        assert!(!valid_cookie_capture(&pointer));

        let query =
            header_capture(serde_json::json!({"header": "Set-Cookie", "cookie": "a_oauth2_project", "query": "state"}));
        assert!(!valid_cookie_capture(&query));

        let missing = header_capture(serde_json::json!({"header": "Set-Cookie"}));
        assert!(valid_cookie_capture(&missing));
    }

    #[test]
    fn path_capture_accepts_identifiers_and_percent_encoded_text() {
        for value in ["abc-123", "a.b_c~d", "http%3A%2F%2Flocalhost%2Fdone", "a%2fb"] {
            assert!(path_capture_value(value), "{value:?} should be accepted");
        }
    }

    #[test]
    fn path_capture_rejects_raw_delimiters_and_lone_percent() {
        for value in ["", ".", "..", "a b", "a/b", "a?b", "a&b", "a#b", "a=b", "%", "%2", "%zz", "%2G"] {
            assert!(!path_capture_value(value), "{value:?} should be rejected");
        }
    }

    #[test]
    fn location_query_capture_rejects_other_headers_and_pointers() {
        let valid = header_capture(serde_json::json!({"header": "Location", "query": "redirect_uri"}));
        assert!(valid_location_query_capture(&valid));

        let wrong_header = header_capture(serde_json::json!({"header": "Set-Cookie", "query": "state"}));
        assert!(!valid_location_query_capture(&wrong_header));

        let pointer = header_capture(serde_json::json!({"header": "Location", "query": "state", "pointer": "/state"}));
        assert!(!valid_location_query_capture(&pointer));
    }

    #[test]
    fn error_pages_compare_without_trace_frames_or_console_origins() {
        let reference = concat!(
            r#"<body> <div class="main"> <div id="views-error" class="content large-error"> <a href="http://127.0.0.1:18080/console/projects/p/functions/f/settings"> <button class="bordered-button"> View settings </button> </a> <a href="/"> <button>Reload</button></a>"#,
            r#" <div class="trace-grid-header">Error trace</div> <div class="trace-grid"> <div class="trace-value">/usr/src/code/app/controllers/general.php</div> </div> </div> </div> <script> f() </script></body>"#
        );
        let candidate = concat!(
            r#"<body> <div class="main"> <div id="views-error" class="content large-error"> <a href="http://127.0.0.1:18787/projects/p/functions/f/settings"> <button class="bordered-button"> View settings </button> </a> <a href="/"> <button>Reload</button></a>"#,
            r#" <div class="trace-grid-header">Error trace</div> </div> </div> <script> f() </script></body>"#
        );
        assert_eq!(normalize_error_page(reference.as_bytes()), normalize_error_page(candidate.as_bytes()));
        let other_type = candidate.replace("View settings", "View logs");
        assert_ne!(normalize_error_page(reference.as_bytes()), normalize_error_page(other_type.as_bytes()));
        let other_target = candidate.replace("/functions/f/settings", "/functions/g/settings");
        assert_ne!(normalize_error_page(reference.as_bytes()), normalize_error_page(other_target.as_bytes()));
        // A body that is not the error view is compared as answered.
        assert_eq!(&*normalize_error_page(b"<a href=\"http://x/\">"), b"<a href=\"http://x/\">");
    }
}
