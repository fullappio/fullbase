mod auth;
mod packet;
mod subscriptions;
pub(crate) mod tcp;

pub(crate) use auth::prune;

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::lock::Mutex;
use serde::{Deserialize, Serialize};
use worker::{
    Date, DurableObject, Env, Method, Request, Response, Result, State, WebSocket, WebSocketIncomingMessage,
    WebSocketPair, d1::D1Database, durable_object, wasm_bindgen,
};

use crate::{auth_secrets, http, identifiers, origin::variable};

use self::{auth::Identity, subscriptions::Subscription};

const URL: &str = "/v1/mqtt";
const SHARDS: u8 = 16;
const CHECK_INTERVAL: Duration = Duration::from_secs(3);
const CONNECT_GRACE_MS: u64 = 45_000;
const KEEP_ALIVE: u16 = 1200;

#[durable_object]
pub struct MqttBroker {
    state: State,
    env: Env,
    serial: Mutex<()>,
}

#[derive(Default, Deserialize, Serialize)]
struct Socket {
    identity: Option<Identity>,
    client: String,
    /// MQTT protocol level (4 for 3.1.1, 5 for 5.0) chosen by CONNECT.
    #[serde(default = "version_default")]
    version: u8,
    last_active: u64,
    last_lease: u64,
    keep_alive: u16,
    maximum_packet: u32,
    receive_maximum: u16,
    next_packet: u16,
    scan_after: String,
    encrypted_fragment: Option<String>,
    filters: BTreeMap<String, Subscription>,
}

fn version_default() -> u8 {
    5
}

pub(crate) fn matches(request: &Request) -> Result<bool> {
    if matches!(request.path().as_str(), URL | "/mqtt") {
        return Ok(true);
    }
    Ok(request.path() == "/" && protocol(request)?)
}

fn protocol(request: &Request) -> Result<bool> {
    Ok(request
        .headers()
        .get("Sec-WebSocket-Protocol")?
        .is_some_and(|value| value.split(',').any(|value| value.trim() == "mqtt")))
}

fn upgrade(request: &Request) -> Result<bool> {
    Ok(request.method() == Method::Get
        && request.headers().get("Upgrade")?.is_some_and(|s| s.eq_ignore_ascii_case("websocket"))
        && protocol(request)?)
}

pub(crate) async fn forward(request: &Request, env: &Env) -> Result<Response> {
    if !upgrade(request)? {
        return http::error(
            426,
            "general_argument_invalid",
            "MQTT requires a WebSocket upgrade with the mqtt subprotocol.",
        );
    }
    let mut random = [0];
    getrandom::fill(&mut random).map_err(|error| worker::Error::RustError(error.to_string()))?;
    let name = format!("mqtt-{}", random[0] % SHARDS);
    env.durable_object("MQTT")?.id_from_name(&name)?.get_stub()?.fetch_with_request(request.clone()?).await
}

impl DurableObject for MqttBroker {
    fn new(state: State, env: Env) -> Self {
        Self { state, env, serial: Mutex::new(()) }
    }

    async fn fetch(&self, request: Request) -> Result<Response> {
        let _lock = self.serial.lock().await;
        if !matches(&request)? || !upgrade(&request)? {
            return Response::error("Not found", 404);
        }
        if self.state.get_websockets().len() >= 2048 {
            return Response::error("Broker is busy", 503);
        }
        let id = identifiers::mutation_token()?;
        let store = self.state.storage();
        store.put(&id, Socket { last_active: Date::now().as_millis(), ..Socket::default() }).await?;
        let pair = WebSocketPair::new()?;
        self.state.accept_web_socket(&pair.server);
        pair.server.serialize_attachment(&id)?;
        if store.get_alarm().await?.is_none() {
            store.set_alarm(CHECK_INTERVAL).await?;
        }
        let mut response = Response::from_websocket(pair.client)?;
        response.headers_mut().set("Sec-WebSocket-Protocol", "mqtt")?;
        Ok(response)
    }

