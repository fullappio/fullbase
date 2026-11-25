use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{BufReader, ErrorKind, Write},
    net::{IpAddr, SocketAddr, TcpStream},
    time::{Duration, Instant},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use http::{HeaderMap, HeaderName, HeaderValue, Request, Uri};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tungstenite::{
    Message, WebSocket,
    client::{IntoClientRequest, client_with_config},
    protocol::WebSocketConfig,
};
use ureq::Agent;

use crate::{REFERENCE, Result, parity_http::loopback_origin, presences};

#[path = "mqtt/mod.rs"]
mod mqtt;

type Socket = WebSocket<TcpStream>;
type Fields = BTreeMap<String, Value>;

/// A connection-limit scenario holds one socket per allowed connection before
/// opening the refused one: 32 per user plus the refusal, replacement and
/// probes. The map only holds client handles; the worker owns the real limit.
const MAX_SCENARIO_SOCKETS: usize = 64;
const MAX_COLLECTED_FRAMES: usize = 64;
const MAX_DIFFERENCES: usize = 16;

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
        // Full-surface A/B coverage: user/team/file/record/presence events, console
        // families, revocations and the MQTT wire contract.
        include_str!("../scenarios/realtime-parity.json"),
        include_str!("../scenarios/realtime-mqtt-parity.json"),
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
    /// Declares a divergence the A/B run is expected to reproduce. The scenario is
    /// recorded as `known-divergence` instead of failing, and fails as
    /// `unexpected-match` once reference and candidate agree, so the declaration is
    /// removed rather than silently outliving the gap.
    #[serde(default)]
    expected_divergence: Option<String>,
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
    /// Reads up to `count` frames and compares the whole normalized sequence, so
    /// channel, payload and ordering differences surface in one record.
    Collect {
        socket: String,
        count: usize,
        #[serde(default)]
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
        multipart: Option<Multipart>,
        status: u16,
    },
    /// Upserts the authenticated socket's presence and returns the response payload
    /// through the shared presence contract projection.
    Presence {
        socket: String,
        presence_id: String,
        status: String,
        permissions: Option<Vec<String>>,
        metadata: Option<Value>,
        #[serde(default)]
        fields: Fields,
        #[serde(default)]
        normalize: Vec<String>,
        #[serde(default = "receive_timeout")]
        timeout_ms: u64,
    },
    /// Reads a presence through the REST API as the fixture sees it.
    PresenceState {
        project: String,
        presence_id: String,
        key: Option<String>,
        #[serde(default)]
        headers: BTreeMap<String, String>,
        status: u16,
        #[serde(default)]
        fields: Fields,
        #[serde(default)]
        normalize: Vec<String>,
    },
    /// Deletes a presence through the REST API and returns the status both sides
    /// agreed on, leaving the delete event for a following collect.
    PresenceLeave {
        project: String,
        presence_id: String,
        key: Option<String>,
        #[serde(default)]
        headers: BTreeMap<String, String>,
        status: u16,
    },
    MqttOpen {
        socket: String,
        project: String,
        client_id: String,
        #[serde(default = "default_true")]
        clean: bool,
        #[serde(default = "default_keep_alive")]
        keep_alive: u16,
        #[serde(default = "default_version")]
        version: u8,
        credential: Option<String>,
        method: Option<String>,
        path: Option<String>,
    },
    MqttSubscribe {
        socket: String,
        packet_id: u16,
        filters: Vec<MqttFilter>,
    },
    MqttUnsubscribe {
        socket: String,
        packet_id: u16,
        filters: Vec<String>,
    },
    MqttRead {
        socket: String,
        packet: MqttKind,
        #[serde(default)]
        fields: Fields,
        #[serde(default)]
        normalize: Vec<String>,
        #[serde(default = "receive_timeout")]
        timeout_ms: u64,
    },
    MqttCollect {
        socket: String,
        count: usize,
        #[serde(default)]
        fields: Fields,
        #[serde(default)]
        normalize: Vec<String>,
        #[serde(default = "receive_timeout")]
        timeout_ms: u64,
    },
    MqttPublish {
        socket: String,
        topic: String,
        qos: u8,
        packet_id: Option<u16>,
        payload: Value,
        #[serde(default)]
        retain: bool,
    },
    MqttPuback {
        socket: String,
        packet_id: u16,
        #[serde(default)]
        reason: u8,
    },
    MqttPing {
        socket: String,
        #[serde(default = "receive_timeout")]
        timeout_ms: u64,
    },
    MqttQuiet {
        socket: String,
        timeout_ms: u64,
    },
    MqttClose {
        socket: String,
    },
    MqttReadClose {
        socket: String,
        disconnect_reason: Option<u8>,
        #[serde(default = "receive_timeout")]
        timeout_ms: u64,
    },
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
    const BOUNDARY: &'static str = "fullboard-realtime-parity-multipart";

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
struct MqttFilter {
    filter: String,
    qos: u8,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum MqttKind {
    Connack,
    Suback,
    Publish,
    Puback,
    Unsuback,
    Pingresp,
    Disconnect,
    Auth,
    Close,
}

impl MqttKind {
    fn name(self) -> &'static str {
        match self {
            Self::Connack => "connack",
            Self::Suback => "suback",
            Self::Publish => "publish",
            Self::Puback => "puback",
            Self::Unsuback => "unsuback",
            Self::Pingresp => "pingresp",
            Self::Disconnect => "disconnect",
            Self::Auth => "auth",
            Self::Close => "close",
        }
    }
}

