use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use http::Request;
use serde_json::Value;

use crate::Result;

/// Default socket timeout for fixture requests and responses. Every fixture
/// connection is bounded by it so a stalled client can never block teardown.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(2);
pub const DEFAULT_MAX_HEAD: usize = 16_384;
pub const DEFAULT_MAX_BODY: usize = 16_384;
/// Upper bound on sockets a fixture server serves at once. Beyond it, new
/// connections are closed without a handler call.
pub const MAX_CONNECTIONS: usize = 64;

/// Deterministic limits for one fixture connection.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub read_timeout: Duration,
    pub write_timeout: Duration,
    pub max_head: usize,
    pub max_body: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            read_timeout: DEFAULT_TIMEOUT,
            write_timeout: DEFAULT_TIMEOUT,
            max_head: DEFAULT_MAX_HEAD,
            max_body: DEFAULT_MAX_BODY,
        }
    }
}

impl Limits {
    pub fn with_timeout(timeout: Duration) -> Self {
        Self { read_timeout: timeout, write_timeout: timeout, ..Self::default() }
    }
}

/// Outcome of reading one fixture request. `TimedOut` is distinct from
/// `Closed` so servers can keep serving after an idle probe.
#[derive(Debug)]
pub enum Incoming {
    Request(Request<Vec<u8>>),
    Closed,
    TimedOut,
}

pub fn read(stream: &mut TcpStream) -> Result<Option<Request<Vec<u8>>>> {
    Ok(match read_with(stream, Limits::default())? {
        Incoming::Request(request) => Some(request),
        Incoming::Closed | Incoming::TimedOut => None,
    })
}

pub fn read_with(stream: &mut TcpStream, limits: Limits) -> Result<Incoming> {
    if limits.max_head == 0
        || limits.max_body == 0
        || limits.read_timeout.is_zero()
        || limits.write_timeout.is_zero()
    {
        return Err("loopback limits must be non-zero".into());
    }
    stream.set_read_timeout(Some(limits.read_timeout))?;
    stream.set_write_timeout(Some(limits.write_timeout))?;
    // Capacity 1 keeps the reader from consuming bytes after the request body:
    // a WebSocket client may pipeline its first frames behind the upgrade.
    let mut input = BufReader::with_capacity(1, stream);
    let mut remaining = limits.max_head;
    let first = match read_line(&mut input, &mut remaining)? {
        Line::Line(line) => line,
        Line::Eof => return Ok(Incoming::Closed),
        Line::Timeout => return Ok(Incoming::TimedOut),
    };
    let mut words = first.split_ascii_whitespace();
    let (Some(method), Some(path), Some("HTTP/1.1" | "HTTP/1.0"), None) =
        (words.next(), words.next(), words.next(), words.next())
    else {
        return Err("invalid loopback fixture request line".into());
    };
    if !path.starts_with('/') || path.starts_with("//") || path.contains('#') {
        return Err("fixture request must use a relative HTTP path".into());
    }
    let mut request = Request::builder().method(method).uri(path);
    let mut size = None;
    loop {
        let header = match read_line(&mut input, &mut remaining)? {
            Line::Line(line) => line,
            Line::Eof => return Err("loopback request ended inside its headers".into()),
            Line::Timeout => return Err("loopback request timed out inside its headers".into()),
        };
        if header.is_empty() {
            break;
        }
        let Some((key, value)) = header.split_once(':') else {
            return Err("invalid loopback fixture header".into());
        };
        let value = value.trim();
        if key.is_empty() {
            return Err("invalid loopback fixture header".into());
        }
        if key.eq_ignore_ascii_case("content-length") {
            if !value.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err("invalid fixture content length".into());
            }
            if size.replace(value.parse::<usize>()?).is_some() {
                return Err("duplicate fixture content length".into());
            }
        }
        if key.eq_ignore_ascii_case("transfer-encoding") {
            return Err("unexpected transfer encoding in fixture request".into());
        }
        request = request.header(key, value);
    }
    let size = size.unwrap_or(0);
    if size > limits.max_body {
        return Err("fixture body exceeds size limit".into());
    }
    let mut body = vec![0; size];
    input.read_exact(&mut body).map_err(|error| match error.kind() {
        io::ErrorKind::UnexpectedEof => io::Error::new(io::ErrorKind::UnexpectedEof, "truncated fixture body"),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => {
            io::Error::new(io::ErrorKind::TimedOut, "timed out reading fixture body")
        }
        _ => error,
    })?;
    Ok(Incoming::Request(request.body(body)?))
}

