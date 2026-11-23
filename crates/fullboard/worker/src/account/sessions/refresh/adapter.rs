use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use worker::{
    Env, Headers, Method, Request, RequestInit, RequestRedirect, Response, Result, Url, url::form_urlencoded,
};

use crate::{
    account::oauth2::{apple, microsoft_endpoint, oidc, transport},
    http, identifiers, oauth2_mock,
};

#[derive(Clone, Copy)]
enum Wire {
    Form,
    QueryPost,
    QueryGet,
    Basic,
    BasicId,
    BasicRefreshOnly,
    BasicUrlencoded,
    Bearer,
    ClientId,
    Yandex,
    TikTok,
    Vk,
    Instagram,
    Mock,
    NoExchange,
}

pub(super) struct Adapter {
    endpoint: String,
    wire: Wire,
    provider: String,
    id: String,
    stored_secret: String,
    oidc_binding: Option<oidc::Binding>,
    transport: transport::Transport,
}

pub(super) struct Tokens {
    pub access: String,
    pub refresh: String,
    pub expires_in: i64,
    pub photo: Option<String>,
    pub id_token: Option<String>,
    pub oidc_binding: Option<oidc::Binding>,
}

pub(super) enum Rejection {
    Unsupported,
    Invalid(&'static str),
    Unauthorized,
    Provider,
}

impl Rejection {
    pub(super) fn response(self) -> Result<Response> {
        match self {
            Self::Unsupported => http::error(
                400,
                "project_provider_unsupported",
                "The chosen OAuth provider is unsupported. Please check the <a href=\"/docs/client/account?sdk=web-default#accountCreateOAuth2Session\">Create OAuth2 Session docs</a> for the complete list of supported OAuth providers.",
            ),
            Self::Invalid(message) => http::error(400, "user_oauth2_bad_request", message),
            Self::Unauthorized => {
                http::error(401, "user_oauth2_unauthorized", "OAuth2 provider rejected the unauthorized request.")
            }
            Self::Provider => http::error(424, "user_oauth2_provider_error", "OAuth2 provider returned some error."),
        }
    }
}

impl Adapter {
    pub(super) fn new(
        request: &Request,
        env: &Env,
        provider: &str,
        id: &str,
        secret: &str,
        binding: Option<&Value>,
    ) -> Result<std::result::Result<Self, Rejection>> {
        use Wire::*;
        let oidc_binding = if provider == "oidc" {
            match binding {
                Some(value) => {
                    let Ok(binding) = serde_json::from_value::<oidc::Binding>(value.clone()) else {
                        return Ok(Err(Rejection::Invalid("Invalid OpenID Connect session binding.")));
                    };
                    if !binding.matches_client(id, secret) {
                        return Ok(Err(Rejection::Invalid("The OpenID Connect client changed. Sign in again.")));
                    }
                    Some(binding)
                }
                None => None,
            }
        } else {
            None
        };
        let endpoint = if crate::account::oauth2::configured::handles(provider) {
            let settings = serde_json::from_str::<Value>(secret).unwrap_or_default();
            let Some(endpoints) = crate::account::oauth2::configured::Endpoints::resolve(provider, &settings) else {
                return Ok(Err(Rejection::Invalid("Invalid OAuth2 provider endpoint.")));
            };
            Some(endpoints.token)
        } else {
            None
        };
        let (url, wire) = match provider {
            "amazon" => ("https://api.amazon.com/auth/o2/token", Form),
            "apple" => ("https://appleid.apple.com/auth/token", Form),
            "appwrite" => ("https://cloud.appwrite.io/v1/oauth2/console/token", Form),
            "atlassian" => ("https://auth.atlassian.com/oauth/token", Form),
            "autodesk" => ("https://developer.api.autodesk.com/authentication/v2/token", Basic),
            "bird" => ("https://platform.bird.com/v1/oauth/token", Form),
            "bitbucket" => ("https://bitbucket.org/site/oauth2/access_token", Basic),
            "bitly" => ("https://api-ssl.bitly.com/oauth/access_token", Form),
            "box" => ("https://account.box.com/api/oauth2/token", Form),
            "cloudflare" => ("https://dash.cloudflare.com/oauth2/token", Form),
            "dailymotion" => ("https://api.dailymotion.com/oauth/token", Form),
            "discord" => ("https://discordapp.com/api/oauth2/token", Form),
            "disqus" => ("https://disqus.com/api/oauth/2.0/access_token/?", Form),
            "dropbox" => ("https://api.dropboxapi.com/oauth2/token", Form),
            "etsy" => ("https://api.etsy.com/v3/public/oauth/token", ClientId),
            "facebook" => ("https://graph.facebook.com/v2.8/oauth/access_token", QueryGet),
            "figma" => ("https://api.figma.com/v1/oauth/refresh", BasicRefreshOnly),
            "github" => ("https://github.com/login/oauth/access_token", Form),
            "gitlab" => ("", QueryPost),
            "auth0" | "authentik" | "fusionauth" | "keycloak" | "oidc" | "okta" => ("", Form),
            "google" => ("https://oauth2.googleapis.com/token", QueryPost),
            "huggingface" => ("https://huggingface.co/oauth/token", BasicId),
            "instagram" => ("https://graph.instagram.com/refresh_access_token", Instagram),
            "kakao" => ("https://kauth.kakao.com/oauth/token", Form),
            "kick" => ("https://id.kick.com/oauth/token", Form),
            "line" => ("https://api.line.me/oauth2/v2.1/token", Form),
            "linear" => ("https://api.linear.app/oauth/token", Form),
            "linkedin" => ("https://www.linkedin.com/oauth/v2/accessToken", Form),
            "microsoft" => ("https://login.microsoftonline.com/", Form),
            "naver" => ("https://nid.naver.com/oauth2.0/token", Form),
            "netlify" => ("https://api.netlify.com/oauth/token", Form),
            "notion" => ("https://api.notion.com/v1/oauth/token", Basic),
            "patreon" => ("https://www.patreon.com/api/oauth2/token", Form),
            "paypal" => ("https://api.paypal.com/v1/oauth2/token", Basic),
            "paypalSandbox" => ("https://api.sandbox.paypal.com/v1/oauth2/token", Basic),
            "podio" => ("https://api.podio.com/oauth/token", Form),
            "railway" => ("https://backboard.railway.com/oauth/token", Basic),
            "reddit" => ("https://www.reddit.com/api/v1/access_token", Basic),
            "resend" => ("https://api.resend.com/oauth/token", Form),
            "roblox" => ("https://apis.roblox.com/oauth/v1/token", Form),
            "salesforce" => ("https://login.salesforce.com/services/oauth2/token", Basic),
            "slack" => ("https://slack.com/api/oauth.v2.access", QueryGet),
            "spotify" => ("https://accounts.spotify.com/api/token", Basic),
            "strava" => ("https://www.strava.com/oauth/token", Form),
            "stripe" => ("https://connect.stripe.com/oauth/token", Bearer),
            "tiktok" => ("https://open.tiktokapis.com/v2/oauth/token/", TikTok),
            "tradeshift" => ("https://api.tradeshift.com/tradeshift/auth/token", Basic),
            "tradeshiftBox" => ("https://api-sandbox.tradeshift.com/tradeshift/auth/token", Basic),
            "twitch" => ("https://id.twitch.tv/oauth2/token", QueryPost),
            "vercel" => ("https://api.vercel.com/login/oauth/token", Form),
            "vipps" => ("https://api.vipps.no/access-management-1.0/access/oauth2/token", BasicUrlencoded),
            "vippsSandbox" => ("https://apitest.vipps.no/access-management-1.0/access/oauth2/token", BasicUrlencoded),
            "vk" => ("https://id.vk.ru/oauth2/auth", Vk),
            "webflow" => ("", NoExchange),
            "wordpress" => ("https://public-api.wordpress.com/oauth2/token", Form),
            "workos" => ("https://api.workos.com/user_management/authenticate", Form),
            "x" => ("https://api.x.com/2/oauth2/token", BasicId),
            "yahoo" => ("https://api.login.yahoo.com/oauth2/get_token", Basic),
            "yammer" => ("https://www.yammer.com/oauth2/access_token?", Form),
            "yandex" => ("https://oauth.yandex.com/token", Yandex),
            "zoho" => ("https://accounts.zoho.com/oauth/v2/token", Form),
            "zoom" => ("https://zoom.us/oauth/token", Basic),
            "mock" | "mock-unverified" | "mock-no-email" | "mock-link-only" => {
                if !oauth2_mock::allowed(&request.url()?, env) {
                    return Ok(Err(Rejection::Unsupported));
                }
                ("", Mock)
            }
            _ => return Ok(Err(Rejection::Unsupported)),
        };
        Ok(Ok(Self {
            endpoint: endpoint.map_or_else(|| url.to_owned(), |endpoint| endpoint.to_string()),
            wire,
            provider: provider.to_owned(),
            id: id.to_owned(),
            stored_secret: secret.to_owned(),
            oidc_binding,
            transport: transport::Transport::for_request(request, env)?,
        }))
    }

