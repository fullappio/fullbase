use std::collections::BTreeMap;

use base64::{Engine, engine::general_purpose::STANDARD};
use http::Request;
use serde_json::{Value, json};

use crate::Result;

use super::{CODE, PREFIX, PROJECT, SECRET, parse_params};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Wire {
    Form,
    Basic,
    QueryPost,
    QueryGet,
}

pub(super) struct Case {
    pub name: &'static str,
    token: &'static str,
    wire: Wire,
}

pub(super) const CASES: &[Case] = &[
    Case { name: "amazon", token: "/api.amazon.com/auth/o2/token", wire: Wire::Form },
    Case { name: "bitbucket", token: "/bitbucket.org/site/oauth2/access_token", wire: Wire::Basic },
    Case { name: "box", token: "/account.box.com/api/oauth2/token", wire: Wire::Form },
    Case { name: "gitlab", token: "/gitlab.com/oauth/token", wire: Wire::QueryPost },
    Case { name: "reddit", token: "/www.reddit.com/api/v1/access_token", wire: Wire::Basic },
    Case { name: "slack", token: "/slack.com/api/oauth.v2.access", wire: Wire::QueryGet },
    Case { name: "spotify", token: "/accounts.spotify.com/api/token", wire: Wire::Basic },
    Case { name: "twitch", token: "/id.twitch.tv/oauth2/token", wire: Wire::QueryPost },
];

pub(super) struct Step {
    method: &'static str,
    path: &'static str,
    headers: Vec<(&'static str, String)>,
    query: BTreeMap<String, String>,
    form: BTreeMap<String, String>,
    pub status: u16,
    pub response: Value,
}

impl Step {
    fn new(method: &'static str, path: &'static str, response: Value) -> Self {
        Self { method, path, response, status: 200, headers: Vec::new(), query: BTreeMap::new(), form: BTreeMap::new() }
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
        if query != self.query || parse_params(request.body())? != self.form {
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
        matches!(self.name, "spotify" | "reddit")
    }

    fn client(&self) -> String {
        format!("fixture-{}-client", self.name)
    }
    pub(super) fn subject(&self) -> String {
        format!("subject-{}", self.name)
    }
    pub(super) fn access(&self) -> String {
        format!("access-{}", self.name)
    }
    pub(super) fn refresh(&self) -> String {
        format!("refresh-{}", self.name)
    }
    pub(super) fn display_name(&self) -> String {
        format!("Fixture {}", self.name)
    }
    pub(super) fn email(&self) -> String {
        if self.name == "reddit" { String::new() } else { format!("{}@oauth-wire.example.test", self.name) }
    }

    pub(super) fn steps(&self, base: &str) -> Vec<Step> {
        let client = self.client();
        let callback = format!("{base}{PREFIX}/callback/{}/{PROJECT}", self.name);
        let mut params: BTreeMap<String, String> = BTreeMap::from([("code".into(), CODE.into())]);
        if self.name != "bitbucket" {
            params.insert("redirect_uri".into(), callback);
        }
        if self.wire != Wire::QueryGet {
            params.insert("grant_type".into(), "authorization_code".into());
        }
        if self.wire != Wire::Basic {
            params.insert("client_id".into(), client.clone());
            params.insert("client_secret".into(), SECRET.into());
        }
        let access = self.access();
        let refresh = self.refresh();
        let token = json!({"access_token":access,"refresh_token":refresh,"expires_in":300});
        let mut step = Step::new(
            if self.wire == Wire::QueryGet { "GET" } else { "POST" },
            self.token,
            if self.name == "slack" { json!({"ok":true,"authed_user":token}) } else { token },
        );
        if self.wire == Wire::Basic {
            let value = STANDARD.encode(format!("{client}:{SECRET}"));
            step.headers.push(("authorization", format!("Basic {value}")));
        }
        let agent = format!("web:{client}:1.0 (by Appwrite)");
        if self.name == "reddit" {
            step.headers.push(("user-agent", agent.clone()));
        }
        if matches!(self.wire, Wire::QueryGet | Wire::QueryPost) {
            step.query = params;
        } else {
            let media = if self.name == "amazon" {
                "application/x-www-form-urlencoded;charset=UTF-8"
            } else {
                "application/x-www-form-urlencoded"
            };
            step.headers.push(("content-type", media.into()));
            step.form = params;
        }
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
            _ => unreachable!("fixture case without profile"),
        }
        if self.renews() {
            steps.extend(self.renewal_steps());
        }
        steps
    }

    fn renewal_steps(&self) -> [Step; 2] {
        let client = self.client();
        let mut exchange = Step::new(
            "POST",
            self.token,
            json!({
                "access_token":"rotated-access","refresh_token":"rotated-refresh","expires_in":300,
            }),
        );
        exchange.headers.push(("content-type", "application/x-www-form-urlencoded".into()));
        exchange.headers.push(("authorization", format!("Basic {}", STANDARD.encode(format!("{client}:{SECRET}")))));
        exchange.form =
            BTreeMap::from([("grant_type".into(), "refresh_token".into()), ("refresh_token".into(), self.refresh())]);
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
        [exchange, profile]
    }
}
