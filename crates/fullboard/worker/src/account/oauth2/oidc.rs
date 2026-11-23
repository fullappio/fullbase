use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use worker::{Env, Headers, Method, RequestInit, Url};

use crate::{auth_secrets, session};

use super::{configured::https_url, transport::Transport};

const PURPOSE: &str = "oauth2-oidc-endpoints";
pub(in crate::account) const CREDENTIALS_FIELD: &str = "oidcBinding";

pub(super) struct Discovery {
    pub authorization: Url,
    pub exchange: Exchange,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Exchange {
    pub binding: Binding,
    userinfo: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub(in crate::account) struct Binding {
    token: String,
    client_revision: String,
}

impl Discovery {
    pub async fn resolve(transport: &Transport, client: &str, secret: &str) -> Option<Self> {
        let settings: Value = serde_json::from_str(secret).ok()?;
        let authorization = nonempty(&settings["authorizationEndpoint"]);
        let token = nonempty(&settings["tokenEndpoint"]);
        let userinfo = nonempty(&settings["userInfoEndpoint"]).or_else(|| nonempty(&settings["userinfoEndpoint"]));
        let metadata = if authorization.is_none() || token.is_none() || userinfo.is_none() {
            metadata(transport, &settings).await?
        } else {
            Value::Null
        };
        let endpoint = |explicit: Option<&str>, key: &str| https_url(explicit.or_else(|| nonempty(&metadata[key]))?);
        Some(Self {
            authorization: endpoint(authorization, "authorization_endpoint")?,
            exchange: Exchange {
                binding: Binding::new(endpoint(token, "token_endpoint")?, client, &settings),
                userinfo: endpoint(userinfo, "userinfo_endpoint")?.to_string(),
            },
        })
    }
}

impl Exchange {
    pub fn seal(&self, env: &Env, project: &str, user: &str, nonce: &str) -> worker::Result<String> {
        let payload = serde_json::to_string(self)?;
        auth_secrets::seal(env, project, user, PURPOSE, nonce, &payload)
    }

    pub fn open(env: &Env, project: &str, user: &str, nonce: &str, sealed: &str) -> worker::Result<Self> {
        let payload = auth_secrets::open(env, project, user, PURPOSE, nonce, sealed)?;
        Ok(serde_json::from_str(&payload)?)
    }

    pub fn userinfo(&self) -> Option<Url> {
        https_url(&self.userinfo)
    }
}

impl Binding {
    fn new(token: Url, client: &str, settings: &Value) -> Self {
        Self { token: token.to_string(), client_revision: client_revision(client, settings) }
    }

    pub async fn for_imported_session(transport: &Transport, client: &str, secret: &str) -> Option<Self> {
        let settings: Value = serde_json::from_str(secret).ok()?;
        let token = if let Some(endpoint) = nonempty(&settings["tokenEndpoint"]) {
            https_url(endpoint)?
        } else {
            let metadata = metadata(transport, &settings).await?;
            https_url(nonempty(&metadata["token_endpoint"])?)?
        };
        Some(Self::new(token, client, &settings))
    }

    pub fn matches_client(&self, client: &str, secret: &str) -> bool {
        serde_json::from_str::<Value>(secret)
            .is_ok_and(|settings| self.client_revision == client_revision(client, &settings))
    }

    pub fn token(&self) -> Option<Url> {
        https_url(&self.token)
    }
}

async fn metadata(transport: &Transport, settings: &Value) -> Option<Value> {
    let url = https_url(nonempty(&settings["wellKnownEndpoint"])?)?;
    let headers = Headers::new();
    headers.set("Accept", "application/json").ok()?;
    let mut init = RequestInit::new();
    init.with_method(Method::Get).with_headers(headers);
    let bytes = transport.send(&url, init).await.ok()?;
    serde_json::from_slice::<Value>(&bytes).ok()
}

fn client_revision(client: &str, settings: &Value) -> String {
    session::digest(
        &json!([client, settings["clientSecret"], settings["wellKnownEndpoint"], settings["tokenEndpoint"]])
            .to_string(),
    )
}

fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|value| !value.is_empty())
}
