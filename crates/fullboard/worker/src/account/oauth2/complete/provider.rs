mod fixed;
mod pkce_profile;

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use worker::{Env, Headers, Method, Request, RequestInit, Result, Url, d1::D1Database, url::form_urlencoded};

use crate::{account::authenticate::native_oidc::apple_code_claims, oauth2_mock};

use super::super::{
    apple, configured, microsoft_endpoint, oidc, pkce,
    transport::{self, Transport},
    vipps_credentials,
};

pub(super) struct Code<'a> {
    pub provider: &'a str,
    pub code: &'a str,
    pub app_id: &'a str,
    pub secret: &'a str,
    pub callback: &'a str,
    pub scopes: &'a str,
    pub user: &'a str,
    pub transport: &'a Transport,
    pub verifier: Option<&'a str>,
    pub oidc: Option<&'a oidc::Exchange>,
    pub device: &'a str,
    pub wire_state: &'a str,
}

pub(super) struct Identity {
    pub claims: Value,
    pub access: String,
    pub refresh: String,
    pub expires_in: u32,
}

pub(super) enum Failure {
    Unsupported,
    Rejected(&'static str),
    MissingSubject,
}

impl Code<'_> {
    pub(super) async fn exchange(
        &self,
        request: &Request,
        env: &Env,
        db: &D1Database,
    ) -> Result<std::result::Result<Identity, Failure>> {
        if matches!(self.provider, "mock" | "mock-unverified" | "mock-no-email" | "mock-link-only") {
            if !oauth2_mock::allowed(&request.url()?, env) {
                return Ok(Err(Failure::Unsupported));
            }
            return Ok(self.mock());
        }
        let pkce_provider = pkce::Provider::get(self.provider);
        if pkce_provider.is_some() && self.verifier.is_none() {
            return Ok(Err(Failure::Rejected("Missing OAuth2 code verifier")));
        }
        if self.provider == "vk" && (self.device.is_empty() || self.device.contains(':')) {
            return Ok(Err(Failure::Rejected("Missing or invalid device_id")));
        }
        let settings = serde_json::from_str::<Value>(self.secret).unwrap_or_default();
        let configured = if configured::handles(self.provider) {
            let Some(endpoints) = configured::Endpoints::resolve(self.provider, &settings) else {
                return Ok(Err(Failure::Rejected("Invalid OAuth2 provider endpoint")));
            };
            Some(endpoints)
        } else {
            None
        };
        let oidc_token = if let Some(binding) = self.oidc {
            let Some(token) =
                binding.binding.token().filter(|_| binding.binding.matches_client(self.app_id, self.secret))
            else {
                return Ok(Err(Failure::Rejected("Invalid OpenID Connect provider endpoint")));
            };
            Some(token)
        } else {
            None
        };
        let endpoint = match (pkce_provider.as_ref(), configured.as_ref(), oidc_token.as_ref()) {
            (Some(provider), _, _) => provider.token,
            (_, Some(endpoints), _) => endpoints.token.as_str(),
            (_, _, Some(endpoint)) => endpoint.as_str(),
            _ => match self.provider {
                "amazon" => "https://api.amazon.com/auth/o2/token",
                "apple" => "https://appleid.apple.com/auth/token",
                "atlassian" => "https://auth.atlassian.com/oauth/token",
                "dropbox" => "https://api.dropboxapi.com/oauth2/token",
                "figma" => "https://api.figma.com/v1/oauth/token",
                "notion" => "https://api.notion.com/v1/oauth/token",
                "patreon" => "https://www.patreon.com/api/oauth2/token",
                "bitbucket" => "https://bitbucket.org/site/oauth2/access_token",
                "box" => "https://account.box.com/api/oauth2/token",
                "discord" => "https://discordapp.com/api/oauth2/token",
                "github" => "https://github.com/login/oauth/access_token",
                "facebook" => "https://graph.facebook.com/v2.8/oauth/access_token",
                "huggingface" => "https://huggingface.co/oauth/token",
                "naver" => "https://nid.naver.com/oauth2.0/token",
                "strava" => "https://www.strava.com/oauth/token",
                "wordpress" => "https://public-api.wordpress.com/oauth2/token",
                "zoom" => "https://zoom.us/oauth/token",
                "autodesk" => "https://developer.api.autodesk.com/authentication/v2/token",
                "bitly" => "https://api-ssl.bitly.com/oauth/access_token",
                "dailymotion" => "https://api.dailymotion.com/oauth/token",
                "disqus" => "https://disqus.com/api/oauth/2.0/access_token/",
                "netlify" => "https://api.netlify.com/oauth/token",
                "podio" => "https://api.podio.com/oauth/token",
                "webflow" => "https://api.webflow.com/oauth/access_token",
                "yahoo" => "https://api.login.yahoo.com/oauth2/get_token",
                "yandex" => "https://oauth.yandex.com/token",
                "instagram" => "https://api.instagram.com/oauth/access_token",
                "kakao" => "https://kauth.kakao.com/oauth/token",
                "paypal" => "https://api.paypal.com/v1/oauth2/token",
                "paypalSandbox" => "https://api.sandbox.paypal.com/v1/oauth2/token",
                "salesforce" => "https://login.salesforce.com/services/oauth2/token",
                "stripe" => "https://connect.stripe.com/oauth/token",
                "tiktok" => "https://open.tiktokapis.com/v2/oauth/token/",
                "workos" => "https://api.workos.com/user_management/authenticate",
                "yammer" => "https://www.yammer.com/oauth2/access_token",
                "zoho" => "https://accounts.zoho.com/oauth/v2/token",
                "tradeshift" => "https://api.tradeshift.com/tradeshift/auth/token",
                "tradeshiftBox" => "https://api-sandbox.tradeshift.com/tradeshift/auth/token",
                "vipps" => "https://api.vipps.no/access-management-1.0/access/oauth2/token",
                "vippsSandbox" => "https://apitest.vipps.no/access-management-1.0/access/oauth2/token",
                "google" => "https://oauth2.googleapis.com/token",
                "linkedin" => "https://www.linkedin.com/oauth/v2/accessToken",
                "microsoft" => "https://login.microsoftonline.com/",
                "reddit" => "https://www.reddit.com/api/v1/access_token",
                "slack" => "https://slack.com/api/oauth.v2.access",
                "spotify" => "https://accounts.spotify.com/api/token",
                "twitch" => "https://id.twitch.tv/oauth2/token",
                _ => return Ok(Err(Failure::Unsupported)),
            },
        };
        let microsoft = if self.provider == "microsoft" {
            let Some(url) = microsoft_endpoint(&settings, "token") else {
                return Ok(Err(Failure::Rejected("Microsoft tenant is required")));
            };
            Some(url)
        } else {
            None
        };
        let secret = if self.provider == "apple" {
            let Some(secret) = apple::client_secret(self.app_id, &settings).await else {
                return Ok(Err(Failure::Rejected("Invalid client secret")));
            };
            secret
        } else if self.oidc.is_some() {
            let Some(secret) = settings["clientSecret"].as_str().filter(|secret| !secret.is_empty()) else {
                return Ok(Err(Failure::Rejected("OpenID Connect client secret is required")));
            };
            secret.to_owned()
        } else {
            settings["clientSecret"].as_str().unwrap_or(self.secret).to_owned()
        };
        let token = match self.tokens(microsoft.as_ref().map_or(endpoint, Url::as_str), &secret).await {
            Ok(token) => token,
            Err(error) => return Ok(Err(error)),
        };
        let access = token["access_token"].as_str().unwrap_or_default().to_owned();
        if access.is_empty() {
            return Ok(Err(Failure::Rejected("Missing provider access token")));
        }
        let claims = if let Some(binding) = self.oidc {
            oidc_profile(self.transport, binding, &access).await
        } else if let Some(endpoints) = &configured {
            fixed::configured_profile(self.transport, self.provider, endpoints, &access).await
        } else {
            match self.provider {
                _ if pkce_provider.is_some() => pkce_profile::read(self, &token, &access).await,
                "apple" => {
                    let id_token = token["id_token"].as_str().unwrap_or_default();
                    if id_token.len() > 8192 {
                        return Ok(Err(Failure::Rejected("Invalid provider identity token")));
                    }
                    let Some(mut claims) = apple_code_claims(request, env, db, id_token, self.app_id).await? else {
                        return Ok(Err(Failure::Rejected("Invalid provider identity token")));
                    };
                    if claims["name"].as_str().is_none_or(str::is_empty)
                        && let Ok(form) = serde_json::from_str::<Value>(self.user)
                        && let (Some(first), Some(last)) =
                            (form["name"]["firstName"].as_str(), form["name"]["lastName"].as_str())
                    {
                        claims["name"] = json!(format!("{first} {last}"));
                    }
                    Ok(claims)
                }
                "google" => {
                    user_info(self.transport, "https://www.googleapis.com/oauth2/v3/userinfo", "Bearer", &access).await
                }
                "github" => github(self.transport, &access).await,
                "discord" => discord(self.transport, &access).await,
                "linkedin" => linkedin(self.transport, &access).await,
                "microsoft" => microsoft_claims(self.transport, &access).await,
                "stripe" => fixed::stripe_profile(self.transport, &token["stripe_user_id"], &access).await,
                "workos" | "zoho" => fixed::inline_claims(self.provider, &token).ok_or(Failure::MissingSubject),
                _ => fixed::profile(self.transport, self.provider, self.app_id, &secret, &access).await,
            }
        };
        let claims = match claims {
            Ok(value) => value,
            Err(error) => return Ok(Err(error)),
        };
        if claims["sub"].as_str().is_none_or(|sub| sub.is_empty() || sub.chars().count() > 2048) {
            return Ok(Err(Failure::MissingSubject));
        }
        let expires_in = token["expires_in"]
            .as_u64()
            .or_else(|| token["expires_in"].as_str()?.parse().ok())
            .unwrap_or_default()
            .min(31_536_000) as u32;
        let refresh = token["refresh_token"].as_str().unwrap_or_default();
        let refresh = match self.provider {
            "instagram" => access.clone(),
            "vk" if !refresh.is_empty() => format!("{}:{refresh}", self.device),
            _ => refresh.to_owned(),
        };
        Ok(Ok(Identity { claims, access, refresh, expires_in }))
    }

