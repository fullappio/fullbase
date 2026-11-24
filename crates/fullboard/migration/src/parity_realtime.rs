use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{BufReader, ErrorKind, Write},
    net::{IpAddr, SocketAddr, TcpStream},
    time::{Duration, Instant},
};

use http::{HeaderMap, HeaderName, HeaderValue, Request, Uri};
use serde::Deserialize;
use serde_json::{Value, json};
use tungstenite::{
    Message, WebSocket,
    client::{IntoClientRequest, client_with_config},
    protocol::WebSocketConfig,
};
use ureq::Agent;

use crate::{REFERENCE, Result, parity_http::loopback_origin};

type Socket = WebSocket<TcpStream>;
type Fields = BTreeMap<String, Value>;

/// A connection-limit scenario holds one socket per allowed connection before
/// opening the refused one: 32 per user plus the refusal, replacement and
/// probes. The map only holds client handles; the worker owns the real limit.
const MAX_SCENARIO_SOCKETS: usize = 64;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    reference: String,
    scenarios: Vec<Scenario>,
}

pub fn scenario_ids() -> Result<BTreeMap<String, Vec<String>>> {
    let mut tests = BTreeMap::<String, Vec<String>>::new();
    for source in [
        include_str!("../scenarios/realtime.json"),
        include_str!("../scenarios/realtime-connection-limits.json"),
        include_str!("../scenarios/realtime-guest-policy.json"),
        include_str!("../scenarios/realtime-limits.json"),
        include_str!("../scenarios/realtime-identities.json"),
        include_str!("../scenarios/realtime-admin-impersonation.json"),
        include_str!("../scenarios/realtime-project-controls.json"),
        include_str!("../scenarios/realtime-project-platforms.json"),
        include_str!("../scenarios/realtime-proxy-rules.json"),
        include_str!("../scenarios/realtime-typed-records.json"),
        include_str!("../scenarios/realtime-record-upserts.json"),
        include_str!("../scenarios/realtime-record-attribute-operators.json"),
        include_str!("../scenarios/realtime-record-filter-mutations.json"),
        include_str!("../scenarios/realtime-record-filter-operators.json"),
        include_str!("../scenarios/realtime-record-bulk-upserts.json"),
        include_str!("../scenarios/realtime-database-transaction-mutations.json"),
        include_str!("../scenarios/realtime-record-numeric-changes.json"),
        include_str!("../scenarios/realtime-database-transaction-upserts.json"),
        include_str!("../scenarios/realtime-database-transaction-bulk-creates.json"),
        include_str!("../scenarios/realtime-database-transaction-queries.json"),
        include_str!("../scenarios/realtime-database-transaction-bulk-upserts.json"),
        include_str!("../scenarios/realtime-database-transaction-operations.json"),
        include_str!("../scenarios/realtime-database-transaction-dependent-upserts.json"),
        include_str!("../scenarios/realtime-database-transaction-dependent-numeric.json"),
        include_str!("../scenarios/realtime-database-transaction-operators.json"),
    ] {
        let manifest: Manifest = serde_json::from_str(source)?;
        for scenario in manifest.scenarios {
            tests.entry(scenario.contract_id).or_default().push(scenario.id);
        }
    }
    Ok(tests)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    id: String,
    contract_id: String,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Step {
    Open {
        socket: String,
        path: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
    Send {
        socket: String,
        frame: Value,
    },
    Read {
        socket: String,
        fields: Fields,
        #[serde(default)]
        normalize: Vec<String>,
        #[serde(default = "receive_timeout")]
        timeout_ms: u64,
    },
    Quiet {
        socket: String,
        timeout_ms: u64,
    },
    ReadClose {
        socket: String,
        code: u16,
        timeout_ms: u64,
    },
    Disconnect {
        socket: String,
    },
    Http {
        method: String,
        path: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
        body: Option<Value>,
        status: u16,
    },
}

fn receive_timeout() -> u64 {
    10_000
}

fn validate_path(path: &str) -> Result<()> {
    if !path.starts_with('/') || path.starts_with("//") || path.contains(['#', '\\']) {
        return Err("scenario requires an origin-relative path".into());
    }
    let _: Uri = path.parse()?;
    Ok(())
}

fn validate_headers(headers: &BTreeMap<String, String>) -> Result<HeaderMap> {
    let mut parsed = HeaderMap::new();
    for (name, value) in headers {
        let name = HeaderName::from_bytes(name.as_bytes())?;
        if !name.as_str().starts_with("x-appwrite-")
            && !matches!(name.as_str(), "cookie" | "origin" | "user-agent" | "content-type")
        {
            return Err("scenario contains a header outside the permitted set".into());
        }
        if parsed.insert(name, HeaderValue::from_str(value)?).is_some() {
            return Err("scenario repeats a header".into());
        }
    }
    Ok(parsed)
}

impl Scenario {
    fn validate(&self) -> Result<()> {
        let mut sockets = BTreeSet::new();
        if self.id.is_empty() || self.contract_id.is_empty() || self.steps.is_empty() {
            return Err("every realtime scenario requires an ID, a contract and steps".into());
        }
        for step in &self.steps {
            match step {
                Step::Open { socket, path, headers } => {
                    if socket.is_empty() || sockets.len() >= MAX_SCENARIO_SOCKETS || !sockets.insert(socket) {
                        return Err("scenario exceeds the socket limit or reuses an open socket name".into());
                    }
                    validate_path(path)?;
                    validate_headers(headers)?;
                }
                Step::Disconnect { socket } | Step::ReadClose { socket, .. } => {
                    if !sockets.remove(socket) {
                        return Err("scenario tried to close an unopened socket".into());
                    }
                }
                Step::Read { socket, fields, normalize, .. } => {
                    if !sockets.contains(socket)
                        || fields.is_empty()
                        || fields.keys().chain(normalize).any(|pointer| !pointer.starts_with('/'))
                    {
                        return Err("read requires an open socket and assertions with JSON pointers".into());
                    }
                }
                Step::Send { socket, .. } | Step::Quiet { socket, .. } => {
                    if !sockets.contains(socket) {
                        return Err("scenario uses an unopened socket".into());
                    }
                }
                Step::Http { method, path, headers, status, .. } => {
                    let _: http::Method = method.parse()?;
                    let _ = http::StatusCode::from_u16(*status)?;
                    validate_path(path)?;
                    validate_headers(headers)?;
                }
            }
            if let Step::Read { timeout_ms, .. } | Step::ReadClose { timeout_ms, .. } | Step::Quiet { timeout_ms, .. } =
                step
                && !(1..=60_000).contains(timeout_ms)
            {
                return Err("scenario timeout must be between 1 and 60000 milliseconds".into());
            }
        }
        Ok(())
    }
}

struct Endpoint {
    http_origin: String,
    ws_origin: String,
    address: SocketAddr,
    agent: Agent,
    sockets: BTreeMap<String, Socket>,
}

impl Endpoint {
    fn new(origin: &str) -> Result<Self> {
        let http_origin = loopback_origin(origin)?;
        let uri: Uri = http_origin.parse()?;
        let authority = uri.authority().ok_or("missing loopback authority")?;
        let address = SocketAddr::new(
            authority.host().trim_matches(['[', ']']).parse::<IpAddr>()?,
            authority.port_u16().ok_or("missing loopback port")?,
        );
        let ws_origin = format!("ws://{authority}");
        let agent = Agent::new_with_config(
            Agent::config_builder()
                .proxy(None)
                .max_redirects(0)
                .max_redirects_will_error(false)
                .http_status_as_error(false)
                .timeout_global(Some(Duration::from_secs(15)))
                .build(),
        );
        Ok(Self { http_origin, ws_origin, address, agent, sockets: BTreeMap::new() })
    }

    fn execute(&mut self, step: &Step) -> Result<Option<Value>> {
        match step {
            Step::Open { socket, path, headers } => {
                let mut request = format!("{}{path}", self.ws_origin).into_client_request()?;
                request.headers_mut().extend(validate_headers(headers)?);
                let timeout = Duration::from_secs(10);
                let stream = TcpStream::connect_timeout(&self.address, timeout)?;
                stream.set_read_timeout(Some(timeout))?;
                stream.set_write_timeout(Some(timeout))?;
                let config = WebSocketConfig { max_message_size: Some(4 * 1024 * 1024), ..Default::default() };
                let (channel, _) = client_with_config(request, stream, Some(config))?;
                self.sockets.insert(socket.clone(), channel);
            }
            Step::Send { socket, frame } => {
                self.socket(socket)?.send(Message::Text(serde_json::to_string(frame)?))?;
            }
            Step::Read { socket, fields, normalize, timeout_ms } => {
                let channel = self.socket(socket)?;
                let Some(Message::Text(text)) = receive(channel, *timeout_ms)? else {
                    return Err("expected a JSON text frame".into());
                };
                let mut value: Value = serde_json::from_str(&text)?;
                for (pointer, expected) in fields {
                    if value.pointer(pointer) != Some(expected) {
                        return Err(format!(
                            "WebSocket assertion failed at {pointer}: expected {expected}, received {}",
                            value.pointer(pointer).map_or_else(|| "nothing".to_owned(), ToString::to_string)
                        )
                        .into());
                    }
                }
                for pointer in normalize {
                    let field = value.pointer_mut(pointer).ok_or("required field to normalize is missing")?;
                    *field = json!({"normalized": field_kind(field)});
                }
                return Ok(Some(value));
            }
            Step::Quiet { socket, timeout_ms } => {
                if receive(self.socket(socket)?, *timeout_ms)?.is_some() {
                    return Err("unexpected WebSocket frame".into());
                }
            }
            Step::ReadClose { socket, code, timeout_ms } => {
                let Some(Message::Close(Some(close))) = receive(self.socket(socket)?, *timeout_ms)? else {
                    return Err("expected a WebSocket close frame".into());
                };
                if u16::from(close.code) != *code {
                    return Err("unexpected WebSocket close status".into());
                }
                self.sockets.remove(socket);
            }
            Step::Disconnect { socket } => {
                if let Some(mut channel) = self.sockets.remove(socket) {
                    channel.close(None)?;
                }
            }
            Step::Http { method, path, headers, body, status } => {
                let mut builder = Request::builder().method(method.as_str()).uri(format!("{}{path}", self.http_origin));
                let destination = builder.headers_mut().ok_or("invalid HTTP request")?;
                destination.extend(validate_headers(headers)?);
                let bytes = if let Some(body) = body {
                    destination.entry("content-type").or_insert(HeaderValue::from_static("application/json"));
                    serde_json::to_vec(body)?
                } else {
                    Vec::new()
                };
                let response = self.agent.run(builder.body(bytes)?)?;
                if response.status().as_u16() != *status {
                    return Err("unexpected HTTP fixture mutation status".into());
                }
            }
        }
        Ok(None)
    }

    fn socket(&mut self, socket: &str) -> Result<&mut Socket> {
        self.sockets.get_mut(socket).ok_or_else(|| "socket is not open".into())
    }
}

fn receive(socket: &mut Socket, timeout_ms: u64) -> Result<Option<Message>> {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(None);
        }
        socket.get_mut().set_read_timeout(Some(remaining))?;
        match socket.read() {
            Ok(Message::Ping(_) | Message::Pong(_)) => socket.flush()?,
            Ok(message) => return Ok(Some(message)),
            Err(tungstenite::Error::Io(error))
                if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error.into()),
        }
    }
}

