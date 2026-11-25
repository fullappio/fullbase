//! The checks a probe monitor runs on a schedule: an HTTP request, a TCP
//! connect, a DNS lookup and an SMTP greeting.
//!
//! Every check is bounded by the monitor's `timeout`: an HTTP request aborts
//! its whole redirect chain at the deadline, and a socket connect or banner
//! read races a `Delay`. A check never returns an error: a refused connection,
//! a deadline, a blocked destination or a wrong answer is a *result* the
//! evaluator compares and records, exactly like a successful one.
//!
//! Result vocabulary, stored in `platform_monitor_probe_signals.result`:
//!
//! - `ok` — the check passed;
//! - `unreachable` — the target refused, reset or could not be resolved;
//! - `timeout` — the deadline expired first;
//! - `blocked` — an HTTP or DNS destination failed the public-address policy;
//! - `invalid_target` — the stored target is missing or malformed;
//! - `status_mismatch` — an HTTP response outside the accepted status codes;
//! - `dns_error` — the resolver answered with a non-zero DNS status;
//! - `no_answer` — the resolver returned no answer for the record type;
//! - `answer_mismatch` — the answer does not match the monitor's expected one;
//! - `banner_mismatch` — the SMTP server did not greet with `220`.
//!
//! HTTP goes through `fetch`, so its TLS certificate is not exposed to the
//! Worker: `certificateDays` cannot be checked and `certificateExpiresAt`
//! stays null rather than inventing an expiry. A DNS check is DNS over HTTPS
//! (the Worker has no system resolver); the monitor's `resolver` must be a
//! DNS-over-HTTPS host, otherwise the lookup reports `unreachable`.

use std::net::IpAddr;
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::future::{Either, select};
use serde::Deserialize;
use serde_json::{Map, Value};
use tokio::io::AsyncReadExt;
use worker::{
    AbortSignal, Date, Delay, Fetch, Headers, Method, Request, RequestInit, RequestRedirect, SecureTransport, Socket,
    Url,
};

use super::{MonitorRow, outbound};

const USER_AGENT: &str = "Appwrite-Server v2.7.2. Please report abuse at https://github.com/appwrite/appwrite";
const DEFAULT_DNS_ENDPOINT: &str = "https://cloudflare-dns.com/dns-query";
const MAX_BANNER: usize = 512;
const MAX_DNS_BODY: usize = 65_536;
const FORBIDDEN_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "connection",
    "transfer-encoding",
    "te",
    "trailer",
    "upgrade",
    "keep-alive",
    "proxy-authorization",
    "proxy-connection",
];

/// What one check observed, ready to record and compare.
pub(super) struct Probe {
    pub result: &'static str,
    pub latency_ms: i64,
    pub code: Option<i64>,
    pub certificate_expires_at: Option<String>,
}

impl Probe {
    fn new(result: &'static str, latency_ms: i64, code: Option<i64>) -> Self {
        Self { result, latency_ms, code, certificate_expires_at: None }
    }

    fn failed(result: &'static str, latency_ms: i64) -> Self {
        Self::new(result, latency_ms, None)
    }
}

pub(super) async fn run(monitor: &MonitorRow) -> Probe {
    let started = Date::now().as_millis() as i64;
    let timeout = monitor.timeout_seconds.clamp(1, 300) as u64 * 1000;
    match monitor.kind.as_str() {
        "http" => http(monitor, started, timeout).await,
        "tcp" => tcp(monitor, started, timeout).await,
        "smtp" => smtp(monitor, started, timeout).await,
        "dns" => dns(monitor, started, timeout).await,
        _ => Probe::failed("invalid_target", 0),
    }
}

fn elapsed(started: i64) -> i64 {
    (Date::now().as_millis() as i64).saturating_sub(started)
}

/// The accepted status codes, or the reference default (`2xx`) when the
/// monitor lists none.
fn accepted(raw: &str) -> Vec<i64> {
    serde_json::from_str::<Vec<i64>>(raw).unwrap_or_default()
}

fn status_ok(codes: &[i64], status: i64) -> bool {
    if codes.is_empty() { (200..=299).contains(&status) } else { codes.contains(&status) }
}

