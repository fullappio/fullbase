mod delivery;
pub(crate) use delivery::function_event;
mod protocol;

use std::{collections::BTreeMap, time::Duration};

use futures_util::lock::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use worker::wasm_bindgen;
use worker::{
    Date, DurableObject, Env, Method, Request, RequestInit, Response, Result, State, Url, WebSocket,
    WebSocketIncomingMessage, WebSocketPair,
    d1::{D1Database, D1Type},
    durable_object,
};

use crate::{
    access::{self, Denial},
    databases::valid_id,
    http, identifiers, permissions, presences,
    session::{self, SessionUser},
};

pub(crate) use self::protocol::Error as FrameError;
use self::protocol::{Add, Error, Frame, Remove, Subscription};

const URL: &str = "/v1/realtime";
const PULSE: &str = "/internal/realtime/pulse";
const FRAME_BYTES: usize = 512_000;
const PROJECT_CONNECTIONS: usize = 2_048;
const AUTH_INTERVAL: Duration = Duration::from_secs(15);

#[durable_object]
pub struct Realtime {
    state: State,
    env: Env,
    serial: Mutex<()>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Identity {
    user: String,
    session: String,
    digest: Option<String>,
    jwt_expiry: Option<String>,
    legacy: bool,
}

impl Identity {
    fn from_user(user: &SessionUser, legacy: bool) -> Self {
        Self {
            user: user.user_id.clone(),
            session: user.session_id.clone(),
            digest: user.jwt_expires_at_ms.is_none().then(|| user.digest.clone()),
            jwt_expiry: user.jwt_expires_at_ms.map(|date| date.to_string()),
            legacy,
        }
    }

    async fn active(&self, db: &D1Database, project: &str) -> Result<Option<SessionUser>> {
        let expiry = self.jwt_expiry.as_deref().and_then(|date| date.parse().ok()).unwrap_or(u64::MAX);
        let user = session::resolve_jwt(db, project, &self.user, &self.session, self.legacy, expiry).await?;
        Ok(user.filter(|user| {
            self.digest.as_deref().is_none_or(|digest| digest == user.digest) && user_error(user).is_none()
        }))
    }
}

#[derive(Deserialize, Serialize)]
struct Socket {
    id: String,
    project: String,
    identity: Option<Identity>,
    guest: String,
    after: String,
    minute: u64,
    messages: u16,
    #[serde(default)]
    has_presence: bool,
}

impl Socket {
    fn user(&self) -> &str {
        self.identity.as_ref().map_or("", |identity| &identity.user)
    }
}

#[derive(Deserialize)]
struct Project {
    hosts: String,
    services: String,
    auth_policy: String,
    websocket_enabled: u8,
}

pub fn matches(request: &Request) -> bool {
    request.path() == URL
}

pub async fn forward(request: &Request, env: &Env) -> Result<Response> {
    if request.method() != Method::Get || !upgrade(request)? {
        return http::error(426, "realtime_policy_violation", "A WebSocket upgrade is required.");
    }
    let project = project_id(request)?;
    if !valid_id(&project) {
        return refuse(Error::policy("Missing or unknown project ID"));
    }
    env.durable_object("REALTIME")?.id_from_name(&project)?.get_stub()?.fetch_with_request(request.clone()?).await
}

pub async fn pulse(env: &Env, project: &str) -> Result<()> {
    let mut url = Url::parse(&format!("https://realtime.internal{PULSE}"))?;
    url.query_pairs_mut().append_pair("project", project);
    let mut init = RequestInit::new();
    init.with_method(Method::Post);
    let request = Request::new_with_init(url.as_str(), &init)?;
    let response =
        env.durable_object("REALTIME")?.id_from_name(project)?.get_stub()?.fetch_with_request(request).await?;
    if response.status_code() != 204 {
        return Err(worker::Error::RustError("realtime notification was refused".into()));
    }
    Ok(())
}

impl DurableObject for Realtime {
    fn new(state: State, env: Env) -> Self {
        Self { state, env, serial: Mutex::new(()) }
    }

