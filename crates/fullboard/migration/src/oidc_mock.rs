//! Development-only mock OpenID Connect provider used by the auth proofs.
//!
//! The provider is a self-contained loopback authorization server: discovery,
//! authorization code with PKCE, token exchange, refresh rotation, UserInfo, a
//! JWKS document and RS256 ID tokens. Codes and tokens live in memory inside
//! the serving thread, so a proof can spawn one, drive the candidate through a
//! real authorization flow and drop it without a database, an upstream network
//! or a secret.
//!
//! Endpoints, relative to [`Server::origin`]:
//!
//! * `GET      /v1/mock/tests/general/oauth2/.well-known/openid-configuration`
//! * `GET      /v1/mock/tests/general/oauth2/oidc/.well-known/openid-configuration`
//! * `GET      /v1/mock/tests/general/oauth2/.well-known/oauth-authorization-server`
//! * `GET      /v1/mock/tests/general/oauth2/oidc/authorize`
//! * `POST     /v1/mock/tests/general/oauth2/oidc/token`
//! * `GET|POST /v1/mock/tests/general/oauth2/oidc/userinfo`
//! * `GET      /v1/mock/tests/general/oauth2/jwks`
//!
//! The signing key is the committed synthetic RSA fixture the passkey proofs
//! already use (`fixtures/synthetic-passkey-rs256.pk8`); it is public test
//! material, never a credential. [`write_key`] remains the `oidc-mock-jwk` CLI
//! fixture consumed by the Worker's `_APP_MOCK_OIDC_PRIVATE_JWK`.

use std::{
    collections::BTreeMap,
    io::Write,
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use rsa::{
    BigUint, RsaPrivateKey, RsaPublicKey,
    pkcs1v15::{Signature as RsaSignature, SigningKey, VerifyingKey},
    pkcs8::DecodePrivateKey,
    signature::{SignatureEncoding, Signer, Verifier},
    traits::{PrivateKeyParts, PublicKeyParts},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{Result, loopback_http, write_record};

/// OpenID Connect discovery document.
pub const DISCOVERY_PATH: &str = "/v1/mock/tests/general/oauth2/.well-known/openid-configuration";
/// Alias the Worker mock also serves for the discovery document.
pub const DISCOVERY_ALIAS_PATH: &str = "/v1/mock/tests/general/oauth2/oidc/.well-known/openid-configuration";
/// OAuth 2.0 authorization server metadata.
pub const OAUTH_DISCOVERY_PATH: &str = "/v1/mock/tests/general/oauth2/.well-known/oauth-authorization-server";
/// Authorization endpoint.
pub const AUTHORIZE_PATH: &str = "/v1/mock/tests/general/oauth2/oidc/authorize";
/// Token endpoint.
pub const TOKEN_PATH: &str = "/v1/mock/tests/general/oauth2/oidc/token";
/// UserInfo endpoint.
pub const USERINFO_PATH: &str = "/v1/mock/tests/general/oauth2/oidc/userinfo";
/// JSON Web Key Set endpoint.
pub const JWKS_PATH: &str = "/v1/mock/tests/general/oauth2/jwks";

/// Client ID registered by [`Config::default`].
pub const DEFAULT_CLIENT_ID: &str = "mock-oidc-client";
/// Client secret registered by [`Config::default`].
pub const DEFAULT_CLIENT_SECRET: &str = "mock-oidc-secret";
/// Redirect URI registered by [`Config::default`].
pub const DEFAULT_REDIRECT_URI: &str = "http://127.0.0.1/callback";
/// Subject returned by [`Config::default`].
pub const DEFAULT_SUBJECT: &str = "mock-oidc-subject";

/// A client registered with the mock provider.
#[derive(Clone, Debug)]
pub struct Client {
    pub id: String,
    /// Empty for a public client, which must use PKCE.
    pub secret: String,
    pub redirect_uris: Vec<String>,
}

impl Client {
    pub fn confidential(id: &str, secret: &str, redirect_uris: &[&str]) -> Self {
        Self {
            id: id.to_owned(),
            secret: secret.to_owned(),
            redirect_uris: redirect_uris.iter().map(|uri| (*uri).to_owned()).collect(),
        }
    }

    /// A public client has no secret and must send a PKCE challenge.
    pub fn public(id: &str, redirect_uris: &[&str]) -> Self {
        Self::confidential(id, "", redirect_uris)
    }
}

/// The synthetic identity the provider signs and serves.
#[derive(Clone, Debug)]
pub struct User {
    pub subject: String,
    pub name: String,
    pub email: String,
    pub email_verified: bool,
    pub picture: String,
}

impl Default for User {
    fn default() -> Self {
        Self {
            subject: DEFAULT_SUBJECT.to_owned(),
            name: "Mock OIDC User".to_owned(),
            email: "mock-oidc@example.test".to_owned(),
            email_verified: true,
            picture: "http://127.0.0.1/avatar.png".to_owned(),
        }
    }
}

/// Provider configuration. All lifetimes are in seconds.
#[derive(Clone, Debug)]
pub struct Config {
    pub clients: Vec<Client>,
    pub user: User,
    pub code_ttl: u64,
    pub access_ttl: u64,
    pub refresh_ttl: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            clients: vec![Client::confidential(
                DEFAULT_CLIENT_ID,
                DEFAULT_CLIENT_SECRET,
                &[DEFAULT_REDIRECT_URI],
            )],
            user: User::default(),
            code_ttl: 300,
            access_ttl: 3600,
            refresh_ttl: 86_400,
        }
    }
}

impl Config {
    /// A single confidential client with one registered redirect URI.
    pub fn for_client(id: &str, secret: &str, redirect_uri: &str) -> Self {
        Self {
            clients: vec![Client::confidential(id, secret, &[redirect_uri])],
            ..Self::default()
        }
    }

    fn validate(&self) -> Result<()> {
        if self.clients.is_empty() {
            return Err("the mock OIDC provider needs at least one client".into());
        }
        for client in &self.clients {
            if client.id.is_empty() || client.id.chars().count() > 256 {
                return Err("the mock OIDC client ID must contain between 1 and 256 characters".into());
            }
            if client.secret.chars().count() > 256 {
                return Err("the mock OIDC client secret is too long".into());
            }
            if client.redirect_uris.is_empty() {
                return Err(format!("the mock OIDC client {} needs a redirect URI", client.id).into());
            }
            for redirect in &client.redirect_uris {
                if !valid_redirect(redirect) {
                    return Err(format!("invalid mock OIDC redirect URI: {redirect}").into());
                }
            }
        }
        if self.user.subject.is_empty() || self.user.name.is_empty() || self.user.email.is_empty() {
            return Err("the mock OIDC user needs a subject, name and e-mail".into());
        }
        if self.code_ttl == 0 || self.access_ttl == 0 || self.refresh_ttl == 0 {
            return Err("mock OIDC token lifetimes must be positive".into());
        }
        Ok(())
    }
}