    async fn tokens(&self, endpoint: &str, secret: &str) -> std::result::Result<Value, Failure> {
        let headers = provider_headers()?;
        let mut fields = vec![("code", self.code)];
        if !matches!(
            self.provider,
            "bitbucket"
                | "naver"
                | "paypal"
                | "paypalSandbox"
                | "roblox"
                | "strava"
                | "stripe"
                | "tradeshift"
                | "tradeshiftBox"
                | "workos"
                | "yammer"
                | "yandex"
        ) {
            fields.push(("redirect_uri", self.callback));
        }
        if !matches!(self.provider, "bitly" | "facebook" | "github" | "slack") {
            fields.push(("grant_type", "authorization_code"));
        }
        if matches!(self.provider, "appwrite" | "dailymotion" | "discord" | "disqus" | "microsoft" | "oidc" | "zoho")
            || configured::handles(self.provider) && self.provider != "gitlab"
        {
            fields.push(("scope", self.scopes));
        }
        if matches!(
            self.provider,
            "autodesk"
                | "bitbucket"
                | "figma"
                | "huggingface"
                | "notion"
                | "paypal"
                | "paypalSandbox"
                | "railway"
                | "reddit"
                | "salesforce"
                | "spotify"
                | "tradeshift"
                | "tradeshiftBox"
                | "vipps"
                | "vippsSandbox"
                | "x"
                | "yahoo"
                | "yandex"
                | "zoom"
        ) {
            let credentials = if matches!(self.provider, "vipps" | "vippsSandbox") {
                vipps_credentials(self.app_id, secret)
            } else {
                format!("{}:{secret}", self.app_id)
            };
            let proof = STANDARD.encode(credentials);
            headers.set("Authorization", &format!("Basic {proof}")).map_err(|_| unavailable())?;
            if matches!(self.provider, "huggingface" | "x") {
                fields.push(("client_id", self.app_id));
            }
        } else if self.provider == "stripe" {
            headers.set("Authorization", &format!("Bearer {secret}")).map_err(|_| unavailable())?;
        } else {
            let id = if self.provider == "tiktok" { "client_key" } else { "client_id" };
            fields.push((id, self.app_id));
            if self.provider != "etsy" {
                fields.push(("client_secret", secret));
            }
        }
        if let Some(verifier) = self.verifier {
            fields.push(("code_verifier", verifier));
        }
        if self.provider == "vk" {
            fields.extend([("device_id", self.device), ("state", self.wire_state)]);
        }
        if matches!(self.provider, "bitly" | "naver") {
            fields.push(("state", self.wire_state));
        }
        if self.provider == "reddit" {
            headers.set("User-Agent", &fixed::reddit_agent(self.app_id)).map_err(|_| unavailable())?;
        }
        if self.provider == "tiktok" {
            headers.set("Cache-Control", "no-cache").map_err(|_| unavailable())?;
        }
        let mut url = Url::parse(endpoint).map_err(|_| unavailable())?;
        let mut init = RequestInit::new();
        init.with_method(if matches!(self.provider, "facebook" | "slack") { Method::Get } else { Method::Post });
        if matches!(self.provider, "facebook" | "gitlab" | "slack" | "twitch") {
            url.query_pairs_mut().extend_pairs(fields);
        } else {
            let content_type = match self.provider {
                "amazon" => "application/x-www-form-urlencoded;charset=UTF-8",
                "kakao" => "application/x-www-form-urlencoded;charset=utf-8",
                _ => "application/x-www-form-urlencoded",
            };
            headers.set("Content-Type", content_type).map_err(|_| unavailable())?;
            let payload = form_urlencoded::Serializer::new(String::new()).extend_pairs(fields).finish();
            init.with_body(Some(payload.into()));
        }
        init.with_headers(headers);
        let bytes = provider_bytes(self.transport, &url, init).await?;
        let mut token: Value = match serde_json::from_slice(&bytes) {
            Ok(token) => token,
            Err(_) if matches!(self.provider, "bitly" | "cloudflare" | "huggingface") => Value::Object(
                form_urlencoded::parse(&bytes)
                    .map(|(key, value)| (key.into_owned(), Value::String(value.into_owned())))
                    .collect(),
            ),
            Err(_) => return Err(unavailable()),
        };
        if !token["error"].is_null() {
            return Err(Failure::Rejected("The provider refused the authorization code"));
        }
        match self.provider {
            "slack" => Ok(token["authed_user"].take()),
            "instagram" => self.instagram_long_lived(token, secret).await,
            _ => Ok(token),
        }
    }

