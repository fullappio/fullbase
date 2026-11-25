use std::collections::BTreeMap;

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use http::Request;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::Result;

use super::{CODE, PREFIX, PROJECT, SECRET, VK_DEVICE, parse_params};

pub(super) mod oidc;
mod pkce;
mod special;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Wire {
    Form,
    Basic,
    Bearer,
    QueryPost,
    QueryGet,
    Public,
}

pub(super) struct Case {
    pub name: &'static str,
    token: &'static str,
    wire: Wire,
    pub pkce: bool,
}

pub(super) const CASES: &[Case] = &[
    Case { name: "amazon", token: "/api.amazon.com/auth/o2/token", wire: Wire::Form, pkce: false },
    Case { name: "bitbucket", token: "/bitbucket.org/site/oauth2/access_token", wire: Wire::Basic, pkce: false },
    Case { name: "box", token: "/account.box.com/api/oauth2/token", wire: Wire::Form, pkce: false },
    Case { name: "gitlab", token: "/gitlab.com/oauth/token", wire: Wire::QueryPost, pkce: false },
    Case { name: "reddit", token: "/www.reddit.com/api/v1/access_token", wire: Wire::Basic, pkce: false },
    Case { name: "slack", token: "/slack.com/api/oauth.v2.access", wire: Wire::QueryGet, pkce: false },
    Case { name: "spotify", token: "/accounts.spotify.com/api/token", wire: Wire::Basic, pkce: false },
    Case { name: "twitch", token: "/id.twitch.tv/oauth2/token", wire: Wire::QueryPost, pkce: false },
    Case { name: "atlassian", token: "/auth.atlassian.com/oauth/token", wire: Wire::Form, pkce: false },
    Case { name: "dropbox", token: "/api.dropboxapi.com/oauth2/token", wire: Wire::Form, pkce: false },
    Case { name: "figma", token: "/api.figma.com/v1/oauth/token", wire: Wire::Basic, pkce: false },
    Case { name: "notion", token: "/api.notion.com/v1/oauth/token", wire: Wire::Basic, pkce: false },
    Case { name: "patreon", token: "/www.patreon.com/api/oauth2/token", wire: Wire::Form, pkce: false },
    Case { name: "facebook", token: "/graph.facebook.com/v2.8/oauth/access_token", wire: Wire::QueryGet, pkce: false },
    Case { name: "huggingface", token: "/huggingface.co/oauth/token", wire: Wire::Basic, pkce: false },
    Case { name: "naver", token: "/nid.naver.com/oauth2.0/token", wire: Wire::Form, pkce: false },
    Case { name: "strava", token: "/www.strava.com/oauth/token", wire: Wire::Form, pkce: false },
    Case { name: "wordpress", token: "/public-api.wordpress.com/oauth2/token", wire: Wire::Form, pkce: false },
    Case { name: "zoom", token: "/zoom.us/oauth/token", wire: Wire::Basic, pkce: false },
    Case {
        name: "autodesk",
        token: "/developer.api.autodesk.com/authentication/v2/token",
        wire: Wire::Basic,
        pkce: false,
    },
    Case { name: "bitly", token: "/api-ssl.bitly.com/oauth/access_token", wire: Wire::Form, pkce: false },
    Case { name: "dailymotion", token: "/api.dailymotion.com/oauth/token", wire: Wire::Form, pkce: false },
    Case { name: "disqus", token: "/disqus.com/api/oauth/2.0/access_token/", wire: Wire::Form, pkce: false },
    Case { name: "netlify", token: "/api.netlify.com/oauth/token", wire: Wire::Form, pkce: false },
    Case { name: "podio", token: "/api.podio.com/oauth/token", wire: Wire::Form, pkce: false },
    Case { name: "webflow", token: "/api.webflow.com/oauth/access_token", wire: Wire::Form, pkce: false },
    Case { name: "yahoo", token: "/api.login.yahoo.com/oauth2/get_token", wire: Wire::Basic, pkce: false },
    Case { name: "yandex", token: "/oauth.yandex.com/token", wire: Wire::Basic, pkce: false },
    Case { name: "instagram", token: "/api.instagram.com/oauth/access_token", wire: Wire::Form, pkce: false },
    Case { name: "kakao", token: "/kauth.kakao.com/oauth/token", wire: Wire::Form, pkce: false },
    Case { name: "paypal", token: "/api.paypal.com/v1/oauth2/token", wire: Wire::Basic, pkce: false },
    Case { name: "paypalSandbox", token: "/api.sandbox.paypal.com/v1/oauth2/token", wire: Wire::Basic, pkce: false },
    Case { name: "salesforce", token: "/login.salesforce.com/services/oauth2/token", wire: Wire::Basic, pkce: false },
    Case { name: "stripe", token: "/connect.stripe.com/oauth/token", wire: Wire::Bearer, pkce: false },
    Case { name: "tiktok", token: "/open.tiktokapis.com/v2/oauth/token/", wire: Wire::Form, pkce: false },
    Case { name: "workos", token: "/api.workos.com/user_management/authenticate", wire: Wire::Form, pkce: false },
    Case { name: "yammer", token: "/www.yammer.com/oauth2/access_token", wire: Wire::Form, pkce: false },
    Case { name: "zoho", token: "/accounts.zoho.com/oauth/v2/token", wire: Wire::Form, pkce: false },
    Case { name: "tradeshift", token: "/api.tradeshift.com/tradeshift/auth/token", wire: Wire::Basic, pkce: false },
    Case {
        name: "tradeshiftBox",
        token: "/api-sandbox.tradeshift.com/tradeshift/auth/token",
        wire: Wire::Basic,
        pkce: false,
    },
    Case {
        name: "vipps",
        token: "/api.vipps.no/access-management-1.0/access/oauth2/token",
        wire: Wire::Basic,
        pkce: false,
    },
    Case {
        name: "vippsSandbox",
        token: "/apitest.vipps.no/access-management-1.0/access/oauth2/token",
        wire: Wire::Basic,
        pkce: false,
    },
    Case { name: "auth0", token: "/auth0.issuer.example.test/oauth/token", wire: Wire::Form, pkce: false },
    Case {
        name: "authentik",
        token: "/authentik.issuer.example.test/application/o/token/",
        wire: Wire::Form,
        pkce: false,
    },
    Case {
        name: "fusionauth",
        token: "/fusionauth.issuer.example.test/sso/oauth2/token",
        wire: Wire::Form,
        pkce: false,
    },
    Case {
        name: "keycloak",
        token: "/keycloak.issuer.example.test/realms/my%20realm/protocol/openid-connect/token",
        wire: Wire::Form,
        pkce: false,
    },
    Case { name: "okta", token: "/okta.issuer.example.test/oauth2/fixture/v1/token", wire: Wire::Form, pkce: false },
    Case {
        name: "gitlab_custom",
        token: "/gitlab.issuer.example.test/code/oauth/token",
        wire: Wire::QueryPost,
        pkce: false,
    },
    Case { name: "oidc", token: oidc::EXPLICIT_TOKEN, wire: Wire::Form, pkce: false },
    Case { name: oidc::DISCOVERY, token: oidc::DISCOVERED_TOKEN, wire: Wire::Form, pkce: false },
    Case { name: "appwrite", token: "/cloud.appwrite.io/v1/oauth2/console/token", wire: Wire::Form, pkce: true },
    Case { name: "bird", token: "/platform.bird.com/v1/oauth/token", wire: Wire::Form, pkce: true },
    Case { name: "cloudflare", token: "/dash.cloudflare.com/oauth2/token", wire: Wire::Form, pkce: true },
    Case { name: "etsy", token: "/api.etsy.com/v3/public/oauth/token", wire: Wire::Public, pkce: true },
    Case { name: "kick", token: "/id.kick.com/oauth/token", wire: Wire::Form, pkce: true },
    Case { name: "line", token: "/api.line.me/oauth2/v2.1/token", wire: Wire::Form, pkce: true },
    Case { name: "linear", token: "/api.linear.app/oauth/token", wire: Wire::Form, pkce: true },
    Case { name: "railway", token: "/backboard.railway.com/oauth/token", wire: Wire::Basic, pkce: true },
    Case { name: "resend", token: "/api.resend.com/oauth/token", wire: Wire::Form, pkce: true },
    Case { name: "roblox", token: "/apis.roblox.com/oauth/v1/token", wire: Wire::Form, pkce: true },
    Case { name: "vercel", token: "/api.vercel.com/login/oauth/token", wire: Wire::Form, pkce: true },
    Case { name: "vk", token: "/id.vk.ru/oauth2/auth", wire: Wire::Form, pkce: true },
    Case { name: "x", token: "/api.x.com/2/oauth2/token", wire: Wire::Basic, pkce: true },
];