fn receive_timeout() -> u64 {
    10_000
}

fn default_true() -> bool {
    true
}

fn default_keep_alive() -> u16 {
    60
}

fn default_version() -> u8 {
    5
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

fn pointers_are_valid<'a>(pointers: impl Iterator<Item = &'a String>) -> bool {
    pointers.into_iter().all(|pointer| pointer.starts_with('/'))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Transport {
    WebSocket,
    Mqtt,
}

impl Scenario {
    fn validate(&self) -> Result<()> {
        let mut sockets = BTreeMap::<String, Transport>::new();
        if self.id.is_empty() || self.contract_id.is_empty() || self.steps.is_empty() {
            return Err("every realtime scenario requires an ID, a contract and steps".into());
        }
        if self.expected_divergence.as_ref().is_some_and(|reason| reason.trim().is_empty()) {
            return Err("a declared divergence requires a reason".into());
        }
        for step in &self.steps {
            match step {
                Step::Open { socket, path, headers } => {
                    if socket.is_empty()
                        || sockets.len() >= MAX_SCENARIO_SOCKETS
                        || sockets.insert(socket.clone(), Transport::WebSocket).is_some()
                    {
                        return Err("scenario exceeds the socket limit or reuses an open socket name".into());
                    }
                    validate_path(path)?;
                    validate_headers(headers)?;
                }
                Step::Disconnect { socket } | Step::ReadClose { socket, .. } => {
                    if sockets.remove(socket) != Some(Transport::WebSocket) {
                        return Err("scenario tried to close an unopened WebSocket".into());
                    }
                }
                Step::MqttOpen { socket, project, client_id, keep_alive, version, credential, method, path, .. } => {
                    if socket.is_empty()
                        || project.is_empty()
                        || client_id.is_empty()
                        || client_id.len() > 128
                        || *keep_alive > 1200
                        || !matches!(version, 4 | 5)
                        || sockets.len() >= MAX_SCENARIO_SOCKETS
                        || sockets.insert(socket.clone(), Transport::Mqtt).is_some()
                    {
                        return Err("MQTT open requires unique sockets and a valid project, client and version".into());
                    }
                    if *version == 5 {
                        credential.as_ref().filter(|value| !value.is_empty()).ok_or("MQTT 5 requires a credential")?;
                        if method.as_deref().is_some_and(|method| {
                            !matches!(method, "appwrite-session" | "appwrite-jwt")
                        }) {
                            return Err("MQTT authentication method is not supported".into());
                        }
                    }
                    if let Some(path) = path {
                        validate_path(path)?;
                    }
                }
                Step::MqttClose { socket } | Step::MqttReadClose { socket, .. } => {
                    if sockets.remove(socket) != Some(Transport::Mqtt) {
                        return Err("scenario tried to close an unopened MQTT connection".into());
                    }
                }
                Step::Read { socket, fields, normalize, .. } => {
                    if sockets.get(socket) != Some(&Transport::WebSocket)
                        || fields.is_empty()
                        || !pointers_are_valid(fields.keys().chain(normalize))
                    {
                        return Err("read requires an open socket and assertions with JSON pointers".into());
                    }
                }
                Step::Collect { socket, count, fields, normalize, .. } => {
                    if sockets.get(socket) != Some(&Transport::WebSocket)
                        || !(1..=MAX_COLLECTED_FRAMES).contains(count)
                        || !pointers_are_valid(fields.keys().chain(normalize))
                    {
                        return Err("collect requires an open socket, a frame count and JSON pointers".into());
                    }
                }
                Step::Send { socket, .. } | Step::Quiet { socket, .. } => {
                    if sockets.get(socket) != Some(&Transport::WebSocket) {
                        return Err("scenario uses an unopened socket".into());
                    }
                }
                Step::Presence {
                    socket,
                    presence_id,
                    status,
                    permissions,
                    metadata,
                    fields,
                    normalize,
                    ..
                } => {
                    if sockets.get(socket) != Some(&Transport::WebSocket)
                        || presence_id.is_empty()
                        || status.is_empty()
                        || status.len() > 2048
                        || !pointers_are_valid(fields.keys().chain(normalize))
                    {
                        return Err("presence requires an authenticated socket and a valid payload".into());
                    }
                    if permissions.as_ref().is_some_and(|values| values.len() > 100) {
                        return Err("presence supports at most 100 permissions".into());
                    }
                    if metadata.as_ref().is_some_and(|value| !value.is_object() && !value.is_null()) {
                        return Err("presence metadata must be an object or null".into());
                    }
                }
                Step::PresenceState { project, presence_id, key, headers, status, fields, normalize } => {
                    validate_presence_route(project, presence_id, key, headers)?;
                    let _ = http::StatusCode::from_u16(*status)?;
                    if !pointers_are_valid(fields.keys().chain(normalize)) {
                        return Err("presence state assertions require JSON pointers".into());
                    }
                }
                Step::PresenceLeave { project, presence_id, key, headers, status } => {
                    validate_presence_route(project, presence_id, key, headers)?;
                    let _ = http::StatusCode::from_u16(*status)?;
                }
                Step::MqttSubscribe { socket, packet_id, filters } => {
                    if sockets.get(socket) != Some(&Transport::Mqtt)
                        || *packet_id == 0
                        || filters.is_empty()
                        || filters.len() > 100
                        || filters.iter().any(|filter| filter.filter.is_empty() || filter.filter.contains('\0') || filter.qos > 2)
                    {
                        return Err("MQTT subscribe requires an open socket and 1..=100 valid filters".into());
                    }
                }
                Step::MqttUnsubscribe { socket, packet_id, filters } => {
                    if sockets.get(socket) != Some(&Transport::Mqtt)
                        || *packet_id == 0
                        || filters.is_empty()
                        || filters.iter().any(|filter| filter.is_empty() || filter.contains('\0'))
                    {
                        return Err("MQTT unsubscribe requires an open socket and at least one filter".into());
                    }
                }
                Step::MqttRead { socket, fields, normalize, .. } => {
                    if sockets.get(socket) != Some(&Transport::Mqtt)
                        || !pointers_are_valid(fields.keys().chain(normalize))
                    {
                        return Err("MQTT read requires an open connection and JSON pointers".into());
                    }
                }
                Step::MqttCollect { socket, count, fields, normalize, .. } => {
                    if sockets.get(socket) != Some(&Transport::Mqtt)
                        || !(1..=MAX_COLLECTED_FRAMES).contains(count)
                        || !pointers_are_valid(fields.keys().chain(normalize))
                    {
                        return Err("MQTT collect requires an open connection, a count and JSON pointers".into());
                    }
                }
                Step::MqttPublish { socket, topic, qos, packet_id, .. } => {
                    if sockets.get(socket) != Some(&Transport::Mqtt)
                        || topic.is_empty()
                        || topic.contains('\0')
                        || *qos > 2
                        || (*qos == 0 && packet_id.is_some())
                        || (*qos > 0 && packet_id.is_none_or(|id| id == 0))
                    {
                        return Err("MQTT publish requires a topic, qos <= 2 and a packet ID for qos > 0".into());
                    }
                }
                Step::MqttPuback { socket, packet_id, reason } => {
                    if sockets.get(socket) != Some(&Transport::Mqtt)
                        || *packet_id == 0
                        || !matches!(reason, 0 | 0x10 | 0x80 | 0x83 | 0x87 | 0x90 | 0x91 | 0x97 | 0x99)
                    {
                        return Err("MQTT PUBACK requires an open socket, a packet ID and a valid reason".into());
                    }
                }
                Step::MqttPing { socket, .. } | Step::MqttQuiet { socket, .. } => {
                    if sockets.get(socket) != Some(&Transport::Mqtt) {
                        return Err("scenario uses an unopened MQTT connection".into());
                    }
                }
                Step::Http { method, path, headers, body, multipart, status } => {
                    let _: http::Method = method.parse()?;
                    let _ = http::StatusCode::from_u16(*status)?;
                    validate_path(path)?;
                    validate_headers(headers)?;
                    if body.is_some() && multipart.is_some() {
                        return Err("HTTP fixture cannot send a JSON and a multipart body".into());
                    }
                    if let Some(form) = multipart {
                        if headers.keys().any(|name| name.eq_ignore_ascii_case("content-type")) {
                            return Err("multipart Content-Type is generated from the fixture".into());
                        }
                        form.encode()?;
                    }
                }
            }
            if let Step::Read { timeout_ms, .. }
            | Step::Collect { timeout_ms, .. }
            | Step::Presence { timeout_ms, .. }
            | Step::ReadClose { timeout_ms, .. }
            | Step::Quiet { timeout_ms, .. }
            | Step::MqttRead { timeout_ms, .. }
            | Step::MqttCollect { timeout_ms, .. }
            | Step::MqttPing { timeout_ms, .. }
            | Step::MqttQuiet { timeout_ms, .. }
            | Step::MqttReadClose { timeout_ms, .. } = step
                && !(1..=60_000).contains(timeout_ms)
            {
                return Err("scenario timeout must be between 1 and 60000 milliseconds".into());
            }
        }
        Ok(())
    }
}

fn validate_presence_route(
    project: &str,
    presence_id: &str,
    key: &Option<String>,
    headers: &BTreeMap<String, String>,
) -> Result<()> {
    if project.is_empty() || presence_id.is_empty() || presence_id.contains('/') {
        return Err("presence route requires a project and a single presence ID".into());
    }
    let parsed = validate_headers(headers)?;
    if key.is_some() && parsed.contains_key("x-appwrite-key") {
        return Err("presence route repeats the project key".into());
    }
    Ok(())
}

struct MqttEndpoint {
    url: String,
}

struct Endpoint {
    http_origin: String,
    ws_origin: String,
    address: SocketAddr,
    mqtt: Option<MqttEndpoint>,
    agent: Agent,
    sockets: BTreeMap<String, Socket>,
    mqtt_sockets: BTreeMap<String, mqtt::Client>,
}

impl Endpoint {
    fn new(origin: &str, mqtt_url: Option<&str>) -> Result<Self> {
        let http_origin = loopback_origin(origin)?;
        let uri: Uri = http_origin.parse()?;
        let authority = uri.authority().ok_or("missing loopback authority")?;
        let address = SocketAddr::new(
            authority.host().trim_matches(['[', ']']).parse::<IpAddr>()?,
            authority.port_u16().ok_or("missing loopback port")?,
        );
        let ws_origin = format!("ws://{authority}");
        if let Some(url) = mqtt_url {
            mqtt::target(url)?;
        }
        let agent = Agent::new_with_config(
            Agent::config_builder()
                .proxy(None)
                .max_redirects(0)
                .max_redirects_will_error(false)
                .http_status_as_error(false)
                .timeout_global(Some(Duration::from_secs(15)))
                .build(),
        );
        Ok(Self {
            http_origin,
            ws_origin,
            address,
            mqtt: mqtt_url.map(|url| MqttEndpoint { url: url.to_owned() }),
            agent,
            sockets: BTreeMap::new(),
            mqtt_sockets: BTreeMap::new(),
        })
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
            Step::Collect { socket, count, fields, normalize, timeout_ms } => {
                let channel = self.socket(socket)?;
                let deadline = Instant::now() + Duration::from_millis(*timeout_ms);
                let mut frames = Vec::with_capacity(*count);
                while frames.len() < *count {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(format!("collected only {} of {count} frames", frames.len()).into());
                    }
                    let Some(Message::Text(text)) = receive(channel, remaining.as_millis() as u64)? else {
                        return Err(format!("collected only {} of {count} frames", frames.len()).into());
                    };
                    frames.push(serde_json::from_str::<Value>(&text)?);
                }
                let mut value = Value::Array(frames);
                for (pointer, expected) in fields {
                    if value.pointer(pointer) != Some(expected) {
                        return Err(format!(
                            "WebSocket sequence assertion failed at {pointer}: expected {expected}, received {}",
                            value.pointer(pointer).map_or_else(|| "nothing".to_owned(), ToString::to_string)
                        )
                        .into());
                    }
                }
                for pointer in normalize {
                    let field = value.pointer_mut(pointer).ok_or("required sequence field to normalize is missing")?;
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
                    return Err(format!("unexpected WebSocket close status {}", u16::from(close.code)).into());
                }
                self.sockets.remove(socket);
            }
            Step::Disconnect { socket } => {
                if let Some(mut channel) = self.sockets.remove(socket) {
                    channel.close(None)?;
                    channel.flush()?;
                }
            }
            Step::Presence { socket, presence_id, status, permissions, metadata, fields, normalize, timeout_ms } => {
                let mut data = Map::new();
                data.insert("presenceId".to_owned(), json!(presence_id));
                data.insert("status".to_owned(), json!(status));
                if let Some(permissions) = permissions {
                    data.insert("permissions".to_owned(), json!(permissions));
                }
                if let Some(metadata) = metadata {
                    data.insert("metadata".to_owned(), metadata.clone());
                }
                let frame = json!({"type":"presence","data":Value::Object(data)});
                self.socket(socket)?.send(Message::Text(serde_json::to_string(&frame)?))?;
                let channel = self.socket(socket)?;
                let Some(Message::Text(text)) = receive(channel, *timeout_ms)? else {
                    return Err("expected a presence response frame".into());
                };
                let mut value: Value = serde_json::from_str(&text)?;
                if value.pointer("/type") != Some(&json!("response")) || value.pointer("/data/to") != Some(&json!("presence"))
                {
                    return Err(format!("expected a presence response, received {}", short(&value)).into());
                }
                let presence = value.pointer_mut("/data/presence").ok_or("presence response has no payload")?;
                *presence = presences::contract_view(presence)?;
                apply_assertions(&mut value, fields, normalize)?;
                return Ok(Some(value));
            }
            Step::PresenceState { project, presence_id, key, headers, status, fields, normalize } => {
                let mut request = Request::builder()
                    .method("GET")
                    .uri(format!("{}/v1/presences/{presence_id}", self.http_origin));
                let destination = request.headers_mut().ok_or("invalid presence request")?;
                destination.insert("x-appwrite-project", HeaderValue::from_str(project)?);
                if let Some(key) = key {
                    destination.insert("x-appwrite-key", HeaderValue::from_str(key)?);
                }
                destination.extend(validate_headers(headers)?);
                let response = self.agent.run(request.body(Vec::new())?)?;
                if response.status().as_u16() != *status {
                    return Err(format!("presence GET returned HTTP {}", response.status().as_u16()).into());
                }
                let bytes = response.into_body().read_to_vec()?;
                let mut value = presences::contract_view(&serde_json::from_slice(&bytes)?)?;
                apply_assertions(&mut value, fields, normalize)?;
                return Ok(Some(value));
            }
            Step::PresenceLeave { project, presence_id, key, headers, status } => {
                let mut request = Request::builder()
                    .method("DELETE")
                    .uri(format!("{}/v1/presences/{presence_id}", self.http_origin));
                let destination = request.headers_mut().ok_or("invalid presence request")?;
                destination.insert("x-appwrite-project", HeaderValue::from_str(project)?);
                if let Some(key) = key {
                    destination.insert("x-appwrite-key", HeaderValue::from_str(key)?);
                }
                destination.extend(validate_headers(headers)?);
                let response = self.agent.run(request.body(Vec::new())?)?;
                if response.status().as_u16() != *status {
                    return Err(format!("presence DELETE returned HTTP {}", response.status().as_u16()).into());
                }
                return Ok(Some(json!({"status":status})));
            }
            Step::Http { method, path, headers, body, multipart, status } => {
                let mut builder = Request::builder().method(method.as_str()).uri(format!("{}{path}", self.http_origin));
                let destination = builder.headers_mut().ok_or("invalid HTTP request")?;
                destination.extend(validate_headers(headers)?);
                let bytes = if let Some(form) = multipart {
                    destination
                        .insert("content-type", HeaderValue::from_str(&format!(
                            "multipart/form-data; boundary={}",
                            Multipart::BOUNDARY
                        ))?);
                    form.encode()?
                } else if let Some(body) = body {
                    destination.entry("content-type").or_insert(HeaderValue::from_static("application/json"));
                    serde_json::to_vec(body)?
                } else {
                    Vec::new()
                };
                let response = self.agent.run(builder.body(bytes)?)?;
                if response.status().as_u16() != *status {
                    return Err(format!("unexpected HTTP fixture mutation status {}", response.status().as_u16()).into());
                }
            }
            Step::MqttOpen { socket, project, client_id, clean, keep_alive, version, credential, method, path } => {
                let url = self.mqtt_url(path.as_deref())?;
                let frame = mqtt::connect(
                    *version,
                    project,
                    client_id,
                    *clean,
                    *keep_alive,
                    method.as_deref().unwrap_or("appwrite-session"),
                    credential.as_deref().unwrap_or_default(),
                )?;
                let mut client = mqtt::Client::open(&url, *version)?;
                client.send(&frame)?;
                self.mqtt_sockets.insert(socket.clone(), client);
            }
            Step::MqttSubscribe { socket, packet_id, filters } => {
                let version = self.mqtt_version(socket)?;
                let filters =
                    filters.iter().map(|filter| (filter.filter.clone(), filter.qos)).collect::<Vec<_>>();
                let frame = mqtt::subscribe(version, *packet_id, &filters)?;
                self.mqtt_socket(socket)?.send(&frame)?;
            }
            Step::MqttUnsubscribe { socket, packet_id, filters } => {
                let version = self.mqtt_version(socket)?;
                let frame = mqtt::unsubscribe(version, *packet_id, filters)?;
                self.mqtt_socket(socket)?.send(&frame)?;
            }
            Step::MqttRead { socket, packet, fields, normalize, timeout_ms } => {
                let value = self.read_mqtt_packet(socket, *timeout_ms)?;
                let expected = packet.name();
                if value.pointer("/type").and_then(Value::as_str) != Some(expected) {
                    return Err(format!("expected MQTT {expected}, received {}", short(&value)).into());
                }
                let mut value = value;
                apply_assertions(&mut value, fields, normalize)?;
                return Ok(Some(value));
            }
            Step::MqttCollect { socket, count, fields, normalize, timeout_ms } => {
                let deadline = Instant::now() + Duration::from_millis(*timeout_ms);
                let mut frames = Vec::with_capacity(*count);
                while frames.len() < *count {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(format!("collected only {} of {count} MQTT packets", frames.len()).into());
                    }
                    let value = self.read_mqtt_packet(socket, remaining.as_millis() as u64)?;
                    let closed = value.pointer("/type").and_then(Value::as_str) == Some("close");
                    frames.push(value);
                    if closed {
                        break;
                    }
                }
                let mut value = Value::Array(frames);
                apply_assertions(&mut value, fields, normalize)?;
                return Ok(Some(value));
            }
            Step::MqttPublish { socket, topic, qos, packet_id, payload, retain } => {
                let version = self.mqtt_version(socket)?;
                let bytes = serde_json::to_vec(payload)?;
                let frame = mqtt::publish(version, topic, *qos, *packet_id, &bytes, *retain)?;
                self.mqtt_socket(socket)?.send(&frame)?;
            }
            Step::MqttPuback { socket, packet_id, reason } => {
                let version = self.mqtt_version(socket)?;
                self.mqtt_socket(socket)?.send(&mqtt::puback(version, *packet_id, *reason))?;
            }
            Step::MqttPing { socket, timeout_ms } => {
                self.mqtt_socket(socket)?.send(&mqtt::pingreq())?;
                let deadline = Instant::now() + Duration::from_millis(*timeout_ms);
                let mut frames = Vec::new();
                loop {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err("MQTT PINGRESP was not received".into());
                    }
                    let value = self.read_mqtt_packet(socket, remaining.as_millis() as u64)?;
                    let kind = value.pointer("/type").and_then(Value::as_str).unwrap_or_default();
                    if kind == "close" {
                        return Err("MQTT connection closed before PINGRESP".into());
                    }
                    frames.push(value);
                    if kind == "pingresp" {
                        return Ok(Some(Value::Array(frames)));
                    }
                }
            }
            Step::MqttQuiet { socket, timeout_ms } => {
                if self.mqtt_socket(socket)?.packet(*timeout_ms)?.is_some() {
                    return Err("unexpected MQTT packet".into());
                }
            }
            Step::MqttClose { socket } => {
                if let Some(mut client) = self.mqtt_sockets.remove(socket) {
                    client.close();
                }
            }
            Step::MqttReadClose { socket, disconnect_reason, timeout_ms } => {
                let deadline = Instant::now() + Duration::from_millis(*timeout_ms);
                let mut reason = None;
                loop {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err("MQTT connection did not close within the timeout".into());
                    }
                    let value = self.read_mqtt_packet(socket, remaining.as_millis() as u64)?;
                    match value.pointer("/type").and_then(Value::as_str) {
                        Some("close") => break,
                        Some("disconnect") => {
                            reason = value.pointer("/reason").and_then(Value::as_u64);
                        }
                        _ => {}
                    }
                }
                self.mqtt_sockets.remove(socket);
                if let Some(expected) = disconnect_reason
                    && reason != Some(u64::from(*expected))
                {
                    return Err(format!("unexpected MQTT disconnect reason {reason:?}").into());
                }
                return Ok(Some(json!({"closed":true,"disconnect_reason":reason})));
            }
        }
        Ok(None)
    }

    fn mqtt_url(&self, path: Option<&str>) -> Result<String> {
        let Some(endpoint) = &self.mqtt else {
            return Err("this endpoint has no MQTT URL; pass it after the manifest path".into());
        };
        match path {
            None => Ok(endpoint.url.clone()),
            Some(path) => {
                let uri: Uri = endpoint.url.parse()?;
                let authority = uri.authority().ok_or("missing MQTT authority")?;
                Ok(format!("ws://{authority}{path}"))
            }
        }
    }

    fn mqtt_version(&self, socket: &str) -> Result<u8> {
        self.mqtt_sockets.get(socket).map(mqtt::Client::version).ok_or_else(|| "MQTT connection is not open".into())
    }

    fn socket(&mut self, socket: &str) -> Result<&mut Socket> {
        self.sockets.get_mut(socket).ok_or_else(|| "socket is not open".into())
    }

    fn mqtt_socket(&mut self, socket: &str) -> Result<&mut mqtt::Client> {
        self.mqtt_sockets.get_mut(socket).ok_or_else(|| "MQTT connection is not open".into())
    }

    fn read_mqtt_packet(&mut self, socket: &str, timeout_ms: u64) -> Result<Value> {
        self.mqtt_socket(socket)?
            .packet(timeout_ms)?
            .ok_or_else(|| "timed out waiting for an MQTT packet".into())
    }

    /// Closes every remaining transport in map order. `close` is best effort: a peer
    /// that already closed returns an error that must not mask the scenario result.
    fn teardown(&mut self) {
        for (_, mut channel) in std::mem::take(&mut self.sockets) {
            let _ = channel.close(None);
            let _ = channel.flush();
        }
        for (_, mut client) in std::mem::take(&mut self.mqtt_sockets) {
            client.close();
        }
    }
}