    async fn fetch(&self, request: Request) -> Result<Response> {
        let _lock = self.serial.lock().await;
        match (request.method(), request.path().as_str()) {
            (Method::Get, URL) if upgrade(&request)? => self.connect_socket(&request).await,
            (Method::Post, PULSE) => {
                self.deliver(&project_id(&request)?).await?;
                Ok(Response::empty()?.with_status(204))
            }
            _ => Response::error("Not found", 404),
        }
    }

    async fn alarm(&self) -> Result<Response> {
        let _lock = self.serial.lock().await;
        for ws in self.state.get_websockets() {
            if let Some(socket) = ws.deserialize_attachment::<Socket>()? {
                self.deliver(&socket.project).await?;
                break;
            }
        }
        Ok(Response::empty()?.with_status(204))
    }

    async fn websocket_message(&self, ws: WebSocket, message: WebSocketIncomingMessage) -> Result<()> {
        let _lock = self.serial.lock().await;
        let Some(mut socket) = ws.deserialize_attachment::<Socket>()? else {
            return ws.close(Some(1011), Some("Connection unavailable"));
        };
        let now = Date::now().as_millis() / 60_000;
        if now != socket.minute {
            socket.minute = now;
            socket.messages = 0;
        }
        if socket.messages >= 120 {
            ws.send(&json!({"type":"error","data":{"code":1013,"message":"Too many messages."}}))?;
            return ws.close(Some(1013), Some("Too many messages"));
        }
        socket.messages += 1;
        ws.serialize_attachment(&socket)?;
        let WebSocketIncomingMessage::String(message) = message else {
            return ws.send(&Error::invalid("Message format is not valid.").data());
        };
        if message.len() > FRAME_BYTES {
            return ws.send(&Error::invalid("Message format is not valid.").data());
        }
        let Ok(frame) = serde_json::from_str::<Frame>(&message) else {
            return ws.send(&Error::invalid("Message format is not valid.").data());
        };
        let publishes = matches!(frame.kind.as_str(), "presence" | "authentication");
        let db = self.env.d1("PLATFORM")?;
        let Some(project) = settings(&db, &socket.project).await? else {
            return close_unauthorized(&ws);
        };
        let user = match &socket.identity {
            Some(identity) => match identity.active(&db, &socket.project).await? {
                Some(user) => Some(user),
                None => return close_unauthorized(&ws),
            },
            None => None,
        };
        let policy: Value = serde_json::from_str(&project.auth_policy)?;
        let inner = self.handle_frame(&db, &mut socket, frame, user.as_ref(), &policy).await?;
        match inner {
            Ok(response) => {
                ws.serialize_attachment(&socket)?;
                ws.send(&response)?;
                if publishes && let Err(error) = crate::events::publish_project(&self.env, &socket.project).await {
                    worker::console_error!("Failed to enqueue presence changes: {error}");
                }
                Ok(())
            }
            Err(error) => {
                ws.send(&error.data())?;
                if error.code == 1008 {
                    ws.close(Some(1008), Some("Policy violation"))?;
                }
                Ok(())
            }
        }
    }

    async fn websocket_close(&self, ws: WebSocket, _code: usize, _reason: String, _clean: bool) -> Result<()> {
        let _lock = self.serial.lock().await;
        self.release_socket(&ws).await
    }

    async fn websocket_error(&self, ws: WebSocket, _error: worker::Error) -> Result<()> {
        let _lock = self.serial.lock().await;
        self.release_socket(&ws).await?;
        ws.close(Some(1011), Some("Connection unavailable"))
    }
}

impl Realtime {
    async fn release_socket(&self, ws: &WebSocket) -> Result<()> {
        if let Some(socket) = ws.deserialize_attachment::<Socket>()? {
            self.state.storage().delete(&socket.id).await?;
            if socket.has_presence {
                presences::release(&self.env.d1("PLATFORM")?, &socket.project, &socket.id).await?;
                if let Err(error) = crate::events::publish_project(&self.env, &socket.project).await {
                    worker::console_error!("Failed to enqueue presence changes: {error}");
                }
            }
        }
        Ok(())
    }