    async fn instagram_long_lived(&self, token: Value, secret: &str) -> std::result::Result<Value, Failure> {
        let short = token["data"][0]["access_token"]
            .as_str()
            .or_else(|| token["access_token"].as_str())
            .filter(|access| !access.is_empty())
            .ok_or_else(unavailable)?;
        fixed::query_profile(
            self.transport,
            "https://graph.instagram.com/access_token",
            &[("grant_type", "ig_exchange_token"), ("client_secret", secret), ("access_token", short)],
        )
        .await
    }

    fn mock(&self) -> std::result::Result<Identity, Failure> {
        let tokens = oauth2_mock::grant_token(self.app_id, self.secret, oauth2_mock::Grant::Code(self.code))
            .map_err(Failure::Rejected)?;
        let kind = match self.provider {
            "mock" => oauth2_mock::Profile::Verified,
            "mock-unverified" => oauth2_mock::Profile::Unverified,
            _ => oauth2_mock::Profile::NoEmail,
        };
        let user = oauth2_mock::profile(kind, &tokens.access).map_err(Failure::Rejected)?;
        let subject = identifier(&user["id"]);
        if subject.is_empty() {
            return Err(Failure::MissingSubject);
        }
        let claims = json!({"sub":subject,"name":user["name"],"email":user["email"],
                           "email_verified":user["verified"],"picture":user["photo"]});
        Ok(Identity {
            claims,
            access: tokens.access,
            refresh: tokens.refresh.to_owned(),
            expires_in: tokens.expires_in,
        })
    }
}