fn field_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

pub fn run(args: &[String], mut output: impl Write) -> Result<()> {
    let [reference, candidate, path] = args else {
        return Err("usage: fullboard-migration parity-realtime <http://loopback-a:port> <http://loopback-b:port> <manifest.json>".into());
    };
    let mut reference = Endpoint::new(reference)?;
    let mut candidate = Endpoint::new(candidate)?;
    if reference.address == candidate.address {
        return Err("the comparison requires separate reference and candidate endpoints".into());
    }
    let manifest: Manifest = serde_json::from_reader(BufReader::new(File::open(path)?))?;
    if manifest.reference != REFERENCE || manifest.scenarios.is_empty() {
        return Err("realtime manifest requires the frozen Git reference and scenarios".into());
    }
    let mut ids = BTreeSet::new();
    for scenario in &manifest.scenarios {
        if !ids.insert(&scenario.id) {
            return Err("realtime manifest repeats a scenario ID".into());
        }
        scenario.validate()?;
    }
    let mut passed = true;
    for scenario in manifest.scenarios {
        let mut failures = Vec::new();
        for (index, step) in scenario.steps.iter().enumerate() {
            match (reference.execute(step), candidate.execute(step)) {
                (Ok(left), Ok(right)) if left == right => continue,
                (Ok(_), Ok(_)) => failures.push("normalized reference and candidate frames differ"),
                (Err(_), Ok(_)) => failures.push("reference step failed"),
                (Ok(_), Err(_)) => failures.push("candidate step failed"),
                (Err(_), Err(_)) => failures.push("both steps failed"),
            }
            crate::write_record(
                &mut output,
                &json!({"id":scenario.id,"contract_id":scenario.contract_id,
                "state":"failed","step":index+1,"differences":failures}),
            )?;
            passed = false;
            break;
        }
        if failures.is_empty() {
            crate::write_record(
                &mut output,
                &json!({"id":scenario.id,"contract_id":scenario.contract_id,"state":"passed"}),
            )?;
        }
        reference.sockets.clear();
        candidate.sockets.clear();
    }
    output.flush()?;
    if !passed {
        return Err("realtime parity scenarios diverged".into());
    }
    Ok(())
}

