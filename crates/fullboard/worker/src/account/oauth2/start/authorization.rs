use serde_json::Value;
use worker::{Env, Result, Url};

use super::super::{configured, form_component, microsoft_endpoint, pkce};
use crate::oauth2_mock;

const MOCK: &[&str] = &["mock", "mock-unverified", "mock-no-email", "mock-link-only"];

pub(super) struct Profile {
    name: &'static str,
    endpoint: &'static str,
    scopes: &'static [&'static str],
}

impl Profile {
    pub(super) fn get(env: &Env, request: &Url, provider: &str) -> Option<Self> {
        if let Some(profile) = pkce::Provider::get(provider) {
            return Some(Self { name: profile.id, endpoint: profile.authorization, scopes: profile.scopes });
        }
        let (name, endpoint, scopes): (_, _, &[_]) = match provider {
            "amazon" => ("amazon", "https://www.amazon.com/ap/oa", &["profile"]),
            "apple" => ("apple", "https://appleid.apple.com/auth/authorize", &["name", "email"]),
            "atlassian" => ("atlassian", "https://auth.atlassian.com/authorize", &["read:me", "offline_access"]),
            "dropbox" => ("dropbox", "https://www.dropbox.com/oauth2/authorize", &[]),
            "figma" => ("figma", "https://www.figma.com/oauth", &["current_user:read"]),
            "notion" => ("notion", "https://api.notion.com/v1/oauth/authorize", &[]),
            "patreon" => ("patreon", "https://www.patreon.com/oauth2/authorize", &["identity", "identity[email]"]),
            "bitbucket" => ("bitbucket", "https://bitbucket.org/site/oauth2/authorize", &[]),
            "box" => ("box", "https://account.box.com/api/oauth2/authorize", &[]),
            "discord" => ("discord", "https://discordapp.com/api/oauth2/authorize", &["identify", "email"]),
            "github" => ("github", "https://github.com/login/oauth/authorize", &["user:email"]),
            "gitlab" => ("gitlab", "", &["read_user", "openid", "email"]),
            "linkedin" => {
                ("linkedin", "https://www.linkedin.com/oauth/v2/authorization", &["openid", "profile", "email"])
            }
            "microsoft" => ("microsoft", "", &["offline_access", "user.read"]),
            "reddit" => ("reddit", "https://www.reddit.com/api/v1/authorize", &["identity"]),
            "slack" => ("slack", "https://slack.com/oauth/v2/authorize", &["openid", "email", "profile"]),
            "spotify" => ("spotify", "https://accounts.spotify.com/authorize", &["user-read-email"]),
            "twitch" => ("twitch", "https://id.twitch.tv/oauth2/authorize", &["user:read:email"]),
            "facebook" => ("facebook", "https://www.facebook.com/v2.8/dialog/oauth", &["email"]),
            "huggingface" => ("huggingface", "https://huggingface.co/oauth/authorize", &["openid", "profile", "email"]),
            "naver" => ("naver", "https://nid.naver.com/oauth2.0/authorize", &[]),
            "strava" => ("strava", "https://www.strava.com/oauth/authorize", &["read"]),
            "wordpress" => ("wordpress", "https://public-api.wordpress.com/oauth2/authorize", &["auth"]),
            "zoom" => ("zoom", "https://zoom.us/oauth/authorize", &["user_info:read"]),
            "autodesk" => {
                ("autodesk", "https://developer.api.autodesk.com/authentication/v2/authorize", &["user-profile:read"])
            }
            "bitly" => ("bitly", "https://bitly.com/oauth/authorize", &[]),
            "dailymotion" => ("dailymotion", "https://www.dailymotion.com/oauth/authorize", &["userinfo", "email"]),
            "disqus" => ("disqus", "https://disqus.com/api/oauth/2.0/authorize/", &["read", "email"]),
            "netlify" => ("netlify", "https://app.netlify.com/authorize", &[]),
            "podio" => ("podio", "https://podio.com/oauth/authorize", &[]),
            "webflow" => ("webflow", "https://webflow.com/oauth/authorize", &["authorized_user:read"]),
            "yahoo" => ("yahoo", "https://api.login.yahoo.com/oauth2/request_auth", &["openid", "profile", "email"]),
            "yandex" => ("yandex", "https://oauth.yandex.com/authorize", &[]),
            "instagram" => ("instagram", "https://www.instagram.com/oauth/authorize", &["instagram_business_basic"]),
            "kakao" => ("kakao", "https://kauth.kakao.com/oauth/authorize", &[]),
            "paypal" => ("paypal", "https://www.paypal.com/connect/", &["openid", "profile", "email"]),
            "paypalSandbox" => {
                ("paypalSandbox", "https://www.sandbox.paypal.com/connect/", &["openid", "profile", "email"])
            }
            "salesforce" => {
                ("salesforce", "https://login.salesforce.com/services/oauth2/authorize", &["openid", "profile"])
            }
            "stripe" => ("stripe", "https://connect.stripe.com/oauth/authorize", &["read_write"]),
            "tiktok" => ("tiktok", "https://www.tiktok.com/v2/auth/authorize/", &["user.info.basic"]),
            "workos" => ("workos", "https://api.workos.com/user_management/authorize", &[]),
            "yammer" => ("yammer", "https://www.yammer.com/oauth2/oauth2/authorize", &[]),
            "zoho" => ("zoho", "https://accounts.zoho.com/oauth/v2/auth", &["email", "profile"]),
            "tradeshift" => ("tradeshift", "https://api.tradeshift.com/tradeshift/auth/login", &["openid", "offline"]),
            "tradeshiftBox" => {
                ("tradeshiftBox", "https://api-sandbox.tradeshift.com/tradeshift/auth/login", &["openid", "offline"])
            }
            "vipps" => {
                ("vipps", "https://api.vipps.no/access-management-1.0/access/oauth2/auth", &["openid", "name", "email"])
            }
            "vippsSandbox" => (
                "vippsSandbox",
                "https://apitest.vipps.no/access-management-1.0/access/oauth2/auth",
                &["openid", "name", "email"],
            ),
            "auth0" => ("auth0", "", configured::OPENID_OFFLINE),
            "authentik" => ("authentik", "", configured::OPENID_OFFLINE),
            "fusionauth" => ("fusionauth", "", configured::OPENID_OFFLINE),
            "keycloak" => ("keycloak", "", configured::OPENID_OFFLINE),
            "oidc" => ("oidc", "", &["openid", "profile", "email"]),
            "okta" => ("okta", "", configured::OPENID_OFFLINE),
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
        scopes: &[&str],
        state: &str,
        challenge: Option<&str>,
        discovered_authorization: Option<Url>,
    ) -> Result<Option<Url>> {
        let settings: Value = serde_json::from_str(secret).unwrap_or_default();
        let mut url = if let Some(endpoint) = discovered_authorization {
            if endpoint.query_pairs().any(|(key, _)| {
                matches!(
                    key.as_ref(),
                    "client_id" | "redirect_uri" | "scope" | "state" | "response_type" | "prompt" | "max_age"
                )
            }) {
                return Ok(None);
            }
            endpoint
        } else if self.name == "microsoft" {
            let Some(url) = microsoft_endpoint(&settings, "authorize") else { return Ok(None) };
            url
        } else if configured::handles(self.name) {
            let Some(endpoints) = configured::Endpoints::resolve(self.name, &settings) else { return Ok(None) };
            endpoints.authorization
        } else {
            Url::parse(self.endpoint)?
        };
        {
            let mut query = url.query_pairs_mut();
            query.append_pair(if self.name == "tiktok" { "client_key" } else { "client_id" }, app_id);
            if matches!(self.name, "paypal" | "paypalSandbox" | "tradeshift" | "tradeshiftBox") {
                let mut callback = callback.clone();
                if callback.host_str() == Some("localhost") {
                    callback.set_host(Some("127.0.0.1"))?;
                }
                query.append_pair("redirect_uri", callback.as_str());
                if matches!(self.name, "paypal" | "paypalSandbox") {
                    query.append_pair("flowEntry", "static");
                }
            } else if !matches!(self.name, "bitbucket" | "yandex") {
                query.append_pair("redirect_uri", callback.as_str());
            }
            if matches!(self.name, "etsy" | "wordpress") {
                for (index, scope) in scopes.iter().enumerate() {
                    query.append_pair(&format!("scope[{index}]"), scope);
                }
            } else if !matches!(
                self.name,
                "bitly" | "dropbox" | "naver" | "netlify" | "notion" | "podio" | "workos" | "yammer"
            ) && (!matches!(self.name, "box" | "kakao") || !scopes.is_empty())
            {
                let separator =
                    if matches!(self.name, "disqus" | "instagram" | "kakao" | "linear" | "strava" | "tiktok") {
                        ","
                    } else {
                        " "
                    };
                query.append_pair(if self.name == "slack" { "user_scope" } else { "scope" }, &scopes.join(separator));
            }
            if self.name == "amazon" {
                query.append_pair("state", &form_component(state));
            } else if pkce::encodes_state(self.name) {
                query.append_pair("state", &pkce::encode_state(state));
            } else {
                query.append_pair("state", state);
            }
            if !matches!(self.name, "bitly" | "facebook" | "github" | "mock" | "podio" | "slack") {
                query.append_pair("response_type", "code");
            }
            if let Some(challenge) = challenge {
                query.append_pair("code_challenge", challenge).append_pair("code_challenge_method", "S256");
            }
            if self.name == "atlassian" {
                query.append_pair("audience", "api.atlassian.com");
            }
            if self.name == "workos" {
                query.append_pair("provider", "authkit");
            }
            if self.name == "notion" {
                query.append_pair("owner", "user");
            }
            if matches!(self.name, "atlassian" | "railway") {
                query.append_pair("prompt", "consent");
            }
            if self.name == "oidc"
                && let Some(seconds) = settings["maxAge"].as_u64().or_else(|| settings["maxAge"].as_str()?.parse().ok())
            {
                query.append_pair("max_age", &seconds.to_string());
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
            if self.name == "reddit" {
                query.append_pair("duration", "permanent");
            }
            if self.name == "twitch" {
                query.append_pair("force_verify", "1");
            }
            if matches!(
                self.name,
                "auth0"
                    | "discord"
                    | "github"
                    | "google"
                    | "kakao"
                    | "microsoft"
                    | "oidc"
                    | "okta"
                    | "salesforce"
                    | "zoho"
            ) {
                let prompt = settings["prompt"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(if self.name == "kakao" { "," } else { " " });
                if !prompt.is_empty() || self.name == "google" {
                    query.append_pair("prompt", if prompt.is_empty() { "consent" } else { &prompt });
                }
            }
        }
        Ok(Some(url))
    }
}