async fn oidc_profile(
    transport: &Transport,
    exchange: &oidc::Exchange,
    access: &str,
) -> std::result::Result<Value, Failure> {
    let endpoint = exchange.userinfo().ok_or_else(unavailable)?;
    let mut user = user_info(transport, endpoint.as_str(), "Bearer", &super::super::form_component(access)).await?;
    if !user.is_object() {
        return Err(unavailable());
    }
    user["email_verified"] = json!(user["email_verified"] == true);
    user["picture"] = Value::Null;
    Ok(user)
}

async fn linkedin(transport: &Transport, access: &str) -> std::result::Result<Value, Failure> {
    let mut claims = user_info(transport, "https://api.linkedin.com/v2/userinfo", "Bearer", access).await?;
    if let Some(profile) = claims.as_object_mut()
        && profile.get("name").and_then(Value::as_str).is_none()
    {
        let names =
            ["given_name", "family_name"].map(|key| profile.get(key).and_then(Value::as_str).unwrap_or_default());
        let name = names.into_iter().filter(|name| !name.is_empty()).collect::<Vec<_>>().join(" ");
        profile.insert("name".to_owned(), json!(name));
    }
    Ok(claims)
}

async fn microsoft_claims(transport: &Transport, access: &str) -> std::result::Result<Value, Failure> {
    let profile = user_info(transport, "https://graph.microsoft.com/v1.0/me", "Bearer", access).await?;
    Ok(json!({
        "sub":identifier(&profile["id"]), "name":profile["displayName"],
        "email":profile["userPrincipalName"], "email_verified":false,
    }))
}