/// A running provider. Dropping it stops the serving thread.
pub struct Server {
    origin: String,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// Absolute URL for a provider path such as [`AUTHORIZE_PATH`].
    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.origin)
    }

    pub fn discovery_url(&self) -> String {
        self.url(DISCOVERY_PATH)
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Spawn a provider on an ephemeral IPv4 loopback port with the default client.
pub fn spawn() -> Result<Server> {
    spawn_with(Config::default())
}

/// Spawn a provider on an ephemeral IPv4 loopback port with `config`.
pub fn spawn_with(config: Config) -> Result<Server> {
    spawn_on(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)), config)
}

/// Spawn a provider on an explicit loopback address.
pub fn spawn_on(address: SocketAddr, config: Config) -> Result<Server> {
    if !address.ip().is_loopback() {
        return Err("the mock OIDC provider only binds a loopback address".into());
    }
    config.validate()?;
    let listener = TcpListener::bind(address)?;
    listener.set_nonblocking(true)?;
    let origin = format!("http://{}", listener.local_addr()?);
    let state = Arc::new(Mutex::new(State::new(config, origin.clone())?));
    let stop = Arc::new(AtomicBool::new(false));
    let serving_stop = Arc::clone(&stop);
    let serving_state = Arc::clone(&state);
    let thread = thread::Builder::new()
        .name("mock-oidc-provider".to_owned())
        .spawn(move || serve(listener, serving_state, serving_stop))?;
    Ok(Server { origin, stop, thread: Some(thread) })
}

struct State {
    origin: String,
    config: Config,
    codes: BTreeMap<String, Code>,
    access: BTreeMap<String, Access>,
    refresh: BTreeMap<String, Refresh>,
    signing: SigningKey<Sha256>,
    public: RsaPublicKey,
    kid: String,
    counter: u64,
}

struct Code {
    client: String,
    redirect: String,
    scope: String,
    nonce: String,
    challenge: String,
    method: String,
    subject: String,
    expires: u64,
}

struct Access {
    scope: String,
    subject: String,
    expires: u64,
}

struct Refresh {
    client: String,
    scope: String,
    subject: String,
    expires: u64,
    pkce: bool,
}

impl State {
    fn new(config: Config, origin: String) -> Result<Self> {
        let key = private_key()?;
        let public = RsaPublicKey::from(&key);
        let fingerprint = format!("{:x}", Sha256::digest(public.n().to_bytes_be()));
        let kid = fingerprint[..16].to_owned();
        Ok(Self {
            origin,
            config,
            codes: BTreeMap::new(),
            access: BTreeMap::new(),
            refresh: BTreeMap::new(),
            signing: SigningKey::<Sha256>::new(key),
            public,
            kid,
            counter: 0,
        })
    }

    fn opaque(&mut self, prefix: &str) -> String {
        self.counter += 1;
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |duration| duration.as_nanos());
        let digest = Sha256::digest(format!("{prefix}:{}:{nanos}:{}", self.counter, self.config.user.subject));
        format!("{prefix}_{}", URL_SAFE_NO_PAD.encode(digest))
    }
}

fn serve(listener: TcpListener, state: Arc<Mutex<State>>, stop: Arc<AtomicBool>) {
    while !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((mut stream, _)) => {
                if let Err(error) = handle(&mut stream, &state) {
                    let payload = json!({
                        "error":"server_error",
                        "error_description":format!("The mock OIDC provider failed: {error}"),
                    });
                    if let Ok(reply) = Reply::json(500, &payload) {
                        let _ = reply.send(&mut stream);
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(_) => break,
        }
    }
}

fn handle(stream: &mut TcpStream, state: &Mutex<State>) -> Result<()> {
    let Some(request) = loopback_http::read(stream)? else {
        return Ok(());
    };
    let method = request.method().as_str();
    let path = request.uri().path();
    let reply = match (method, path) {
        ("GET", DISCOVERY_PATH | DISCOVERY_ALIAS_PATH) => {
            let state = lock(state)?;
            discovery(&state, true)?
        }
        ("GET", OAUTH_DISCOVERY_PATH) => {
            let state = lock(state)?;
            discovery(&state, false)?
        }
        ("GET", JWKS_PATH) => {
            let state = lock(state)?;
            jwks(&state)?
        }
        ("GET", AUTHORIZE_PATH) => authorize(state, &request)?,
        ("POST", TOKEN_PATH) => token(state, &request)?,
        ("GET" | "POST", USERINFO_PATH) => userinfo(state, &request)?,
        (_, DISCOVERY_PATH | DISCOVERY_ALIAS_PATH | OAUTH_DISCOVERY_PATH | JWKS_PATH | AUTHORIZE_PATH) => {
            method_not_allowed()
        }
        (_, TOKEN_PATH | USERINFO_PATH) => method_not_allowed(),
        _ => not_found(),
    };
    reply.send(stream)
}

fn lock(state: &Mutex<State>) -> Result<MutexGuard<'_, State>> {
    state.lock().map_err(|_| "the mock OIDC state lock is unavailable".into())
}

// ---------------------------------------------------------------------------
// Discovery and JWKS
// ---------------------------------------------------------------------------

fn discovery(state: &State, oidc: bool) -> Result<Reply> {
    let origin = &state.origin;
    let mut payload = json!({
        "issuer":origin,
        "authorization_endpoint":format!("{origin}{AUTHORIZE_PATH}"),
        "token_endpoint":format!("{origin}{TOKEN_PATH}"),
        "jwks_uri":format!("{origin}{JWKS_PATH}"),
        "response_types_supported":["code"],
        "response_modes_supported":["query"],
        "grant_types_supported":["authorization_code","refresh_token"],
        "token_endpoint_auth_methods_supported":["client_secret_basic","client_secret_post","none"],
        "code_challenge_methods_supported":["S256","plain"],
        "scopes_supported":["openid","profile","email","offline_access"],
        "claims_supported":["iss","sub","aud","azp","exp","iat","auth_time","nonce","name","email","email_verified","picture"],
    });
    if oidc {
        payload["userinfo_endpoint"] = json!(format!("{origin}{USERINFO_PATH}"));
        payload["subject_types_supported"] = json!(["public"]);
        payload["id_token_signing_alg_values_supported"] = json!(["RS256"]);
        payload["userinfo_signing_alg_values_supported"] = json!(["none"]);
        payload["claims_parameter_supported"] = json!(false);
        payload["request_parameter_supported"] = json!(false);
        payload["request_uri_parameter_supported"] = json!(false);
    }
    Reply::json(200, &payload)
}

fn jwks(state: &State) -> Result<Reply> {
    let key = json!({
        "kty":"RSA",
        "use":"sig",
        "alg":"RS256",
        "kid":state.kid,
        "n":URL_SAFE_NO_PAD.encode(state.public.n().to_bytes_be()),
        "e":URL_SAFE_NO_PAD.encode(state.public.e().to_bytes_be()),
    });
    Reply::json(200, &json!({ "keys":[key] }))
}

// ---------------------------------------------------------------------------
// Authorization endpoint
// ---------------------------------------------------------------------------

