use serde_json::Value;
use worker::{Env, Result, Url};

use super::super::microsoft_endpoint;
use crate::oauth2_mock;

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
            "linkedin" => {
                ("linkedin", "https://www.linkedin.com/oauth/v2/authorization", &["openid", "profile", "email"])
            }
            "microsoft" => ("microsoft", "", &["offline_access", "user.read"]),
            "google" => (
                "google",
                "https://accounts.google.com/o/oauth2/v2/auth",
                &[
                    "https://www.googleapis.com/auth/userinfo.email",
                    "https://www.googleapis.com/auth/userinfo.profile",
                    "openid",
                ],
            ),
            name if MOCK.contains(&name) && oauth2_mock::allowed(request, env) => {
                ("mock", "http://localhost/v1/mock/tests/general/oauth2", &["email"])
            }
            _ => return None,
        };
        Some(Self { name, endpoint, scopes })
    }

    pub(super) fn scopes<'a>(&self, scopes: &'a [String]) -> Vec<&'a str> {
        let mut scope = self.scopes.to_vec();
        for value in scopes {
            if !scope.contains(&value.as_str()) {
                scope.push(value);
            }
        }
        scope
    }

    pub(super) fn url(
        &self,
        app_id: &str,
        secret: &str,
        callback: &Url,
        scope: &str,
        state: &str,
    ) -> Result<Option<Url>> {
        let settings: Value = serde_json::from_str(secret).unwrap_or_default();
        let mut url = if self.name == "microsoft" {
            let Some(url) = microsoft_endpoint(&settings, "authorize") else { return Ok(None) };
            url
        } else {
            Url::parse(self.endpoint)?
        };
        {
            let mut query = url.query_pairs_mut();
            query
                .append_pair("client_id", app_id)
                .append_pair("redirect_uri", callback.as_str())
                .append_pair("scope", scope)
                .append_pair("state", state);
            if matches!(self.name, "google" | "discord" | "apple" | "linkedin" | "microsoft") {
                query.append_pair("response_type", "code");
            }
            if self.name == "apple" {
                query.append_pair("response_mode", "form_post");
            }
            if self.name == "microsoft" {
                query.append_pair("response_mode", "query");
            }
            if self.name == "google" {
                query.append_pair("access_type", "offline");
            }
            if matches!(self.name, "google" | "github" | "discord" | "microsoft") {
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
        Ok(Some(url))
    }
}
