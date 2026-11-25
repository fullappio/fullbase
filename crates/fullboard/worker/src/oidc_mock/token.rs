//! Token endpoint for the OAuth2 and OIDC mock providers.
//!
//! The handler lives beside the RSA signer because the ID token needs Web
//! Crypto, which is async. Everything else (client authentication, code
//! redemption, PKCE, refresh rotation, expiry) is shared with the OAuth2 mock
//! through [`crate::oauth2_mock::protocol`].

use serde_json::Map;
use worker::{Env, Request, Response, Result};

use super::signing;
use crate::oauth2_mock::protocol::{self, Flavor, OAuthError, Params};

pub(crate) async fn handle(request: &mut Request, env: &Env, oidc: bool) -> Result<Response> {
    let params = match Params::read(request).await {
        Ok(params) => params,
        Err(_) => return OAuthError::invalid_request("Malformed token request").response(),
    };
    let client = match protocol::authenticate(&params) {
        Ok(client) => client,
        Err(error) => return error.response(),
    };
    let tokens = match protocol::token_grant(env, &params, &client) {
        Ok(tokens) => tokens,
        Err(error) => return error.response(),
    };
    let flavor = Flavor::parse(&tokens.subject.provider).unwrap_or(Flavor::Mock);
    let id_token = if oidc || flavor.is_oidc() {
        let Some(private) = signing::private_key(request, env)? else {
            return OAuthError::server_error("The local OIDC signing key is not configured").response();
        };
        let origin = protocol::origin(&request.url()?);
        let tenant = protocol::tenant(&params);
        let issued = protocol::now();
        let claims = protocol::id_token_claims(
            &tokens.subject,
            &origin,
            &tenant,
            flavor,
            &client.id,
            !tokens.refresh_grant,
            issued,
            issued + tokens.expires_in,
        );
        let header = Map::new();
        let Some(token) = signing::sign_jwt(&private, header, &claims).await else {
            return OAuthError::server_error("The local OIDC signing key could not sign the ID token").response();
        };
        Some(token)
    } else {
        None
    };
    protocol::token_response(&params, flavor, &tokens, id_token.as_deref())
}