fn authorize(state: &Mutex<State>, request: &http::Request<Vec<u8>>) -> Result<Reply> {
    let params = match Params::read(request) {
        Ok(params) => params,
        Err(error) => return error.response(),
    };
    let client_id = params.text("client_id");
    let client = {
        let state = lock(state)?;
        state.config.clients.iter().find(|client| client.id == client_id).cloned()
    };
    let Some(client) = client else {
        return OAuthError::invalid_request("Unknown client").response();
    };
    let redirect = params.text("redirect_uri");
    let redirect = if redirect.is_empty() {
        if client.redirect_uris.len() == 1 {
            client.redirect_uris[0].clone()
        } else {
            return OAuthError::invalid_request("Param \"redirect_uri\" is not optional.").response();
        }
    } else {
        redirect.to_owned()
    };
    if !client.redirect_uris.iter().any(|registered| registered == &redirect) {
        return OAuthError::invalid_request("Invalid callback URL").response();
    }
    let state_param = params.text("state");
    if state_param.chars().count() > 2048 {
        return redirect_error(
            &redirect,
            OAuthError::invalid_request("The `state` parameter is too long"),
            state_param,
        );
    }
    if params.text("response_type") != "code" {
        let error = if params.get("response_type").is_none() {
            OAuthError::invalid_request("Param \"response_type\" is not optional.")
        } else {
            OAuthError::unsupported_response_type("Only the `code` response type is supported")
        };
        return redirect_error(&redirect, error, state_param);
    }
    let scope = normalized_scope(params.text("scope"));
    if scope.chars().count() > 1024 {
        return redirect_error(&redirect, OAuthError::invalid_scope("The `scope` parameter is too long"), state_param);
    }
    if !scope.split_whitespace().any(|item| item == "openid") {
        return redirect_error(&redirect, OAuthError::invalid_scope("The `openid` scope is required"), state_param);
    }
    let nonce = params.text("nonce");
    if nonce.chars().count() > 2048 {
        return redirect_error(&redirect, OAuthError::invalid_request("The `nonce` parameter is too long"), state_param);
    }
    let challenge = params.text("code_challenge");
    let method = params.text("code_challenge_method");
    let method = match (challenge.is_empty(), method) {
        (true, "") => "",
        (true, _) => {
            return redirect_error(
                &redirect,
                OAuthError::invalid_request("`code_challenge_method` requires a `code_challenge`"),
                state_param,
            );
        }
        (false, "" | "plain") => "plain",
        (false, "S256") => "S256",
        (false, _) => {
            return redirect_error(
                &redirect,
                OAuthError::invalid_request("Unsupported `code_challenge_method`"),
                state_param,
            );
        }
    };
    if !challenge.is_empty() && !(43..=128).contains(&challenge.chars().count()) {
        return redirect_error(
            &redirect,
            OAuthError::invalid_request("`code_challenge` must contain between 43 and 128 characters"),
            state_param,
        );
    }
    if challenge.is_empty() && client.secret.is_empty() {
        return redirect_error(
            &redirect,
            OAuthError::invalid_request("A public client must use PKCE"),
            state_param,
        );
    }
    let issued = now();
    let code = {
        let mut state = lock(state)?;
        let code = state.opaque("code");
        let expires = issued + state.config.code_ttl;
        let subject = state.config.user.subject.clone();
        state.codes.insert(
            code.clone(),
            Code {
                client: client.id.clone(),
                redirect: redirect.clone(),
                scope,
                nonce: nonce.to_owned(),
                challenge: challenge.to_owned(),
                method: method.to_owned(),
                subject,
                expires,
            },
        );
        code
    };
    let mut pairs = vec![("code", code.as_str())];
    if !state_param.is_empty() {
        pairs.push(("state", state_param));
    }
    Ok(Reply::redirect(with_query(&redirect, &pairs)))
}

fn redirect_error(redirect: &str, error: OAuthError, state: &str) -> Result<Reply> {
    let mut pairs = vec![("error", error.kind), ("error_description", error.description.as_str())];
    if !state.is_empty() {
        pairs.push(("state", state));
    }
    Ok(Reply::redirect(with_query(redirect, &pairs)))
}

fn with_query(base: &str, pairs: &[(&str, &str)]) -> String {
    let mut query = form_urlencoded::Serializer::new(String::new());
    for (name, value) in pairs {
        query.append_pair(name, value);
    }
    let separator = if base.ends_with('?') || base.ends_with('&') {
        ""
    } else if base.contains('?') {
        "&"
    } else {
        "?"
    };
    format!("{base}{separator}{}", query.finish())
}

// ---------------------------------------------------------------------------
// Token endpoint
// ---------------------------------------------------------------------------

fn token(state: &Mutex<State>, request: &http::Request<Vec<u8>>) -> Result<Reply> {
    let params = match Params::read(request) {
        Ok(params) => params,
        Err(error) => return error.response(),
    };
    let client = {
        let state = lock(state)?;
        match authenticate(&params, &state.config.clients) {
            Ok(client) => client,
            Err(error) => return error.response(),
        }
    };
    let grant_type = params.text("grant_type");
    let issued = now();
    let mut state = lock(state)?;
    let (subject, scope, nonce, pkce) = match grant_type {
        "authorization_code" => {
            let code_param = params.text("code");
            if code_param.is_empty() {
                return OAuthError::invalid_request("Param \"code\" is not optional.").response();
            }
            let Some(code) = state.codes.remove(code_param) else {
                return OAuthError::invalid_grant("Invalid authorization code").response();
            };
            if code.expires <= issued {
                return OAuthError::invalid_grant("The authorization code has expired").response();
            }
            if code.client != client.id {
                return OAuthError::invalid_grant("The authorization code belongs to another client").response();
            }
            if params.text("redirect_uri") != code.redirect {
                return OAuthError::invalid_grant("The `redirect_uri` does not match the authorization request")
                    .response();
            }
            if let Err(error) = verify_pkce(&code, params.get("code_verifier"), client.secret.is_empty()) {
                return error.response();
            }
            (code.subject, code.scope, code.nonce, !code.challenge.is_empty())
        }
        "refresh_token" => {
            let token_param = params.text("refresh_token");
            if token_param.is_empty() {
                return OAuthError::invalid_request("Param \"refresh_token\" is not optional.").response();
            }
            let Some(refresh) = state.refresh.remove(token_param) else {
                return OAuthError::invalid_grant("Invalid refresh token").response();
            };
            if refresh.expires <= issued {
                return OAuthError::invalid_grant("The refresh token has expired").response();
            }
            if refresh.client != client.id {
                return OAuthError::invalid_grant("The refresh token belongs to another client").response();
            }
            if client.secret.is_empty() && !refresh.pkce {
                return OAuthError::invalid_client("A public client must use PKCE").response();
            }
            (refresh.subject, refresh.scope, String::new(), refresh.pkce)
        }
        _ => return OAuthError::unsupported_grant_type().response(),
    };
    let access = state.opaque("at");
    let refresh = state.opaque("rt");
    let access_ttl = state.config.access_ttl;
    let refresh_ttl = state.config.refresh_ttl;
    state.access.insert(
        access.clone(),
        Access { scope: scope.clone(), subject: subject.clone(), expires: issued + access_ttl },
    );
    state.refresh.insert(
        refresh.clone(),
        Refresh {
            client: client.id.clone(),
            scope: scope.clone(),
            subject: subject.clone(),
            expires: issued + refresh_ttl,
            pkce,
        },
    );
    let id_token = if scope.split_whitespace().any(|item| item == "openid") {
        let nonce = (grant_type == "authorization_code" && !nonce.is_empty()).then_some(nonce.as_str());
        Some(sign_id_token(
            &state.signing,
            &state.kid,
            &id_token_claims(&state, &subject, &client.id, nonce, issued, issued + access_ttl),
        )?)
    } else {
        None
    };
    let mut payload = json!({
        "access_token":access,
        "token_type":"Bearer",
        "expires_in":access_ttl,
        "refresh_token":refresh,
        "scope":scope,
    });
    if let Some(id_token) = id_token {
        payload["id_token"] = json!(id_token);
    }
    Reply::json(200, &payload)
}