    pub(super) async fn exchange(&self, previous: &str) -> std::result::Result<Tokens, Rejection> {
        use Wire::*;
        if matches!(self.wire, Mock) {
            return self.mock(previous);
        }
        if matches!(self.wire, NoExchange) {
            return Ok(Tokens {
                access: String::new(),
                refresh: previous.to_owned(),
                expires_in: 0,
                photo: None,
                id_token: None,
                oidc_binding: None,
            });
        }
        let oidc_binding = if self.provider == "oidc" {
            let binding = match &self.oidc_binding {
                Some(binding) => binding.clone(),
                None => oidc::Binding::for_imported_session(&self.transport, &self.id, &self.stored_secret)
                    .await
                    .ok_or(Rejection::Provider)?,
            };
            Some(binding)
        } else {
            None
        };
        let mut url = if let Some(binding) = &oidc_binding {
            binding.token().ok_or(Rejection::Provider)?
        } else {
            Url::parse(&self.endpoint).map_err(|_| Rejection::Unsupported)?
        };
        let decoded = serde_json::from_str::<Value>(&self.stored_secret).unwrap_or(Value::Null);
        let client_secret = match self.provider.as_str() {
            "apple" => apple::client_secret(&self.id, &decoded).await.ok_or(Rejection::Provider)?,
            "oidc" => decoded["clientSecret"]
                .as_str()
                .filter(|value| !value.is_empty())
                .ok_or(Rejection::Invalid("OpenID Connect client secret is required."))?
                .to_owned(),
            "auth0" | "authentik" | "discord" | "fusionauth" | "github" | "gitlab" | "google" | "kakao"
            | "keycloak" | "microsoft" | "okta" | "salesforce" | "zoho" => {
                decoded["clientSecret"].as_str().unwrap_or(&self.stored_secret).to_owned()
            }
            _ => self.stored_secret.clone(),
        };
        if self.provider == "microsoft" {
            url = microsoft_endpoint(&decoded, "token").ok_or(Rejection::Invalid("Microsoft tenant is required."))?;
        }
        let headers = Headers::new();
        if self.provider == "reddit" {
            set(&headers, "User-Agent", &format!("web:{}:1.0 (by Appwrite)", self.id))?;
        } else {
            set(&headers, "User-Agent", "Appwrite OAuth2")?;
        }
        if matches!(self.provider.as_str(), "github" | "cloudflare") {
            set(&headers, "Accept", "application/json")?;
        }
        if self.provider == "tiktok" {
            set(&headers, "Cache-Control", "no-cache")?;
        }
        let mut params = vec![("grant_type", "refresh_token"), ("refresh_token", previous)];
        let mut device_id = None;
        let state;
        match self.wire {
            Form | QueryPost | QueryGet | TikTok | Vk => {
                let field = if matches!(self.wire, TikTok) { "client_key" } else { "client_id" };
                params.extend([(field, self.id.as_str()), ("client_secret", &client_secret)]);
                if matches!(self.wire, Vk) {
                    let (device, proof) = previous.split_once(':').unwrap_or((previous, ""));
                    device_id = Some(device);
                    state = identifiers::random_hex::<16>().map_err(|_| Rejection::Provider)?;
                    params[1].1 = proof;
                    params.extend([("device_id", device), ("state", &state)]);
                }
                if matches!(self.provider.as_str(), "facebook" | "linkedin") {
                    params.push(("redirect_uri", ""));
                }
            }
            Basic | BasicId | BasicUrlencoded | BasicRefreshOnly | Yandex => {
                let credential = if matches!(self.wire, BasicUrlencoded) {
                    crate::account::oauth2::vipps_credentials(&self.id, &client_secret)
                } else {
                    format!("{}:{}", self.id, client_secret)
                };
                set(&headers, "Authorization", &format!("Basic {}", STANDARD.encode(credential)))?;
                match self.wire {
                    BasicId => params.push(("client_id", &self.id)),
                    BasicRefreshOnly => {
                        params.remove(0);
                    }
                    Yandex => params[0].1 = "authorization_code",
                    _ => (),
                }
            }
            Bearer => set(&headers, "Authorization", &format!("Bearer {client_secret}"))?,
            ClientId => params.push(("client_id", &self.id)),
            Instagram => params = vec![("grant_type", "ig_refresh_token"), ("access_token", previous)],
            Mock | NoExchange => unreachable!("handled before constructing the request"),
        }

        let mut init = RequestInit::new();
        if matches!(self.wire, QueryGet | QueryPost | Instagram) {
            url.query_pairs_mut().extend_pairs(params);
        } else {
            let body = form_urlencoded::Serializer::new(String::new()).extend_pairs(params).finish();
            let content_type = match self.provider.as_str() {
                "amazon" => "application/x-www-form-urlencoded;charset=UTF-8",
                "kakao" => "application/x-www-form-urlencoded;charset=utf-8",
                _ => "application/x-www-form-urlencoded",
            };
            set(&headers, "Content-Type", content_type)?;
            init.with_body(Some(body.into()));
        }
        let method = if matches!(self.wire, QueryGet | Instagram) { Method::Get } else { Method::Post };
        init.with_method(method).with_headers(headers).with_redirect(RequestRedirect::Error);
        let data = send(&self.transport, url, init).await?;
        let tokens = self.decode(&data)?;
        let access = tokens["access_token"].as_str().filter(|token| !token.is_empty()).ok_or(Rejection::Provider)?;
        let refresh = if matches!(self.wire, Instagram) {
            access.to_owned()
        } else if let Some(new) = tokens["refresh_token"].as_str().filter(|value| !value.is_empty()) {
            device_id.map_or_else(|| new.to_owned(), |id| format!("{id}:{new}"))
        } else if matches!(self.wire, Vk) {
            String::new()
        } else {
            previous.to_owned()
        };
        let expires_in =
            tokens["expires_in"].as_i64().or_else(|| tokens["expires_in"].as_str()?.parse().ok()).unwrap_or(0);
        if access.chars().count() > 16_384
            || refresh.chars().count() > 16_384
            || expires_in.abs_diff(0) > i64::MAX as u64 / 1000
        {
            return Err(Rejection::Provider);
        }
        let id_token = tokens["id_token"].as_str().filter(|value| value.len() <= 8192).map(str::to_owned);
        let photo = crate::account::oauth2::inline_token_photo(&self.provider, &tokens);
        Ok(Tokens { access: access.to_owned(), refresh, expires_in, photo, id_token, oidc_binding })
    }

