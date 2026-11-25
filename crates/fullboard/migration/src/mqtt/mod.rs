//! MQTT-over-WebSocket client used by the realtime parity harness.
//!
//! The reference serves MQTT on its own WebSocket listener (default `:8083`) and the
//! candidate on `/v1/mqtt`; both accept the `mqtt` subprotocol and binary frames, so a
//! single client works against either endpoint once each side's URL is supplied. Raw
//! TCP is intentionally not used: the candidate's TCP ingress depends on the Cloudflare
//! Spectrum deployment and is not reachable from a loopback parity run.

mod packet;

use std::{
    io::ErrorKind,
    net::{IpAddr, SocketAddr, TcpStream},
    time::{Duration, Instant},
};

use http::{HeaderValue, Uri};
use serde_json::{Value, json};
use tungstenite::{
    Message, WebSocket,
    client::{IntoClientRequest, client_with_config},
    protocol::WebSocketConfig,
};

use crate::Result;

pub use packet::{connect, disconnect, pingreq, puback, publish, subscribe, unsubscribe};

type Socket = WebSocket<TcpStream>;

/// Validates a loopback MQTT WebSocket URL and returns the address to dial.
pub fn target(url: &str) -> Result<SocketAddr> {
    let uri: Uri = url.parse()?;
    let authority = uri.authority().ok_or("MQTT URL requires a loopback host and port")?;
    let host = authority.host().trim_matches(['[', ']']);
    if uri.scheme_str() != Some("ws")
        || authority.port_u16().filter(|port| *port != 0).is_none()
        || authority.as_str().contains('@')
        || uri.path().is_empty()
        || !uri.path().starts_with('/')
        || uri.query().is_some()
        || uri.fragment().is_some()
        || !host.parse::<IpAddr>()?.is_loopback()
    {
        return Err("MQTT URL must be ws:// on a numeric loopback host with an explicit port and path".into());
    }
    Ok(SocketAddr::new(host.parse::<IpAddr>()?, authority.port_u16().ok_or("missing MQTT port")?))
}

pub struct Client {
    socket: Socket,
    buffer: Vec<u8>,
    version: u8,
    closed: bool,
}

impl Client {
    pub fn open(url: &str, version: u8) -> Result<Self> {
        let address = target(url)?;
        let mut request = url.into_client_request()?;
        request.headers_mut().insert("sec-websocket-protocol", HeaderValue::from_static("mqtt"));
        let timeout = Duration::from_secs(10);
        let stream = TcpStream::connect_timeout(&address, timeout)?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        let config = WebSocketConfig { max_message_size: Some(1024 * 1024), ..Default::default() };
        let (socket, _) = client_with_config(request, stream, Some(config))?;
        Ok(Self { socket, buffer: Vec::new(), version, closed: false })
    }

    pub fn send(&mut self, bytes: &[u8]) -> Result<()> {
        if self.closed {
            return Err("MQTT connection is closed".into());
        }
        self.socket.send(Message::Binary(bytes.to_vec()))?;
        Ok(())
    }

    pub fn version(&self) -> u8 {
        self.version
    }

    /// Returns the next decoded packet, `{"type":"close"}` when the peer closed the
    /// socket, or `None` when the timeout expired with an incomplete packet buffered.
    pub fn packet(&mut self, timeout_ms: u64) -> Result<Option<Value>> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            if let Some(frame) = packet::take(&mut self.buffer)? {
                return packet::decode(&frame, self.version).map(Some);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            self.socket.get_mut().set_read_timeout(Some(remaining))?;
            match self.socket.read() {
                Ok(Message::Binary(bytes)) => self.buffer.extend_from_slice(&bytes),
                Ok(Message::Ping(_) | Message::Pong(_)) => self.socket.flush()?,
                Ok(Message::Text(_)) => return Err("MQTT WebSocket received a text frame".into()),
                Ok(Message::Close(_)) | Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                    self.closed = true;
                    return Ok(Some(json!({"type":"close"})));
                }
                Ok(Message::Frame(_)) => {}
                Err(tungstenite::Error::Io(error))
                    if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
                {
                    return Ok(None);
                }
                Err(error) => return Err(error.into()),
            }
        }
    }

    pub fn close(&mut self) {
        if self.closed {
            return;
        }
        let _ = self.send(&packet::disconnect());
        let _ = self.socket.close(None);
        let _ = self.socket.flush();
        self.closed = true;
    }
}