    async fn connect_socket(&self, request: &Request) -> Result<Response> {
        let id = project_id(request)?;
        let db = self.env.d1("PLATFORM")?;
        let Some(project) = settings(&db, &id).await? else {
            return refuse(Error::policy("Missing or unknown project ID"));
        };
        let local = authenticate(&self.env, request, &db, &id).await?;
        let (user, legacy) = match local {
            Ok((user, legacy)) => (user, legacy),
            Err(error) => return refuse(error),
        };
        if project.websocket_enabled == 0 {
            return refuse(Error {
                code: 403,
                message: "The requested API is disabled. You can enable the API from the Appwrite console.",
            });
        }
        if let Some(message) = rejected_origin(&self.env, &db, request, &id, &project).await? {
            return refuse_frame(1008, &message);
        }
        let user_id = user.as_ref().map_or("", |user| user.user_id.as_str());
        let guest = guest_key(request)?;
        let room = self.state.get_websockets();
        if room.len() >= PROJECT_CONNECTIONS || !room_limit(&room, user_id, &guest, "")? {
            return refuse(Error::policy("Too many open connections. Close an existing connection and try again."));
        }
        let (channels, slots) = match protocol::url_subscriptions(&request.url()?, user_id) {
            Ok(data) => data,
            Err(error) => return refuse(error),
        };
        let policy: Value = serde_json::from_str(&project.auth_policy)?;
        if user.is_none() && !channels.is_empty() && deny_guests(&policy) {
            return refuse(Error::policy("This project does not allow guests to subscribe. Sign in first."));
        }
        let after = latest(&db, &id).await?;
        let mut subscriptions = Vec::new();
        let mut mapping = BTreeMap::new();
        for (index, (channels, queries)) in slots {
            let subscription_id = identifiers::unique()?;
            let subscription = match Subscription::new(subscription_id.clone(), channels, queries, user_id, &after) {
                Ok(subscription) => subscription,
                Err(error) => return refuse(error),
            };
            mapping.insert(index, subscription_id);
            subscriptions.push(subscription);
        }
        if let Err(error) = protocol::limits(&subscriptions) {
            return refuse(error);
        }
        let connection = identifiers::mutation_token()?;
        let socket = Socket {
            id: connection.clone(),
            project: id,
            identity: user.as_ref().map(|user| Identity::from_user(user, legacy)),
            guest,
            after,
            minute: Date::now().as_millis() / 60_000,
            messages: 0,
            has_presence: false,
        };
        let store = self.state.storage();
        store.put(&connection, subscriptions).await?;
        if store.get_alarm().await?.is_none() {
            store.set_alarm(AUTH_INTERVAL).await?;
        }
        let pair = WebSocketPair::new()?;
        self.state.accept_web_socket(&pair.server);
        pair.server.serialize_attachment(&socket)?;
        let ids = if mapping.keys().copied().eq(0..mapping.len()) {
            json!(mapping.values().collect::<Vec<_>>())
        } else {
            json!(mapping)
        };
        let user = user.map(|user| serde_json::from_str::<Value>(&user.account_profile)).transpose()?;
        pair.server.send(&json!({"type":"connected","data":{"channels":channels,"subscriptions":ids,"user":user}}))?;
        Response::from_websocket(pair.client)
    }

