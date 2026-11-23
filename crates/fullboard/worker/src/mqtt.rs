mod auth;
mod packet;
mod subscriptions;

pub(crate) use auth::prune;

use std::{collections::BTreeMap, time::Duration};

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
        let WebSocketIncomingMessage::Binary(incoming) = message else { return self.disconnect(&ws, &id, 0x81).await };
        let maximum = self.maximum_packet();
        if incoming.len() > maximum * 2 {
            return self.disconnect(&ws, &id, 0x95).await;
        }
        let mut buffer = if let Some(sealed) = socket.encrypted_fragment.take() {
            let clear = auth_secrets::open(&self.env, "", "", "mqtt-fragment", &id, &sealed)?;
            STANDARD.decode(clear).map_err(|error| worker::Error::RustError(error.to_string()))?
        } else {
            Vec::new()
        };
        buffer.extend_from_slice(&incoming);
        let db = self.env.d1("PLATFORM")?;
        let mut remaining = buffer.as_slice();
        while !remaining.is_empty() {
            match packet::frame(remaining, maximum) {
                Ok(Some((len, header, body))) => {
                    match self.packet(&db, &ws, &id, &mut socket, header, body).await {
                        Ok(None) => {
                            socket.last_active = Date::now().as_millis();
                        }
                        Ok(Some(reason)) => return self.disconnect(&ws, &id, reason).await,
                        Err(error) => {
                            ws.close::<&str>(Some(1011), None)?;
                            self.cleanup(&id).await?;
                            return Err(error);
                        }
                    }
                    remaining = &remaining[len..];
                }
                Ok(None) => break,
                Err(_) => return self.disconnect(&ws, &id, 0x81).await,
            }
        }
        if !remaining.is_empty() {
            socket.encrypted_fragment =
                Some(auth_secrets::seal(&self.env, "", "", "mqtt-fragment", &id, &STANDARD.encode(remaining))?);
        }
        if let Some(reason) = subscriptions::flush(&db, &ws, &mut socket).await? {
            return self.disconnect(&ws, &id, reason).await;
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
            let limit = if socket.identity.is_some() { u64::from(socket.keep_alive) * 1500 } else { 15_000 };
            if now.saturating_sub(socket.last_active) > limit {
                self.disconnect(&ws, &id, 0x8d).await?;
                continue;
            }
            let mut save = !socket.filters.is_empty();
            if let Some(identity) = &socket.identity
                && now.saturating_sub(socket.last_lease) >= 30_000
            {
                if !identity.active(&db).await? {
                    self.disconnect(&ws, &id, 0x87).await?;
                    continue;
                }
                if !auth::refresh(&db, &id).await? {
                    self.disconnect(&ws, &id, 0x97).await?;
                    continue;
                }
                socket.last_lease = now;
                save = true;
            }
            if let Some(reason) = subscriptions::flush(&db, &ws, &mut socket).await? {
                self.disconnect(&ws, &id, reason).await?;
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
    fn maximum_packet(&self) -> usize {
        variable(&self.env, "_APP_MQTT_MAX_PACKET_SIZE")
            .and_then(|value| value.parse().ok())
            .unwrap_or(64_000)
            .clamp(8, packet::PACKET_MAX)
    }

    async fn packet(
        &self,
        db: &D1Database,
        ws: &WebSocket,
        id: &str,
        socket: &mut Socket,
        header: u8,
        body: &[u8],
    ) -> Result<Option<u8>> {
        if socket.identity.is_none() {
            if header != 0x10 {
                return Ok(Some(0x82));
            }
            return self.on_connect(db, ws, id, socket, body).await;
        }
        let identity = socket.identity.as_ref().expect("authenticated socket");
        let filters = variable(&self.env, "_APP_LIMIT_MQTT_FILTERS")
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(100)
            .max(1);
        match header {
            0xc0 if body.is_empty() => ws.send_with_bytes([0xd0, 0])?,
            0xe0 => return Ok(Some(0)),
            0xf0 => {
                let Ok(incoming) = packet::authenticate(body) else { return Ok(Some(0x82)) };
                if incoming.project != identity.project || incoming.method != identity.method {
                    return Ok(Some(0x87));
                }
                let Some(renewed) = Identity::authenticate(&self.env, db, &incoming)
                    .await?
                    .filter(|renewed| renewed.user == identity.user)
                else {
                    return Ok(Some(0x87));
                };
                ws.send_with_bytes(packet::auth_success(&renewed.method))?;
                socket.identity = Some(renewed);
            }
            0x82 => {
                let Ok((packet, requested)) = packet::subscribe(body, filters) else { return Ok(Some(0x82)) };
                if !identity.limit(&self.env, db, "subscribe", 32).await? {
                    return Ok(Some(0x96));
                }
                if !identity.active(db).await? {
                    return Ok(Some(0x87));
                }
                let mut reasons = Vec::with_capacity(requested.len());
                for filter in requested {
                    let previous = socket.filters.remove(filter.topic);
                    if let Some(subscription) =
                        subscriptions::open(&self.env, db, identity, &socket.client, filter.topic, filter.qos, previous)
                            .await?
                    {
                        reasons.push(subscription.qos);
                        socket.filters.insert(filter.topic.into(), subscription);
                    } else {
                        reasons.push(0x80);
                    }
                }
                ws.send_with_bytes(packet::acknowledgment(0x90, packet, &reasons))?;
            }
            0xa2 => {
                let Ok((packet, requested)) = packet::unsubscribe(body, filters) else { return Ok(Some(0x82)) };
                let reasons: Vec<_> = requested
                    .into_iter()
                    .map(|wire| if socket.filters.remove(wire).is_some() { 0 } else { 0x11 })
                    .collect();
                ws.send_with_bytes(packet::acknowledgment(0xb0, packet, &reasons))?;
            }
            0x40 => {
                let Ok((packet_id, _)) = packet::puback(body) else { return Ok(Some(0x81)) };
                subscriptions::ack(db, socket, packet_id).await?;
            }
            header if header >> 4 == 3 => {
                let Ok(packet) = packet::incoming_publish(header, body) else { return Ok(Some(0x82)) };
                if let Some(packet) = packet {
                    ws.send_with_bytes(packet::acknowledgment(0x40, packet, &[]))?;
                }
            }
            _ => return Ok(Some(0x82)),
        }
        Ok(None)
    }

    async fn on_connect(
        &self,
        db: &D1Database,
        ws: &WebSocket,
        id: &str,
        socket: &mut Socket,
        body: &[u8],
    ) -> Result<Option<u8>> {
        let Ok(incoming) = packet::connect(body) else { return Ok(Some(0x81)) };
        let maximum = self.maximum_packet() as u32;
        let keep = if incoming.keep_alive == 0 { KEEP_ALIVE } else { incoming.keep_alive.min(KEEP_ALIVE) };
        let refuse = |reason| {
            ws.send_with_bytes(packet::connack(incoming.version, reason, incoming.auth.method, None, maximum))?;
            Ok(Some(0))
        };
        let Some(identity) = Identity::authenticate(&self.env, db, &incoming.auth).await? else { return refuse(0x87) };
        if !identity.active(db).await? {
            return refuse(0x87);
        }
        let client = if incoming.client.is_empty() {
            format!("custom_{}_{}", identity.project, identity.user)
        } else {
            incoming.client.to_owned()
        };
        if !identity.limit(&self.env, db, "connect", 128).await?
            || !identity.admit(&self.env, db, id, &client, incoming.clean).await?
        {
            return refuse(0x97);
        }
        if !identity.active(db).await? {
            return refuse(0x87);
        }
        socket.identity = Some(identity);
        socket.client = client;
        socket.keep_alive = keep;
        socket.maximum_packet = incoming.auth.maximum_packet.unwrap_or(packet::PACKET_MAX as u32);
        socket.receive_maximum = incoming.auth.receive_maximum.unwrap_or(u16::MAX);
        socket.last_lease = Date::now().as_millis();
        ws.send_with_bytes(packet::connack(
            incoming.version,
            0,
            incoming.auth.method,
            (keep != incoming.keep_alive).then_some(keep),
            maximum,
        ))?;
        Ok(None)
    }

    async fn disconnect(&self, ws: &WebSocket, id: &str, reason: u8) -> Result<()> {
        if reason != 0 {
            let _ = ws.send_with_bytes([0xe0, 1, reason]);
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