fn monitor_headers(monitor: &MonitorRow) -> std::result::Result<Headers, ()> {
    let headers = Headers::new();
    headers.set("User-Agent", USER_AGENT).map_err(|_| ())?;
    let configured: Map<String, Value> = serde_json::from_str(&monitor.headers).unwrap_or_default();
    for (name, value) in configured {
        let Some(value) = value.as_str() else { continue };
        if FORBIDDEN_HEADERS.contains(&name.to_ascii_lowercase().as_str()) {
            continue;
        }
        headers.set(&name, value).map_err(|_| ())?;
    }
    Ok(headers)
}

// ---------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------

async fn http(monitor: &MonitorRow, started: i64, timeout: u64) -> Probe {
    let Some(mut current) = Url::parse(&monitor.url)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some())
    else {
        return Probe::failed("invalid_target", elapsed(started));
    };
    let deadline = started.saturating_add(timeout as i64);
    let codes = accepted(&monitor.status_codes);
    let method = if monitor.http_method.is_empty() { Method::Get } else { Method::from(monitor.http_method.clone()) };
    for hop in 0..=outbound::MAX_REDIRECTS {
        let Some(valid) = outbound::public_url(current.as_str()) else {
            let result = if hop == 0 { "invalid_target" } else { "blocked" };
            return Probe::failed(result, elapsed(started));
        };
        let remaining = deadline.saturating_sub(Date::now().as_millis() as i64);
        if remaining <= 0 {
            return Probe::failed("timeout", elapsed(started));
        }
        let Ok(headers) = monitor_headers(monitor) else {
            return Probe::failed("invalid_target", elapsed(started));
        };
        let mut init = RequestInit::new();
        init.with_method(method.clone()).with_headers(headers).with_redirect(RequestRedirect::Manual);
        if !monitor.body.is_empty() && !matches!(method, Method::Get | Method::Head | Method::Options) {
            init.with_body(Some(monitor.body.clone().into()));
        }
        let Ok(request) = Request::new_with_init(valid.as_str(), &init) else {
            return Probe::failed("invalid_target", elapsed(started));
        };
        let signal: AbortSignal = web_sys::AbortSignal::timeout_with_u32(remaining as u32).into();
        let response = match Fetch::Request(request).send_with_signal(&signal).await {
            Ok(response) => response,
            Err(_) => {
                let result = if Date::now().as_millis() as i64 >= deadline { "timeout" } else { "unreachable" };
                return Probe::failed(result, elapsed(started));
            }
        };
        let status = i64::from(response.status_code());
        if (300..400).contains(&status) && hop < outbound::MAX_REDIRECTS {
            let location = response.headers().get("location").ok().flatten().unwrap_or_default();
            if !location.is_empty() {
                let Ok(next) = valid.join(&location) else {
                    return Probe::failed("unreachable", elapsed(started));
                };
                current = next;
                continue;
            }
        }
        let latency = elapsed(started);
        let result = if status_ok(&codes, status) { "ok" } else { "status_mismatch" };
        return Probe::new(result, latency, Some(status));
    }
    Probe::failed("unreachable", elapsed(started))
}

// ---------------------------------------------------------------------------
// TCP and SMTP
// ---------------------------------------------------------------------------

enum Opened {
    Yes,
    Refused,
    TimedOut,
}

async fn open(socket: &mut Socket, timeout: u64) -> Opened {
    match select(Box::pin(socket.opened()), Box::pin(Delay::from(Duration::from_millis(timeout)))).await {
        Either::Left((Ok(_), _)) => Opened::Yes,
        Either::Left((Err(_), _)) => Opened::Refused,
        Either::Right(_) => Opened::TimedOut,
    }
}

fn endpoint(monitor: &MonitorRow) -> Option<(String, u16)> {
    let host = monitor.host.trim();
    if host.is_empty() || host.chars().any(char::is_whitespace) || host.contains('/') {
        return None;
    }
    let port = u16::try_from(monitor.port).ok().filter(|port| *port != 0)?;
    Some((host.to_owned(), port))
}