    async fn handle_frame(
        &self,
        db: &D1Database,
        socket: &mut Socket,
        frame: Frame,
        user: Option<&SessionUser>,
        policy: &Value,
    ) -> Result<std::result::Result<Value, Error>> {
        let store = self.state.storage();
        let mut subscriptions = store.get::<Vec<Subscription>>(&socket.id).await?.unwrap_or_default();
        match frame.kind.as_str() {
            "ping" => return Ok(Ok(json!({"type":"pong"}))),
            "subscribe" => {
                if user.is_none() && deny_guests(policy) {
                    return Ok(Err(Error::unauthorized(
                        "This project does not allow guests to subscribe. Sign in first.",
                    )));
                }
                let Ok(batch) = serde_json::from_value::<Vec<Add>>(frame.data) else {
                    return Ok(Err(Error::invalid("Payload is not valid.")));
                };
                if batch.len() > 100 {
                    return Ok(Err(Error::invalid("Payload must contain at most 100 subscriptions.")));
                }
                let from = latest(db, &socket.project).await?;
                let mut response = Vec::new();
                for add in batch {
                    let id = match add.subscription_id {
                        Some(id) if valid_id(&id) => id,
                        Some(_) => return Ok(Err(Error::invalid("subscriptionId is not a valid id."))),
                        None => identifiers::unique()?,
                    };
                    if add.channels.len() > 100 {
                        return Ok(Err(Error::invalid("channels must contain at most 100 channels.")));
                    }
                    let validated = match Subscription::new(id.clone(), add.channels, add.queries, socket.user(), &from)
                    {
                        Ok(subscription) => subscription,
                        Err(error) => return Ok(Err(error)),
                    };
                    response.push(
                        json!({"subscriptionId": id, "channels": validated.channels, "queries": validated.queries}),
                    );
                    if let Some(current) = subscriptions.iter_mut().find(|sub| sub.id == id) {
                        let mut raw = current.raw_channels.clone();
                        for channel in validated.raw_channels {
                            if !raw.contains(&channel) {
                                raw.push(channel);
                            }
                        }
                        *current = match Subscription::new(id, raw, validated.queries, socket.user(), &from) {
                            Ok(subscription) => subscription,
                            Err(error) => return Ok(Err(error)),
                        };
                    } else if !validated.channels.is_empty() {
                        subscriptions.push(validated);
                    }
                }
                if let Err(error) = protocol::limits(&subscriptions) {
                    return Ok(Err(error));
                }
                store.put(&socket.id, subscriptions).await?;
                Ok(Ok(json!({"type":"response","data":{"to":"subscribe","success":true,"subscriptions":response}})))
            }
            "unsubscribe" => {
                let Ok(batch) = serde_json::from_value::<Vec<Remove>>(frame.data) else {
                    return Ok(Err(Error::invalid("Payload is not valid.")));
                };
                if batch.len() > 100 || batch.iter().any(|item| !valid_id(&item.subscription_id)) {
                    return Ok(Err(Error::invalid("Invalid subscriptionId.")));
                }
                let mut response = Vec::new();
                for item in batch {
                    let old = subscriptions.len();
                    subscriptions.retain(|sub| sub.id != item.subscription_id);
                    response.push(json!({"subscriptionId":item.subscription_id,"removed":old != subscriptions.len()}));
                }
                store.put(&socket.id, subscriptions).await?;
                Ok(Ok(json!({"type":"response","data":{"to":"unsubscribe","success":true,"subscriptions":response}})))
            }
            "authentication" => {
                let Some(token) =
                    frame.data["session"].as_str().filter(|token| !token.is_empty() && token.len() <= 2048)
                else {
                    return Ok(Err(Error::invalid("Session is not valid.")));
                };
                let Some(user) = session::resolve_encoded(token, db, &socket.project).await? else {
                    return Ok(Err(Error::invalid("Session is not valid.")));
                };
                if let Some(error) = user_error(&user) {
                    return Ok(Err(error));
                }
                if !room_limit(&self.state.get_websockets(), &user.user_id, &socket.guest, &socket.id)? {
                    return Ok(Err(Error::policy(
                        "Too many open connections. Close an existing connection and try again.",
                    )));
                }
                let from = latest(db, &socket.project).await?;
                for subscription in &mut subscriptions {
                    *subscription = match Subscription::new(
                        subscription.id.clone(),
                        subscription.raw_channels.clone(),
                        subscription.queries.clone(),
                        &user.user_id,
                        &from,
                    ) {
                        Ok(subscription) => subscription,
                        Err(error) => return Ok(Err(error)),
                    };
                }
                if let Err(error) = protocol::limits(&subscriptions) {
                    return Ok(Err(error));
                }
                if socket.has_presence && socket.user() != user.user_id {
                    presences::release(db, &socket.project, &socket.id).await?;
                    socket.has_presence = false;
                }
                store.put(&socket.id, subscriptions).await?;
                socket.identity = Some(Identity::from_user(&user, false));
                socket.after = from;
                let profile: Value = serde_json::from_str(&user.account_profile)?;
                Ok(Ok(json!({"type":"response","data":{"to":"authentication","success":true,"user":profile}})))
            }
            "presence" => {
                let Some(user) = user else {
                    return Ok(Err(Error::unauthorized("User must be authorized")));
                };
                if socket.project == "console" {
                    return Ok(Err(Error::policy("Presence requires a project context.")));
                }
                Ok(match presences::socket_upsert(db, user, &socket.id, frame.data).await? {
                    Ok(presence) => {
                        socket.has_presence = true;
                        Ok(json!({"type":"response","data":{"to":"presence","presence":presence}}))
                    }
                    Err(error) => Err(error),
                })
            }
            _ => Ok(Err(Error::invalid("Message format is not valid."))),
        }
    }