    pub(super) async fn profile_photo(&self, access: &str, id_token: Option<&str>) -> Option<String> {
        crate::account::oauth2::profile_photo(
            &self.transport,
            &self.provider,
            &self.id,
            access,
            &self.stored_secret,
            id_token,
        )
        .await
    }

    fn decode(&self, data: &[u8]) -> std::result::Result<Value, Rejection> {
        let data = std::str::from_utf8(data).map_err(|_| Rejection::Provider)?;
        let urlencoded = || {
            let mut form = Url::parse("https://oauth-response.invalid/").expect("static URL");
            form.set_query(Some(data));
            Value::Object(form.query_pairs().map(|(name, value)| (name.into_owned(), json!(value))).collect())
        };
        let form_fallback = matches!(self.provider.as_str(), "github" | "huggingface" | "cloudflare");
        let data = if self.provider == "bitly" {
            urlencoded()
        } else if let Ok(value) = serde_json::from_str::<Value>(data) {
            value
        } else if form_fallback {
            urlencoded()
        } else {
            return Err(Rejection::Provider);
        };
        if data.get("error").is_some_and(|error| !error.is_null() && error != "") {
            return Err(Rejection::Invalid("OAuth2 provider rejected the bad request."));
        }
        if self.provider == "slack" { Ok(data["authed_user"].clone()) } else { Ok(data) }
    }

