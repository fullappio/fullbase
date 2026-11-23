use serde_json::{Value, json};
use worker::{Env, Headers, Method, Request, RequestInit, Result, Url, d1::D1Database, url::form_urlencoded};

use crate::{account::authenticate::native_oidc::apple_code_claims, origin};

use super::super::{apple, transport};

pub(super) struct Code<'a> {
    pub provider: &'a str,
    pub code: &'a str,
    pub app_id: &'a str,
    pub secret: &'a str,
    pub callback: &'a str,
    pub scopes: &'a str,
    pub user: &'a str,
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
            if origin::variable(env, "_APP_ENV").as_deref() != Some("development")
                || !matches!(request.url()?.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
            {
                return Ok(Err(Failure::Unsupported));
            }
            return Ok(self.mock());
        }
        let endpoint = match self.provider {
            "apple" => "https://appleid.apple.com/auth/token",
            "discord" => "https://discordapp.com/api/oauth2/token",
            "github" => "https://github.com/login/oauth/access_token",
            "google" => "https://oauth2.googleapis.com/token",
            _ => return Ok(Err(Failure::Unsupported)),
        };
        let settings = serde_json::from_str::<Value>(self.secret).unwrap_or_default();
        let secret = if self.provider == "apple" {
            let Some(secret) = apple::client_secret(self.app_id, &settings).await else {
                return Ok(Err(Failure::Rejected("Invalid client secret")));
            };
            secret
        } else {
            settings["clientSecret"].as_str().unwrap_or(self.secret).to_owned()
        };
        let token = match self.tokens(endpoint, &secret).await {
            Ok(token) => token,
            Err(error) => return Ok(Err(error)),
        };
        let access = token["access_token"].as_str().unwrap_or_default().to_owned();
        if access.is_empty() {
            return Ok(Err(Failure::Rejected("Missing provider access token")));
        }
        let claims = match self.provider {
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
            "google" => user_info("https://www.googleapis.com/oauth2/v3/userinfo", "Bearer", &access).await,
            "github" => github(&access).await,
            "discord" => discord(&access).await,
            _ => unreachable!("authorization endpoint checked before exchange"),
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
        Ok(Ok(Identity {
            claims,
            access,
            refresh: token["refresh_token"].as_str().unwrap_or_default().to_owned(),
            expires_in,
        }))
    }

    async fn tokens(&self, endpoint: &str, secret: &str) -> std::result::Result<Value, Failure> {
        let mut fields = vec![
            ("code", self.code),
            ("client_id", self.app_id),
            ("client_secret", secret),
            ("redirect_uri", self.callback),
        ];
        if self.provider != "github" {
            fields.push(("grant_type", "authorization_code"));
        }
        if self.provider == "discord" {
            fields.push(("scope", self.scopes));
        }
        let payload = form_urlencoded::Serializer::new(String::new()).extend_pairs(fields).finish();
        let headers = provider_headers()?;
        headers.set("Content-Type", "application/x-www-form-urlencoded").map_err(|_| unavailable())?;
        let mut init = RequestInit::new();
        init.with_method(Method::Post).with_headers(headers).with_body(Some(payload.into()));
        provider_json(endpoint, init).await
    }

    fn mock(&self) -> std::result::Result<Identity, Failure> {
        let canonical = self.app_id.strip_prefix("canonical-");
        if self.app_id != "1" && canonical.is_none() {
            return Err(Failure::Rejected("Invalid client ID"));
        }
        if self.secret != "123456" {
            return Err(Failure::Rejected("Invalid client secret"));
        }
        if self.code != "abcdef" {
            return Err(Failure::Rejected("Invalid token"));
        }
        let photo = "http://localhost/v1/mock/tests/general/oauth2/photo";
        let claims = match (self.provider, canonical) {
            ("mock", Some(id)) if !id.is_empty() => {
                let email = if id.contains('@') { id.to_owned() } else { format!("oauth.{id}@gmail.com") };
                json!({"sub":id,"name":"Canonical Email User","email":email,"email_verified":true,"picture":photo})
            }
            ("mock", Some(_)) => return Err(Failure::MissingSubject),
            (_, Some(_)) => return Err(Failure::Rejected("Invalid token")),
            ("mock", _) => {
                json!({"sub":"1","name":"User Name","email":"useroauth@localhost.test","email_verified":true,"picture":photo})
            }
            ("mock-unverified", _) => {
                json!({"sub":"2","name":"User Name Unverified","email":"useroauthunverified@localhost.test","email_verified":false})
            }
            _ => json!({"sub":"3","name":"User Name NoEmail"}),
        };
        let access = if canonical.is_some() { self.app_id.to_owned() } else { "123456".to_owned() };
        Ok(Identity { claims, access, refresh: "tuvwxyz".to_owned(), expires_in: 14_400 })
    }
}

async fn github(access: &str) -> std::result::Result<Value, Failure> {
    let profile = user_info("https://api.github.com/user", "token", access).await?;
    let emails = user_info("https://api.github.com/user/emails", "token", access).await?;
    let verified = emails.as_array().ok_or_else(unavailable)?.iter().filter(|email| email["verified"] == true);
    let choice = verified.clone().filter(|email| email["primary"] == true).last().or_else(|| verified.last());
    Ok(json!({
        "sub":identifier(&profile["id"]), "name":profile["name"], "picture":profile["avatar_url"],
        "email":choice.map_or_else(|| profile["email"].clone(), |email| email["email"].clone()),
        "email_verified":choice.is_some(),
    }))
}

async fn discord(access: &str) -> std::result::Result<Value, Failure> {
    let profile = user_info("https://discordapp.com/api/users/@me", "Bearer", access).await?;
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

fn provider_headers() -> std::result::Result<Headers, Failure> {
    let headers = Headers::new();
    headers.set("Accept", "application/json").map_err(|_| unavailable())?;
    headers.set("User-Agent", "Appwrite OAuth2").map_err(|_| unavailable())?;
    Ok(headers)
}

async fn user_info(endpoint: &str, scheme: &str, token: &str) -> std::result::Result<Value, Failure> {
    let headers = provider_headers()?;
    headers.set("Authorization", &format!("{scheme} {token}")).map_err(|_| unavailable())?;
    let mut init = RequestInit::new();
    init.with_method(Method::Get).with_headers(headers);
    provider_json(endpoint, init).await
}

async fn provider_json(endpoint: &str, init: RequestInit) -> std::result::Result<Value, Failure> {
    let url = Url::parse(endpoint).map_err(|_| unavailable())?;
    let bytes = transport::send(&url, init).await.map_err(|error| match error {
        transport::Error::Status(400 | 401) => Failure::Rejected("The provider refused the authorization code"),
        _ => unavailable(),
    })?;
    serde_json::from_slice(&bytes).map_err(|_| unavailable())
}