    async fn deliver(&self, project_id: &str) -> Result<()> {
        let sockets = self.state.get_websockets();
        if sockets.is_empty() {
            return Ok(());
        }
        let db = self.env.d1("PLATFORM")?;
        let Some(project) = settings(&db, project_id).await? else {
            for ws in sockets {
                let _ = close_unauthorized(&ws);
            }
            return Ok(());
        };
        let policy: Value = serde_json::from_str(&project.auth_policy)?;
        let services: Value = serde_json::from_str(&project.services)?;
        let store = self.state.storage();
        let mut active = Vec::new();
        for ws in sockets {
            let Some(socket) = ws.deserialize_attachment::<Socket>()? else {
                continue;
            };
            if socket.project != project_id {
                continue;
            }
            let identity = match &socket.identity {
                Some(identity) => match identity.active(&db, project_id).await? {
                    Some(user) => Some(user),
                    None => {
                        if socket.has_presence {
                            presences::release(&db, project_id, &socket.id).await?;
                        }
                        let _ = close_unauthorized(&ws);
                        continue;
                    }
                },
                None => None,
            };
            let mut subscriptions = store.get::<Vec<Subscription>>(&socket.id).await?.unwrap_or_default();
            if identity.is_none() && deny_guests(&policy) && !subscriptions.is_empty() {
                subscriptions.clear();
                store.put(&socket.id, &subscriptions).await?;
            }
            let roles = permissions::caller_roles(identity.as_ref())?;
            active.push((ws, socket, subscriptions, roles));
        }
        if active.is_empty() {
            return Ok(());
        }
        let holds = active
            .iter()
            .filter(|(_, socket, _, _)| socket.has_presence)
            .map(|(_, socket, _, _)| socket.id.as_str())
            .collect::<Vec<_>>();
        presences::renew(&db, project_id, &holds).await?;
        let Some(oldest) = active.iter().map(|(_, socket, _, _)| &socket.after).min_by_key(|id| protocol::cursor(id))
        else {
            return Ok(());
        };
        let events = delivery::pending(&db, project_id, oldest).await?;
        let next = if events.len() == delivery::BATCH { Duration::from_millis(200) } else { AUTH_INTERVAL };
        for row in &events {
            let event = row.project(&db, project_id, &services).await?;
            let id = protocol::cursor(&row.id);
            for (ws, socket, subscriptions, roles) in &mut active {
                if id <= protocol::cursor(&socket.after) {
                    continue;
                }
                if let Some(event) = &event
                    && let Some(payload) = event.payload(socket.user(), roles, &policy)
                {
                    let mut matches = matching_subscriptions(subscriptions, id, &event.channels, &payload);
                    if !matches.is_empty()
                        && let Some(identity) = &socket.identity
                    {
                        let Some(user) = identity.active(&db, project_id).await? else {
                            if socket.has_presence {
                                presences::release(&db, project_id, &socket.id).await?;
                            }
                            let _ = close_unauthorized(ws);
                            subscriptions.clear();
                            continue;
                        };
                        *roles = permissions::caller_roles(Some(&user))?;
                        if event.payload(socket.user(), roles, &policy).is_none() {
                            matches.clear();
                        }
                    }
                    if !matches.is_empty() {
                        let frame = json!({"type":"event","data":{"subscriptions":matches,"channels":event.channels,
                                    "events":event.events,"timestamp":row.created_at,"payload":payload}});
                        if ws.send(&frame).is_err() {
                            let _ = ws.close(Some(1011), Some("Event could not be delivered"));
                            subscriptions.clear();
                            continue;
                        }
                    }
                }
                socket.after.clone_from(&row.id);
                if ws.serialize_attachment(&socket).is_err() {
                    let _ = ws.close(Some(1011), Some("Connection unavailable"));
                }
            }
        }
        store.set_alarm(next).await?;
        Ok(())
    }
}

fn matching_subscriptions<'a>(
    subscriptions: &'a [Subscription],
    id: u64,
    channels: &[String],
    payload: &Value,
) -> Vec<&'a str> {
    subscriptions.iter().filter(|sub| sub.matches(id, channels, payload)).map(|sub| sub.id.as_str()).collect()
}