pub(super) struct Step {
    method: &'static str,
    path: &'static str,
    headers: Vec<(&'static str, String)>,
    query: BTreeMap<String, String>,
    form: BTreeMap<String, String>,
    json: Option<Value>,
    challenge: Option<String>,
    pub form_response: bool,
    pub status: u16,
    pub response: Value,
}

impl Step {
    fn new(method: &'static str, path: &'static str, response: Value) -> Self {
        Self {
            method,
            path,
            response,
            status: 200,
            headers: Vec::new(),
            query: BTreeMap::new(),
            form: BTreeMap::new(),
            json: None,
            challenge: None,
            form_response: false,
        }
    }

    fn bearer(path: &'static str, access: &str, response: Value) -> Self {
        let mut step = Self::new("GET", path, response);
        step.headers.push(("authorization", format!("Bearer {access}")));
        step
    }

    pub(super) fn check(&self, request: &Request<Vec<u8>>) -> Result<()> {
        let path = request.uri().path();
        if path != self.path || request.method() != self.method {
            return Err(format!("expected OAuth2 request {} {}", self.method, self.path).into());
        }
        let query = parse_params(request.uri().query().unwrap_or_default().as_bytes())?;
        let mut form = if let Some(want) = &self.json {
            let body: Value = serde_json::from_slice(request.body())?;
            if &body != want {
                return Err(format!("OAuth2 JSON differed for {}", self.path).into());
            }
            BTreeMap::new()
        } else {
            parse_params(request.body())?
        };
        if let Some(challenge) = &self.challenge {
            let received = form.remove("code_verifier").ok_or("provider did not receive a PKCE verifier")?;
            if !(43..=128).contains(&received.len())
                || received == *challenge
                || URL_SAFE_NO_PAD.encode(Sha256::digest(received.as_bytes())) != *challenge
            {
                return Err("PKCE verifier does not match the public S256 challenge".into());
            }
        }
        if query != self.query || form != self.form {
            return Err(format!("OAuth2 parameters differed for {}", self.path).into());
        }
        if self
            .headers
            .iter()
            .any(|(name, want)| request.headers().get(*name).and_then(|value| value.to_str().ok()) != Some(want))
        {
            return Err(format!("OAuth2 headers differed for {}", self.path).into());
        }
        if !self.headers.iter().any(|(name, _)| *name == "authorization")
            && request.headers().contains_key("authorization")
        {
            return Err(format!("unexpected OAuth2 Authorization header for {}", self.path).into());
        }
        Ok(())
    }
}

impl Case {
    pub(super) fn renews(&self) -> bool {
        matches!(
            self.name,
            "auth0"
                | "bitly"
                | "oidc"
                | oidc::DISCOVERY
                | "instagram"
                | "line"
                | "podio"
                | "reddit"
                | "spotify"
                | "vipps"
                | "vippsSandbox"
                | "workos"
                | "zoho"
        )
    }

