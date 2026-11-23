mod apple;

use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::StreamExt;
use serde_json::{Value, json};
use worker::{AbortSignal, Env, Fetch, Headers, Method, Request, RequestInit, RequestRedirect, Response, Result, Url};

use crate::{http, identifiers};

const MAX_RESPONSE_BYTES: usize = 65_536;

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
}

pub(super) struct Tokens {
    pub access: String,
    pub refresh: String,
    pub expires_in: i64,
    pub photo: Option<&'static str>,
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
    ) -> Result<std::result::Result<Self, Rejection>> {
        use Wire::*;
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
            "gitlab" => {
                let config: Value = serde_json::from_str(secret).unwrap_or(Value::Null);
                let endpoint = config["endpoint"].as_str().unwrap_or_default().trim_end_matches('/');
                if !matches!(endpoint, "" | "https://gitlab.com") {
                    return Ok(Err(Rejection::Unsupported));
                }
                ("https://gitlab.com/oauth/token", QueryPost)
            }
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
            "podio" => ("https://podio.com/oauth/oauth/token", Form),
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
                let local = matches!(request.url()?.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
                if !local || !env.var("_APP_ENV").is_ok_and(|env| env.to_string() == "development") {
                    return Ok(Err(Rejection::Unsupported));
                }
                ("", Mock)
            }
            _ => return Ok(Err(Rejection::Unsupported)),
        };
        Ok(Ok(Self {
            endpoint: url.to_owned(),
            wire,
            provider: provider.to_owned(),
            id: id.to_owned(),
            stored_secret: secret.to_owned(),
        }))
    }

    pub(super) async fn exchange(&self, previous: &str) -> std::result::Result<Tokens, Rejection> {
        use Wire::*;
        if matches!(self.wire, Mock) {
            return self.mock(previous);
        }
        if matches!(self.wire, NoExchange) {
            return Ok(Tokens { access: String::new(), refresh: previous.to_owned(), expires_in: 0, photo: None });
        }
        let mut url = Url::parse(&self.endpoint).map_err(|_| Rejection::Unsupported)?;
        let decoded = serde_json::from_str::<Value>(&self.stored_secret).unwrap_or(Value::Null);
        let client_secret = match self.provider.as_str() {
            "apple" => apple::client_secret(&self.id, &decoded).await.ok_or(Rejection::Provider)?,
            "github" | "gitlab" | "google" | "discord" | "kakao" | "microsoft" | "salesforce" | "zoho" => {
                decoded["clientSecret"].as_str().unwrap_or(&self.stored_secret).to_owned()
            }
            _ => self.stored_secret.clone(),
        };
        if self.provider == "microsoft" {
            let tenant = decoded["tenantID"]
                .as_str()
                .filter(|tenant| {
                    !matches!(*tenant, "" | "." | "..")
                        && tenant.len() <= 256
                        && tenant.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
                })
                .ok_or(Rejection::Invalid("Microsoft tenant is required."))?;
            url.path_segments_mut()
                .map_err(|_| Rejection::Unsupported)?
                .clear()
                .extend([tenant, "oauth2", "v2.0", "token"]);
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
                    format!("{}:{}", form_component(&self.id), form_component(&client_secret))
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

        let original_query = url.query().map(str::to_owned);
        url.query_pairs_mut().extend_pairs(params);
        let query = matches!(self.wire, QueryGet | QueryPost | Instagram);
        let mut init = RequestInit::new();
        if !query {
            let body = url.query().unwrap_or_default().to_owned();
            url.set_query(original_query.as_deref());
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
        let data = send(url, init).await?;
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
        Ok(Tokens { access: access.to_owned(), refresh, expires_in, photo: None })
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
        let canonical = self.id.starts_with("canonical-");
        if self.id != "1" && !canonical {
            return Err(Rejection::Invalid("Invalid client ID: No description"));
        }
        if self.stored_secret != "123456" {
            return Err(Rejection::Invalid("Invalid client secret: No description"));
        }
        if previous != "tuvwxyz" {
            return Err(Rejection::Invalid("Invalid refresh token: No description"));
        }
        let (access, photo) = if canonical {
            (self.id.clone(), "http://localhost/v1/mock/tests/general/oauth2/photo")
        } else {
            ("refreshed-123456".to_owned(), "http://localhost/v1/mock/tests/general/oauth2/photo-refreshed")
        };
        Ok(Tokens { access, refresh: previous.to_owned(), expires_in: 14_400, photo: Some(photo) })
    }
}

fn form_component(input: &str) -> String {
    let mut url = Url::parse("https://oauth-form.invalid/").expect("static URL");
    url.query_pairs_mut().append_pair("", input);
    url.query().unwrap_or_default().trim_start_matches('=').to_owned()
}

fn set(headers: &Headers, name: &str, value: &str) -> std::result::Result<(), Rejection> {
    headers.set(name, value).map_err(|_| Rejection::Provider)
}

async fn send(url: Url, init: RequestInit) -> std::result::Result<Vec<u8>, Rejection> {
    let failed = |_| Rejection::Provider;
    let request = Request::new_with_init(url.as_str(), &init).map_err(failed)?;
    let signal: AbortSignal = web_sys::AbortSignal::timeout_with_u32(10_000).into();
    let mut response = Fetch::Request(request).send_with_signal(&signal).await.map_err(failed)?;
    match response.status_code() {
        200..=299 => (),
        400 => return Err(Rejection::Invalid("OAuth2 provider rejected the bad request.")),
        401 => return Err(Rejection::Unauthorized),
        _ => return Err(Rejection::Provider),
    }
    let mut bytes = Vec::new();
    let mut stream = response.stream().map_err(failed)?;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(failed)?;
        if chunk.len() > MAX_RESPONSE_BYTES - bytes.len() {
            return Err(Rejection::Provider);
        }
        bytes.extend(chunk);
    }
    Ok(bytes)
}