async fn github(transport: &Transport, access: &str) -> std::result::Result<Value, Failure> {
    let profile = user_info(transport, "https://api.github.com/user", "token", access).await?;
    let emails = user_info(transport, "https://api.github.com/user/emails", "token", access).await?;
    let verified = emails.as_array().ok_or_else(unavailable)?.iter().filter(|email| email["verified"] == true);
    let choice = verified.clone().filter(|email| email["primary"] == true).last().or_else(|| verified.last());
    Ok(json!({
        "sub":identifier(&profile["id"]), "name":profile["name"], "picture":profile["avatar_url"],
        "email":choice.map_or_else(|| profile["email"].clone(), |email| email["email"].clone()),
        "email_verified":choice.is_some(),
    }))
}

async fn discord(transport: &Transport, access: &str) -> std::result::Result<Value, Failure> {
    let profile = user_info(transport, "https://discordapp.com/api/users/@me", "Bearer", access).await?;
    let id = identifier(&profile["id"]);
    let photo = if let Some(avatar) = profile["avatar"].as_str().filter(|avatar| !avatar.is_empty()) {
        let extension = if avatar.starts_with("a_") { "gif" } else { "png" };
        format!("https://cdn.discordapp.com/avatars/{id}/{avatar}.{extension}?size=512")
    } else {
        let discriminator = identifier(&profile["discriminator"]).parse::<u64>().unwrap_or(0);
        let index = if discriminator == 0 { (id.parse::<u64>().unwrap_or(0) >> 22) % 6 } else { discriminator % 5 };
        format!("https://cdn.discordapp.com/embed/avatars/{index}.png")
    };
    Ok(
        json!({"sub":id,"name":profile["username"],"email":profile["email"],"email_verified":profile["verified"],"picture":photo}),
    )
}

fn identifier(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        Value::Number(value) => value.to_string(),
        _ => String::new(),
    }
}

fn unavailable() -> Failure {
    Failure::Rejected("The provider did not return a valid response")
}