/// Runs a manifest against one endpoint only. Used by proofs for behaviour the
/// frozen reference does not share (a stricter refusal) or does not implement
/// (standard-key admin mode), where comparing both sides would hide the result.
pub fn run_proof(args: &[String], mut output: impl Write) -> Result<()> {
    let [candidate, path] = args else {
        return Err("usage: fullboard-migration realtime-proof <http://loopback:port> <manifest.json>".into());
    };
    let mut candidate = Endpoint::new(candidate)?;
    let manifest: Manifest = serde_json::from_reader(BufReader::new(File::open(path)?))?;
    if manifest.reference != REFERENCE || manifest.scenarios.is_empty() {
        return Err("realtime proof manifest requires the frozen Git reference and scenarios".into());
    }
    let mut ids = BTreeSet::new();
    for scenario in &manifest.scenarios {
        if !ids.insert(&scenario.id) {
            return Err("realtime proof manifest repeats a scenario ID".into());
        }
        scenario.validate()?;
    }
    let mut passed = true;
    for scenario in manifest.scenarios {
        let mut failure = None;
        for (index, step) in scenario.steps.iter().enumerate() {
            if let Err(error) = candidate.execute(step) {
                failure = Some((index + 1, error.to_string()));
                break;
            }
        }
        match failure {
            None => crate::write_record(
                &mut output,
                &json!({"id":scenario.id,"contract_id":scenario.contract_id,"state":"passed"}),
            )?,
            Some((step, error)) => {
                crate::write_record(
                    &mut output,
                    &json!({"id":scenario.id,"contract_id":scenario.contract_id,
                    "state":"failed","step":step,"differences":[error]}),
                )?;
                passed = false;
            }
        }
        candidate.sockets.clear();
    }
    output.flush()?;
    if !passed {
        return Err("realtime proof scenarios diverged".into());
    }
    Ok(())
}