fn authenticate(params: &Params, clients: &[Client]) -> OAuthResult<Client> {
    let (basic_id, basic_secret) = match params.authorization.as_deref() {
        Some(value) => {
            let Some((scheme, credentials)) = value.split_once(' ') else {
                return Err(OAuthError::invalid_client("Malformed client credentials"));
            };
            if !scheme.eq_ignore_ascii_case("basic") {
                return Err(OAuthError::invalid_client("Unsupported client authentication scheme"));
            }
            let raw = STANDARD
                .decode(credentials.trim())
                .or_else(|_| URL_SAFE_NO_PAD.decode(credentials.trim()))
                .map_err(|_| OAuthError::invalid_client("Malformed client credentials"))?;
            let decoded =
                String::from_utf8(raw).map_err(|_| OAuthError::invalid_client("Malformed client credentials"))?;
            let (id, secret) = decoded
                .split_once(':')
                .ok_or_else(|| OAuthError::invalid_client("Malformed client credentials"))?;
            (Some(percent_decode(id)), Some(percent_decode(secret)))
        }
        None => (None, None),
    };
    let id = basic_id.or_else(|| params.get("client_id").map(str::to_owned)).unwrap_or_default();
    let secret = basic_secret.or_else(|| params.get("client_secret").map(str::to_owned));
    if id.is_empty() || id.chars().count() > 256 {
        return Err(OAuthError::invalid_client("Missing or invalid client ID"));
    }
    let Some(client) = clients.iter().find(|client| client.id == id) else {
        return Err(OAuthError::invalid_client("Unknown client"));
    };
    if client.secret.is_empty() {
        if secret.as_deref().is_some_and(|secret| !secret.is_empty()) {
            return Err(OAuthError::invalid_client("Invalid client secret"));
        }
    } else if secret.as_deref() != Some(client.secret.as_str()) {
        return Err(OAuthError::invalid_client("Invalid client secret"));
    }
    Ok(client.clone())
}

fn verify_pkce(code: &Code, verifier: Option<&str>, public: bool) -> OAuthResult<()> {
    if code.challenge.is_empty() {
        return if public {
            Err(OAuthError::invalid_client("A public client must use PKCE"))
        } else {
            Ok(())
        };
    }
    let verifier = verifier.filter(|value| !value.is_empty()).ok_or_else(|| {
        OAuthError::invalid_grant("The `code_verifier` parameter is required for this authorization code")
    })?;
    if !(43..=128).contains(&verifier.chars().count())
        || !verifier
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~'))
    {
        return Err(OAuthError::invalid_grant("Invalid `code_verifier` value"));
    }
    let computed = match code.method.as_str() {
        "S256" => URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())),
        "plain" => verifier.to_owned(),
        _ => return Err(OAuthError::invalid_grant("Unsupported `code_challenge_method`")),
    };
    if computed != code.challenge {
        return Err(OAuthError::invalid_grant("The `code_verifier` does not match the challenge"));
    }
    Ok(())
}

fn sign_id_token(signing: &SigningKey<Sha256>, kid: &str, claims: &Value) -> Result<String> {
    let header = json!({"alg":"RS256","kid":kid,"typ":"JWT"});
    let message = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header)?),
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims)?)
    );
    let signature = signing.try_sign(message.as_bytes()).map_err(|_| "the mock OIDC provider could not sign")?;
    Ok(format!("{message}.{}", URL_SAFE_NO_PAD.encode(signature.to_vec())))
}

fn id_token_claims(
    state: &State,
    subject: &str,
    audience: &str,
    nonce: Option<&str>,
    issued: u64,
    expires: u64,
) -> Value {
    let user = &state.config.user;
    let mut claims = json!({
        "iss":state.origin,
        "sub":subject,
        "aud":audience,
        "azp":audience,
        "iat":issued,
        "exp":expires,
        "auth_time":issued,
        "name":user.name,
        "email":user.email,
        "email_verified":user.email_verified,
        "picture":user.picture,
        "preferred_username":user.email,
    });
    if let Some(nonce) = nonce.filter(|value| !value.is_empty()) {
        claims["nonce"] = json!(nonce);
    }
    claims
}

/// Verify an ID token against a JWKS document and the expected issuer,
/// audience and nonce.
///
/// This is the proof-side verifier: it checks the RS256 signature, the key ID,
/// issuer, audience, expiry and (when supplied) nonce. It returns the claims so
/// a proof can assert the synthetic profile.
pub fn verify_id_token(
    jwks: &Value,
    token: &str,
    issuer: &str,
    audience: &str,
    nonce: Option<&str>,
) -> Result<Value> {
    let mut parts = token.split('.');
    let (Some(encoded_header), Some(encoded_payload), Some(encoded_signature), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err("malformed ID token".into());
    };
    let header: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(encoded_header)?)?;
    if header["alg"] != "RS256" {
        return Err("the ID token is not signed with RS256".into());
    }
    let Some(kid) = header["kid"].as_str() else {
        return Err("the ID token has no key ID".into());
    };
    let key = jwks["keys"]
        .as_array()
        .and_then(|keys| keys.iter().find(|key| key["kid"] == kid))
        .ok_or("the ID token names an unknown signing key")?;
    let modulus = URL_SAFE_NO_PAD.decode(key["n"].as_str().ok_or("the JWKS key has no modulus")?)?;
    let exponent = URL_SAFE_NO_PAD.decode(key["e"].as_str().ok_or("the JWKS key has no exponent")?)?;
    let public = RsaPublicKey::new(BigUint::from_bytes_be(&modulus), BigUint::from_bytes_be(&exponent))
        .map_err(|_| "the JWKS key is not a valid RSA public key")?;
    let signature = URL_SAFE_NO_PAD.decode(encoded_signature)?;
    let signature = RsaSignature::try_from(signature.as_slice()).map_err(|_| "malformed ID token signature")?;
    VerifyingKey::<Sha256>::new(public)
        .verify(format!("{encoded_header}.{encoded_payload}").as_bytes(), &signature)
        .map_err(|_| "the ID token signature did not verify")?;
    let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(encoded_payload)?)?;
    if claims["iss"] != issuer {
        return Err(format!("the ID token issuer is not {issuer}").into());
    }
    let audiences: Vec<&str> = match &claims["aud"] {
        Value::String(value) => vec![value.as_str()],
        Value::Array(values) => values.iter().filter_map(Value::as_str).collect(),
        _ => return Err("the ID token has no audience".into()),
    };
    if !audiences.contains(&audience) {
        return Err(format!("the ID token audience is not {audience}").into());
    }
    match claims["sub"].as_str() {
        Some(subject) if !subject.is_empty() => (),
        _ => return Err("the ID token has no subject".into()),
    }
    let now = now();
    let expires = claims["exp"].as_u64().ok_or("the ID token has no expiry")?;
    if expires <= now {
        return Err("the ID token has expired".into());
    }
    let issued = claims["iat"].as_u64().ok_or("the ID token has no issued-at")?;
    if issued > now.saturating_add(60) {
        return Err("the ID token was issued in the future".into());
    }
    if let Some(nonce) = nonce {
        if claims["nonce"].as_str() != Some(nonce) {
            return Err("the ID token nonce does not match".into());
        }
    }
    Ok(claims)
}