async fn authenticate(
    env: &Env,
    request: &Request,
    db: &D1Database,
    project: &str,
) -> Result<std::result::Result<(Option<SessionUser>, bool), Error>> {
    let url = request.url()?;
    let query =
        |name: &str| url.query_pairs().filter(|(key, _)| key == name).last().map(|(_, value)| value.into_owned());
    let mode = query("mode").or(request.headers().get("x-appwrite-mode")?).unwrap_or_default();
    if mode == "admin" || request.headers().get("x-appwrite-impersonate-user-id")?.is_some_and(|id| !id.is_empty()) {
        return Ok(Err(Error::policy("This Realtime authentication mode is unsupported.")));
    }
    let session = session::resolve(request, db, project).await?;
    let jwt = request.headers().get("x-appwrite-jwt")?.or_else(|| query("jwt")).filter(|value| !value.is_empty());
    let (user, legacy) = if let Some(jwt) = jwt {
        if session.is_some() {
            return Ok(Err(Error { code: 403, message: "JWT and cookie used in the same request." }));
        }
        match access::resolve_jwt(env, db, project, &jwt).await? {
            Ok(Some((user, legacy))) => (Some(user), legacy),
            Ok(None) => (None, false),
            Err(Denial::JwtInvalid) => return Ok(Err(Error::unauthorized("The JWT token is invalid."))),
            Err(_) => return Ok(Err(Error::unauthorized("Unauthorized"))),
        }
    } else {
        (session, false)
    };
    if let Some(user) = &user
        && let Some(error) = user_error(user)
    {
        return Ok(Err(error));
    }
    Ok(Ok((user, legacy)))
}

fn user_error(user: &SessionUser) -> Option<Error> {
    if user.enabled == 0 {
        return Some(Error { code: 403, message: "The current user has been blocked." });
    }
    if user.password_reset_required != 0 {
        return Some(Error { code: 412, message: "The current user requires a password reset." });
    }
    if user.has_session() && user.factors < u32::from(user.minimum_factors) {
        return Some(Error::unauthorized("More factors are required to complete the sign in process."));
    }
    None
}

pub(crate) fn upgrade(request: &Request) -> Result<bool> {
    Ok(request.headers().get("upgrade")?.is_some_and(|value| value.eq_ignore_ascii_case("websocket")))
}