pub(in crate::account) async fn profile_photo(
    transport: &Transport,
    provider: &str,
    client: &str,
    access: &str,
    secret: &str,
    id_token: Option<&str>,
) -> Option<String> {
    if access.is_empty() {
        return None;
    }
    let (profile, photo_key) = match provider {
        "amazon" | "apple" | "appwrite" | "bird" | "bitly" | "cloudflare" | "microsoft" | "podio" | "resend"
        | "stripe" | "tradeshift" | "tradeshiftBox" | "vipps" | "vippsSandbox" | "webflow" => {
            return Some(String::new());
        }
        "bitbucket" => {
            let profile = user_info(transport, "https://api.bitbucket.org/2.0/user", "Bearer", access).await.ok()?;
            return photo(&profile["links"]["avatar"]["href"]);
        }
        "github" => (user_info(transport, "https://api.github.com/user", "token", access).await.ok()?, "avatar_url"),
        "discord" => (discord(transport, access).await.ok()?, "picture"),
        "google" => (
            user_info(transport, "https://www.googleapis.com/oauth2/v3/userinfo", "Bearer", access).await.ok()?,
            "picture",
        ),
        "linkedin" => (linkedin(transport, access).await.ok()?, "picture"),
        "authentik" | "fusionauth" | "keycloak" | "oidc" | "okta" => return Some(String::new()),
        "auth0" | "gitlab" => {
            let settings = serde_json::from_str::<Value>(secret).unwrap_or_default();
            let endpoints = configured::Endpoints::resolve(provider, &settings)?;
            (fixed::configured_profile(transport, provider, &endpoints, access).await.ok()?, "picture")
        }
        "disqus" => {
            let settings = serde_json::from_str::<Value>(secret).unwrap_or_default();
            let secret = settings["clientSecret"].as_str().unwrap_or(secret);
            (fixed::profile(transport, provider, client, secret, access).await.ok()?, "picture")
        }
        "atlassian" | "autodesk" | "box" | "dailymotion" | "dropbox" | "facebook" | "figma" | "huggingface"
        | "instagram" | "kakao" | "naver" | "netlify" | "notion" | "patreon" | "paypal" | "paypalSandbox"
        | "reddit" | "salesforce" | "slack" | "spotify" | "strava" | "tiktok" | "twitch" | "wordpress" | "yahoo"
        | "yammer" | "yandex" | "zoom" => {
            (fixed::profile(transport, provider, client, "", access).await.ok()?, "picture")
        }
        _ if pkce::Provider::get(provider).is_some() => {
            let token = json!({"id_token":id_token});
            (pkce_profile::profile(transport, provider, client, secret, &token, access).await.ok()?, "picture")
        }
        _ => return None,
    };
    photo(&profile[photo_key])
}

pub(in crate::account) fn inline_token_photo(provider: &str, tokens: &Value) -> Option<String> {
    let claims = fixed::inline_claims(provider, tokens)?;
    photo(&claims["picture"])
}

fn photo(value: &Value) -> Option<String> {
    let url = value.as_str().unwrap_or_default();
    (url.len() <= 2048).then(|| url.to_owned())
}

fn provider_headers() -> std::result::Result<Headers, Failure> {
    let headers = Headers::new();
    headers.set("Accept", "application/json").map_err(|_| unavailable())?;
    headers.set("User-Agent", "Appwrite OAuth2").map_err(|_| unavailable())?;
    Ok(headers)
}

async fn user_info(
    transport: &Transport,
    endpoint: &str,
    scheme: &str,
    token: &str,
) -> std::result::Result<Value, Failure> {
    user_info_with(transport, endpoint, scheme, token, &[]).await
}

async fn user_info_with(
    transport: &Transport,
    endpoint: &str,
    scheme: &str,
    token: &str,
    extra: &[(&str, &str)],
) -> std::result::Result<Value, Failure> {
    let headers = provider_headers()?;
    headers.set("Authorization", &format!("{scheme} {token}")).map_err(|_| unavailable())?;
    for (name, value) in extra {
        headers.set(name, value).map_err(|_| unavailable())?;
    }
    let mut init = RequestInit::new();
    init.with_method(Method::Get).with_headers(headers);
    provider_json(transport, endpoint, init).await
}

async fn provider_json(
    transport: &Transport,
    endpoint: &str,
    init: RequestInit,
) -> std::result::Result<Value, Failure> {
    let url = Url::parse(endpoint).map_err(|_| unavailable())?;
    let bytes = provider_bytes(transport, &url, init).await?;
    serde_json::from_slice(&bytes).map_err(|_| unavailable())
}

async fn provider_bytes(transport: &Transport, url: &Url, init: RequestInit) -> std::result::Result<Vec<u8>, Failure> {
    transport.send(url, init).await.map_err(|error| match error {
        transport::Error::Status(400 | 401) => Failure::Rejected("The provider refused the authorization code"),
        _ => unavailable(),
    })
}
