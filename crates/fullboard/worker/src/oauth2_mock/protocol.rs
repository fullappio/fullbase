//! Protocol surface shared by the development OAuth2 and OIDC mock providers.
//!
//! The legacy endpoints in [`super`] mirror the PHP fixtures one-for-one and
//! are what the account e2e flows call through their in-process mock branch.
//! The routes that use this module expose a small, real authorization server
//! so a proof can exercise authorization codes, PKCE, refresh tokens, ID
//! tokens, discovery and scope-aware errors over HTTP.
//!
//! Everything here is stateless: codes and tokens are HMAC-signed JSON
//! envelopes. That keeps the mock usable in an isolate without a migration,
//! database table or shared cache. The signing key is the optional
//! `_APP_MOCK_OAUTH2_SECRET` secret, then the OIDC private JWK, and finally a
//! documented fixed development key. The fixed key is acceptable because every
//! route is gated on loopback plus `_APP_ENV=development`; a token can only
//! reach synthetic profile data.

use std::collections::BTreeMap;

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use hmac::{Hmac, KeyInit, Mac};
use percent_encoding::percent_decode_str;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2_11::{Digest, Sha256};
use worker::{Date, Env, Method, Request, Response, Result, Url, url::form_urlencoded};

use crate::{http, identifiers, oauth2_mock};

const BASE: &str = "/v1/mock/tests/general/oauth2";
const DEV_KEY: &str = "fullboard-oauth2-mock-development-key";
const MAX_FIELD: usize = 4096;
const MAX_TOKEN: usize = 8192;
const CODE_TTL: u64 = 300;
const ACCESS_TTL: u64 = 3600;
const REFRESH_TTL: u64 = 86_400;

/// A provider flavour selects the shape of the token and profile responses.
/// The subject, name and e-mail stay the synthetic mock identity; only the
/// wire shape changes, which is what provider-specific client code consumes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Flavor {
    Mock,
    Github,
    Gitlab,
    Discord,
    Google,
    Microsoft,
    Apple,
}

impl Flavor {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "" | "mock" | "mock-unverified" | "mock-no-email" | "mock-link-only" => Some(Self::Mock),
            "github" => Some(Self::Github),
            "gitlab" => Some(Self::Gitlab),
            "discord" => Some(Self::Discord),
            "google" => Some(Self::Google),
            "microsoft" => Some(Self::Microsoft),
            "apple" => Some(Self::Apple),
            _ => None,
        }
    }

    pub(crate) fn is_oidc(self) -> bool {
        matches!(self, Self::Google | Self::Microsoft | Self::Apple)
    }

    /// GitHub returns `application/x-www-form-urlencoded` unless the caller
    /// asks for JSON. The other mock flavours answer JSON.
    fn form_encoded(self) -> bool {
        self == Self::Github
    }

    fn issuer(self, origin: &str, tenant: &str) -> String {
        match self {
            Self::Google => "https://accounts.google.com".to_owned(),
            Self::Microsoft => format!("https://login.microsoftonline.com/{tenant}/v2.0"),
            Self::Apple => "https://appleid.apple.com".to_owned(),
            _ => origin.to_owned(),
        }
    }
}

/// Request parameters merged from the query string and, for POST/PUT/PATCH,
/// a form or JSON body. The token endpoint accepts both `client_secret_post`
/// and `client_secret_basic`, so the Authorization header is kept alongside.
pub(crate) struct Params {
    values: BTreeMap<String, String>,
    authorization: Option<String>,
    accept: String,
}

impl Params {
    pub(crate) async fn read(request: &mut Request) -> Result<Self> {
        let authorization = request.headers().get("authorization")?;
        let accept = request.headers().get("accept")?.unwrap_or_default().to_ascii_lowercase();
        let mut values = BTreeMap::new();
        for (key, value) in request.url()?.query_pairs() {
            values.insert(key.into_owned(), value.into_owned());
        }
        if matches!(request.method(), Method::Post | Method::Put | Method::Patch) {
            let content_type = request.headers().get("content-type")?.unwrap_or_default();
            let media = content_type.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
            if media == "application/x-www-form-urlencoded" {
                let body = request.text().await?;
                for (key, value) in form_urlencoded::parse(body.as_bytes()) {
                    values.insert(key.into_owned(), value.into_owned());
                }
            } else if media == "application/json" {
                let body = request.text().await?;
                if let Ok(Value::Object(fields)) = serde_json::from_str::<Value>(&body) {
                    for (key, value) in fields {
                        values.insert(key, text(value));
                    }
                }
            }
        }
        Ok(Self { values, authorization, accept })
    }