pub fn json(stream: &mut TcpStream, status: u16, data: &Value) -> Result<()> {
    let bytes = serde_json::to_vec(data)?;
    respond(stream, status, "application/json", &bytes)
}

pub fn respond(stream: &mut TcpStream, status: u16, media: &str, bytes: &[u8]) -> Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status} Fixture\r\nContent-Type: {media}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        bytes.len(),
    )?;
    stream.write_all(bytes)?;
    stream.flush()?;
    Ok(())
}

/// Result of a successful WebSocket upgrade.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Upgrade {
    pub protocol: Option<String>,
    pub accept: String,
}

/// Answer a WebSocket (including MQTT-over-WebSocket) upgrade. `protocols`
/// lists the subprotocols this fixture speaks; the first one also offered by
/// the client is echoed back. The caller keeps the stream and speaks the
/// protocol itself.
pub fn upgrade(stream: &mut TcpStream, request: &Request<Vec<u8>>, protocols: &[&str]) -> Result<Upgrade> {
    if request.method() != http::Method::GET {
        return Err("WebSocket upgrade must use GET".into());
    }
    if !request.body().is_empty() {
        return Err("WebSocket upgrade must not carry a body".into());
    }
    if !header(request, "upgrade").is_some_and(|value| value.eq_ignore_ascii_case("websocket")) {
        return Err("missing WebSocket upgrade header".into());
    }
    if !header(request, "connection")
        .is_some_and(|value| value.split(',').any(|part| part.trim().eq_ignore_ascii_case("upgrade")))
    {
        return Err("missing Connection: Upgrade header".into());
    }
    if header(request, "sec-websocket-version") != Some("13") {
        return Err("unsupported WebSocket version".into());
    }
    let key = header(request, "sec-websocket-key").ok_or("missing WebSocket key")?;
    let decoded = STANDARD.decode(key.as_bytes()).map_err(|_| "invalid WebSocket key")?;
    if decoded.len() != 16 {
        return Err("invalid WebSocket key".into());
    }
    let offered: Vec<&str> = header(request, "sec-websocket-protocol")
        .map(|value| value.split(',').map(str::trim).filter(|part| !part.is_empty()).collect())
        .unwrap_or_default();
    let protocol = offered
        .iter()
        .copied()
        .find(|offered| protocols.iter().any(|allowed| allowed.eq_ignore_ascii_case(offered)))
        .map(str::to_owned);
    if protocol.is_none() && !offered.is_empty() && !protocols.is_empty() {
        return Err("no supported WebSocket subprotocol".into());
    }
    let accept = tungstenite::handshake::derive_accept_key(key.as_bytes());
    write!(
        stream,
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n"
    )?;
    if let Some(protocol) = &protocol {
        write!(stream, "Sec-WebSocket-Protocol: {protocol}\r\n")?;
    }
    write!(stream, "\r\n")?;
    stream.flush()?;
    Ok(Upgrade { protocol, accept })
}

fn header<'a>(request: &'a Request<Vec<u8>>, name: &str) -> Option<&'a str> {
    request.headers().get(name).and_then(|value| value.to_str().ok())
}

/// A concurrent loopback fixture server: one thread per connection, bounded
/// by [`MAX_CONNECTIONS`], with every connection on deterministic socket
/// timeouts. Each connection carries one request; handlers reply and the
/// socket closes.
pub struct Server {
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    active: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    failure: Arc<Mutex<Option<String>>>,
    connections: Arc<Mutex<Vec<JoinHandle<()>>>>,
    accept: Option<JoinHandle<()>>,
}

type Handler = dyn Fn(Request<Vec<u8>>, &mut TcpStream) -> Result<()> + Send + Sync;

