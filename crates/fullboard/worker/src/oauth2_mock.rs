//! Development-only OAuth2 mock provider.
//!
//! The legacy routes here mirror the PHP fixtures one-for-one:
//!
//! * `GET /v1/mock/tests/general/oauth2` authorizes and redirects with
//!   `code=abcdef` and the caller's `state`;
//! * `GET .../token` exchanges that fixed code or `tuvwxyz` for the fixed
//!   access tokens used by the account e2e suite;
//! * `GET .../user`, `/user-unverified`, `/user-no-email` return the synthetic
//!   profiles, and `/photo`, `/photo-refreshed` the two PNG fixtures.
//!
//! [`protocol`] adds the standards-shaped authorization server (PKCE,
//! refresh, expiry, errors, discovery) driven by `oauth2-mock-proof.mjs`.
//! Every route requires a loopback request and `_APP_ENV=development`.

pub(crate) mod protocol;

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use worker::{Env, Method, Request, Response, Result, Url};

use crate::{http, origin};

const BASE: &str = "/v1/mock/tests/general/oauth2";
pub(crate) const PHOTO: &str = "http://localhost/v1/mock/tests/general/oauth2/photo";
pub(crate) const REFRESHED_PHOTO: &str = "http://localhost/v1/mock/tests/general/oauth2/photo-refreshed";
const PHOTO_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAIAAAAlC+aJAAAATUlEQVR42u3PQQ0AAAgEoNP+nbWBfzdoQGXyWicCAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICArcFUYYBf4Fjt4EAAAAASUVORK5CYII=";
const REFRESHED_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAYAAACqaXHeAAAAPUlEQVR42u3BAQEAAACCIP+vbkhAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACEG12AAAH7Qv1cAAAAAElFTkSuQmCC";

pub(crate) enum Route {
    Authorize,
    Token,
    User(Profile),
    Photo(bool),
    Result(bool),
}

#[derive(Clone, Copy)]
pub(crate) enum Profile {
    Verified,
    Unverified,
    NoEmail,
}

pub(crate) enum Grant<'a> {
    Code(&'a str),
    Refresh(&'a str),
}

pub(crate) struct Tokens {
    pub access: String,
    pub refresh: &'static str,
    pub expires_in: u32,
}

pub(crate) fn allowed(url: &Url, env: &Env) -> bool {
    loopback(url) && origin::variable(env, "_APP_ENV").as_deref() == Some("development")
}

fn loopback(url: &Url) -> bool {
    matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
}

impl Route {
    pub(crate) fn lookup(method: &Method, path: &str) -> Option<Self> {
        if method != &Method::Get {
            return None;
        }
        match path.strip_prefix(BASE)? {
            "" => Some(Self::Authorize),
            "/token" => Some(Self::Token),
            "/user" => Some(Self::User(Profile::Verified)),
            "/user-unverified" => Some(Self::User(Profile::Unverified)),
            "/user-no-email" => Some(Self::User(Profile::NoEmail)),
            "/photo" => Some(Self::Photo(false)),
            "/photo-refreshed" => Some(Self::Photo(true)),
            "/success" => Some(Self::Result(true)),
            "/failure" => Some(Self::Result(false)),
            _ => None,
        }
    }

    pub(crate) fn respond(self, request: &Request, env: &Env) -> Result<Response> {
        let url = request.url()?;
        if !allowed(&url, env) {
            return http::route_not_found();
        }
        let field = |name| {
            url.query_pairs()
                .filter(|(key, _)| key == name)
                .last()
                .map(|(_, value)| value.into_owned())
                .unwrap_or_default()
        };
        match self {
            Self::Authorize => {
                let Ok(mut callback) = Url::parse(&field("redirect_uri")) else {
                    return invalid("Invalid callback URL");
                };
                if !loopback(&callback)
                    || !matches!(callback.scheme(), "http" | "https")
                    || !callback.username().is_empty()
                    || callback.password().is_some()
                {
                    return invalid("Invalid callback URL");
                }
                callback.query_pairs_mut().append_pair("code", "abcdef").append_pair("state", &field("state"));
                let mut response = Response::empty()?.with_status(301);
                response.headers_mut().set("Location", callback.as_str())?;
                Ok(response)
            }
            Self::Token => {
                let code = field("code");
                let refresh = field("refresh_token");
                let grant = match field("grant_type").as_str() {
                    "" | "authorization_code" => Grant::Code(&code),
                    "refresh_token" => Grant::Refresh(&refresh),
                    _ => return invalid("Invalid grant type"),
                };
                match grant_token(&field("client_id"), &field("client_secret"), grant) {
                    Ok(tokens) => http::json_response(&json!({
                        "access_token":tokens.access,"refresh_token":tokens.refresh,"expires_in":tokens.expires_in
                    })),
                    Err(message) => invalid(message),
                }
            }
            Self::User(kind) => match profile(kind, &field("token")) {
                Ok(user) => http::json_response(&user),
                Err(message) => invalid(message),
            },
            Self::Photo(refreshed) => {
                let data = if refreshed { REFRESHED_PNG } else { PHOTO_PNG };
                let mut response = Response::from_bytes(STANDARD.decode(data).expect("synthetic PNG"))?;
                response.headers_mut().set("Content-Type", "image/png")?;
                Ok(response)
            }
            Self::Result(success) => {
                let result = if success { "success" } else { "failure" };
                Ok(http::json_response(&json!({"result":result}))?.with_status(if success { 200 } else { 400 }))
            }
        }
    }
}

fn invalid(message: &'static str) -> Result<Response> {
    http::error(400, "general_mock", message)
}

pub(crate) fn grant_token(id: &str, secret: &str, grant: Grant<'_>) -> std::result::Result<Tokens, &'static str> {
    let canonical = id.starts_with("canonical-");
    if id != "1" && !canonical {
        return Err("Invalid client ID");
    }
    if secret != "123456" {
        return Err("Invalid client secret");
    }
    let access = match grant {
        Grant::Code("abcdef") => "123456",
        Grant::Refresh("tuvwxyz") => "refreshed-123456",
        Grant::Code(_) => return Err("Invalid token"),
        Grant::Refresh(_) => return Err("Invalid refresh token"),
    };
    Ok(Tokens { access: if canonical { id } else { access }.to_owned(), refresh: "tuvwxyz", expires_in: 14_400 })
}

pub(crate) fn profile(kind: Profile, access: &str) -> std::result::Result<Value, &'static str> {
    match (kind, access) {
        (Profile::Unverified, "123456") => Ok(json!({
            "id":2,"name":"User Name Unverified","email":"useroauthunverified@localhost.test","verified":false
        })),
        (Profile::NoEmail, "123456") => Ok(json!({"id":3,"name":"User Name NoEmail"})),
        (Profile::Verified, "123456" | "refreshed-123456") => {
            let photo = if access == "123456" { PHOTO } else { REFRESHED_PHOTO };
            Ok(json!({"id":1,"name":"User Name","email":"useroauth@localhost.test","verified":true,"photo":photo}))
        }
        (Profile::Verified, token) if token.starts_with("canonical-") => {
            let id = token.strip_prefix("canonical-").expect("matched prefix");
            let email = if id.contains('@') { id.to_owned() } else { format!("oauth.{id}@gmail.com") };
            Ok(json!({"id":id,"name":"Canonical Email User","email":email,"verified":true,"photo":PHOTO}))
        }
        _ => Err("Invalid token"),
    }
}