    pub(crate) fn get(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    fn text(&self, name: &str) -> &str {
        self.get(name).unwrap_or_default()
    }

    fn bounded(&self, name: &str, limit: usize) -> std::result::Result<&str, OAuthError> {
        let value = self.text(name);
        if value.chars().count() > limit {
            return Err(OAuthError::invalid_request(format!("The `{name}` parameter is too long")));
        }
        Ok(value)
    }

    fn accepts_json(&self) -> bool {
        self.accept.contains("application/json") || self.accept.contains("+json")
    }
}

/// The OAuth2 authorization server error body. Unlike the Appwrite API error
/// envelope, these endpoints follow RFC 6749 §5.2 so SDK and provider client
/// code can consume them directly.
#[derive(Debug)]
pub(crate) struct OAuthError {
    status: u16,
    kind: &'static str,
    description: String,
    scheme: &'static str,
}

impl OAuthError {
    pub(crate) fn invalid_request(description: impl Into<String>) -> Self {
        Self { status: 400, kind: "invalid_request", description: description.into(), scheme: "" }
    }

    fn invalid_client(description: impl Into<String>) -> Self {
        Self { status: 401, kind: "invalid_client", description: description.into(), scheme: "Basic" }
    }

    fn invalid_grant(description: impl Into<String>) -> Self {
        Self { status: 400, kind: "invalid_grant", description: description.into(), scheme: "" }
    }

    fn invalid_token(description: impl Into<String>) -> Self {
        Self { status: 401, kind: "invalid_token", description: description.into(), scheme: "Bearer" }
    }

    fn unsupported_grant_type() -> Self {
        Self {
            status: 400,
            kind: "unsupported_grant_type",
            description: "Only `authorization_code` and `refresh_token` are supported".into(),
            scheme: "",
        }
    }

    pub(crate) fn server_error(description: impl Into<String>) -> Self {
        Self { status: 500, kind: "server_error", description: description.into(), scheme: "" }
    }

