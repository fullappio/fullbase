//! Development-only OAuth2/OIDC mock authorization server.
//!
//! The legacy routes (`id-token`, `jwks`, `native`) mirror the PHP fixtures
//! used by the e2e suites. The protocol routes add a small RFC 6749 / OpenID
//! Connect authorization server for proofs:
//!
//! * `GET  /v1/mock/tests/general/oauth2/authorize`
//! * `POST /v1/mock/tests/general/oauth2/token`
//! * `GET  /v1/mock/tests/general/oauth2/userinfo`
//! * `GET  /v1/mock/tests/general/oauth2/.well-known/oauth-authorization-server`
//! * `GET  /v1/mock/tests/general/oauth2/oidc/authorize`
//! * `GET|POST /v1/mock/tests/general/oauth2/oidc/token`
//! * `GET  /v1/mock/tests/general/oauth2/oidc/userinfo`
//! * `GET  /v1/mock/tests/general/oauth2/.well-known/openid-configuration`
//!
//! Every route requires a loopback request and `_APP_ENV=development`.
//! OIDC signing additionally requires `_APP_MOCK_OIDC_PRIVATE_JWK`.

mod signing;
mod token;

use serde_json::{Map, Value, json};
use worker::{Env, Method, Request, Response, Result};

use crate::{http, oauth2_mock, oauth2_mock::protocol};

const AUTHORIZE: &str = "/v1/mock/tests/general/oauth2/authorize";
const TOKEN: &str = "/v1/mock/tests/general/oauth2/token";
const USERINFO: &str = "/v1/mock/tests/general/oauth2/userinfo";
const OAUTH_DISCOVERY: &str = "/v1/mock/tests/general/oauth2/.well-known/oauth-authorization-server";
const OIDC_AUTHORIZE: &str = "/v1/mock/tests/general/oauth2/oidc/authorize";
const OIDC_TOKEN: &str = "/v1/mock/tests/general/oauth2/oidc/token";
const OIDC_USERINFO: &str = "/v1/mock/tests/general/oauth2/oidc/userinfo";
const OIDC_DISCOVERY: &str = "/v1/mock/tests/general/oauth2/.well-known/openid-configuration";
const OIDC_DISCOVERY_ALIAS: &str = "/v1/mock/tests/general/oauth2/oidc/.well-known/openid-configuration";

pub(crate) enum Route {
    IdToken,
    Jwks,
    Native,
    Authorize,
    Token,
    UserInfo,
    Discovery,
    OidcAuthorize,
    OidcToken,
    OidcUserInfo,
    OidcDiscovery,
}

impl Route {
    pub(crate) fn lookup(method: &Method, path: &str) -> Option<Self> {
        match (method, path) {
            (Method::Get, "/v1/mock/tests/general/oauth2/id-token") => Some(Self::IdToken),
            (Method::Get, "/v1/mock/tests/general/oauth2/jwks") => Some(Self::Jwks),
            (Method::Patch, "/v1/mock/tests/general/oauth2/native") => Some(Self::Native),
            (Method::Get, AUTHORIZE) => Some(Self::Authorize),
            (Method::Post, TOKEN) => Some(Self::Token),
            (Method::Get, USERINFO) => Some(Self::UserInfo),
            (Method::Get, OAUTH_DISCOVERY) => Some(Self::Discovery),
            (Method::Get, OIDC_AUTHORIZE) => Some(Self::OidcAuthorize),
            (Method::Get | Method::Post, OIDC_TOKEN) => Some(Self::OidcToken),
            (Method::Get, OIDC_USERINFO) => Some(Self::OidcUserInfo),
            (Method::Get, OIDC_DISCOVERY | OIDC_DISCOVERY_ALIAS) => Some(Self::OidcDiscovery),
            _ => None,
        }
    }

    pub(crate) async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        let url = request.url()?;
        let local = oauth2_mock::allowed(&url, env);
        match self {
            Self::Native => {
                if signing::private_key(request, env)?.is_none() {
                    return http::route_not_found();
                }
                crate::project::configure_mock_native(request, env).await
            }
            Self::IdToken => id_token(request, env).await,
            Self::Jwks => {
                let Some(private) = signing::private_key(request, env)? else {
                    return http::route_not_found();
                };
                let key = signing::public_key(&private)?;
                let mut response = http::json_response(&json!({"keys":[key]}))?;
                response.headers_mut().set("Cache-Control", "private, no-store")?;
                Ok(response)
            }
            Self::Authorize => {
                if !local {
                    return http::route_not_found();
                }
                let params = protocol::Params::read(request).await?;
                protocol::authorize(request, env, &params, false)
            }
            Self::Token => {
                if !local {
                    return http::route_not_found();
                }
                token::handle(request, env, false).await
            }
            Self::UserInfo => {
                if !local {
                    return http::route_not_found();
                }
                let params = protocol::Params::read(request).await?;
                protocol::userinfo(request, env, Some(&params))
            }
            Self::Discovery => {
                if !local {
                    return http::route_not_found();
                }
                protocol::discovery(request, env, false)
            }
            Self::OidcAuthorize => {
                if !local || signing::private_key(request, env)?.is_none() {
                    return http::route_not_found();
                }
                let params = protocol::Params::read(request).await?;
                protocol::authorize(request, env, &params, true)
            }
            Self::OidcToken => {
                if !local || signing::private_key(request, env)?.is_none() {
                    return http::route_not_found();
                }
                token::handle(request, env, true).await
            }
            Self::OidcUserInfo => {
                if !local || signing::private_key(request, env)?.is_none() {
                    return http::route_not_found();
                }
                let params = protocol::Params::read(request).await?;
                protocol::userinfo(request, env, Some(&params))
            }
            Self::OidcDiscovery => {
                if !local || signing::private_key(request, env)?.is_none() {
                    return http::route_not_found();
                }
                protocol::discovery(request, env, true)
            }
        }
    }
}

async fn id_token(request: &Request, env: &Env) -> Result<Response> {
    let Some(private) = signing::private_key(request, env)? else {
        return http::route_not_found();
    };
    let url = request.url()?;
    let get = |name| url.query_pairs().filter(|(key, _)| key == name).last().map(|(_, value)| value.into_owned());
    let Some(claims) = get("claims") else {
        return http::error(400, "general_argument_invalid", "Param \"claims\" is not optional.");
    };
    let header = get("header").unwrap_or_default();
    if claims.chars().count() > 4096 || header.chars().count() > 1024 {
        return http::error(400, "general_mock", "Invalid claims or header");
    }
    let claims = match serde_json::from_str::<Value>(&claims) {
        Ok(claims @ (Value::Object(_) | Value::Array(_))) => claims,
        _ => return http::error(400, "general_mock", "Invalid claims or header"),
    };
    let extras = match header.as_str() {
        "" => Map::new(),
        _ => match serde_json::from_str::<Map<String, Value>>(&header) {
            Ok(extras) => extras,
            Err(_) => return http::error(400, "general_mock", "Invalid claims or header"),
        },
    };
    let Some(token) = signing::sign_jwt(&private, extras, &claims).await else {
        return Err(signing::invalid_key());
    };
    let mut response = http::json_response(&json!({"token": token}))?;
    response.headers_mut().set("Cache-Control", "private, no-store")?;
    Ok(response)
}

pub(crate) fn verification_key(request: &Request, env: &Env) -> Result<Option<Value>> {
    signing::verification_key(request, env)
}

fn _unused(_: &Url) -> Error {
    Error::RustError(String::new())
}