fn project_id(request: &Request) -> Result<String> {
    if let Some(header) = request.headers().get("x-appwrite-project")?.filter(|header| !header.is_empty()) {
        return Ok(header);
    }
    Ok(request
        .url()?
        .query_pairs()
        .filter(|(key, _)| key == "project")
        .last()
        .map(|(_, value)| value.into_owned())
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| "console".to_owned()))
}

async fn settings(db: &D1Database, id: &str) -> Result<Option<Project>> {
    db.prepare(
        "SELECT platform_hosts AS hosts, services, auth_policy,
            coalesce(json_extract(project_metadata, '$.websocketEnabled'), 1) AS websocket_enabled
         FROM platform_projects WHERE id = ?1
        AND coalesce(json_extract(services, '$.realtime'), 1)",
    )
    .bind_refs([&D1Type::Text(id)])?
    .first(None)
    .await
}

async fn rejected_origin(
    env: &Env,
    db: &D1Database,
    request: &Request,
    id: &str,
    project: &Project,
) -> Result<Option<String>> {
    let Some(raw) = request.headers().get("origin")? else {
        return Ok(None);
    };
    let origin = crate::origin::Origin::parse(&raw);
    if origin.is_empty() {
        return Ok(None);
    }
    let mut hosts = crate::origin::deployment_hosts(env, &request.url()?);
    if let Some(extra) = crate::origin::variable(env, "_APP_CONSOLE_HOSTNAMES") {
        hosts.extend(extra.split(',').map(str::trim).filter(|host| !host.is_empty()).map(str::to_ascii_lowercase));
    }
    let client = (id != "console").then_some(id);
    if client.is_some() {
        hosts.extend(serde_json::from_str::<Vec<String>>(&project.hosts)?);
    }
    if let Some(host) = origin.host()
        && crate::project::proxy::allows_origin(env, db, host, id, false).await?
    {
        hosts.push(host.to_owned());
    }
    Ok((!origin.allowed(env, db, &hosts, client).await?).then(|| origin.denial()))
}

fn guest_key(request: &Request) -> Result<String> {
    let value = request.headers().get("CF-Connecting-IP")?.unwrap_or_default();
    let network = match value.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => ip.to_string(),
        Ok(std::net::IpAddr::V6(ip)) => format!("{:016x}/64", u128::from(ip) >> 64),
        Err(_) => "loopback".to_owned(),
    };
    Ok(session::digest(&network))
}

fn room_limit(sockets: &[WebSocket], user: &str, guest: &str, current: &str) -> Result<bool> {
    let max = if user.is_empty() { 128 } else { 32 };
    let mut active = 0usize;
    for socket in sockets {
        if let Some(socket) = socket.deserialize_attachment::<Socket>()?
            && socket.id != current
            && socket.user() == user
            && (!user.is_empty() || socket.guest == guest)
        {
            active += 1;
        }
    }
    Ok(active < max)
}

fn deny_guests(policy: &Value) -> bool {
    policy["realtimeGuests"] == true
}

async fn latest(db: &D1Database, project: &str) -> Result<String> {
    Ok(db
        .prepare("SELECT CAST(coalesce(max(id),0) AS TEXT) AS id FROM platform_outbox WHERE project_id = ?1")
        .bind_refs([&D1Type::Text(project)])?
        .first::<String>(Some("id"))
        .await?
        .unwrap_or_else(|| "0".to_owned()))
}

fn refuse(error: Error) -> Result<Response> {
    refuse_frame(error.code, error.message)
}

fn refuse_frame(code: u16, message: &str) -> Result<Response> {
    let pair = WebSocketPair::new()?;
    pair.server.accept()?;
    pair.server.send(&json!({"type":"error","data":{"code":code,"message":message}}))?;
    pair.server.close(Some(if code >= 1000 { code } else { 1008 }), Some("Connection refused"))?;
    Response::from_websocket(pair.client)
}

fn close_unauthorized(ws: &WebSocket) -> Result<()> {
    ws.send(&Error::unauthorized("The current user is not authorized to perform the requested action.").data())?;
    ws.close(Some(1008), Some("Unauthorized"))
}