    async fn websocket_message(&self, ws: WebSocket, message: WebSocketIncomingMessage) -> Result<()> {
        let _lock = self.serial.lock().await;
        let Some(id) = ws.deserialize_attachment::<String>()? else { return ws.close::<&str>(Some(1011), None) };
        let store = self.state.storage();
        let Some(mut socket) = store.get::<Socket>(&id).await? else { return ws.close::<&str>(Some(1002), None) };
        let WebSocketIncomingMessage::Binary(incoming) = message else {
            return self.disconnect(&ws, &id, 0x81, socket.version).await;
        };
        let maximum = maximum_packet(&self.env);
        if incoming.len() > maximum * 2 {
            return self.disconnect(&ws, &id, 0x95, socket.version).await;
        }
        let mut buffer = if let Some(sealed) = socket.encrypted_fragment.take() {
            let clear = auth_secrets::open(&self.env, "", "", "mqtt-fragment", &id, &sealed)?;
            STANDARD.decode(clear).map_err(|error| worker::Error::RustError(error.to_string()))?
        } else {
            Vec::new()
        };
        buffer.extend_from_slice(&incoming);
        let db = self.env.d1("PLATFORM")?;
        let mut send = async |frame: &[u8]| ws.send_with_bytes(frame);
        let mut remaining = buffer.as_slice();
        while !remaining.is_empty() {
            match packet::frame(remaining, maximum) {
                Ok(Some((len, header, body))) => {
                    match handle_packet(&self.env, &db, &mut send, &id, &mut socket, header, body).await {
                        Ok(None) => {
                            socket.last_active = Date::now().as_millis();
                        }
                        Ok(Some(reason)) => return self.disconnect(&ws, &id, reason, socket.version).await,
                        Err(error) => {
                            ws.close::<&str>(Some(1011), None)?;
                            self.cleanup(&id).await?;
                            return Err(error);
                        }
                    }
                    remaining = &remaining[len..];
                }
                Ok(None) => break,
                Err(packet::Invalid::Oversize) => return self.disconnect(&ws, &id, 0x95, socket.version).await,
                Err(_) => return self.disconnect(&ws, &id, 0x81, socket.version).await,
            }
        }
        if !remaining.is_empty() {
            socket.encrypted_fragment =
                Some(auth_secrets::seal(&self.env, "", "", "mqtt-fragment", &id, &STANDARD.encode(remaining))?);
        }
        if let Some(reason) = subscriptions::flush(&db, &mut send, &mut socket, None).await? {
            return self.disconnect(&ws, &id, reason, socket.version).await;
        }
        store.put(&id, socket).await?;
        Ok(())
    }

    async fn websocket_close(&self, ws: WebSocket, _code: usize, _reason: String, _clean: bool) -> Result<()> {
        let _lock = self.serial.lock().await;
        if let Some(id) = ws.deserialize_attachment::<String>()? {
            self.cleanup(&id).await?;
        }
        ws.close::<&str>(None, None)
    }

    async fn websocket_error(&self, ws: WebSocket, _error: worker::Error) -> Result<()> {
        let _lock = self.serial.lock().await;
        if let Some(id) = ws.deserialize_attachment::<String>()? {
            self.cleanup(&id).await?;
        }
        ws.close::<&str>(Some(1011), None)
    }

    async fn alarm(&self) -> Result<Response> {
        let _lock = self.serial.lock().await;
        let store = self.state.storage();
        let sockets = self.state.get_websockets();
        if sockets.is_empty() {
            return Ok(Response::empty()?.with_status(204));
        }
        store.set_alarm(CHECK_INTERVAL).await?;
        let db = self.env.d1("PLATFORM")?;
        let now = Date::now().as_millis();
        for ws in sockets {
            let Some(id) = ws.deserialize_attachment::<String>()? else { continue };
            let Some(mut socket) = store.get::<Socket>(&id).await? else { continue };
            let last_lease = socket.last_lease;
            if let Some(reason) = maintain(&db, &id, &mut socket, now).await? {
                self.disconnect(&ws, &id, reason, socket.version).await?;
                continue;
            }
            let save = !socket.filters.is_empty() || socket.last_lease != last_lease;
            let mut send = async |frame: &[u8]| ws.send_with_bytes(frame);
            if let Some(reason) = subscriptions::flush(&db, &mut send, &mut socket, None).await? {
                self.disconnect(&ws, &id, reason, socket.version).await?;
                continue;
            }
            if save {
                store.put(&id, socket).await?;
            }
        }
        Ok(Response::empty()?.with_status(204))
    }
}

impl MqttBroker {
    async fn disconnect(&self, ws: &WebSocket, id: &str, reason: u8, version: u8) -> Result<()> {
        if reason != 0 {
            let frame = packet::close_packet(reason, version);
            if !frame.is_empty() {
                let _ = ws.send_with_bytes(frame);
            }
        }
        let closed = ws.close::<&str>(Some(1000), None);
        self.cleanup(id).await?;
        closed
    }