// ---------------------------------------------------------------------------
// UserInfo endpoint
// ---------------------------------------------------------------------------

fn userinfo(state: &Mutex<State>, request: &http::Request<Vec<u8>>) -> Result<Reply> {
    let params = match Params::read(request) {
        Ok(params) => params,
        Err(error) => return error.response(),
    };
    let bearer = bearer(request).or_else(|| params.get("access_token")).filter(|value| !value.is_empty());
    let Some(bearer) = bearer else {
        return OAuthError::invalid_token("Missing bearer access token").response();
    };
    let state = lock(state)?;
    let Some(access) = state.access.get(bearer) else {
        return OAuthError::invalid_token("Unknown access token").response();
    };
    if access.expires <= now() {
        return OAuthError::invalid_token("The access token has expired").response();
    }
    let scopes: Vec<&str> = access.scope.split_whitespace().collect();
    if !scopes.contains(&"openid") {
        return OAuthError::invalid_token("The access token was not issued for OpenID Connect").response();
    }
    let user = &state.config.user;
    let mut claims = json!({ "sub":access.subject });
    if scopes.contains(&"profile") {
        claims["name"] = json!(user.name);
        claims["picture"] = json!(user.picture);
        claims["preferred_username"] = json!(user.email);
    }
    if scopes.contains(&"email") {
        claims["email"] = json!(user.email);
        claims["email_verified"] = json!(user.email_verified);
    }
    Reply::json(200, &claims)
}

fn bearer(request: &http::Request<Vec<u8>>) -> Option<&str> {
    let value = request.headers().get("authorization")?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

// ---------------------------------------------------------------------------
// Request parameters and OAuth 2.0 errors
// ---------------------------------------------------------------------------

struct Params {
    values: BTreeMap<String, String>,
    authorization: Option<String>,
}

impl Params {
    fn read(request: &http::Request<Vec<u8>>) -> OAuthResult<Self> {
        let mut values = BTreeMap::new();
        for (key, value) in form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes()) {
            values.insert(key.into_owned(), value.into_owned());
        }
        if !request.body().is_empty() {
            let content_type =
                request.headers().get("content-type").and_then(|value| value.to_str().ok()).unwrap_or_default();
            let media = content_type.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
            match media.as_str() {
                "application/x-www-form-urlencoded" => {
                    for (key, value) in form_urlencoded::parse(request.body()) {
                        values.insert(key.into_owned(), value.into_owned());
                    }
                }
                "application/json" => {
                    let Value::Object(fields) = serde_json::from_slice(request.body())
                        .map_err(|_| OAuthError::invalid_request("Malformed JSON body"))?
                    else {
                        return Err(OAuthError::invalid_request("The request body must be a JSON object"));
                    };
                    for (key, value) in fields {
                        values.insert(key, text(value));
                    }
                }
                _ => return Err(OAuthError::invalid_request("Unsupported content type")),
            }
        }
        let authorization = request.headers().get("authorization").and_then(|value| value.to_str().ok());
        Ok(Self { values, authorization: authorization.map(str::to_owned) })
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    fn text(&self, name: &str) -> &str {
        self.get(name).unwrap_or_default()
    }
}

#[derive(Debug)]
struct OAuthError {
    status: u16,
    kind: &'static str,
    description: String,
    challenge: Option<&'static str>,
}

type OAuthResult<T> = std::result::Result<T, OAuthError>;

impl OAuthError {
    fn invalid_request(description: impl Into<String>) -> Self {
        Self { status: 400, kind: "invalid_request", description: description.into(), challenge: None }
    }

    fn invalid_client(description: impl Into<String>) -> Self {
        Self {
            status: 401,
            kind: "invalid_client",
            description: description.into(),
            challenge: Some("Basic realm=\"mock\", charset=\"UTF-8\""),
        }
    }

    fn invalid_grant(description: impl Into<String>) -> Self {
        Self { status: 400, kind: "invalid_grant", description: description.into(), challenge: None }
    }

    fn invalid_token(description: impl Into<String>) -> Self {
        Self {
            status: 401,
            kind: "invalid_token",
            description: description.into(),
            challenge: Some("Bearer realm=\"mock\", error=\"invalid_token\""),
        }
    }

    fn invalid_scope(description: impl Into<String>) -> Self {
        Self { status: 400, kind: "invalid_scope", description: description.into(), challenge: None }
    }

    fn unsupported_grant_type() -> Self {
        Self {
            status: 400,
            kind: "unsupported_grant_type",
            description: "Only `authorization_code` and `refresh_token` are supported".to_owned(),
            challenge: None,
        }
    }

    fn unsupported_response_type(description: impl Into<String>) -> Self {
        Self { status: 400, kind: "unsupported_response_type", description: description.into(), challenge: None }
    }

    fn response(self) -> Result<Reply> {
        let payload = json!({"error":self.kind,"error_description":self.description});
        let reply = Reply::json(self.status, &payload)?;
        Ok(match self.challenge {
            Some(challenge) => reply.with_header("WWW-Authenticate", challenge),
            None => reply,
        })
    }
}

// ---------------------------------------------------------------------------
// HTTP reply
// ---------------------------------------------------------------------------

struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Reply {
    fn json(status: u16, payload: &Value) -> Result<Self> {
        Ok(Self {
            status,
            headers: vec![
                ("Content-Type".to_owned(), "application/json; charset=utf-8".to_owned()),
                ("Cache-Control".to_owned(), "no-store".to_owned()),
                ("Pragma".to_owned(), "no-cache".to_owned()),
            ],
            body: serde_json::to_vec(payload)?,
        })
    }

    fn redirect(location: String) -> Self {
        Self {
            status: 302,
            headers: vec![
                ("Location".to_owned(), location),
                ("Cache-Control".to_owned(), "no-store".to_owned()),
                ("Pragma".to_owned(), "no-cache".to_owned()),
            ],
            body: Vec::new(),
        }
    }

    fn with_header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.to_owned(), value.into()));
        self
    }

    fn send(self, stream: &mut TcpStream) -> Result<()> {
        let reason = match self.status {
            200 => "OK",
            302 => "Found",
            400 => "Bad Request",
            401 => "Unauthorized",
            404 => "Not Found",
            405 => "Method Not Allowed",
            500 => "Internal Server Error",
            _ => "Response",
        };
        write!(stream, "HTTP/1.1 {} {reason}\r\n", self.status)?;
        for (name, value) in &self.headers {
            write!(stream, "{name}: {value}\r\n")?;
        }
        write!(stream, "Content-Length: {}\r\nConnection: close\r\n\r\n", self.body.len())?;
        stream.write_all(&self.body)?;
        stream.flush()?;
        Ok(())
    }
}

