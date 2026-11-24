use worker::{Env, Request, Response, Result, Url};

use super::{php_query, php_urlencode, web_headers};
use crate::{http, origin};

pub(crate) enum Route {
    PreservePath,
    Login,
    Register,
    Recover,
    Invite,
}

impl Route {
    pub(super) fn lookup(path: &str) -> Option<Self> {
        match path {
            "/" | "/mfa" | "/auth" => Some(Self::PreservePath),
            "/login" => Some(Self::Login),
            "/register" | "/register/" => Some(Self::Register),
            "/recover" => Some(Self::Recover),
            "/invite" => Some(Self::Invite),
            path if path.starts_with("/auth/") => Some(Self::PreservePath),
            path if path.starts_with("/register/") => Some(Self::Register),
            _ => None,
        }
    }

    pub(super) fn respond(self, request: &Request, env: &Env) -> Result<Response> {
        let request_url = request.url()?;
        let console = origin::variable(env, "_APP_CONSOLE_URL").unwrap_or_else(|| origin::default_console_url(env));
        let console = Url::parse(&console)?;
        if !matches!(console.scheme(), "http" | "https")
            || console.host_str().is_none()
            || !console.username().is_empty()
            || console.password().is_some()
            || console.query().is_some()
            || console.fragment().is_some()
        {
            return Err("Invalid Console URL".into());
        }
        if request_url.host_str() == console.host_str() {
            return http::route_not_found();
        }
        let path = match self {
            Self::PreservePath => request_url.path().to_owned(),
            Self::Login => "/sign-in".to_owned(),
            Self::Register => "/sign-up".to_owned(),
            Self::Invite => "/join".to_owned(),
            Self::Recover => {
                let has = |key| {
                    php_query(request_url.query())
                        .into_iter()
                        .filter(|(name, _)| name == key)
                        .next_back()
                        .is_some_and(|(_, value)| !value.is_empty() && value != "0")
                };
                if has("userId") && has("secret") { "/reset".to_owned() } else { "/recovery".to_owned() }
            }
        };
        let mut target = Url::parse(&format!("{}{path}", console.as_str().trim_end_matches('/')))?;
        target.set_query(None);
        target.set_fragment(None);
        let params = php_query(request_url.query());
        if !params.is_empty() {
            let query = params
                .iter()
                .map(|(name, value)| format!("{}={}", php_urlencode(name), php_urlencode(value)))
                .collect::<Vec<_>>()
                .join("&");
            target.set_query(Some(&query));
        }
        target.set_fragment(request_url.fragment());
        let mut response = Response::empty()?.with_status(302);
        response.headers_mut().set("Location", target.as_str())?;
        web_headers(response, request)
    }
}