    pub(super) fn project(&self) -> &'static str {
        match self.name {
            "gitlab_custom" => "parity-oauth-custom",
            oidc::DISCOVERY => "parity-oauth-oidc-discovery",
            _ => PROJECT,
        }
    }

    pub(super) fn provider(&self) -> &'static str {
        match self.name {
            "gitlab_custom" => "gitlab",
            oidc::DISCOVERY => "oidc",
            _ => self.name,
        }
    }

    fn client(&self) -> String {
        let marker = if matches!(self.name, "vipps" | "vippsSandbox") { "+" } else { "" };
        format!("fixture-{}-client{marker}", self.name)
    }

    fn basic_authorization(&self) -> String {
        let client = self.client();
        let credentials = if matches!(self.name, "vipps" | "vippsSandbox") {
            format!("{}%2B:fixture+secret%2B%2A", client.trim_end_matches('+'))
        } else {
            format!("{client}:{SECRET}")
        };
        format!("Basic {}", STANDARD.encode(credentials))
    }

    pub(super) fn subject(&self) -> String {
        match self.name {
            "etsy" => "42".into(),
            "instagram" => "774".into(),
            "kakao" => "775".into(),
            "stripe" => "acct_Synthetic".into(),
            "strava" => "774".into(),
            "wordpress" => "775".into(),
            _ => format!("subject-{}", self.name),
        }
    }
    pub(super) fn access(&self) -> String {
        match self.name {
            "etsy" => "42.synthetic-access".to_owned(),
            "bitly" => "access+bitly".to_owned(),
            "resend" => {
                format!("synthetic.{}.signature", URL_SAFE_NO_PAD.encode(json!({"sub":self.subject()}).to_string()))
            }
            _ => format!("access-{}", self.name),
        }
    }
    pub(super) fn refresh(&self) -> String {
        match self.name {
            "instagram" => self.access(),
            "vk" => format!("{VK_DEVICE}:refresh-vk"),
            _ => format!("refresh-{}", self.name),
        }
    }
    pub(super) fn display_name(&self) -> String {
        if self.name == "resend" { String::new() } else { format!("Fixture {}", self.name) }
    }
    pub(super) fn email(&self) -> String {
        if matches!(self.name, "instagram" | "reddit" | "resend" | "roblox" | "strava" | "tiktok") {
            String::new()
        } else {
            format!("{}@oauth-wire.example.test", self.name.to_ascii_lowercase())
        }
    }

    pub(super) fn verifies_email(&self) -> bool {
        matches!(
            self.name,
            "appwrite"
                | "auth0"
                | "authentik"
                | "atlassian"
                | "autodesk"
                | "bitbucket"
                | "bitly"
                | "dailymotion"
                | "dropbox"
                | "fusionauth"
                | "gitlab_custom"
                | "huggingface"
                | "kakao"
                | "keycloak"
                | "oidc"
                | oidc::DISCOVERY
                | "okta"
                | "patreon"
                | "paypal"
                | "paypalSandbox"
                | "podio"
                | "railway"
                | "salesforce"
                | "vercel"
                | "vipps"
                | "vippsSandbox"
                | "wordpress"
                | "workos"
                | "x"
                | "yahoo"
                | "zoho"
                | "zoom"
        )
    }

    pub(super) fn steps(&self, base: &str, state: &str, challenge: Option<String>) -> Vec<Step> {
        let client = self.client();
        let callback = format!("{base}{PREFIX}/callback/{}/{}", self.provider(), self.project());
        let mut params: BTreeMap<String, String> = BTreeMap::from([("code".into(), CODE.into())]);
        if !matches!(
            self.name,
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
            params.insert("redirect_uri".into(), callback);
        }
        if self.wire != Wire::QueryGet && self.name != "bitly" {
            params.insert("grant_type".into(), "authorization_code".into());
        }
        if !matches!(self.wire, Wire::Basic | Wire::Bearer) || matches!(self.name, "huggingface" | "x") {
            let key = if self.name == "tiktok" { "client_key" } else { "client_id" };
            params.insert(key.into(), client.clone());
        }
        if !matches!(self.wire, Wire::Basic | Wire::Bearer | Wire::Public) {
            params.insert("client_secret".into(), SECRET.into());
        }
        let scope = match self.name {
            "appwrite" | "oidc" | oidc::DISCOVERY => Some("openid profile email"),
            "auth0" | "authentik" | "fusionauth" | "keycloak" | "okta" => Some("openid profile email offline_access"),
            "dailymotion" => Some("userinfo email"),
            "disqus" => Some("read email"),
            "zoho" => Some("email profile"),
            _ => None,
        };
        if let Some(scope) = scope {
            params.insert("scope".into(), scope.into());
        }
        if self.name == "vk" {
            params.insert("device_id".into(), VK_DEVICE.into());
        }
        if matches!(self.name, "bitly" | "naver" | "vk") {
            params.insert("state".into(), state.into());
        }
        let access = self.access();
        let mut token = json!({"access_token":access,"refresh_token":format!("refresh-{}",self.name),"expires_in":300});
        if self.name == "line" {
            token["id_token"] = json!(pkce::LINE_ID_TOKEN);
        }
        if self.name == "bird" {
            token["workspace_id"] = json!(self.subject());
        }
        let mut step = Step::new(
            if self.wire == Wire::QueryGet { "GET" } else { "POST" },
            self.token,
            if self.name == "slack" {
                json!({"ok":true,"authed_user":token})
            } else {
                special::token_response(self, token)
            },
        );
        step.challenge = challenge;
        step.form_response = matches!(self.name, "bitly" | "cloudflare" | "huggingface");
        match self.wire {
            Wire::Basic => step.headers.push(("authorization", self.basic_authorization())),
            Wire::Bearer => step.headers.push(("authorization", format!("Bearer {SECRET}"))),
            _ => (),
        }
        if self.name == "tiktok" {
            step.headers.push(("cache-control", "no-cache".into()));
        }
        let agent = format!("web:{client}:1.0 (by Appwrite)");
        if self.name == "reddit" {
            step.headers.push(("user-agent", agent.clone()));
        }
        if matches!(self.wire, Wire::QueryGet | Wire::QueryPost) {
            step.query = params;
        } else {
            let media = match self.name {
                "amazon" => "application/x-www-form-urlencoded;charset=UTF-8",
                "kakao" => "application/x-www-form-urlencoded;charset=utf-8",
                _ => "application/x-www-form-urlencoded",
            };
            step.headers.push(("content-type", media.into()));
            step.form = params;
        }
        oidc::token_fields(self, &mut step);
        let mut steps = vec![step];
        let id = self.subject();
        let email = self.email();
        let name = self.display_name();
        match self.name {
            "amazon" => {
                let mut row =
                    Step::new("GET", "/api.amazon.com/user/profile", json!({"user_id":id,"email":email,"name":name}));
                row.query.insert("access_token".into(), access);
                steps.push(row);
            }
            "bitbucket" => steps.extend([
                Step::bearer("/api.bitbucket.org/2.0/user", &access, json!({"uuid":id,"display_name":name})),
                Step::bearer(
                    "/api.bitbucket.org/2.0/user/emails",
                    &access,
                    json!({"values":[
                        {"email":"unverified@oauth-wire.example.test","is_confirmed":false},
                        {"email":email,"is_confirmed":true}
                    ]}),
                ),
            ]),
            "box" => steps.push(Step::bearer(
                "/api.box.com/2.0/users/me",
                &access,
                json!({"id":id,"name":name,"login":email}),
            )),
            "gitlab" => {
                let mut unavailable =
                    Step::bearer("/gitlab.com/oauth/userinfo", &access, json!({"error":"missing scope"}));
                unavailable.status = 403;
                steps.extend([
                    unavailable,
                    Step::bearer("/gitlab.com/api/v4/user", &access, json!({"id":id,"name":name,"email":email})),
                ]);
            }
            "reddit" => {
                let mut who = Step::bearer(
                    "/oauth.reddit.com/api/v1/me",
                    &access,
                    json!({
                        "id":id,"name":name,"icon_img":"https://example.test/icon?a=1&amp;b=2"
                    }),
                );
                who.headers.push(("user-agent", agent));
                steps.push(who);
            }
            "slack" => steps.push(Step::bearer(
                "/slack.com/api/users.identity",
                &access,
                json!({
                    "ok":true,"user":{"id":id,"name":name,"email":email,"image_192":"https://example.test/icon"}
                }),
            )),
            "spotify" => steps.push(Step::bearer(
                "/api.spotify.com/v1/me",
                &access,
                json!({"id":id,"display_name":name,"email":email}),
            )),
            "twitch" => {
                let mut who = Step::bearer(
                    "/api.twitch.tv/helix/users",
                    &access,
                    json!({"data":[{"id":id,"display_name":name,"email":email}]}),
                );
                who.headers.push(("client-id", client));
                steps.push(who);
            }
            "atlassian" => steps.push(Step::bearer(
                "/api.atlassian.com/me",
                &access,
                json!({"account_id":id,"name":name,"email":email,"email_verified":true}),
            )),
            "dropbox" => {
                let mut user = Step::bearer(
                    "/api.dropboxapi.com/2/users/get_current_account",
                    &access,
                    json!({"account_id":id,"name":{"display_name":name},"email":email,"email_verified":true}),
                );
                user.method = "POST";
                steps.push(user);
            }
            "figma" => steps.push(Step::bearer(
                "/api.figma.com/v1/me",
                &access,
                json!({"id":id,"handle":name,"email":email,"email_verified":true}),
            )),
            "notion" => {
                let mut user = Step::bearer(
                    "/api.notion.com/v1/users/me",
                    &access,
                    json!({"bot":{"owner":{"user":{"id":id,"name":name,"person":{"email":email}}}}}),
                );
                user.headers.push(("notion-version", "2021-08-16".into()));
                steps.push(user);
            }
            "patreon" => {
                let mut user = Step::bearer(
                    "/www.patreon.com/api/oauth2/v2/identity",
                    &access,
                    json!({"data":{"id":id,"attributes":{"full_name":name,"email":email,"is_email_verified":true}}}),
                );
                user.query.insert("fields[user]".into(), "full_name,email,image_url,is_email_verified".into());
                steps.push(user);
            }
            "facebook" => {
                let mut user = Step::new(
                    "GET",
                    "/graph.facebook.com/v2.8/me",
                    json!({"id":id,"name":name,"email":email,"picture":{"data":{"url":"https://example.test/facebook.png"}}}),
                );
                user.query.insert("fields".into(), "email,name,picture".into());
                user.query.insert("access_token".into(), access);
                steps.push(user);
            }
            "huggingface" => steps.push(Step::bearer(
                "/huggingface.co/oauth/userinfo",
                &access,
                json!({"sub":id,"name":name,"email":email,"email_verified":true}),
            )),
            "naver" => steps.push(Step::bearer(
                "/openapi.naver.com/v1/nid/me",
                &access,
                json!({"response":{"id":id,"nickname":name,"email":email}}),
            )),
            "strava" => steps.push(Step::bearer(
                "/www.strava.com/api/v3/athlete",
                &access,
                json!({"id":774,"firstname":"Fixture","lastname":"strava","profile":"images/placeholder.png"}),
            )),
            "wordpress" => steps.push(Step::bearer(
                "/public-api.wordpress.com/rest/v1/me",
                &access,
                json!({"ID":775,"username":name,"email":email,"verified":true,"email_verified":true}),
            )),
            "zoom" => steps.push(Step::bearer(
                "/api.zoom.us/v2/users/me",
                &access,
                json!({"id":id,"first_name":"Fixture","last_name":"zoom","email":email,"verified":1}),
            )),
            "autodesk" => steps.push(Step::bearer(
                "/developer.api.autodesk.com/userprofile/v1/users/@me",
                &access,
                json!({"userId":id,"userName":name,"emailId":email,"emailVerified":true,
                    "profileImages":{"sizeX20":"https://example.test/autodesk-small","sizeX176":"https://example.test/autodesk-large"}}),
            )),
            "bitly" => {
                let mut user = Step::bearer(
                    "/api-ssl.bitly.com/v4/user", "access%2Bbitly",
                    json!({"login":id,"name":name,"emails":[
                        {"email":"other@oauth-wire.example.test","is_verified":false},
                        {"email":email,"is_verified":true}
                    ]}),
                );
                user.headers.push(("accept", "application/json".into()));
                steps.push(user);
            }
            "dailymotion" => {
                let mut user = Step::bearer(
                    "/api.dailymotion.com/user/me", &access,
                    json!({"id":id,"fullname":name,"email":email,"verified":true,"avatar_720_url":"https://example.test/dailymotion"}),
                );
                user.query.insert("fields".into(), "email,id,fullname,verified,avatar_720_url".into());
                steps.push(user);
            }
            "disqus" => {
                let mut user = Step::new(
                    "GET", "/disqus.com/api/3.0/users/details.json",
                    json!({"response":{"id":id,"name":name,"email":email,"avatar":{"permalink":"https://example.test/disqus"}}}),
                );
                user.query.extend([("access_token".into(), access), ("api_key".into(), client), ("api_secret".into(), SECRET.into())]);
                steps.push(user);
            }
            "netlify" => steps.push(Step::bearer(
                "/api.netlify.com/api/v1/user", &access, json!({"id":id,"full_name":name,"email":email}),
            )),
            "podio" => steps.extend([
                Step::bearer(
                    "/api.podio.com/user", &access,
                    json!({"user_id":id,"mail":email,"mails":[
                        {"mail":"other@oauth-wire.example.test","verified":false},
                        {"mail":email,"verified":true}
                    ]}),
                ),
                Step::bearer("/api.podio.com/user/profile", &access, json!({"name":name})),
            ]),
            "webflow" => steps.push(Step::bearer(
                "/api.webflow.com/v2/token/authorized_by", &access,
                json!({"id":id,"firstName":"Fixture","lastName":"webflow","email":email}),
            )),
            "yahoo" => steps.push(Step::bearer(
                "/api.login.yahoo.com/openid/v1/userinfo", &access,
                json!({"sub":id,"name":name,"email":email,"email_verified":true}),
            )),
            "yandex" => {
                let mut user = Step::new(
                    "GET", "/login.yandex.ru/info",
                    json!({"id":id,"display_name":name,"default_email":email,"is_avatar_empty":false,"default_avatar_id":"123/photo"}),
                );
                user.query.extend([("format".into(),"json".into()), ("oauth_token".into(), access)]);
                steps.push(user);
            }
            "oidc" | oidc::DISCOVERY => steps.push(oidc::profile(self, &access)),
            _ => steps.extend(
                special::profile_steps(self, &access)
                    .unwrap_or_else(|| pkce::profiles(self, &client, &access, &id, &name, &email)),
            ),
        }
        if self.renews() {
            steps.extend(self.renewal_steps(code.nonce())?);
        }
        Ok(steps)
    }

    fn renewal_steps(&self, nonce: &str) -> Result<Vec<Step>> {
        let client = self.client();
        let mut exchange = Step::new(
            "POST",
            self.token,
            json!({
                "access_token":"rotated-access","refresh_token":"rotated-refresh","expires_in":300,
            }),
        );
        exchange.headers.push(("content-type", "application/x-www-form-urlencoded".into()));
        exchange.form =
            BTreeMap::from([("grant_type".into(), "refresh_token".into()), ("refresh_token".into(), self.refresh())]);
        exchange.exchange = Some(Exchange::Refresh(Refresh::new(&self.refresh(), nonce)));
        if self.issues_id_token() {
            let signed = jwt::sign(self, nonce, chrono::Utc::now().timestamp())?;
            jwt::verify(&signed, &jwt::jwks()?, self, nonce, chrono::Utc::now().timestamp())?;
            exchange.response["id_token"] = json!(signed);
        }
        if self.provider() == "oidc" {
            return Ok(oidc::renewal(self, exchange));
        }
        if matches!(self.name, "vipps" | "vippsSandbox") {
            exchange.headers.push(("authorization", self.basic_authorization()));
            return Ok(vec![exchange]);
        }
        if matches!(self.name, "auth0" | "instagram" | "workos" | "zoho") {
            return Ok(special::renewal_steps(self, exchange));
        }
        if matches!(self.name, "bitly" | "podio") {
            exchange.form.extend([("client_id".into(), client), ("client_secret".into(), SECRET.into())]);
            if self.name == "bitly" {
                exchange.response.as_object_mut().expect("token object").remove("refresh_token");
                exchange.form_response = true;
            }
            return Ok(vec![exchange]);
        }
        if self.name == "line" {
            const ID_TOKEN: &str = "synthetic-line-renewal-id-token";
            exchange.form.extend([("client_id".into(), client.clone()), ("client_secret".into(), SECRET.into())]);
            exchange.response["id_token"] = json!(ID_TOKEN);
            let mut verify = Step::new(
                "POST",
                "/api.line.me/oauth2/v2.1/verify",
                json!({
                    "aud":client, "sub":self.subject(), "name":self.display_name(),"email":self.email(),
                    "picture":"https://example.test/line-renewed",
                }),
            );
            verify.headers.push(("content-type", "application/x-www-form-urlencoded".into()));
            verify.form.extend([("id_token".into(), ID_TOKEN.into()), ("client_id".into(), client)]);
            return Ok(vec![exchange, verify]);
        }
        exchange.headers.push(("authorization", format!("Basic {}", STANDARD.encode(format!("{client}:{SECRET}")))));
        let profile = if self.name == "reddit" {
            let agent = format!("web:{client}:1.0 (by Appwrite)");
            exchange.headers.push(("user-agent", agent.clone()));
            let mut down =
                Step::bearer("/oauth.reddit.com/api/v1/me", "rotated-access", json!({"error":"unavailable"}));
            down.headers.push(("user-agent", agent));
            down.status = 503;
            down
        } else {
            Step::bearer(
                "/api.spotify.com/v1/me",
                "rotated-access",
                json!({
                    "id":self.subject(),"display_name":self.display_name(),"email":self.email(),
                    "images":[{"url":"https://example.test/spotify-renewed"}],
                }),
            )
        };
        Ok(vec![exchange, profile])
    }
}