    pub(crate) fn response(self) -> Result<Response> {
        let mut response =
            response_with_status(&json!({"error":self.kind,"error_description":self.description}), self.status)?;
        if self.status == 401 && !self.scheme.is_empty() {
            let challenge = match self.scheme {
                "Bearer" => r#"Bearer realm="mock", error="invalid_token""#.to_owned(),
                _ => r#"Basic realm="mock", charset="UTF-8""#.to_owned(),
            };
            response.headers_mut().set("WWW-Authenticate", &challenge)?;
        }
        Ok(response)
    }
}

fn text(value: Value) -> String {
    match value {
        Value::String(value) => value,
        other => other.to_string(),
    }
}

fn response_with_status(payload: &Value, status: u16) -> Result<Response> {
    let mut response = http::json_response(payload)?.with_status(status);
    let headers = response.headers_mut();
    headers.set("Cache-Control", "no-store")?;
    headers.set("Pragma", "no-cache")?;
    Ok(response)
}

pub(crate) fn now() -> u64 {
    (Date::now().as_millis() / 1000) as u64
}

fn ttl(params: &Params, name: &str, default: u64, max: u64) -> u64 {
    params.get(name).and_then(|value| value.parse::<u64>().ok()).unwrap_or(default).clamp(1, max)
}

// ---------------------------------------------------------------------------
// Stateless signed envelopes
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Grant {
    pub typ: String,
    pub client: String,
    pub redirect: String,
    pub scope: String,
    pub provider: String,
    pub sub: String,
    pub name: String,
    pub email: String,
    pub verified: bool,
    pub picture: String,
    pub nonce: String,
    pub challenge: String,
    pub method: String,
    pub iat: u64,
    pub exp: u64,
    pub jti: String,
    #[serde(default)]
    pub access_ttl: u64,
    #[serde(default)]
    pub refresh_ttl: u64,
}

fn key(env: &Env) -> Vec<u8> {
    env.secret("_APP_MOCK_OAUTH2_SECRET")
        .ok()
        .map(|value| value.to_string())
        .filter(|value| !value.is_empty())
        .or_else(|| {
            env.secret("_APP_MOCK_OIDC_PRIVATE_JWK")
                .ok()
                .map(|value| value.to_string())
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_else(|| DEV_KEY.to_owned())
        .into_bytes()
}

fn mac(env: &Env, payload: &[u8]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(&key(env)).expect("HMAC accepts any key size");
    mac.update(payload);
    mac.finalize().into_bytes().to_vec()
}

fn issue(env: &Env, grant: &Grant) -> Result<String> {
    let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(grant)?);
    let signature = URL_SAFE_NO_PAD.encode(mac(env, payload.as_bytes()));
    Ok(format!("{payload}.{signature}"))
}

fn verify(env: &Env, token: &str, typ: &str) -> std::result::Result<Grant, OAuthError> {
    if token.is_empty() || token.len() > MAX_TOKEN {
        return Err(OAuthError::invalid_grant("Missing or malformed token"));
    }
    let (payload, signature) = token.split_once('.').ok_or_else(|| OAuthError::invalid_grant("Malformed token"))?;
    let signature = URL_SAFE_NO_PAD.decode(signature).map_err(|_| OAuthError::invalid_grant("Malformed token"))?;
    let mut mac = Hmac::<Sha256>::new_from_slice(&key(env)).expect("HMAC accepts any key size");
    mac.update(payload.as_bytes());
    mac.verify_slice(&signature).map_err(|_| OAuthError::invalid_grant("Invalid token signature"))?;
    let bytes = URL_SAFE_NO_PAD.decode(payload).map_err(|_| OAuthError::invalid_grant("Malformed token"))?;
    let grant: Grant = serde_json::from_slice(&bytes).map_err(|_| OAuthError::invalid_grant("Malformed token"))?;
    if grant.typ != typ {
        return Err(OAuthError::invalid_grant(format!("Expected a {typ} token")));
    }
    if now() >= grant.exp {
        return Err(OAuthError::invalid_grant("The token has expired"));
    }
    Ok(grant)
}

// ---------------------------------------------------------------------------
// Client authentication and PKCE
// ---------------------------------------------------------------------------

pub(crate) struct Client {
    pub id: String,
    public: bool,
}

pub(crate) fn authenticate(params: &Params) -> std::result::Result<Client, OAuthError> {
    let (basic_id, basic_secret) = match params.authorization.as_deref() {
        Some(value) => {
            let (scheme, credentials) = value.split_once(' ').unwrap_or_default();
            if !scheme.eq_ignore_ascii_case("basic") {
                return Err(OAuthError::invalid_client("Unsupported client authentication scheme"));
            }
            let raw = STANDARD
                .decode(credentials.trim())
                .or_else(|_| URL_SAFE_NO_PAD.decode(credentials.trim()))
                .map_err(|_| OAuthError::invalid_client("Malformed client credentials"))?;
            let decoded =
                String::from_utf8(raw).map_err(|_| OAuthError::invalid_client("Malformed client credentials"))?;
            let (id, secret) =
                decoded.split_once(':').ok_or_else(|| OAuthError::invalid_client("Malformed client credentials"))?;
            (Some(decode(id)), Some(decode(secret)))
        }
        None => (None, None),
    };
    let id = basic_id.or_else(|| params.get("client_id").map(str::to_owned)).unwrap_or_default();
    let secret = basic_secret.or_else(|| params.get("client_secret").map(str::to_owned));
    if id.is_empty() || id.chars().count() > 256 {
        return Err(OAuthError::invalid_client("Missing or invalid client ID"));
    }
    match secret {
        Some(secret) if secret != "123456" => {
            return Err(OAuthError::invalid_client("Invalid client secret"));
        }
        Some(_) => Ok(Client { id, public: false }),
        // A public client is accepted only when the authorization code carries
        // a PKCE challenge; the token endpoint checks that after redeeming it.
        None => Ok(Client { id, public: true }),
    }
}

fn decode(value: &str) -> String {
    percent_decode_str(value).decode_utf8_lossy().into_owned()
}

fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn verify_pkce(grant: &Grant, verifier: Option<&str>, client: &Client) -> std::result::Result<(), OAuthError> {
    if grant.challenge.is_empty() {
        return if client.public { Err(OAuthError::invalid_client("A public client must use PKCE")) } else { Ok(()) };
    }
    let verifier = verifier.filter(|value| !value.is_empty()).ok_or_else(|| {
        OAuthError::invalid_grant("The `code_verifier` parameter is required for this authorization code")
    })?;
    if !(43..=128).contains(&verifier.chars().count())
        || !verifier.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~'))
    {
        return Err(OAuthError::invalid_grant("Invalid `code_verifier` value"));
    }
    let computed = match grant.method.as_str() {
        "S256" => pkce_challenge(verifier),
        "plain" => verifier.to_owned(),
        _ => return Err(OAuthError::invalid_grant("Unsupported `code_challenge_method`")),
    };
    if computed != grant.challenge {
        return Err(OAuthError::invalid_grant("The `code_verifier` does not match the challenge"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Authorization endpoint
// ---------------------------------------------------------------------------

pub(crate) fn authorize(env: &Env, params: &Params, oidc: bool) -> Result<Response> {
    let client_id = match params.bounded("client_id", 256) {
        Ok(value) if !value.is_empty() => value,
        Ok(_) => return OAuthError::invalid_request("Param \"client_id\" is not optional.").response(),
        Err(error) => return error.response(),
    };
    let redirect = match params.bounded("redirect_uri", 2048).and_then(callback) {
        Ok(Some(redirect)) => redirect,
        Ok(None) => return OAuthError::invalid_request("Invalid callback URL").response(),
        Err(error) => return error.response(),
    };
    let state = params.text("state");
    if state.chars().count() > 2048 {
        return redirect_error(
            &redirect,
            OAuthError::invalid_request("The `state` parameter is too long"),
            state,
            oidc,
        );
    }
    let response_type = params.text("response_type");
    if response_type != "code" {
        return redirect_error(
            &redirect,
            OAuthError::invalid_request("The `response_type` parameter must be `code`"),
            state,
            oidc,
        );
    }
    let provider = params.text("provider");
    let Some(flavor) = Flavor::parse(provider) else {
        return redirect_error(
            &redirect,
            OAuthError::invalid_request("Unsupported mock provider flavour"),
            state,
            oidc,
        );
    };
    let provider = if provider.is_empty() { "mock" } else { provider };
    let nonce = params.text("nonce");
    if nonce.chars().count() > 2048 {
        return redirect_error(
            &redirect,
            OAuthError::invalid_request("The `nonce` parameter is too long"),
            state,
            oidc,
        );
    }
    let challenge = params.text("code_challenge");
    if challenge.chars().count() > 256 {
        return redirect_error(&redirect, OAuthError::invalid_request("Invalid PKCE challenge"), state, oidc);
    }
    let method = params.text("code_challenge_method");
    let method = if challenge.is_empty() {
        ""
    } else {
        match method {
            "" | "plain" => "plain",
            "S256" => "S256",
            _ => {
                return redirect_error(
                    &redirect,
                    OAuthError::invalid_request("Unsupported `code_challenge_method`"),
                    state,
                    oidc,
                );
            }
        }
    };
    if !challenge.is_empty() && !(43..=128).contains(&challenge.chars().count()) {
        return redirect_error(
            &redirect,
            OAuthError::invalid_request("`code_challenge` must contain between 43 and 128 characters"),
            state,
            oidc,
        );
    }
    let scope = params.text("scope");
    let scope =
        if scope.is_empty() { if oidc || flavor.is_oidc() { "openid profile email" } else { "email" } } else { scope };
    if scope.chars().count() > MAX_FIELD {
        return redirect_error(
            &redirect,
            OAuthError::invalid_request("The `scope` parameter is too long"),
            state,
            oidc,
        );
    }
    let identity = identity(provider, client_id);
    let issued = now();
    let code = issue(
        env,
        &Grant {
            typ: "code".to_owned(),
            client: client_id.to_owned(),
            redirect: redirect.to_string(),
            scope: scope.to_owned(),
            provider: provider.to_owned(),
            sub: identity.sub,
            name: identity.name,
            email: identity.email,
            verified: identity.verified,
            picture: identity.picture,
            nonce: nonce.to_owned(),
            challenge: challenge.to_owned(),
            method: method.to_owned(),
            iat: issued,
            exp: issued + ttl(params, "code_ttl", CODE_TTL, 86_400),
            jti: identifiers::mutation_token()?,
            access_ttl: ttl(params, "access_ttl", ACCESS_TTL, 31_536_000),
            refresh_ttl: ttl(params, "refresh_ttl", REFRESH_TTL, 31_536_000),
        },
    )?;
    let response_mode = params.text("response_mode");
    if response_mode == "form_post" || (flavor == Flavor::Apple && response_mode.is_empty()) {
        return form_post(&redirect, &code, state);
    }
    redirect_success(&redirect, &code, state)
}

fn callback(value: &str) -> std::result::Result<Option<Url>, OAuthError> {
    if value.is_empty() {
        return Ok(None);
    }
    let Ok(url) = Url::parse(value) else { return Ok(None) };
    let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if !loopback || !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some()
    {
        return Ok(None);
    }
    Ok(Some(url))
}

fn redirect_success(redirect: &Url, code: &str, state: &str) -> Result<Response> {
    let mut target = redirect.clone();
    target.query_pairs_mut().append_pair("code", code);
    if !state.is_empty() {
        target.query_pairs_mut().append_pair("state", state);
    }
    let mut response = Response::empty()?.with_status(302);
    response.headers_mut().set("Location", target.as_str())?;
    no_store(&mut response)?;
    Ok(response)
}

fn redirect_error(redirect: &Url, error: OAuthError, state: &str, _oidc: bool) -> Result<Response> {
    let mut target = redirect.clone();
    {
        let mut query = target.query_pairs_mut();
        query.append_pair("error", error.kind);
        query.append_pair("error_description", &error.description);
        if !state.is_empty() {
            query.append_pair("state", state);
        }
    }
    let mut response = Response::empty()?.with_status(302);
    response.headers_mut().set("Location", target.as_str())?;
    no_store(&mut response)?;
    Ok(response)
}

fn form_post(redirect: &Url, code: &str, state: &str) -> Result<Response> {
    let escape = |value: &str| {
        value
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&#39;")
    };
    let html = format!(
        "<!DOCTYPE html><html><body><form method=\"post\" action=\"{}\">\
         <input type=\"hidden\" name=\"code\" value=\"{}\">\
         <input type=\"hidden\" name=\"state\" value=\"{}\">\
         <noscript><button type=\"submit\">Continue</button></noscript>\
         </form><script>document.forms[0].submit()</script></body></html>",
        escape(redirect.as_str()),
        escape(code),
        escape(state),
    );
    let mut response = Response::from_bytes(html.into_bytes())?;
    response.headers_mut().set("Content-Type", "text/html; charset=UTF-8")?;
    no_store(&mut response)?;
    Ok(response)
}

fn no_store(response: &mut Response) -> Result<()> {
    let headers = response.headers_mut();
    headers.set("Cache-Control", "no-store")?;
    headers.set("Pragma", "no-cache")?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Token endpoint
// ---------------------------------------------------------------------------

pub(crate) struct Tokens {
    pub access: String,
    pub refresh: String,
    pub expires_in: u64,
    pub scope: String,
    pub subject: Grant,
    pub refresh_grant: bool,
}

pub(crate) fn token_grant(env: &Env, params: &Params, client: &Client) -> std::result::Result<Tokens, OAuthError> {
    let grant_type = params.text("grant_type");
    let mut refresh_grant = false;
    let grant = match grant_type {
        "authorization_code" => {
            let code = params.text("code");
            let redirect = params.text("redirect_uri");
            let grant = verify(env, code, "code").map_err(code_error)?;
            if grant.client != client.id {
                return Err(OAuthError::invalid_grant("The authorization code belongs to another client"));
            }
            if !redirect.is_empty() && redirect != grant.redirect {
                return Err(OAuthError::invalid_grant("The `redirect_uri` does not match the authorization request"));
            }
            verify_pkce(&grant, params.get("code_verifier"), client)?;
            grant
        }
        "refresh_token" => {
            refresh_grant = true;
            let mut grant = verify(env, params.text("refresh_token"), "refresh").map_err(code_error)?;
            if grant.client != client.id {
                return Err(OAuthError::invalid_grant("The refresh token belongs to another client"));
            }
            if client.public && grant.challenge.is_empty() {
                return Err(OAuthError::invalid_client("A public client must use PKCE"));
            }
            grant.iat = now();
            grant.exp = grant.iat + access_ttl(params, &grant);
            grant.picture = oauth2_mock::REFRESHED_PHOTO.to_owned();
            grant.jti =
                identifiers::mutation_token().map_err(|_| OAuthError::server_error("Could not issue a token"))?;
            grant
        }
        _ => return Err(OAuthError::unsupported_grant_type()),
    };
    let expires_in = access_ttl(params, &grant);
    let refresh_ttl = refresh_ttl(params, &grant);
    let issued = now();
    let access = issue(
        env,
        &Grant {
            typ: "access".to_owned(),
            iat: issued,
            exp: issued + expires_in,
            jti: identifiers::mutation_token().map_err(|_| OAuthError::server_error("Could not issue a token"))?,
            ..grant.clone()
        },
    )
    .map_err(|_| OAuthError::server_error("Could not issue a token"))?;
    let refresh = issue(
        env,
        &Grant {
            typ: "refresh".to_owned(),
            iat: issued,
            exp: issued + refresh_ttl,
            jti: identifiers::mutation_token().map_err(|_| OAuthError::server_error("Could not issue a token"))?,
            ..grant.clone()
        },
    )
    .map_err(|_| OAuthError::server_error("Could not issue a token"))?;
    let scope = grant.scope.clone();
    Ok(Tokens { access, refresh, expires_in, scope, subject: grant, refresh_grant })
}

fn access_ttl(params: &Params, grant: &Grant) -> u64 {
    params
        .get("access_ttl")
        .and_then(|value| value.parse::<u64>().ok())
        .or_else(|| (grant.access_ttl > 0).then_some(grant.access_ttl))
        .unwrap_or(ACCESS_TTL)
        .clamp(1, 31_536_000)
}

fn refresh_ttl(params: &Params, grant: &Grant) -> u64 {
    params
        .get("refresh_ttl")
        .and_then(|value| value.parse::<u64>().ok())
        .or_else(|| (grant.refresh_ttl > 0).then_some(grant.refresh_ttl))
        .unwrap_or(REFRESH_TTL)
        .clamp(1, 31_536_000)
}

fn code_error(error: OAuthError) -> OAuthError {
    // A malformed signature is an invalid grant, never an authentication
    // failure: the client proved itself above.
    if error.kind == "invalid_grant" { error } else { OAuthError::invalid_grant(error.description) }
}

pub(crate) fn token_response(
    params: &Params,
    flavor: Flavor,
    tokens: &Tokens,
    id_token: Option<&str>,
) -> Result<Response> {
    let use_form = flavor.form_encoded() && !params.accepts_json();
    if use_form {
        let mut body = form_urlencoded::Serializer::new(String::new());
        body.append_pair("access_token", &tokens.access);
        body.append_pair("token_type", "bearer");
        body.append_pair("expires_in", &tokens.expires_in.to_string());
        body.append_pair("refresh_token", &tokens.refresh);
        body.append_pair("scope", &tokens.scope);
        if let Some(id_token) = id_token {
            body.append_pair("id_token", id_token);
        }
        let mut response = Response::from_bytes(body.finish().into_bytes())?;
        response.headers_mut().set("Content-Type", "application/x-www-form-urlencoded; charset=UTF-8")?;
        no_store(&mut response)?;
        return Ok(response);
    }
    let mut payload = json!({
        "access_token":tokens.access,
        "token_type":"Bearer",
        "expires_in":tokens.expires_in,
        "refresh_token":tokens.refresh,
        "scope":tokens.scope,
    });
    if let Some(id_token) = id_token {
        payload["id_token"] = json!(id_token);
    }
    let mut response = response_with_status(&payload, 200)?;
    // `response_with_status` already sets the two cache headers.
    response.headers_mut().set("Content-Type", "application/json; charset=UTF-8")?;
    Ok(response)
}

// ---------------------------------------------------------------------------
// UserInfo and discovery
// ---------------------------------------------------------------------------

pub(crate) fn userinfo(request: &Request, env: &Env, params: Option<&Params>) -> Result<Response> {
    let header = request.headers().get("authorization")?.unwrap_or_default();
    let bearer = header
        .split_once(' ')
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, value)| value.trim().to_owned())
        .or_else(|| params.and_then(|params| params.get("access_token")).map(str::to_owned));
    let Some(bearer) = bearer.filter(|value| !value.is_empty()) else {
        return OAuthError::invalid_token("Missing bearer access token").response();
    };
    let grant = match verify(env, &bearer, "access") {
        Ok(grant) => grant,
        Err(error) => return OAuthError::invalid_token(error.description).response(),
    };
    let flavor = Flavor::parse(&grant.provider).unwrap_or(Flavor::Mock);
    response_with_status(&profile(flavor, &grant), 200)
}

pub(crate) fn discovery(request: &Request, env: &Env, oidc: bool) -> Result<Response> {
    let url = request.url()?;
    let origin = origin(&url);
    let (authorize, token, userinfo) = if oidc {
        (
            format!("{origin}{BASE}/oidc/authorize"),
            format!("{origin}{BASE}/oidc/token"),
            format!("{origin}{BASE}/oidc/userinfo"),
        )
    } else {
        (format!("{origin}{BASE}/authorize"), format!("{origin}{BASE}/token"), format!("{origin}{BASE}/userinfo"))
    };
    let mut payload = json!({
        "issuer":origin,
        "authorization_endpoint":authorize,
        "token_endpoint":token,
        "userinfo_endpoint":userinfo,
        "response_types_supported":["code"],
        "response_modes_supported":["query","form_post"],
        "grant_types_supported":["authorization_code","refresh_token"],
        "token_endpoint_auth_methods_supported":["client_secret_basic","client_secret_post","none"],
        "code_challenge_methods_supported":["S256","plain"],
        "scopes_supported":["openid","profile","email","offline_access"],
        "subject_types_supported":["public"],
        "claims_supported":["iss","sub","aud","exp","iat","nonce","name","email","email_verified","picture"],
        "authorization_response_iss_parameter_supported":true,
    });
    if env.secret("_APP_MOCK_OIDC_PRIVATE_JWK").is_ok() {
        payload["jwks_uri"] = json!(format!("{origin}{BASE}/jwks"));
    }
    if oidc {
        payload["id_token_signing_alg_values_supported"] = json!(["RS256"]);
        payload["userinfo_signing_alg_values_supported"] = json!(["none"]);
    }
    let mut response = response_with_status(&payload, 200)?;
    response.headers_mut().set("Cache-Control", "no-store")?;
    Ok(response)
}

// ---------------------------------------------------------------------------
// Identity and provider-specific profile shapes
// ---------------------------------------------------------------------------

struct Identity {
    sub: String,
    name: String,
    email: String,
    verified: bool,
    picture: String,
}

pub(crate) fn identity(provider: &str, client: &str) -> Identity {
    if let Some(id) = client.strip_prefix("canonical-") {
        let email = if id.contains('@') { id.to_owned() } else { format!("oauth.{id}@gmail.com") };
        return Identity {
            sub: id.to_owned(),
            name: "Canonical Email User".to_owned(),
            email,
            verified: true,
            picture: oauth2_mock::PHOTO.to_owned(),
        };
    }
    match provider {
        "mock-unverified" => Identity {
            sub: "2".to_owned(),
            name: "User Name Unverified".to_owned(),
            email: "useroauthunverified@localhost.test".to_owned(),
            verified: false,
            picture: oauth2_mock::PHOTO.to_owned(),
        },
        "mock-no-email" | "mock-link-only" => Identity {
            sub: "3".to_owned(),
            name: "User Name NoEmail".to_owned(),
            email: String::new(),
            verified: false,
            picture: oauth2_mock::PHOTO.to_owned(),
        },
        _ => Identity {
            sub: "1".to_owned(),
            name: "User Name".to_owned(),
            email: "useroauth@localhost.test".to_owned(),
            verified: true,
            picture: oauth2_mock::PHOTO.to_owned(),
        },
    }
}

pub(crate) fn profile(flavor: Flavor, grant: &Grant) -> Value {
    match flavor {
        Flavor::Github => json!({
            "id":number_or_text(&grant.sub),
            "login":grant.email.split('@').next().filter(|value| !value.is_empty()).unwrap_or("mock"),
            "name":grant.name,
            "email":grant.email,
            "avatar_url":grant.picture,
            "email_verified":grant.verified,
        }),
        Flavor::Gitlab => json!({
            "sub":grant.sub,
            "name":grant.name,
            "email":grant.email,
            "picture":grant.picture,
            "email_verified":grant.verified,
        }),
        Flavor::Discord => json!({
            "id":grant.sub,
            "username":grant.email.split('@').next().filter(|value| !value.is_empty()).unwrap_or("mock"),
            "discriminator":"0",
            "email":grant.email,
            "verified":grant.verified,
            "avatar":grant.picture,
        }),
        Flavor::Google => json!({
            "sub":grant.sub,
            "name":grant.name,
            "email":grant.email,
            "email_verified":grant.verified,
            "picture":grant.picture,
        }),
        Flavor::Microsoft => json!({
            "id":grant.sub,
            "displayName":grant.name,
            "userPrincipalName":grant.email,
            "mail":grant.email,
        }),
        Flavor::Apple => json!({
            "sub":grant.sub,
            "email":grant.email,
            "email_verified":grant.verified,
            "is_private_email":false,
        }),
        Flavor::Mock => json!({
            "sub":grant.sub,
            "name":grant.name,
            "email":grant.email,
            "email_verified":grant.verified,
            "picture":grant.picture,
        }),
    }
}

fn number_or_text(value: &str) -> Value {
    value.parse::<u64>().map_or_else(|_| json!(value), |number| json!(number))
}

pub(crate) fn id_token_claims(
    grant: &Grant,
    origin: &str,
    tenant: &str,
    flavor: Flavor,
    audience: &str,
    include_nonce: bool,
    issued: u64,
    expires: u64,
) -> Value {
    let mut claims = json!({
        "iss":flavor.issuer(origin, tenant),
        "sub":grant.sub,
        "aud":audience,
        "iat":issued,
        "exp":expires,
        "name":grant.name,
        "email":grant.email,
        "email_verified":grant.verified,
        "picture":grant.picture,
    });
    if include_nonce && !grant.nonce.is_empty() {
        claims["nonce"] = json!(grant.nonce);
    }
    match flavor {
        Flavor::Microsoft => {
            claims["tid"] = json!(tenant);
            claims["preferred_username"] = json!(grant.email);
        }
        Flavor::Apple => {
            claims["is_private_email"] = json!(false);
        }
        Flavor::Google => {
            claims["email_verified"] = json!(grant.verified);
        }
        _ => (),
    }
    claims
}

pub(crate) fn origin(url: &Url) -> String {
    let mut base = url.clone();
    base.set_path("");
    base.set_query(None);
    base.set_fragment(None);
    base.as_str().trim_end_matches('/').to_owned()
}

pub(crate) fn tenant(params: &Params) -> String {
    let tenant = params.text("tenant");
    if tenant.is_empty()
        || tenant.len() > 256
        || matches!(tenant, "." | "..")
        || tenant.bytes().any(|byte| !byte.is_ascii_alphanumeric() && !matches!(byte, b'.' | b'-'))
    {
        return "common".to_owned();
    }
    tenant.to_owned()
}