async fn tcp(monitor: &MonitorRow, started: i64, timeout: u64) -> Probe {
    let Some((host, port)) = endpoint(monitor) else {
        return Probe::failed("invalid_target", elapsed(started));
    };
    let Ok(mut socket) = Socket::builder().connect(host, port) else {
        return Probe::failed("unreachable", elapsed(started));
    };
    let outcome = open(&mut socket, timeout).await;
    let latency = elapsed(started);
    let _ = socket.close().await;
    match outcome {
        Opened::Yes => Probe::new("ok", latency, None),
        Opened::Refused => Probe::failed("unreachable", latency),
        Opened::TimedOut => Probe::failed("timeout", latency),
    }
}

async fn smtp(monitor: &MonitorRow, started: i64, timeout: u64) -> Probe {
    let Some((host, port)) = endpoint(monitor) else {
        return Probe::failed("invalid_target", elapsed(started));
    };
    let mut builder = Socket::builder();
    if monitor.tls_mode == "implicit" {
        builder = builder.secure_transport(SecureTransport::On);
    }
    let Ok(mut socket) = builder.connect(host, port) else {
        return Probe::failed("unreachable", elapsed(started));
    };
    match open(&mut socket, timeout).await {
        Opened::Yes => {}
        Opened::Refused => {
            let latency = elapsed(started);
            let _ = socket.close().await;
            return Probe::failed("unreachable", latency);
        }
        Opened::TimedOut => {
            let latency = elapsed(started);
            let _ = socket.close().await;
            return Probe::failed("timeout", latency);
        }
    }
    // `starttls` still greets in plaintext; only `implicit` wraps the greeting.
    let remaining = timeout.saturating_sub(elapsed(started) as u64).max(1);
    let banner =
        match select(Box::pin(banner(&mut socket)), Box::pin(Delay::from(Duration::from_millis(remaining)))).await {
            Either::Left((Ok(banner), _)) => Ok(banner),
            Either::Left((Err(_), _)) => Err("unreachable"),
            Either::Right((_, pending)) => {
                drop(pending);
                Err("timeout")
            }
        };
    let latency = elapsed(started);
    let _ = socket.close().await;
    match banner {
        Ok(greeting) => {
            let code = greeting
                .get(..3)
                .and_then(|head| std::str::from_utf8(head).ok())
                .and_then(|head| head.parse::<i64>().ok());
            if greeting.starts_with(b"220") {
                Probe::new("ok", latency, code)
            } else {
                Probe::new("banner_mismatch", latency, code)
            }
        }
        Err(result) => Probe::failed(result, latency),
    }
}

async fn banner(socket: &mut Socket) -> std::io::Result<Vec<u8>> {
    let mut greeting = Vec::new();
    let mut chunk = [0u8; 128];
    while greeting.len() < MAX_BANNER {
        let read = socket.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        greeting.extend_from_slice(&chunk[..read]);
        if greeting.contains(&b'\n') {
            break;
        }
    }
    Ok(greeting)
}

// ---------------------------------------------------------------------------
// DNS
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct DohResponse {
    #[serde(rename = "Status", default)]
    status: i64,
    #[serde(rename = "Answer", default)]
    answer: Vec<DohAnswer>,
}

#[derive(Deserialize)]
struct DohAnswer {
    #[serde(rename = "type", default)]
    kind: i64,
    #[serde(default)]
    data: String,
}

fn record_type(record: &str) -> (&'static str, i64) {
    match record {
        "AAAA" => ("AAAA", 28),
        "CNAME" => ("CNAME", 5),
        "MX" => ("MX", 15),
        "TXT" => ("TXT", 16),
        "NS" => ("NS", 2),
        _ => ("A", 1),
    }
}