    async fn cleanup(&self, id: &str) -> Result<()> {
        self.state.storage().delete(id).await?;
        auth::release(&self.env.d1("PLATFORM")?, id).await
    }
}

fn maximum_packet(env: &Env) -> usize {
    variable(env, "_APP_MQTT_MAX_PACKET_SIZE")
        .and_then(|value| value.parse().ok())
        .unwrap_or(64_000)
        .clamp(8, packet::PACKET_MAX)
}

async fn maintain(db: &D1Database, id: &str, socket: &mut Socket, now: u64) -> Result<Option<u8>> {
    let limit = if socket.identity.is_some() { u64::from(socket.keep_alive) * 1500 } else { CONNECT_GRACE_MS };
    if now.saturating_sub(socket.last_active) > limit {
        return Ok(Some(0));
    }
    if let Some(identity) = &socket.identity
        && now.saturating_sub(socket.last_lease) >= 30_000
    {
        if !identity.active(db).await? {
            return Ok(Some(0x87));
        }
        if !auth::refresh(db, id).await? {
            return Ok(Some(0x97));
        }
        socket.last_lease = now;
    }
    Ok(None)
}

async fn handle_packet(
    env: &Env,
    db: &D1Database,
    send: &mut impl AsyncFnMut(&[u8]) -> Result<()>,
    id: &str,
    socket: &mut Socket,
    header: u8,
    body: &[u8],
) -> Result<Option<u8>> {
    if socket.identity.is_none() {
        if header != 0x10 {
            return Ok(Some(0x82));
        }
        return on_connect(env, db, send, id, socket, body).await;
    }
    let identity = socket.identity.as_ref().expect("authenticated socket");
    let filters =
        variable(env, "_APP_LIMIT_MQTT_FILTERS").and_then(|value| value.parse::<usize>().ok()).unwrap_or(100).max(1);
    match header {
        0xc0 if body.is_empty() => {
            // PINGREQ is the one packet an idle device sends on its keep-alive, so re-check the
            // credential here: a revoked session or device closes the connection at the next
            // ping instead of waiting for the periodic lease sweep.
            if !identity.active(db).await? {
                return Ok(Some(0x87));
            }
            send(&[0xd0, 0]).await?;
        }
        0xe0 => return Ok(Some(0)),
        0xf0 => {
            // AUTH is an MQTT 5.0 packet; 3.1.1 has no re-authentication exchange.
            if socket.version < 5 {
                return Ok(Some(0x82));
            }
            let Ok(incoming) = packet::authenticate(body) else { return Ok(Some(0x82)) };
            if incoming.project != identity.project {
                return Ok(Some(0x87));
            }
            // Re-authentication refreshes the credential of the identity resolved at CONNECT;
            // it never switches user, project or method.
            if incoming.method != identity.method {
                return Ok(Some(0x87));
            }
            let Some(renewed) =
                Identity::authenticate(env, db, &incoming).await?.filter(|renewed| renewed.user == identity.user)
            else {
                return Ok(Some(0x87));
            };
            send(&packet::auth_success(&renewed.method)).await?;
            socket.identity = Some(renewed);
        }
        0x82 => {
            let Ok((packet, requested)) = packet::subscribe(body, filters, socket.version) else {
                return Ok(Some(0x82));
            };
            if !identity.limit(env, db, "subscribe", 32).await? {
                return Ok(Some(0x96));
            }
            let Some(requested) = requested else {
                let diagnostic = format!("SUBSCRIBE must contain at most {filters} topic filters.");
                let frame = packet::disconnect(0x97, Some(&diagnostic), socket.version);
                if !frame.is_empty() {
                    send(&frame).await?;
                }
                return Ok(Some(0));
            };
            if !identity.active(db).await? {
                return Ok(Some(0x87));
            }
            let mut reasons = Vec::with_capacity(requested.len());
            let mut replay = Vec::new();
            let mut seen = BTreeSet::new();
            for filter in &requested {
                let previous = socket.filters.remove(filter.topic);
                if let Some(subscription) =
                    subscriptions::open(env, db, identity, &socket.client, filter.topic, filter.qos, previous).await?
                {
                    if subscription.replaying() && seen.insert(filter.topic) {
                        replay.push(filter.topic);
                    }
                    reasons.push(subscription.qos);
                    socket.filters.insert(filter.topic.into(), subscription);
                } else {
                    reasons.push(0x80);
                }
            }
            if !replay.is_empty()
                && let Some(reason) = subscriptions::flush(db, send, socket, Some(&replay)).await?
            {
                return Ok(Some(reason));
            }
            let identity = socket.identity.as_ref().expect("authenticated socket");
            if !identity.active(db).await? {
                return Ok(Some(0x87));
            }
            for (filter, reason) in requested.iter().zip(&mut reasons) {
                if *reason == 0x80 {
                    continue;
                }
                if let Some(subscription) = socket.filters.get(filter.topic)
                    && subscription.authorized(db, identity, filter.topic).await?
                {
                    continue;
                }
                socket.filters.remove(filter.topic);
                *reason = 0x80;
            }
            send(&packet::acknowledgment(0x90, packet, &reasons, socket.version)).await?;
        }
        0xa2 => {
            let Ok((packet, requested)) = packet::unsubscribe(body, socket.version) else {
                return Ok(Some(0x82));
            };
            let reasons = vec![0; requested.len()];
            for wire in requested {
                socket.filters.remove(wire);
            }
            send(&packet::acknowledgment(0xb0, packet, &reasons, socket.version)).await?;
        }
        0x40 => {
            let Ok((packet_id, reason)) = packet::puback(body) else { return Ok(Some(0x81)) };
            subscriptions::ack(db, socket, packet_id, reason).await?;
        }
        header if header >> 4 == 3 => match packet::incoming_publish(header, body, socket.version) {
            // Appwrite is server -> client push: an inbound QoS 0 publish is discarded, a QoS 1
            // publish is acknowledged as having no matching subscribers (nothing is routed), and
            // QoS 2 is refused because the broker grants at most QoS 1.
            Ok(packet::Incoming::Qos0) => {}
            Ok(packet::Incoming::Qos1(id)) => send(&packet::puback_reply(id, 0x10, socket.version)).await?,
            Ok(packet::Incoming::Qos2(_)) => return Ok(Some(0x9b)),
            Err(_) => return Ok(Some(0x82)),
        },
        _ => return Ok(Some(0x82)),
    }
    Ok(None)
}