impl Server {
    pub fn start<F>(handler: F) -> Result<Self>
    where
        F: Fn(Request<Vec<u8>>, &mut TcpStream) -> Result<()> + Send + Sync + 'static,
    {
        Self::start_at(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)), handler)
    }

    pub fn start_at<F>(address: SocketAddr, handler: F) -> Result<Self>
    where
        F: Fn(Request<Vec<u8>>, &mut TcpStream) -> Result<()> + Send + Sync + 'static,
    {
        Self::start_with(address, Limits::default(), handler)
    }

    pub fn start_with<F>(address: SocketAddr, limits: Limits, handler: F) -> Result<Self>
    where
        F: Fn(Request<Vec<u8>>, &mut TcpStream) -> Result<()> + Send + Sync + 'static,
    {
        if limits.read_timeout.is_zero() || limits.write_timeout.is_zero() {
            return Err("loopback limits must be non-zero".into());
        }
        let listener = TcpListener::bind(address)?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let handler: Arc<Handler> = Arc::new(handler);
        let stop = Arc::new(AtomicBool::new(false));
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let failure = Arc::new(Mutex::new(None));
        let connections = Arc::new(Mutex::new(Vec::new()));
        let accept = {
            let stop = Arc::clone(&stop);
            let handler = Arc::clone(&handler);
            let active = Arc::clone(&active);
            let peak = Arc::clone(&peak);
            let failure = Arc::clone(&failure);
            let connections = Arc::clone(&connections);
            thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let count = active.fetch_add(1, Ordering::SeqCst) + 1;
                            if count > MAX_CONNECTIONS {
                                active.fetch_sub(1, Ordering::SeqCst);
                                drop(stream);
                                continue;
                            }
                            peak.fetch_max(count, Ordering::SeqCst);
                            let handler = Arc::clone(&handler);
                            let failure = Arc::clone(&failure);
                            let active = Arc::clone(&active);
                            lock(&connections).push(thread::spawn(move || {
                                let _active = Active(active);
                                let mut stream = stream;
                                match read_with(&mut stream, limits) {
                                    Ok(Incoming::Request(request)) => {
                                        if let Err(error) = handler(request, &mut stream) {
                                            record(&failure, format!("loopback fixture handler failed: {error}"));
                                        }
                                    }
                                    // Malformed or idle clients are closed without a handler call.
                                    Ok(Incoming::Closed | Incoming::TimedOut) | Err(_) => {}
                                }
                                let _ = stream.shutdown(Shutdown::Both);
                            }));
                        }
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => {
                            record(&failure, format!("loopback fixture accept failed: {error}"));
                            break;
                        }
                    }
                    let finished = {
                        let mut handles = lock(&connections);
                        let mut finished = Vec::new();
                        let mut index = 0;
                        while index < handles.len() {
                            if handles[index].is_finished() {
                                finished.push(handles.swap_remove(index));
                            } else {
                                index += 1;
                            }
                        }
                        finished
                    };
                    for handle in finished {
                        if handle.join().is_err() {
                            record(&failure, "loopback fixture connection panicked".to_owned());
                        }
                    }
                }
            })
        };
        Ok(Self { address, stop, active, peak, failure, connections, accept: Some(accept) })
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.address)
    }

    pub fn url(&self, path: &str) -> String {
        let path = if path.starts_with('/') { path.to_owned() } else { format!("/{path}") };
        format!("{}{path}", self.base_url())
    }

    pub fn peak_connections(&self) -> usize {
        self.peak.load(Ordering::SeqCst)
    }

    pub fn failure(&self) -> Option<String> {
        lock(&self.failure).clone()
    }

    pub fn shutdown(mut self) -> Result<()> {
        self.stop()
    }

    fn stop(&mut self) -> Result<()> {
        if self.accept.is_none() {
            return Ok(());
        }
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect_timeout(&self.address, Duration::from_millis(200));
        if let Some(accept) = self.accept.take() {
            accept.join().map_err(|_| "loopback fixture accept thread panicked")?;
        }
        let handles = std::mem::take(&mut *lock(&self.connections));
        for handle in handles {
            handle.join().map_err(|_| "loopback fixture connection panicked")?;
        }
        let _ = self.active.load(Ordering::SeqCst);
        if let Some(error) = self.failure() {
            return Err(error.into());
        }
        Ok(())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

struct Active(Arc<AtomicUsize>);

impl Drop for Active {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn serve(stream: &mut TcpStream, limits: Limits, handler: &Handler) -> Result<()> {
    match read_with(stream, limits)? {
        Incoming::Request(request) => handler(request, stream),
        Incoming::Closed | Incoming::TimedOut => Ok(()),
    }
}

enum Line {
    Line(String),
    Eof,
    Timeout,
}

fn read_line(input: &mut impl BufRead, remaining: &mut usize) -> Result<Line> {
    let mut line = Vec::new();
    loop {
        if *remaining == 0 {
            return Err("loopback request headers exceed the size limit".into());
        }
        let mut byte = [0u8; 1];
        match input.read(&mut byte) {
            Ok(0) if line.is_empty() => return Ok(Line::Eof),
            Ok(0) => return Err("loopback request ended inside its headers".into()),
            Ok(_) => {}
            Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                if line.is_empty() {
                    return Ok(Line::Timeout);
                }
                return Err("loopback request timed out inside its headers".into());
            }
            Err(error) => return Err(error.into()),
        }
        *remaining -= 1;
        if byte[0] == b'\n' {
            if !line.ends_with(b"\r") {
                return Err("loopback request lines must end with CRLF".into());
            }
            line.pop();
            return Ok(Line::Line(String::from_utf8(line).map_err(|_| "loopback request headers must be UTF-8")?));
        }
        line.push(byte[0]);
    }
}

fn record(failure: &Mutex<Option<String>>, message: String) {
    let mut failure = lock(failure);
    if failure.is_none() {
        *failure = Some(message);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use std::{
        io::Read,
        sync::{
            Arc, Barrier,
            atomic::{AtomicUsize, Ordering},
        },
        time::Instant,
    };

    use serde_json::json;

    use super::*;

    fn agent() -> ureq::Agent {
        ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .proxy(None)
                .http_status_as_error(false)
                .timeout_global(Some(Duration::from_secs(10)))
                .build(),
        )
    }

    fn get(url: &str) -> Result<(u16, Value)> {
        let mut response = agent().get(url).call()?;
        let status = response.status().as_u16();
        let bytes = response.body_mut().read_to_vec()?;
        Ok((status, if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes)? }))
    }

    fn post(url: &str, body: &Value) -> Result<u16> {
        let response = agent().post(url).header("content-type", "application/json").send(body.to_string())?;
        Ok(response.status().as_u16())
    }

    #[test]
    fn loopback_serves_requests_and_receives_webhooks_concurrently() -> Result<()> {
        let received = Arc::new(Mutex::new(Vec::new()));
        let server = Server::start({
            let received = Arc::clone(&received);
            move |request, stream| {
                if request.method() == http::Method::POST {
                    let payload = serde_json::from_slice(request.body())?;
                    lock(&received).push(payload);
                    return respond(stream, 202, "application/json", b"{\"accepted\":true}");
                }
                json(stream, 200, &json!({"path": request.uri().path()}))
            }
        })?;
        let (status, body) = get(&server.url("/health"))?;
        assert_eq!(status, 200);
        assert_eq!(body["path"], json!("/health"));

        let mut webhooks = Vec::new();
        for index in 0..4 {
            let url = server.url("/hook");
            webhooks.push(std::thread::spawn(move || post(&url, &json!({"event": index}))));
        }
        for webhook in webhooks {
            assert_eq!(webhook.join().expect("webhook client")?, 202);
        }
        let mut payloads: Vec<i64> = lock(&received).iter().filter_map(|value| value["event"].as_i64()).collect();
        payloads.sort_unstable();
        assert_eq!(payloads, vec![0, 1, 2, 3]);
        server.shutdown()
    }

    #[test]
    fn loopback_serves_overlapping_requests() -> Result<()> {
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let server = Server::start({
            let active = Arc::clone(&active);
            let peak = Arc::clone(&peak);
            move |_request, stream| {
                let count = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(count, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(250));
                active.fetch_sub(1, Ordering::SeqCst);
                json(stream, 200, &json!({"ok": true}))
            }
        })?;
        let barrier = Arc::new(Barrier::new(4));
        let mut clients = Vec::new();
        for _ in 0..4 {
            let url = server.url("/slow");
            let barrier = Arc::clone(&barrier);
            clients.push(std::thread::spawn(move || {
                let _ = barrier.wait();
                get(&url)
            }));
        }
        for client in clients {
            let (status, body) = client.join().expect("client")?;
            assert_eq!(status, 200);
            assert_eq!(body["ok"], json!(true));
        }
        assert!(peak.load(Ordering::SeqCst) >= 2, "requests did not overlap");
        server.shutdown()
    }

    #[test]
    fn loopback_upgrades_mqtt_websocket_and_preserves_frames() -> Result<()> {
        let server = Server::start(|request, stream| {
            if request.uri().path() != "/mqtt" {
                return respond(stream, 404, "text/plain", b"missing");
            }
            let upgrade = upgrade(stream, &request, &["mqtt"])?;
            if upgrade.protocol.as_deref() != Some("mqtt") {
                return Err("MQTT subprotocol was not negotiated".into());
            }
            let mut frame = [0u8; 5];
            stream.read_exact(&mut frame)?;
            stream.write_all(&frame)?;
            Ok(())
        })?;
        let mut client = TcpStream::connect(server.address())?;
        client.set_read_timeout(Some(Duration::from_secs(5)))?;
        write!(
            client,
            "GET /mqtt HTTP/1.1\r\nHost: fixture\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Protocol: mqtt\r\n\r\n"
        )?;
        let mut reader = BufReader::new(client.try_clone()?);
        let mut status = String::new();
        reader.read_line(&mut status)?;
        assert!(status.starts_with("HTTP/1.1 101 "), "unexpected upgrade status: {status}");
        let mut accept = None;
        let mut protocol = None;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line)?;
            if line == "\r\n" {
                break;
            }
            let (name, value) = line.trim_end().split_once(':').ok_or("invalid upgrade response header")?;
            if name.eq_ignore_ascii_case("sec-websocket-accept") {
                accept = Some(value.trim().to_owned());
            }
            if name.eq_ignore_ascii_case("sec-websocket-protocol") {
                protocol = Some(value.trim().to_owned());
            }
        }
        assert_eq!(accept.as_deref(), Some("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="));
        assert_eq!(protocol.as_deref(), Some("mqtt"));
        client.write_all(b"PING!")?;
        let mut echoed = [0u8; 5];
        client.read_exact(&mut echoed)?;
        assert_eq!(&echoed, b"PING!");
        server.shutdown()
    }

    #[test]
    fn loopback_closes_idle_connections_on_the_configured_timeout() -> Result<()> {
        let server = Server::start_with(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            Limits::with_timeout(Duration::from_millis(300)),
            |_request, stream| json(stream, 200, &json!({"ok": true})),
        )?;
        let started = Instant::now();
        let mut idle = TcpStream::connect(server.address())?;
        idle.set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut byte = [0u8; 1];
        assert_eq!(idle.read(&mut byte)?, 0, "the idle connection was not closed");
        let elapsed = started.elapsed();
        assert!(elapsed >= Duration::from_millis(250), "idle connection closed too early: {elapsed:?}");
        assert!(elapsed < Duration::from_secs(5), "idle connection outlived the timeout: {elapsed:?}");

        let (status, body) = get(&server.url("/after-timeout"))?;
        assert_eq!(status, 200);
        assert_eq!(body["ok"], json!(true));
        server.shutdown()
    }

    #[test]
    fn loopback_rejects_framing_it_cannot_bound() -> Result<()> {
        let server = Server::start(|_request, stream| respond(stream, 200, "text/plain", b"unexpected"))?;
        for request in [
            "POST /upload HTTP/1.1\r\nHost: fixture\r\nContent-Length: 999999\r\n\r\n",
            "POST /upload HTTP/1.1\r\nHost: fixture\r\nTransfer-Encoding: chunked\r\n\r\n",
        ] {
            let mut client = TcpStream::connect(server.address())?;
            client.write_all(request.as_bytes())?;
            let mut response = String::new();
            let mut reader = BufReader::new(client.try_clone()?);
            let _ = reader.read_line(&mut response);
            assert!(!response.starts_with("HTTP/1.1 200"), "unsafe request was served: {response:?}");
        }
        server.shutdown()
    }
}