async fn dns(monitor: &MonitorRow, started: i64, timeout: u64) -> Probe {
    if monitor.domain.is_empty() || !outbound::public_host(&monitor.domain) {
        return Probe::failed("invalid_target", elapsed(started));
    }
    let endpoint = if monitor.resolver.is_empty() {
        DEFAULT_DNS_ENDPOINT.to_owned()
    } else if monitor.resolver.starts_with("http://") || monitor.resolver.starts_with("https://") {
        monitor.resolver.clone()
    } else {
        format!("https://{}/dns-query", monitor.resolver.trim_end_matches('/'))
    };
    let Some(valid) = outbound::public_url(&endpoint) else {
        return Probe::failed("blocked", elapsed(started));
    };
    let (record, kind) = record_type(&monitor.record);
    let mut url = valid;
    url.query_pairs_mut().append_pair("name", &monitor.domain).append_pair("type", record);
    let headers = Headers::new();
    if headers.set("Accept", "application/dns-json").is_err() {
        return Probe::failed("invalid_target", elapsed(started));
    }
    let mut init = RequestInit::new();
    init.with_method(Method::Get).with_headers(headers).with_redirect(RequestRedirect::Manual);
    let Ok(request) = Request::new_with_init(url.as_str(), &init) else {
        return Probe::failed("invalid_target", elapsed(started));
    };
    let signal: AbortSignal = web_sys::AbortSignal::timeout_with_u32(timeout as u32).into();
    let mut response = match Fetch::Request(request).send_with_signal(&signal).await {
        Ok(response) => response,
        Err(_) => {
            let result = if elapsed(started) >= timeout as i64 { "timeout" } else { "unreachable" };
            return Probe::failed(result, elapsed(started));
        }
    };
    let status = i64::from(response.status_code());
    if !(200..300).contains(&status) {
        return Probe::new("dns_error", elapsed(started), Some(status));
    }
    if response
        .headers()
        .get("Content-Length")
        .ok()
        .flatten()
        .and_then(|value| value.parse::<usize>().ok())
        .is_some_and(|size| size > MAX_DNS_BODY)
    {
        return Probe::failed("dns_error", elapsed(started));
    }
    let Some(body) = read_body(&mut response, MAX_DNS_BODY).await else {
        return Probe::failed("dns_error", elapsed(started));
    };
    let Ok(answer) = serde_json::from_slice::<DohResponse>(&body) else {
        return Probe::failed("dns_error", elapsed(started));
    };
    let latency = elapsed(started);
    if answer.status != 0 {
        return Probe::new("dns_error", latency, Some(answer.status));
    }
    if answer.answer.is_empty() {
        return Probe::new("no_answer", latency, Some(answer.status));
    }
    let expected = monitor.answer.trim();
    if expected.is_empty() {
        return answer
            .answer
            .iter()
            .any(|entry| entry.kind == kind)
            .then(|| Probe::new("ok", latency, Some(answer.status)))
            .unwrap_or_else(|| Probe::new("no_answer", latency, Some(answer.status)));
    }
    let found = answer.answer.iter().any(|entry| answer_matches(expected, &entry.data, record));
    let result = if found { "ok" } else { "answer_mismatch" };
    Probe::new(result, latency, Some(answer.status))
}

/// Compares one DNS answer with the monitor's expected value. Addresses are
/// compared as addresses, names without their trailing dot and TXT quotes, so
/// the same answer written differently still matches.
fn answer_matches(expected: &str, actual: &str, record: &str) -> bool {
    if let (Ok(expected), Ok(actual)) = (expected.trim().parse::<IpAddr>(), actual.trim().parse::<IpAddr>()) {
        return expected == actual;
    }
    let expected = normalize(expected);
    let actual = normalize(actual);
    if expected == actual {
        return true;
    }
    if record == "MX"
        && let Some((_, name)) = actual.split_once(' ')
    {
        return name.trim() == expected;
    }
    false
}

fn normalize(value: &str) -> String {
    value.trim().trim_end_matches('.').trim_matches('"').to_ascii_lowercase()
}

/// Reads at most `limit` bytes, so a hostile resolver cannot exhaust memory.
async fn read_body(response: &mut worker::Response, limit: usize) -> Option<Vec<u8>> {
    let Ok(mut stream) = response.stream() else {
        let body = response.bytes().await.ok()?;
        return (body.len() <= limit).then_some(body);
    };
    let mut body = Vec::new();
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else { return None };
        if body.len() + chunk.len() > limit {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    Some(body)
}