fn not_found() -> Reply {
    let payload = json!({"error":"not_found","error_description":"Unknown mock OIDC endpoint"});
    Reply::json(404, &payload).unwrap_or_else(|_| Reply {
        status: 404,
        headers: Vec::new(),
        body: b"{\"error\":\"not_found\"}".to_vec(),
    })
}

fn method_not_allowed() -> Reply {
    let payload = json!({"error":"invalid_request","error_description":"Method not allowed on this mock OIDC endpoint"});
    Reply::json(405, &payload).unwrap_or_else(|_| Reply {
        status: 405,
        headers: Vec::new(),
        body: b"{\"error\":\"invalid_request\"}".to_vec(),
    })
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn text(value: Value) -> String {
    match value {
        Value::String(value) => value,
        other => other.to_string(),
    }
}

fn normalized_scope(raw: &str) -> String {
    let mut scopes = Vec::new();
    for scope in raw.split_whitespace() {
        if !scopes.contains(&scope) {
            scopes.push(scope);
        }
    }
    if scopes.is_empty() {
        scopes.extend(["openid", "profile", "email"]);
    }
    scopes.join(" ")
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |duration| duration.as_secs())
}

fn valid_redirect(value: &str) -> bool {
    if value.contains('\r') || value.contains('\n') {
        return false;
    }
    value.parse::<http::Uri>().is_ok_and(|uri| {
        matches!(uri.scheme_str(), Some("http" | "https")) && uri.authority().is_some()
    })
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => match (hex(bytes[index + 1]), hex(bytes[index + 2])) {
                (Some(high), Some(low)) => {
                    decoded.push(high << 4 | low);
                    index += 3;
                }
                _ => {
                    decoded.push(b'%');
                    index += 1;
                }
            },
            b'+' => {
                decoded.push(b' ');
                index += 1;
            }
            byte => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn private_key() -> Result<RsaPrivateKey> {
    let mut key = RsaPrivateKey::from_pkcs8_der(include_bytes!("../fixtures/synthetic-passkey-rs256.pk8"))
        .map_err(|_| "invalid local RSA fixture")?;
    key.precompute()?;
    Ok(key)
}

pub fn write_key(mut output: impl Write) -> Result<()> {
    let key = private_key()?;
    let [p, q] = key.primes() else {
        return Err("the synthetic RSA fixture must have two primes".into());
    };
    let dp = key.dp().ok_or("missing synthetic RSA exponent dp")?;
    let dq = key.dq().ok_or("missing synthetic RSA exponent dq")?;
    let qi = key.qinv().and_then(|value| value.to_biguint()).ok_or("missing synthetic RSA coefficient")?;
    let encode = |value: &rsa::BigUint| URL_SAFE_NO_PAD.encode(value.to_bytes_be());
    write_record(
        &mut output,
        &json!({
            "kty":"RSA", "alg":"RS256", "use":"sig",
            "n":encode(key.n()), "e":encode(key.e()), "d":encode(key.d()),
            "p":encode(p), "q":encode(q), "dp":encode(dp), "dq":encode(dq), "qi":encode(&qi),
        }),
    )?;
    output.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;
    use ureq::Agent;

    use super::*;

    fn agent() -> Agent {
        Agent::new_with_config(
            Agent::config_builder()
                .proxy(None)
                .max_redirects(0)
                .max_redirects_will_error(false)
                .http_status_as_error(false)
                .timeout_global(Some(Duration::from_secs(10)))
                .build(),
        )
    }

    fn send(
        agent: &Agent,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&[u8]>,
    ) -> (u16, http::HeaderMap, Vec<u8>) {
        let mut request = http::Request::builder().method(method).uri(url);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let request = request.body(body.map(|body| body.to_vec()).unwrap_or_default()).unwrap();
        let mut response = agent.run(request).unwrap();
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let body = response.body_mut().read_to_vec().unwrap();
        (status, headers, body)
    }

    fn location(headers: &http::HeaderMap) -> http::Uri {
        headers.get("location").unwrap().to_str().unwrap().parse().unwrap()
    }

    fn location_pairs(headers: &http::HeaderMap) -> BTreeMap<String, String> {
        form_urlencoded::parse(location(headers).query().unwrap_or_default().as_bytes())
            .into_owned()
            .collect()
    }

    fn authorize_url(server: &Server, query: &[(&str, &str)]) -> String {
        let mut serializer = form_urlencoded::Serializer::new(String::new());
        for (name, value) in query {
            serializer.append_pair(name, value);
        }
        format!("{}{AUTHORIZE_PATH}?{}", server.origin(), serializer.finish())
    }

    fn authorize(agent: &Agent, server: &Server, state: &str, nonce: &str, challenge: Option<&str>) -> (String, String) {
        let mut query = vec![
            ("response_type", "code"),
            ("client_id", DEFAULT_CLIENT_ID),
            ("redirect_uri", DEFAULT_REDIRECT_URI),
            ("scope", "openid profile email"),
            ("state", state),
            ("nonce", nonce),
        ];
        if let Some(challenge) = challenge {
            query.push(("code_challenge", challenge));
            query.push(("code_challenge_method", "S256"));
        }
        let (status, headers, _) = send(agent, "GET", &authorize_url(server, &query), &[], None);
        assert_eq!(status, 302);
        let params = location_pairs(&headers);
        assert!(!params.contains_key("error"), "authorize failed: {params:?}");
        assert_eq!(params.get("state").map(String::as_str), Some(state));
        (params.get("code").cloned().expect("authorization code"), state.to_owned())
    }

    fn token_request(
        agent: &Agent,
        server: &Server,
        form: &[(&str, &str)],
        authorization: Option<&str>,
    ) -> (u16, http::HeaderMap, Value) {
        let mut body = form_urlencoded::Serializer::new(String::new());
        for (name, value) in form {
            body.append_pair(name, value);
        }
        let body = body.finish();
        let mut headers = vec![("content-type", "application/x-www-form-urlencoded")];
        if let Some(authorization) = authorization {
            headers.push(("authorization", authorization));
        }
        let (status, headers, bytes) = send(agent, "POST", &server.url(TOKEN_PATH), &headers, Some(body.as_bytes()));
        let payload = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, headers, payload)
    }

    fn exchange(
        agent: &Agent,
        server: &Server,
        code: &str,
        verifier: Option<&str>,
        basic: bool,
    ) -> (u16, http::HeaderMap, Value) {
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", DEFAULT_REDIRECT_URI),
        ];
        if let Some(verifier) = verifier {
            form.push(("code_verifier", verifier));
        }
        let authorization = if basic {
            Some(format!(
                "Basic {}",
                STANDARD.encode(format!("{DEFAULT_CLIENT_ID}:{DEFAULT_CLIENT_SECRET}"))
            ))
        } else {
            form.push(("client_id", DEFAULT_CLIENT_ID));
            form.push(("client_secret", DEFAULT_CLIENT_SECRET));
            None
        };
        token_request(agent, server, &form, authorization.as_deref())
    }

    fn refresh(agent: &Agent, server: &Server, refresh_token: &str) -> (u16, http::HeaderMap, Value) {
        token_request(
            agent,
            server,
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token),
                ("client_id", DEFAULT_CLIENT_ID),
                ("client_secret", DEFAULT_CLIENT_SECRET),
            ],
            None,
        )
    }

    fn jwks(agent: &Agent, server: &Server) -> Value {
        let (status, _, body) = send(agent, "GET", &server.url(JWKS_PATH), &[], None);
        assert_eq!(status, 200);
        serde_json::from_slice(&body).unwrap()
    }

    fn s256(verifier: &str) -> String {
        URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
    }

    fn state_matches(expected: &str, returned: &str) -> Result<()> {
        if expected == returned {
            Ok(())
        } else {
            Err("the authorization response state does not match the request state".into())
        }
    }

    fn pkce_verifier(prefix: &str, fill: char) -> String {
        format!("{prefix}-{}", fill.to_string().repeat(50))
    }

    #[test]
    fn oidc_discovery_exposes_provider_metadata() {
        let server = spawn().unwrap();
        let agent = agent();
        for path in [DISCOVERY_PATH, DISCOVERY_ALIAS_PATH] {
            let (status, _, body) = send(&agent, "GET", &server.url(path), &[], None);
            assert_eq!(status, 200);
            let metadata: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(metadata["issuer"], server.origin());
            assert_eq!(metadata["authorization_endpoint"], server.url(AUTHORIZE_PATH));
            assert_eq!(metadata["token_endpoint"], server.url(TOKEN_PATH));
            assert_eq!(metadata["userinfo_endpoint"], server.url(USERINFO_PATH));
            assert_eq!(metadata["jwks_uri"], server.url(JWKS_PATH));
            assert_eq!(metadata["id_token_signing_alg_values_supported"], json!(["RS256"]));
            assert_eq!(metadata["response_types_supported"], json!(["code"]));
            assert_eq!(metadata["grant_types_supported"], json!(["authorization_code", "refresh_token"]));
            assert!(
                metadata["code_challenge_methods_supported"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("S256"))
            );
        }
        let (status, _, body) = send(&agent, "GET", &server.url(OAUTH_DISCOVERY_PATH), &[], None);
        assert_eq!(status, 200);
        let metadata: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(metadata["issuer"], server.origin());
        assert_eq!(metadata["jwks_uri"], server.url(JWKS_PATH));
        assert!(metadata.get("userinfo_endpoint").is_none());
        assert!(metadata.get("id_token_signing_alg_values_supported").is_none());
    }

    #[test]
    fn oidc_jwks_exposes_only_the_public_signing_key() {
        let server = spawn().unwrap();
        let agent = agent();
        let jwks = jwks(&agent, &server);
        let key = &jwks["keys"][0];
        assert_eq!(key["kty"], "RSA");
        assert_eq!(key["use"], "sig");
        assert_eq!(key["alg"], "RS256");
        assert_eq!(key["e"], "AQAB");
        assert_eq!(key["kid"].as_str().unwrap().len(), 16);
        assert!(key["kid"].as_str().unwrap().bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert!(key["n"].as_str().unwrap().len() > 300);
        assert!(key.get("d").is_none());
        assert!(key.get("p").is_none());
    }

    #[test]
    fn oidc_code_pkce_exchange_signs_a_verifiable_id_token() {
        let server = spawn().unwrap();
        let agent = agent();
        let verifier = pkce_verifier("code-pkce", 'a');
        let challenge = s256(&verifier);
        let (code, returned_state) = authorize(&agent, &server, "state-code", "nonce-code", Some(&challenge));
        assert_eq!(returned_state, "state-code");
        let (status, _, tokens) = exchange(&agent, &server, &code, Some(&verifier), true);
        assert_eq!(status, 200, "token response: {tokens}");
        assert_eq!(tokens["token_type"], "Bearer");
        assert!(tokens["expires_in"].as_u64().unwrap() > 0);
        assert!(tokens["access_token"].as_str().unwrap().starts_with("at_"));
        assert!(tokens["refresh_token"].as_str().unwrap().starts_with("rt_"));
        let jwks = jwks(&agent, &server);
        let claims = verify_id_token(
            &jwks,
            tokens["id_token"].as_str().unwrap(),
            server.origin(),
            DEFAULT_CLIENT_ID,
            Some("nonce-code"),
        )
        .unwrap();
        assert_eq!(claims["iss"], server.origin());
        assert_eq!(claims["aud"], DEFAULT_CLIENT_ID);
        assert_eq!(claims["azp"], DEFAULT_CLIENT_ID);
        assert_eq!(claims["sub"], DEFAULT_SUBJECT);
        assert_eq!(claims["name"], "Mock OIDC User");
        assert_eq!(claims["email"], "mock-oidc@example.test");
        assert_eq!(claims["email_verified"], true);

        let authorization = format!("Bearer {}", tokens["access_token"].as_str().unwrap());
        let (status, _, body) =
            send(&agent, "GET", &server.url(USERINFO_PATH), &[("authorization", authorization.as_str())], None);
        assert_eq!(status, 200);
        let profile: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(profile["sub"], DEFAULT_SUBJECT);
        assert_eq!(profile["name"], "Mock OIDC User");
        assert_eq!(profile["email"], "mock-oidc@example.test");
        assert_eq!(profile["email_verified"], true);

        let (status, _, error) = exchange(&agent, &server, &code, Some(&verifier), true);
        assert_eq!(status, 400);
        assert_eq!(error["error"], "invalid_grant");

        let (wrong_code, _) = authorize(&agent, &server, "state-wrong", "nonce-wrong", Some(&challenge));
        let wrong = pkce_verifier("code-pkce-wrong", 'b');
        let (status, _, error) = exchange(&agent, &server, &wrong_code, Some(&wrong), true);
        assert_eq!(status, 400);
        assert_eq!(error["error"], "invalid_grant");
    }

    #[test]
    fn oidc_refresh_rotates_tokens_without_replaying_the_nonce() {
        let server = spawn().unwrap();
        let agent = agent();
        let verifier = verifier("refresh", 'c');
        let challenge = s256(&verifier);
        let (code, _) = authorize(&agent, &server, "state-refresh", "nonce-refresh", Some(&challenge));
        let (status, _, first) = exchange(&agent, &server, &code, Some(&verifier), false);
        assert_eq!(status, 200, "token response: {first}");
        let first_access = first["access_token"].as_str().unwrap().to_owned();
        let first_refresh = first["refresh_token"].as_str().unwrap().to_owned();
        let (status, _, second) = refresh(&agent, &server, &first_refresh);
        assert_eq!(status, 200, "refresh response: {second}");
        assert_ne!(second["access_token"].as_str().unwrap(), first_access);
        assert_ne!(second["refresh_token"].as_str().unwrap(), first_refresh);
        let jwks = jwks(&agent, &server);
        let claims = verify_id_token(
            &jwks,
            second["id_token"].as_str().unwrap(),
            server.origin(),
            DEFAULT_CLIENT_ID,
            None,
        )
        .unwrap();
        assert_eq!(claims["sub"], DEFAULT_SUBJECT);
        assert!(claims.get("nonce").is_none());

        let authorization = format!("Bearer {}", second["access_token"].as_str().unwrap());
        let (status, _, body) =
            send(&agent, "GET", &server.url(USERINFO_PATH), &[("authorization", authorization.as_str())], None);
        assert_eq!(status, 200);
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["sub"], DEFAULT_SUBJECT);

        let (status, _, error) = refresh(&agent, &server, &first_refresh);
        assert_eq!(status, 400);
        assert_eq!(error["error"], "invalid_grant");
    }

    #[test]
    fn oidc_state_and_nonce_mismatches_are_detectable() {
        let server = spawn().unwrap();
        let agent = agent();
        let verifier = verifier("state-nonce", 'd');
        let challenge = s256(&verifier);
        let (code, returned_state) = authorize(&agent, &server, "state&expected", "nonce&expected", Some(&challenge));
        assert_eq!(returned_state, "state&expected");
        assert_eq!(state_matches("state&expected", &returned_state).unwrap(), ());
        assert!(state_matches("state&expected", "state&tampered").is_err());

        let (status, _, tokens) = exchange(&agent, &server, &code, Some(&verifier), true);
        assert_eq!(status, 200, "token response: {tokens}");
        let jwks = jwks(&agent, &server);
        let id_token = tokens["id_token"].as_str().unwrap();
        assert!(
            verify_id_token(&jwks, id_token, server.origin(), DEFAULT_CLIENT_ID, Some("nonce&tampered")).is_err()
        );
        let claims =
            verify_id_token(&jwks, id_token, server.origin(), DEFAULT_CLIENT_ID, Some("nonce&expected")).unwrap();
        assert_eq!(claims["nonce"], "nonce&expected");

        let long_state = "s".repeat(2049);
        let query = vec![
            ("response_type", "code"),
            ("client_id", DEFAULT_CLIENT_ID),
            ("redirect_uri", DEFAULT_REDIRECT_URI),
            ("scope", "openid profile email"),
            ("state", long_state.as_str()),
        ];
        let (status, headers, _) = send(&agent, "GET", &authorize_url(&server, &query), &[], None);
        assert_eq!(status, 302);
        let params = location_pairs(&headers);
        assert_eq!(params["error"], "invalid_request");
        assert_eq!(params["state"], long_state);
        assert!(!params.contains_key("code"));
    }

    #[test]
    fn oidc_error_responses_follow_oauth2() {
        let server = spawn().unwrap();
        let agent = agent();
        let unknown = format!("Basic {}", STANDARD.encode("unknown-client:secret"));
        let (status, headers, error) = token_request(
            &agent,
            &server,
            &[("grant_type", "authorization_code"), ("code", "unknown")],
            Some(&unknown),
        );
        assert_eq!(status, 401);
        assert_eq!(error["error"], "invalid_client");
        assert!(headers.get("www-authenticate").unwrap().to_str().unwrap().starts_with("Basic"));

        let (status, _, error) = token_request(
            &agent,
            &server,
            &[
                ("grant_type", "authorization_code"),
                ("code", "unknown"),
                ("client_id", DEFAULT_CLIENT_ID),
                ("client_secret", "wrong"),
            ],
            None,
        );
        assert_eq!(status, 401);
        assert_eq!(error["error"], "invalid_client");

        let (status, _, error) = token_request(
            &agent,
            &server,
            &[
                ("grant_type", "password"),
                ("client_id", DEFAULT_CLIENT_ID),
                ("client_secret", DEFAULT_CLIENT_SECRET),
            ],
            None,
        );
        assert_eq!(status, 400);
        assert_eq!(error["error"], "unsupported_grant_type");

        let query = vec![
            ("response_type", "code"),
            ("client_id", "unknown-client"),
            ("redirect_uri", DEFAULT_REDIRECT_URI),
        ];
        let (status, headers, body) = send(&agent, "GET", &authorize_url(&server, &query), &[], None);
        assert_eq!(status, 400);
        assert!(!headers.contains_key("location"));
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["error"], "invalid_request");

        let query = vec![
            ("response_type", "code"),
            ("client_id", DEFAULT_CLIENT_ID),
            ("redirect_uri", "http://127.0.0.1/other"),
        ];
        let (status, headers, _) = send(&agent, "GET", &authorize_url(&server, &query), &[], None);
        assert_eq!(status, 400);
        assert!(!headers.contains_key("location"));

        let query = vec![
            ("response_type", "token"),
            ("client_id", DEFAULT_CLIENT_ID),
            ("redirect_uri", DEFAULT_REDIRECT_URI),
            ("state", "state-response-type"),
        ];
        let (status, headers, _) = send(&agent, "GET", &authorize_url(&server, &query), &[], None);
        assert_eq!(status, 302);
        let params = location_pairs(&headers);
        assert_eq!(params["error"], "unsupported_response_type");
        assert_eq!(params["state"], "state-response-type");

        let (status, headers, body) = send(&agent, "GET", &server.url(USERINFO_PATH), &[], None);
        assert_eq!(status, 401);
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["error"], "invalid_token");
        assert!(headers.get("www-authenticate").unwrap().to_str().unwrap().starts_with("Bearer"));
    }

    #[test]
    fn oidc_public_client_requires_pkce_and_accepts_plain() {
        let server = spawn_with(Config {
            clients: vec![Client::public("public-client", &[DEFAULT_REDIRECT_URI])],
            ..Config::default()
        })
        .unwrap();
        let agent = agent();
        let query = vec![
            ("response_type", "code"),
            ("client_id", "public-client"),
            ("redirect_uri", DEFAULT_REDIRECT_URI),
            ("scope", "openid profile email"),
            ("state", "state-public"),
        ];
        let (status, headers, _) = send(&agent, "GET", &authorize_url(&server, &query), &[], None);
        assert_eq!(status, 302);
        let params = location_pairs(&headers);
        assert_eq!(params["error"], "invalid_request");
        assert!(params["error_description"].contains("PKCE"));
        assert_eq!(params["state"], "state-public");

        let verifier = verifier("plain-pkce", 'e');
        let query = vec![
            ("response_type", "code"),
            ("client_id", "public-client"),
            ("redirect_uri", DEFAULT_REDIRECT_URI),
            ("scope", "openid profile email"),
            ("state", "state-plain"),
            ("code_challenge", verifier.as_str()),
            ("code_challenge_method", "plain"),
        ];
        let (status, headers, _) = send(&agent, "GET", &authorize_url(&server, &query), &[], None);
        assert_eq!(status, 302);
        let params = location_pairs(&headers);
        let code = params.get("code").unwrap();
        let (status, _, tokens) = token_request(
            &agent,
            &server,
            &[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", DEFAULT_REDIRECT_URI),
                ("client_id", "public-client"),
                ("code_verifier", verifier.as_str()),
            ],
            None,
        );
        assert_eq!(status, 200, "token response: {tokens}");
        assert_eq!(tokens["token_type"], "Bearer");
    }
}