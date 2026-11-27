use worker::{Env, Request, Response, Result, Url, d1::D1Type};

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

    /// Console route to land on, the request path unless the console names it differently.
    fn target_path(self, path: &str, params: &[(String, String)]) -> String {
        match self {
            Self::PreservePath => path.to_owned(),
            Self::Login => "/sign-in".to_owned(),
            Self::Register => "/sign-up".to_owned(),
            Self::Invite => "/join".to_owned(),
            Self::Recover => {
                // The reset page requires the emailed userId and secret, without them only the request form is usable
                let has = |key: &str| {
                    params
                        .iter()
                        .filter(|(name, _)| name == key)
                        .next_back()
                        .is_some_and(|(_, value)| !value.is_empty() && value != "0")
                };
                if has("userId") && has("secret") { "/reset".to_owned() } else { "/recovery".to_owned() }
            }
        }
    }

    pub(super) async fn respond(self, request: &Request, env: &Env) -> Result<Response> {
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
        // The reference router (app/controllers/general.php `router`) serves
        // every host without a rule as the API, so any host but the console's
        // own is redirected. Only the reserved deployment domains differ: the
        // base domain itself is refused, and a host under one that no rule
        // claims is not connected to anything.
        let host = request_url.host_str().unwrap_or_default().to_ascii_lowercase();
        let reserved = ["_APP_DOMAIN_FUNCTIONS_FALLBACK", "_APP_DOMAIN_FUNCTIONS", "_APP_DOMAIN_SITES"]
            .into_iter()
            .filter_map(|name| origin::variable(env, name))
            .flat_map(|value| value.split(',').map(|domain| domain.trim().to_ascii_lowercase()).collect::<Vec<_>>())
            .filter(|domain| !domain.is_empty())
            .collect::<Vec<_>>();
        if reserved.iter().any(|domain| *domain == host) {
            return http::error(
                403,
                "general_access_forbidden",
                "This domain cannot be used for security reasons. Please use any subdomain instead.",
            );
        }
        if reserved.iter().any(|domain| host.ends_with(domain.as_str())) && !claimed(env, &host).await? {
            return http::error(
                404,
                "rule_not_found",
                "This domain is not connected to any Appwrite resources. Visit domains tab under function/site settings to configure it.",
            );
        }
        let params = php_query(request_url.query());
        let path = self.target_path(request_url.path(), &params);
        let target = destination(&console, &path, &params, request_url.fragment())?;
        let mut response = Response::empty()?.with_status(302);
        response.headers_mut().set("Location", target.as_str())?;
        web_headers(response, request)
    }
}

/// Whether a proxy rule claims the host, whatever it routes to.
async fn claimed(env: &Env, host: &str) -> Result<bool> {
    let found = env
        .d1("PLATFORM")?
        .prepare("SELECT 1 AS found FROM platform_proxy_rules WHERE domain=?1 LIMIT 1")
        .bind_refs([&D1Type::Text(host)])?
        .first::<u8>(Some("found"))
        .await?;
    Ok(found.is_some())
}

/// The console URL plus the mapped path and the request's own query and fragment.
/// The target keeps the console origin whatever the request path holds, so no
/// caller input can turn the redirect into an open redirect.
fn destination(console: &Url, path: &str, params: &[(String, String)], fragment: Option<&str>) -> Result<Url> {
    let mut target = Url::parse(&format!("{}{path}", console.as_str().trim_end_matches('/')))?;
    target.set_query(None);
    target.set_fragment(None);
    if !params.is_empty() {
        let query = params
            .iter()
            .map(|(name, value)| format!("{}={}", php_urlencode(name), php_urlencode(value)))
            .collect::<Vec<_>>()
            .join("&");
        target.set_query(Some(&query));
    }
    if let Some(fragment) = fragment.filter(|fragment| !fragment.is_empty()) {
        target.set_fragment(Some(fragment));
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::{Route, destination};
    use worker::Url;

    fn target(path: &str, query: Option<&str>) -> String {
        let route = Route::lookup(path).expect("redirect route");
        route.target_path(path, &super::php_query(query))
    }

    #[test]
    fn covers_every_console_redirect_path() {
        for path in [
            "/",
            "/mfa",
            "/auth",
            "/auth/confirm",
            "/login",
            "/register",
            "/register/",
            "/register/team",
            "/recover",
            "/invite",
        ] {
            assert!(Route::lookup(path).is_some(), "{path}");
        }
        for path in ["/sign-in", "/v1/console/variables", "/recover/"] {
            assert!(Route::lookup(path).is_none(), "{path}");
        }
    }

    #[test]
    fn maps_paths_like_the_reference() {
        assert_eq!(target("/", Some("redirect=%2Fconsole&space=a+b")), "/");
        assert_eq!(target("/mfa", None), "/mfa");
        assert_eq!(target("/auth/confirm", None), "/auth/confirm");
        assert_eq!(target("/login", None), "/sign-in");
        assert_eq!(target("/register/team", None), "/sign-up");
        assert_eq!(target("/invite", None), "/join");
        assert_eq!(target("/recover", None), "/recovery");
        assert_eq!(target("/recover", Some("userId=user")), "/recovery");
        assert_eq!(target("/recover", Some("secret=secret")), "/recovery");
        assert_eq!(target("/recover", Some("userId=user&secret=secret")), "/reset");
        assert_eq!(target("/recover", Some("userId=0&secret=secret")), "/recovery");
        assert_eq!(target("/recover", Some("userId=user&secret=0")), "/recovery");
    }

    #[test]
    fn builds_the_console_target() {
        let console = Url::parse("https://console.example").expect("console url");
        let params = vec![("redirect".to_owned(), "/console".to_owned()), ("space".to_owned(), "a b".to_owned())];
        assert_eq!(
            destination(&console, "/sign-in", &params, Some("ok")).expect("target").as_str(),
            "https://console.example/sign-in?redirect=%2Fconsole&space=a+b#ok"
        );
        let mounted = Url::parse("https://console.example/app/").expect("console url");
        assert_eq!(
            destination(&mounted, "/join", &[], None).expect("target").as_str(),
            "https://console.example/app/join"
        );
        assert_eq!(
            destination(&console, "/mfa", &[], Some("")).expect("target").as_str(),
            "https://console.example/mfa"
        );
    }

    #[test]
    fn keeps_the_console_host_for_absolute_looking_paths() {
        let console = Url::parse("https://console.example").expect("console url");
        let target = destination(&console, "//evil.example/steal", &[], None).expect("target");
        assert_eq!(target.host_str(), Some("console.example"));
        assert_eq!(target.as_str(), "https://console.example//evil.example/steal");
    }
}