    fn mock(&self, previous: &str) -> std::result::Result<Tokens, Rejection> {
        let tokens = oauth2_mock::grant_token(&self.id, &self.stored_secret, oauth2_mock::Grant::Refresh(previous))
            .map_err(|message| {
                Rejection::Invalid(match message {
                    "Invalid client ID" => "Invalid client ID: No description",
                    "Invalid client secret" => "Invalid client secret: No description",
                    _ => "Invalid refresh token: No description",
                })
            })?;
        let photo = match self.provider.as_str() {
            "mock" if tokens.access == "refreshed-123456" => Some(oauth2_mock::REFRESHED_PHOTO),
            "mock" => Some(oauth2_mock::PHOTO),
            _ => None,
        };
        Ok(Tokens {
            access: tokens.access,
            refresh: tokens.refresh.to_owned(),
            expires_in: i64::from(tokens.expires_in),
            photo: photo.map(str::to_owned),
            id_token: None,
            oidc_binding: None,
        })
    }
}

fn set(headers: &Headers, name: &str, value: &str) -> std::result::Result<(), Rejection> {
    headers.set(name, value).map_err(|_| Rejection::Provider)
}

async fn send(client: &transport::Transport, url: Url, init: RequestInit) -> std::result::Result<Vec<u8>, Rejection> {
    match client.send(&url, init).await {
        Ok(bytes) => Ok(bytes),
        Err(transport::Error::Status(400)) => Err(Rejection::Invalid("OAuth2 provider rejected the bad request.")),
        Err(transport::Error::Status(401)) => Err(Rejection::Unauthorized),
        Err(_) => Err(Rejection::Provider),
    }
}