async fn on_connect(
    env: &Env,
    db: &D1Database,
    send: &mut impl AsyncFnMut(&[u8]) -> Result<()>,
    id: &str,
    socket: &mut Socket,
    body: &[u8],
) -> Result<Option<u8>> {
    let Ok(incoming) = packet::connect(body) else { return Ok(Some(0x81)) };
    // 3.1.1 enforces the client's keep-alive as asked; 5.0 lets the server cap it and tells the
    // client through the Server Keep Alive property. A disabled (0) keep-alive becomes the cap.
    let keep = if incoming.keep_alive == 0 {
        KEEP_ALIVE
    } else if incoming.version < 5 {
        incoming.keep_alive
    } else {
        incoming.keep_alive.min(KEEP_ALIVE)
    };
    let mut refuse = async |reason, diagnostic| {
        send(&packet::connack(incoming.version, reason, incoming.auth.method, None, Some(diagnostic))).await?;
        Ok(Some(0))
    };
    let Some(identity) = Identity::authenticate(env, db, &incoming.auth).await? else {
        return refuse(0x87, packet::UNAUTHORIZED).await;
    };
    if !identity.active(db).await? {
        return refuse(0x87, packet::UNAUTHORIZED).await;
    }
    let client = if incoming.client.is_empty() {
        format!("custom_{}_{}", identity.project, identity.user)
    } else {
        incoming.client.to_owned()
    };
    if !identity.limit(env, db, "connect", 128).await? {
        return refuse(0x97, packet::RATE_LIMITED).await;
    }
    if !identity.admit(env, db, id, &client, incoming.clean).await? {
        return refuse(0x97, "Too many open connections. Close an existing connection and try again.").await;
    }
    if !identity.active(db).await? {
        return refuse(0x87, packet::UNAUTHORIZED).await;
    }
    socket.identity = Some(identity);
    socket.client = client;
    socket.version = incoming.version;
    socket.keep_alive = keep;
    socket.maximum_packet = incoming.auth.maximum_packet.unwrap_or(packet::PACKET_MAX as u32);
    socket.receive_maximum = incoming.auth.receive_maximum.unwrap_or(u16::MAX);
    socket.last_lease = Date::now().as_millis();
    send(&packet::connack(
        incoming.version,
        0,
        incoming.auth.method,
        (keep != incoming.keep_alive).then_some(keep),
        None,
    ))
    .await?;
    Ok(None)
}