fn apply_assertions(value: &mut Value, fields: &Fields, normalize: &[String]) -> Result<()> {
    for (pointer, expected) in fields {
        if value.pointer(pointer) != Some(expected) {
            return Err(format!(
                "assertion failed at {pointer}: expected {expected}, received {}",
                value.pointer(pointer).map_or_else(|| "nothing".to_owned(), ToString::to_string)
            )
            .into());
        }
    }
    for pointer in normalize {
        let field = value.pointer_mut(pointer).ok_or("required field to normalize is missing")?;
        *field = json!({"normalized": field_kind(field)});
    }
    Ok(())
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

fn short(value: &Value) -> String {
    let text = value.to_string();
    if text.chars().count() <= 160 {
        return text;
    }
    let mut shortened = text.chars().take(160).collect::<String>();
    shortened.push('…');
    shortened
}

fn escape_pointer(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

/// Records the first structural differences between two normalized frames. The
/// pointer (for arrays, the index) shows whether a divergence is an extra event, a
/// channel mismatch, a payload change or reordering.
fn diff_values(left: &Value, right: &Value, path: &str, differences: &mut Vec<String>) {
    if differences.len() >= MAX_DIFFERENCES {
        return;
    }
    match (left, right) {
        (Value::Object(left), Value::Object(right)) => {
            let keys = left.keys().chain(right.keys()).map(String::as_str).collect::<BTreeSet<_>>();
            for key in keys {
                let pointer = format!("{path}/{}", escape_pointer(key));
                match (left.get(key), right.get(key)) {
                    (Some(left), Some(right)) => diff_values(left, right, &pointer, differences),
                    (Some(left), None) => {
                        differences.push(format!("{pointer}: reference only ({})", short(left)));
                    }
                    (None, Some(right)) => {
                        differences.push(format!("{pointer}: candidate only ({})", short(right)));
                    }
                    (None, None) => {}
                }
                if differences.len() >= MAX_DIFFERENCES {
                    return;
                }
            }
        }
        (Value::Array(left), Value::Array(right)) => {
            if left.len() != right.len() {
                differences.push(format!("{path}: {} frames vs {} frames", left.len(), right.len()));
            }
            for (index, (left, right)) in left.iter().zip(right).enumerate() {
                diff_values(left, right, &format!("{path}/{index}"), differences);
                if differences.len() >= MAX_DIFFERENCES {
                    return;
                }
            }
        }
        _ if left != right => differences.push(format!("{path}: {} vs {}", short(left), short(right))),
        _ => {}
    }
}

fn compare_step(left: Result<Option<Value>>, right: Result<Option<Value>>) -> Vec<String> {
    match (left, right) {
        (Ok(None), Ok(None)) => Vec::new(),
        (Ok(Some(left)), Ok(Some(right))) if left == right => Vec::new(),
        (Ok(Some(left)), Ok(Some(right))) => {
            let mut differences = Vec::new();
            diff_values(&left, &right, "", &mut differences);
            if differences.is_empty() {
                differences.push("normalized reference and candidate values differ".to_owned());
            }
            differences
        }
        (Ok(Some(left)), Ok(None)) => vec![format!("candidate returned no value, reference returned {}", short(&left))],
        (Ok(None), Ok(Some(right))) => vec![format!("reference returned no value, candidate returned {}", short(&right))],
        (Err(reference), Ok(_)) => vec![format!("reference step failed: {reference}")],
        (Ok(_), Err(candidate)) => vec![format!("candidate step failed: {candidate}")],
        (Err(reference), Err(candidate)) => {
            vec![format!("both sides failed: reference: {reference}; candidate: {candidate}")]
        }
    }
}

enum Outcome<'a> {
    Passed,
    Failed,
    KnownDivergence(&'a str),
    UnexpectedMatch(&'a str),
}

fn report<'a>(scenario: &'a Scenario, outcome: Outcome<'a>, step: Option<usize>, differences: Vec<String>) -> Value {
    match outcome {
        Outcome::Passed => {
            json!({"id":scenario.id,"contract_id":scenario.contract_id,"state":"passed"})
        }
        Outcome::Failed => {
            json!({"id":scenario.id,"contract_id":scenario.contract_id,"state":"failed",
                "step":step,"differences":differences})
        }
        Outcome::KnownDivergence(reason) => {
            json!({"id":scenario.id,"contract_id":scenario.contract_id,"state":"known-divergence",
                "step":step,"reason":reason,"differences":differences})
        }
        Outcome::UnexpectedMatch(reason) => {
            json!({"id":scenario.id,"contract_id":scenario.contract_id,"state":"unexpected-match",
                "reason":reason,"differences":differences})
        }
    }
}

fn load(path: &str) -> Result<Manifest> {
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
    Ok(manifest)
}

pub fn run(args: &[String], mut output: impl Write) -> Result<()> {
    let (reference, candidate, path, reference_mqtt, candidate_mqtt) = match args {
        [reference, candidate, path] => (reference, candidate, path, None, None),
        [reference, candidate, path, reference_mqtt, candidate_mqtt] => {
            (reference, candidate, path, Some(reference_mqtt.as_str()), Some(candidate_mqtt.as_str()))
        }
        _ => {
            return Err(
                "usage: fullboard-migration parity-realtime <http://loopback-a:port> <http://loopback-b:port> <manifest.json> [<ws://loopback-a:port/path> <ws://loopback-b:port/path>]"
                    .into(),
            );
        }
    };
    let mut reference = Endpoint::new(reference, reference_mqtt)?;
    let mut candidate = Endpoint::new(candidate, candidate_mqtt)?;
    if reference.address == candidate.address
        || reference.mqtt.as_ref().map(|mqtt| &mqtt.url) == candidate.mqtt.as_ref().map(|mqtt| &mqtt.url)
            && reference.mqtt.is_some()
    {
        return Err("the comparison requires separate reference and candidate endpoints".into());
    }
    let manifest = load(path)?;
    let mut passed = true;
    for scenario in manifest.scenarios {
        let mut failure = None;
        for (index, step) in scenario.steps.iter().enumerate() {
            let differences = compare_step(reference.execute(step), candidate.execute(step));
            if !differences.is_empty() {
                failure = Some((index + 1, differences));
                break;
            }
        }
        let declared = scenario.expected_divergence.as_deref();
        let (outcome, step, differences) = match (failure, declared) {
            (None, None) => (Outcome::Passed, None, Vec::new()),
            (None, Some(reason)) => (Outcome::UnexpectedMatch(reason), None, Vec::new()),
            (Some((step, differences)), None) => (Outcome::Failed, Some(step), differences),
            (Some((step, differences)), Some(reason)) => {
                (Outcome::KnownDivergence(reason), Some(step), differences)
            }
        };
        if matches!(outcome, Outcome::Failed | Outcome::UnexpectedMatch(_)) {
            passed = false;
        }
        crate::write_record(&mut output, &report(&scenario, outcome, step, differences))?;
        reference.teardown();
        candidate.teardown();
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
    let (candidate, path, candidate_mqtt) = match args {
        [candidate, path] => (candidate, path, None),
        [candidate, path, candidate_mqtt] => (candidate, path, Some(candidate_mqtt.as_str())),
        _ => {
            return Err(
                "usage: fullboard-migration realtime-proof <http://loopback:port> <manifest.json> [<ws://loopback:port/path>]"
                    .into(),
            );
        }
    };
    let mut candidate = Endpoint::new(candidate, candidate_mqtt)?;
    let manifest = load(path)?;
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
        candidate.teardown();
    }
    output.flush()?;
    if !passed {
        return Err("realtime proof scenarios diverged".into());
    }
    Ok(())
}