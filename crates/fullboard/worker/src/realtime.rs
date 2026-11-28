mod delivery;
pub(crate) use delivery::function_event;
mod protocol;
mod tail;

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
    /// The project's realtime settings for [`SETTINGS_TTL_MS`]: every connect,
    /// message and delivery read them from D1, which under load made a socket
    /// upgrade wait up to a minute behind D1 (production k6 run, LIM-94).
    settings: std::cell::RefCell<Option<(String, f64, Option<Project>)>>,
}

const SETTINGS_TTL_MS: f64 = 5_000.0;

#[derive(Clone, Deserialize, Serialize)]
struct Identity {
    /// The project whose session store and users hold this credential: the
    /// socket's own project, or `console` for an admin-mode console session.
    #[serde(default)]
    scope: String,
    user: String,
    session: String,
    digest: Option<String>,
    jwt_expiry: Option<String>,
    legacy: bool,
}

impl Identity {
    fn from_user(user: &SessionUser, legacy: bool) -> Self {
        Self {
            scope: user.project_id.clone(),
            user: user.user_id.clone(),
            session: user.session_id.clone(),
            digest: user.jwt_expires_at_ms.is_none().then(|| user.digest.clone()),
            jwt_expiry: user.jwt_expires_at_ms.map(|date| date.to_string()),
            legacy,
        }
    }

    fn credential_scope<'a>(&'a self, project: &'a str) -> &'a str {
        if self.scope.is_empty() { project } else { &self.scope }
    }

    async fn active(&self, db: &D1Database, project: &str) -> Result<Option<SessionUser>> {
        let expiry = self.jwt_expiry.as_deref().and_then(|date| date.parse().ok()).unwrap_or(u64::MAX);
        let scope = self.credential_scope(project);
        let user = session::resolve_jwt(db, scope, &self.user, &self.session, self.legacy, expiry).await?;
        Ok(user.filter(|user| {
            self.digest.as_deref().is_none_or(|digest| digest == user.digest) && user_error(user).is_none()
        }))
    }
}

/// The console membership that granted an admin-mode socket its access. `roles`
/// is the raw membership role list, kept so a role, team or project transfer
/// change ends the socket, as the reference closes it.
#[derive(Clone, Deserialize, Serialize)]
struct Admin {
    user: String,
    team: String,
    roles: Vec<String>,
}

#[derive(Deserialize, Serialize)]
struct Socket {
    id: String,
    project: String,
    identity: Option<Identity>,
    #[serde(default)]
    admin: Option<Admin>,
    #[serde(default)]
    impersonate: Option<String>,
    #[serde(default)]
    key: Option<String>,
    guest: String,
    #[serde(default)]
    owner: String,
    #[serde(default)]
    authenticated: bool,
    after: String,
    minute: u64,
    messages: u16,
    #[serde(default)]
    has_presence: bool,
}

impl Socket {
    /// The identity used for account channels and event audiences. An admin
    /// connection is no user of the project it administers, and an admin-mode
    /// impersonation keeps that empty subscriber id.
    fn user(&self) -> &str {
        if self.admin.is_some() || self.key.is_some() {
            return "";
        }
        self.impersonate.as_deref().unwrap_or_else(|| self.identity.as_ref().map_or("", |identity| &identity.user))
    }

    fn owner(&self) -> &str {
        if self.owner.is_empty() { self.user() } else { &self.owner }
    }
}

#[derive(Clone, Deserialize)]
struct Project {
    id: String,
    hosts: String,
    services: String,
    auth_policy: String,
    metadata: String,
    team: String,
    websocket_enabled: u8,
}

impl Project {
    fn metadata(&self) -> Result<Value> {
        Ok(serde_json::from_str(&self.metadata)?)
    }

    /// The read roles the project itself grants, used as the audience of a
    /// standard-key admin socket: a key is a project credential, so it may see
    /// what the project's own read permissions expose.
    fn read_roles(&self) -> Result<Vec<String>> {
        let metadata = self.metadata()?;
        let mut roles = vec!["any".to_owned()];
        for permission in metadata["$permissions"].as_array().into_iter().flatten() {
            let Some(permission) = permission.as_str() else { continue };
            let Some((action, role)) = permission.split_once("(\"") else { continue };
            let Some(role) = role.strip_suffix("\")") else { continue };
            if action == "read" && !roles.iter().any(|existing| existing == role) {
                roles.push(role.to_owned());
            }
        }
        Ok(roles)
    }

