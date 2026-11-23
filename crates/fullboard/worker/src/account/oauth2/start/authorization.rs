use serde_json::Value;
use worker::{Env, Result, Url};

use crate::origin;

const MOCK: &[&str] = &["mock", "mock-unverified", "mock-no-email", "mock-link-only"];

pub(super) struct Profile {
    name: &'static str,
    endpoint: &'static str,
    scopes: &'static [&'static str],
}

impl Profile {
    pub(super) fn get(env: &Env, request: &Url, provider: &str) -> Option<Self> {
        let (name, endpoint, scopes): (_, _, &[_]) = match provider {
            "apple" => ("apple", "https://appleid.apple.com/auth/authorize", &["name", "email"]),
            "discord" => ("discord", "https://discordapp.com/api/oauth2/authorize", &["identify", "email"]),
            "github" => ("github", "https://github.com/login/oauth/authorize", &["user:email"]),
            "google" => (
                "google",
                "https://accounts.google.com/o/oauth2/v2/auth",
                &[
                    "https://www.googleapis.com/auth/userinfo.email",
                    "https://www.googleapis.com/auth/userinfo.profile",
                    "openid",
                ],
            ),
            name if MOCK.contains(&name)
                && matches!(request.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
                && origin::variable(env, "_APP_ENV").as_deref() == Some("development") =>
            {
                ("mock", "http://localhost/v1/mock/tests/general/oauth2", &["email"])
            }
            _ => return None,
        };
        Some(Self { name, endpoint, scopes })
    }

    pub(super) fn url(
        &self,
        app_id: &str,
        secret: &str,
        callback: &Url,
        scopes: &[String],
        state: &str,
    ) -> Result<Url> {
        let mut scope = self.scopes.to_vec();
        for value in scopes {
            if !scope.contains(&value.as_str()) {
                scope.push(value);
            }
        }
        let scope = scope.join(" ");
        let mut url = Url::parse(self.endpoint)?;
        {
            let mut query = url.query_pairs_mut();
            query
                .append_pair("client_id", app_id)
                .append_pair("redirect_uri", callback.as_str())
                .append_pair("scope", &scope)
                .append_pair("state", state);
            if matches!(self.name, "google" | "discord" | "apple") {
                query.append_pair("response_type", "code");
            }
            if self.name == "apple" {
                query.append_pair("response_mode", "form_post");
            }
            if self.name == "google" {
                query.append_pair("access_type", "offline");
            }
            if matches!(self.name, "google" | "github" | "discord") {
                let settings: Value = serde_json::from_str(secret).unwrap_or_default();
                let prompt = settings["prompt"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ");
                if !prompt.is_empty() || self.name == "google" {
                    query.append_pair("prompt", if prompt.is_empty() { "consent" } else { &prompt });
                }
            }
        }
        Ok(url)
    }
}