    /// The REST admin-mode project read check: a confirmed membership is not
    /// enough when its only role belongs to another project.
    fn permits_read(&self, raw_roles: &[String]) -> Result<bool> {
        let metadata = self.metadata()?;
        let Some(permissions) = metadata["$permissions"].as_array() else {
            return Ok(raw_roles.iter().any(|role| {
                matches!(role.as_str(), "owner" | "admin" | "developer")
                    || role.strip_prefix("project-").and_then(|rest| rest.rsplit_once('-')).is_some_and(
                        |(project, role)| project == self.id && matches!(role, "owner" | "admin" | "developer"),
                    )
            }));
        };
        for permission in permissions {
            let Some(permission) = permission.as_str() else { continue };
            let Some((action, role)) = permission.split_once("(\"") else { continue };
            let Some(role) = role.strip_suffix("\")") else { continue };
            if action != "read" {
                continue;
            }
            if role == "any" || raw_roles.iter().any(|value| value == role) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// What one socket is allowed to see, recomputed from the database before every
/// delivery so a revoked session, membership or key stops events immediately.
struct Viewer {
    session: Option<SessionUser>,
    subscriber: String,
    roles: Vec<String>,
    guest: bool,
}

/// The result of connection authentication, before the socket is created.
struct Authentication {
    identity: Option<Identity>,
    admin: Option<Admin>,
    impersonate: Option<String>,
    key: Option<String>,
    profile: Option<Value>,
    owner: String,
    authenticated: bool,
    roles: Vec<String>,
}

impl Authentication {
    fn subscriber(&self) -> &str {
        if self.admin.is_some() || self.key.is_some() {
            ""
        } else {
            self.impersonate.as_deref().unwrap_or_else(|| self.identity.as_ref().map_or("", |identity| &identity.user))
        }
    }

    fn privileged(&self) -> bool {
        self.key.is_some() || self.roles.iter().any(|role| matches!(role.as_str(), "owner" | "admin" | "developer"))
    }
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
        Self { state, env, serial: Mutex::new(()), settings: std::cell::RefCell::new(None) }
    }

    async fn fetch(&self, request: Request) -> Result<Response> {
        match (request.method(), request.path().as_str()) {
            // `connect_socket` takes the serial lock itself, after its read-only checks.
            (Method::Get, URL) if upgrade(&request)? => self.connect_socket(&request).await,
            (Method::Post, PULSE) => {
                let _lock = self.serial.lock().await;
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
        let Some(project) = self.project_settings(&db, &socket.project).await? else {
            return close_unauthorized(&ws);
        };
        let Some(viewer) = self.viewer(&db, &socket.project, &project, &socket).await? else {
            return close_unauthorized(&ws);
        };
        let policy: Value = serde_json::from_str(&project.auth_policy)?;
        let inner = self.handle_frame(&db, &mut socket, frame, &viewer, &policy).await?;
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

    async fn websocket_close(&self, ws: WebSocket, code: usize, reason: String, _clean: bool) -> Result<()> {
        let _lock = self.serial.lock().await;
        self.release_socket(&ws).await?;
        // Complete the closing handshake: echo the client's code, or 1000 when it
        // sent none or a code a server may not send. Without the reply a client
        // that closes cleanly sees an abnormal 1006 after its close timeout.
        let code = match code {
            1000..=1003 | 1007..=1014 | 3000..=4999 => code as u16,
            _ => 1000,
        };
        // The runtime may already have answered the close frame; nothing is left to do then.
        let _ = ws.close(Some(code), Some(reason));
        Ok(())
    }

    async fn websocket_error(&self, ws: WebSocket, _error: worker::Error) -> Result<()> {
        let _lock = self.serial.lock().await;
        self.release_socket(&ws).await?;
        ws.close(Some(1011), Some("Connection unavailable"))
    }
}

impl Realtime {
    /// [`settings`] through the object's short-lived copy.
    async fn project_settings(&self, db: &D1Database, id: &str) -> Result<Option<Project>> {
        let now = Date::now().as_millis() as f64;
        if let Some((cached, expires, project)) = self.settings.borrow().as_ref()
            && cached == id
            && *expires > now
        {
            return Ok(project.clone());
        }
        let project = settings(db, id).await?;
        *self.settings.borrow_mut() = Some((id.to_owned(), now + SETTINGS_TTL_MS, project.clone()));
        Ok(project)
    }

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
        let Some(project) = self.project_settings(&db, &id).await? else {
            return refuse(Error::policy("Missing or unknown project ID"));
        };
        let admin_mode = admin_requested(request)?;
        let authentication = match authenticate(&self.env, request, &db, &id, &project).await? {
            Ok(authentication) => authentication,
            Err(error) => return refuse(error),
        };
        if project.websocket_enabled == 0 && !authentication.privileged() {
            return refuse(Error {
                code: 403,
                message: "The requested API is disabled. You can enable the API from the Appwrite console.",
            });
        }
        if let Some(message) = rejected_origin(&self.env, &db, request, &id, &project, admin_mode).await? {
            return refuse_frame(1008, &message);
        }
        // Everything above only reads D1. Connections wait for each other, and
        // for event pulses, from here on only: the room limits, the delivery
        // cursor and the accepted socket must be decided one at a time.
        let _lock = self.serial.lock().await;
        let user_id = authentication.subscriber().to_owned();
        let guest = guest_key(request)?;
        let room = self.state.get_websockets();
        if room.len() >= PROJECT_CONNECTIONS || !room_limit(&room, &authentication.owner, &guest, "")? {
            return refuse(Error::policy("Too many open connections. Close an existing connection and try again."));
        }
        let (channels, slots) = match protocol::url_subscriptions(&request.url()?, &user_id) {
            Ok(data) => data,
            Err(error) => return refuse(error),
        };
        if let Some(error) = tail_refusal(&channels, authentication.admin.is_some(), &id) {
            return refuse(error);
        }
        let policy: Value = serde_json::from_str(&project.auth_policy)?;
        if !authentication.authenticated && !channels.is_empty() && deny_guests(&policy) {
            return refuse(Error::policy("This project does not allow guests to subscribe. Sign in first."));
        }
        let after = latest(&db, &id).await?;
        let mut subscriptions = Vec::new();
        let mut mapping = BTreeMap::new();
        for (index, (channels, queries)) in slots {
            let subscription_id = identifiers::unique()?;
            let subscription = match Subscription::new(subscription_id.clone(), channels, queries, &user_id, &after) {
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
            identity: authentication.identity,
            admin: authentication.admin,
            impersonate: authentication.impersonate,
            key: authentication.key,
            guest,
            owner: authentication.owner,
            authenticated: authentication.authenticated,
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
        pair.server.send(
            &json!({"type":"connected","data":{"channels":channels,"subscriptions":ids,"user":authentication.profile}}),
        )?;
        Response::from_websocket(pair.client)
    }

    async fn handle_frame(
        &self,
        db: &D1Database,
        socket: &mut Socket,
        frame: Frame,
        viewer: &Viewer,
        policy: &Value,
    ) -> Result<std::result::Result<Value, Error>> {
        let store = self.state.storage();
        let mut subscriptions = store.get::<Vec<Subscription>>(&socket.id).await?.unwrap_or_default();
        match frame.kind.as_str() {
            "ping" => return Ok(Ok(json!({"type":"pong"}))),
            "subscribe" => {
                if viewer.guest && deny_guests(policy) {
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
                    if let Some(error) = tail_refusal(&add.channels, socket.admin.is_some(), &socket.project) {
                        return Ok(Err(error));
                    }
                    let validated =
                        match Subscription::new(id.clone(), add.channels, add.queries, &viewer.subscriber, &from) {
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
                        *current = match Subscription::new(id, raw, validated.queries, &viewer.subscriber, &from) {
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
                if socket.impersonate.is_some() {
                    return Ok(Err(Error::invalid("Cannot re-authenticate on an impersonated connection.")));
                }
                if socket.admin.is_some() || socket.key.is_some() {
                    return Ok(Err(Error::invalid("Cannot re-authenticate on an admin-mode connection.")));
                }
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
                    // A tail is console-only and this connection is now a
                    // project viewer, so the tail cannot survive the change.
                    subscription.raw_channels.retain(|channel| tail::project(channel).is_none());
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
                socket.owner = user.user_id.clone();
                socket.authenticated = true;
                socket.identity = Some(Identity::from_user(&user, false));
                socket.after = from;
                let profile: Value = serde_json::from_str(&user.account_profile)?;
                Ok(Ok(json!({"type":"response","data":{"to":"authentication","success":true,"user":profile}})))
            }
            "presence" => {
                let (Some(session), false) = (viewer.session.as_ref(), viewer.subscriber.is_empty()) else {
                    return Ok(Err(Error::unauthorized("User must be authorized")));
                };
                if socket.project == "console" {
                    return Ok(Err(Error::policy("Presence requires a project context.")));
                }
                Ok(match presences::socket_upsert(db, session, &socket.id, frame.data).await? {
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
        let Some(project) = self.project_settings(&db, project_id).await? else {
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
            let Some(viewer) = self.viewer(&db, project_id, &project, &socket).await? else {
                if socket.has_presence {
                    presences::release(&db, project_id, &socket.id).await?;
                }
                let _ = close_unauthorized(&ws);
                continue;
            };
            let mut subscriptions = store.get::<Vec<Subscription>>(&socket.id).await?.unwrap_or_default();
            if viewer.guest && deny_guests(&policy) && !subscriptions.is_empty() {
                subscriptions.clear();
                store.put(&socket.id, &subscriptions).await?;
            }
            active.push((ws, socket, subscriptions, viewer));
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
        // One chunk per (socket, subscription) for this pass, flushed through the
        // reference's batching frame after the ordinary frames.
        let mut tails = BTreeMap::<(usize, usize), Vec<Value>>::new();
        for row in &events {
            let event = row.project(&db, project_id, &services).await?;
            let id = protocol::cursor(&row.id);
            let metadata = active
                .iter()
                .any(|(_, socket, subscriptions, _)| {
                    socket.admin.is_some() && subscriptions.iter().any(|sub| sub.tails(project_id))
                })
                .then(|| tail::metadata(row))
                .flatten();
            for (index, (ws, socket, subscriptions, viewer)) in active.iter_mut().enumerate() {
                if id <= protocol::cursor(&socket.after) {
                    continue;
                }
                if let Some(event) = &event
                    && let Some(payload) = event.payload(socket.user(), &viewer.roles, &policy)
                {
                    let mut matches = matching_subscriptions(subscriptions, id, &event.channels, &payload);
                    if !matches.is_empty() {
                        let Some(current) = self.viewer(&db, project_id, &project, socket).await? else {
                            if socket.has_presence {
                                presences::release(&db, project_id, &socket.id).await?;
                            }
                            let _ = close_unauthorized(ws);
                            subscriptions.clear();
                            continue;
                        };
                        *viewer = current;
                        if event.payload(socket.user(), &viewer.roles, &policy).is_none() {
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
                // The tail is a project-wide stream: it does not depend on the
                // payload's audience, so a row whose ACL no longer resolves (or
                // a schema/functions row, which the project projection skips)
                // still reaches an authorized tail.
                if let Some(metadata) = &metadata
                    && socket.admin.is_some()
                {
                    for (slot, subscription) in subscriptions.iter().enumerate() {
                        if subscription.tails(project_id) && subscription.filters_match(metadata) {
                            tails.entry((index, slot)).or_default().push(metadata.clone());
                        }
                    }
                }
                socket.after.clone_from(&row.id);
                if ws.serialize_attachment(&socket).is_err() {
                    let _ = ws.close(Some(1011), Some("Connection unavailable"));
                }
            }
        }
        for ((index, slot), payload) in tails {
            let (ws, _socket, subscriptions, _) = &mut active[index];
            let Some(subscription) = subscriptions.get(slot) else { continue };
            let frame = tail::frame(project_id, &subscription.id, &payload);
            if ws.send(&frame).is_err() {
                let _ = ws.close(Some(1011), Some("Event could not be delivered"));
                subscriptions.clear();
            }
        }
        store.set_alarm(next).await?;
        Ok(())
    }

    /// Recomputes the socket's authorization. A `None` answer means the
    /// credential or membership behind it was revoked and the socket must close.
    async fn viewer(
        &self,
        db: &D1Database,
        project_id: &str,
        project: &Project,
        socket: &Socket,
    ) -> Result<Option<Viewer>> {
        if let Some(digest) = &socket.key {
            let Some(scopes) = access::key_scopes(db, project_id, digest).await? else {
                return Ok(None);
            };
            if !scopes.iter().any(|scope| admin_read_scope(scope)) {
                return Ok(None);
            }
            return Ok(Some(Viewer {
                session: None,
                subscriber: String::new(),
                roles: project.read_roles()?,
                guest: false,
            }));
        }
        let Some(identity) = &socket.identity else {
            return Ok(Some(Viewer {
                session: None,
                subscriber: String::new(),
                roles: permissions::caller_roles(None)?,
                guest: true,
            }));
        };
        let Some(caller) = identity.active(db, project_id).await? else {
            return Ok(None);
        };
        if let Some(target_id) = &socket.impersonate {
            if !impersonator(&caller) || caller.session_id.is_empty() {
                return Ok(None);
            }
            let scope = identity.credential_scope(project_id);
            let Some(target) = session::resolve_user(db, scope, target_id).await? else {
                return Ok(None);
            };
            if target.enabled == 0 {
                return Ok(None);
            }
            if let Some(admin) = &socket.admin {
                if admin.team.is_empty() || project.team != admin.team {
                    return Ok(None);
                }
                let Some(roles) = membership_roles(db, &admin.team, &target.user_id).await? else {
                    return Ok(None);
                };
                if roles != admin.roles || !project.permits_read(&project_read_roles(&admin.team, &roles))? {
                    return Ok(None);
                }
                return Ok(Some(Viewer {
                    session: Some(target),
                    subscriber: String::new(),
                    roles: admin_roles(project_id, &roles),
                    guest: false,
                }));
            }
            let subscriber = target.user_id.clone();
            let roles = permissions::caller_roles(Some(&target))?;
            return Ok(Some(Viewer { session: Some(target), subscriber, roles, guest: false }));
        }
        if let Some(admin) = &socket.admin {
            if admin.user != caller.user_id || admin.team.is_empty() || project.team != admin.team {
                return Ok(None);
            }
            let Some(roles) = membership_roles(db, &admin.team, &caller.user_id).await? else {
                return Ok(None);
            };
            if roles != admin.roles || !project.permits_read(&project_read_roles(&admin.team, &roles))? {
                return Ok(None);
            }
            return Ok(Some(Viewer {
                session: Some(caller),
                subscriber: String::new(),
                roles: admin_roles(project_id, &roles),
                guest: false,
            }));
        }
        let subscriber = caller.user_id.clone();
        let roles = permissions::caller_roles(Some(&caller))?;
        Ok(Some(Viewer { session: Some(caller), subscriber, roles, guest: false }))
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
    settings: &Project,
) -> Result<std::result::Result<Authentication, Error>> {
    let impersonate = impersonate_id(request)?;
    if admin_requested(request)? && project != "console" {
        let (caller, legacy) = match credential(env, request, db, "console").await? {
            Ok(credential) => credential,
            Err(error) => return Ok(Err(error)),
        };
        return match caller {
            Some(caller) => admin_authentication(db, project, settings, caller, legacy, impersonate).await,
            None if request.headers().get("x-appwrite-key")?.is_some_and(|key| !key.is_empty()) => {
                key_authentication(env, request, db, project, settings, impersonate).await
            }
            None => Ok(Err(unauthorized())),
        };
    }
    let (caller, legacy) = match credential(env, request, db, project).await? {
        Ok(credential) => credential,
        Err(error) => return Ok(Err(error)),
    };
    match (caller, impersonate) {
        (Some(caller), Some(target)) => impersonate_authentication(db, project, caller, legacy, &target).await,
        (Some(caller), None) => default_authentication(Some(caller), legacy),
        (None, _) => default_authentication(None, false),
    }
}

async fn credential(
    env: &Env,
    request: &Request,
    db: &D1Database,
    scope: &str,
) -> Result<std::result::Result<(Option<SessionUser>, bool), Error>> {
    let session = session::resolve(request, db, scope).await?;
    let jwt = request
        .headers()
        .get("x-appwrite-jwt")?
        .or_else(|| query_value(request, "jwt"))
        .filter(|value| !value.is_empty());
    let (user, legacy) = if let Some(jwt) = jwt {
        if session.is_some() {
            return Ok(Err(Error { code: 403, message: "JWT and cookie used in the same request." }));
        }
        match access::resolve_jwt(env, db, scope, &jwt).await? {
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

fn default_authentication(
    user: Option<SessionUser>,
    legacy: bool,
) -> Result<std::result::Result<Authentication, Error>> {
    match user {
        Some(user) => {
            let profile = profile(&user)?;
            let owner = user.user_id.clone();
            Ok(Ok(Authentication {
                identity: Some(Identity::from_user(&user, legacy)),
                admin: None,
                impersonate: None,
                key: None,
                profile: Some(profile),
                owner,
                authenticated: true,
                roles: permissions::caller_roles(Some(&user))?,
            }))
        }
        None => Ok(Ok(Authentication {
            identity: None,
            admin: None,
            impersonate: None,
            key: None,
            profile: None,
            owner: String::new(),
            authenticated: false,
            roles: permissions::caller_roles(None)?,
        })),
    }
}

async fn impersonate_authentication(
    db: &D1Database,
    project: &str,
    caller: SessionUser,
    legacy: bool,
    target: &str,
) -> Result<std::result::Result<Authentication, Error>> {
    if !impersonator(&caller) {
        return default_authentication(Some(caller), legacy);
    }
    if let Some(error) = session_error(&caller) {
        return Ok(Err(error));
    }
    let scope = if project == "console" { "console" } else { project };
    let Some(target) = session::resolve_user(db, scope, target).await? else {
        return Ok(Err(unauthorized()));
    };
    if target.enabled == 0 {
        return Ok(Err(Error { code: 403, message: "The current user has been blocked." }));
    }
    let subscriber = target.user_id.clone();
    let roles = permissions::caller_roles(Some(&target))?;
    let profile = profile(&target)?;
    Ok(Ok(Authentication {
        identity: Some(Identity::from_user(&caller, legacy)),
        admin: None,
        impersonate: Some(subscriber.clone()),
        key: None,
        profile: Some(profile),
        owner: subscriber,
        authenticated: true,
        roles,
    }))
}

async fn admin_authentication(
    db: &D1Database,
    project: &str,
    settings: &Project,
    caller: SessionUser,
    legacy: bool,
    impersonate: Option<String>,
) -> Result<std::result::Result<Authentication, Error>> {
    let impersonate = if impersonator(&caller) { impersonate } else { None };
    if let Some(target) = impersonate {
        if let Some(error) = session_error(&caller) {
            return Ok(Err(error));
        }
        let Some(target) = session::resolve_user(db, "console", &target).await? else {
            return Ok(Err(unauthorized()));
        };
        if target.enabled == 0 {
            return Ok(Err(Error { code: 403, message: "The current user has been blocked." }));
        }
        let Some(roles) = membership_roles(db, &settings.team, &target.user_id).await? else {
            return Ok(Err(unauthorized()));
        };
        if !settings.permits_read(&project_read_roles(&settings.team, &roles))? {
            return Ok(Err(project_not_found()));
        }
        let admin = Admin { user: target.user_id.clone(), team: settings.team.clone(), roles };
        let profile = profile(&target)?;
        let owner = target.user_id.clone();
        return Ok(Ok(Authentication {
            identity: Some(Identity::from_user(&caller, legacy)),
            admin: Some(admin.clone()),
            impersonate: Some(target.user_id),
            key: None,
            profile: Some(profile),
            owner,
            authenticated: true,
            roles: admin_roles(project, &admin.roles),
        }));
    }
    let Some(roles) = membership_roles(db, &settings.team, &caller.user_id).await? else {
        return Ok(Err(unauthorized()));
    };
    if !settings.permits_read(&project_read_roles(&settings.team, &roles))? {
        return Ok(Err(project_not_found()));
    }
    let admin = Admin { user: caller.user_id.clone(), team: settings.team.clone(), roles };
    let profile = profile(&caller)?;
    let owner = caller.user_id.clone();
    Ok(Ok(Authentication {
        identity: Some(Identity::from_user(&caller, legacy)),
        admin: Some(admin.clone()),
        impersonate: None,
        key: None,
        profile: Some(profile),
        owner,
        authenticated: true,
        roles: admin_roles(project, &admin.roles),
    }))
}

async fn key_authentication(
    env: &Env,
    request: &Request,
    db: &D1Database,
    project: &str,
    settings: &Project,
    impersonate: Option<String>,
) -> Result<std::result::Result<Authentication, Error>> {
    if impersonate.is_some() {
        return Ok(Err(Error::unauthorized("More factors are required to complete the sign in process.")));
    }
    let (digest, scopes) = match access::resolve_standard_key(env, db, request, project).await? {
        Ok(key) => key,
        Err(denial) => return Ok(Err(key_error(denial))),
    };
    if !scopes.iter().any(|scope| admin_read_scope(scope)) {
        return Ok(Err(unauthorized()));
    }
    Ok(Ok(Authentication {
        identity: None,
        admin: None,
        impersonate: None,
        key: Some(digest.clone()),
        profile: None,
        owner: format!("key:{digest}"),
        authenticated: true,
        roles: settings.read_roles()?,
    }))
}

fn key_error(denial: Denial) -> Error {
    match denial {
        Denial::KeyExpired => Error {
            code: 401,
            message: "The project key has expired. Please generate a new key using the Appwrite console.",
        },
        Denial::ProjectHeaderRequired => Error {
            code: 403,
            message: "When using project API key, make sure to pass x-appwrite-project header with your project ID.",
        },
        Denial::ServiceDisabled => Error {
            code: 403,
            message: "The requested service is disabled. You can enable the service from the Appwrite console.",
        },
        Denial::ApiDisabled => Error {
            code: 403,
            message: "The requested API is disabled. You can enable the API from the Appwrite console.",
        },
        _ => unauthorized(),
    }
}

fn unauthorized() -> Error {
    Error::unauthorized("The current user is not authorized to perform the requested action.")
}

fn project_not_found() -> Error {
    Error {
        code: 404,
        message: "Project with the requested ID could not be found. Please check the value of the X-Appwrite-Project header to ensure the correct project ID is being used.",
    }
}

fn session_error(user: &SessionUser) -> Option<Error> {
    (user.session_id.is_empty() || user.factors < u32::from(user.minimum_factors))
        .then(|| Error::unauthorized("More factors are required to complete the sign in process."))
}

fn profile(user: &SessionUser) -> Result<Value> {
    Ok(serde_json::from_str(&user.account_profile)?)
}

fn impersonator(user: &SessionUser) -> bool {
    user.enabled != 0
        && serde_json::from_str::<Value>(&user.account_profile)
            .ok()
            .and_then(|profile| profile["impersonator"].as_bool())
            == Some(true)
}

async fn membership_roles(db: &D1Database, team: &str, user: &str) -> Result<Option<Vec<String>>> {
    if team.is_empty() {
        return Ok(None);
    }
    let roles = db
        .prepare(
            "SELECT roles FROM platform_memberships
             WHERE project_id='console' AND team_id=?1 AND user_id=?2 AND confirmed=1
             LIMIT 1",
        )
        .bind_refs([team, user].map(D1Type::Text).iter())?
        .first::<String>(Some("roles"))
        .await?;
    Ok(roles.and_then(|roles| serde_json::from_str::<Vec<String>>(&roles).ok()).filter(|roles| !roles.is_empty()))
}

/// Mirrors the reference's admin role derivation: a team-wide role stays as is,
/// a role scoped to this project loses its `project-{id}-` prefix.
fn admin_roles(project: &str, raw: &[String]) -> Vec<String> {
    let mut roles = Vec::new();
    for role in raw {
        let derived = match role.strip_prefix("project-").map(|rest| rest.rsplit_once('-')) {
            Some(Some((id, role))) if id == project => Some(role),
            Some(_) => None,
            None => Some(role.as_str()),
        };
        if let Some(role) = derived
            && !roles.iter().any(|existing| existing == role)
        {
            roles.push(role.to_owned());
        }
    }
    roles
}

/// The console member's roles as they appear in a project's read permissions.
/// Console identity roles (`user:{id}`, `users`) are deliberately absent so a
/// console user that shares an id with a project user gains nothing here.
fn project_read_roles(team: &str, raw: &[String]) -> Vec<String> {
    let mut roles = Vec::new();
    if !team.is_empty() {
        roles.push(format!("team:{team}"));
    }
    for role in raw {
        if !roles.iter().any(|existing| existing == role) {
            roles.push(role.clone());
        }
        if !team.is_empty() {
            let scoped = format!("team:{team}/{role}");
            if !roles.contains(&scoped) {
                roles.push(scoped);
            }
        }
    }
    roles
}

fn admin_read_scope(scope: &str) -> bool {
    matches!(
        scope,
        "documents.read"
            | "rows.read"
            | "files.read"
            | "users.read"
            | "teams.read"
            | "presences.read"
            | "databases.read"
            | "collections.read"
            | "tables.read"
            | "buckets.read"
            | "messages.read"
            | "topics.read"
            | "executions.read"
            | "providers.read"
            | "subscribers.read"
            | "documentsdb.documents.read"
            | "vectorsdb.documents.read"
    )
}

fn admin_requested(request: &Request) -> Result<bool> {
    let mode = query_value(request, "mode").or(request.headers().get("x-appwrite-mode")?).unwrap_or_default();
    Ok(mode == "admin")
}

fn impersonate_id(request: &Request) -> Result<Option<String>> {
    Ok(request
        .headers()
        .get("x-appwrite-impersonate-user-id")?
        .filter(|id| !id.is_empty())
        .or_else(|| query_value(request, "impersonateuserid"))
        .or_else(|| query_value(request, "impersonateUserId"))
        .filter(|id| !id.is_empty()))
}

fn query_value(request: &Request, name: &str) -> Option<String> {
    request.url().ok()?.query_pairs().filter(|(key, _)| key == name).last().map(|(_, value)| value.into_owned())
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
        "SELECT id, platform_hosts AS hosts, services, auth_policy, project_metadata AS metadata,
            coalesce(json_extract(project_metadata, '$.teamId'), '') AS team,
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
    admin: bool,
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
    // Admin mode carries the console session, so only console hosts may use it:
    // project web platforms and custom schemes stay out of its origin policy.
    let client = (!admin && id != "console").then_some(id);
    if client.is_some() {
        hosts.extend(serde_json::from_str::<Vec<String>>(&project.hosts)?);
    }
    if let Some(host) = origin.host()
        && crate::project::proxy::allows_origin(env, db, host, id, admin).await?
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

fn room_limit(sockets: &[WebSocket], owner: &str, guest: &str, current: &str) -> Result<bool> {
    let max = if owner.is_empty() { 128 } else { 32 };
    let mut active = 0usize;
    for socket in sockets {
        if let Some(socket) = socket.deserialize_attachment::<Socket>()?
            && socket.id != current
            && socket.owner() == owner
            && (!owner.is_empty() || socket.guest == guest)
        {
            active += 1;
        }
    }
    Ok(active < max)
}

fn deny_guests(policy: &Value) -> bool {
    policy["realtimeGuests"] == true
}

/// Refuses a `console.tail.<projectId>` channel unless the connection is an
/// admin-mode console session on that same project.
///
/// Admin mode already required a confirmed membership and the project's read
/// permission to open the socket, and `viewer` recomputes both (with the
/// project's team) before every delivery, so a removed membership, a role
/// change or a project transfer ends the tail with the socket. A Durable Object
/// owns one project's outbox, so a tail can only ever name the socket's own
/// project: a console socket cannot read another project's stream through it.
fn tail_refusal(channels: &[String], admin: bool, project: &str) -> Option<Error> {
    for channel in channels {
        let Some(target) = tail::project(channel) else { continue };
        if !admin {
            return Some(Error::policy("Console live tail is only available on an authorized console connection."));
        }
        if target != project {
            return Some(Error::policy("Console live tail is only available for the connection's own project."));
        }
    }
    None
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
