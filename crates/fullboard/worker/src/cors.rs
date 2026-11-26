use worker::{Env, Method, Request, Response, Result, d1::D1Type};

use crate::{
    access,
    origin::{self, Origin},
    project,
};

/// `app/config/cors.php`: every CORS response advertises the same five verbs.
const ALLOWED_METHODS: &str = "GET, POST, PUT, PATCH, DELETE";

/// `app/config/cors.php` request headers, verbatim. The reference does not list
/// `X-Request-Id` here; the correlation header is still echoed on the wire, but
/// a browser does not need to be allowed to send it for parity.
const ALLOWED_HEADERS: &str = concat!(
    "Accept, Origin, Cookie, Set-Cookie, Content-Type, Content-Range, ",
    "X-Appwrite-Project, X-Appwrite-Key, X-Appwrite-Locale, X-Appwrite-Mode, X-Appwrite-JWT, ",
    "X-Appwrite-Organization, X-Appwrite-Environment, X-Appwrite-Response-Format, X-Appwrite-Timeout, ",
    "X-Appwrite-ID, X-Appwrite-Timestamp, X-Appwrite-Session, X-Appwrite-Platform, ",
    "X-Appwrite-Impersonate-User-Id, X-Appwrite-Impersonate-User-Email, X-Appwrite-Impersonate-User-Phone, ",
    "X-Appwrite-Reason, X-SDK-Version, X-SDK-Name, X-SDK-Language, X-SDK-Platform, X-SDK-GraphQL, ",
    "X-SDK-Profile, Range, Cache-Control, Expires, Pragma, X-Fallback-Cookies, X-Requested-With, ",
    "X-Forwarded-For, X-Forwarded-User-Agent",
);

/// `app/config/cors.php` exposed headers, verbatim. `X-Request-Id` stays a
/// response header for logs and SDKs but is not part of the reference CORS
/// surface, so it is not exposed here either.
const EXPOSED_HEADERS: &str = "X-Appwrite-Session, X-Fallback-Cookies";

/// `Cors::$maxAge` in `src/Appwrite/Network/Cors.php`: 24 hours.
const MAX_AGE: &str = "86400";

#[derive(Default)]
pub(crate) struct Cors {
    reflect: Option<String>,
    pub(crate) denial: Option<String>,
}

impl Cors {
    /// CORS state for a static site response. The site router resolves the
    /// project from the host rule instead of the API project header, so it
    /// computes the reflected origin itself and only needs the wrapper.
    pub(crate) fn site(reflect: Option<String>) -> Self {
        Self { reflect, denial: None }
    }

    pub(crate) async fn inspect(request: &Request, env: &Env) -> Result<Self> {
        let Some(header) = request.headers().get("origin")? else {
            return Ok(Self::default());
        };
        let origin = Origin::parse(&header);
        if origin.is_empty() {
            return Ok(Self::default());
        }
        let target = project::request_target(request)?;
        let admin = access::admin_mode(request, &target)?;
        let db = env.d1("PLATFORM")?;
        let mut hosts = origin::deployment_hosts(env, &request.url()?);
        if let Some(host) = origin.host()
            && project::proxy::allows_origin(env, &db, host, &target, admin).await?
        {
            hosts.push(host.to_owned());
        }
        let mut selected = None;
        if !admin && target != "console" {
            let registered = db
                .prepare("SELECT platform_hosts FROM platform_projects WHERE id=?1")
                .bind_refs([&D1Type::Text(&target)])?
                .first::<String>(Some("platform_hosts"))
                .await?;
            if let Some(registered) = registered {
                selected = Some(target.as_str());
                hosts.extend(serde_json::from_str::<Vec<String>>(&registered)?);
            }
        }
        let reflect = origin.can_reflect(&hosts, false).then(|| origin.header_value());
        let allowed = origin.allowed(env, &db, &hosts, selected).await?
            || (request.method() == Method::Post
                && crate::account::oauth2::Callback::lookup(&Method::Post, &request.path()).is_some())
            || (!admin && access::valid_origin_key(request, env, &db, &target).await?);
        Ok(Self { reflect, denial: (!allowed).then(|| origin.denial()) })
    }

    /// Answer an `OPTIONS` preflight before any project, key or platform lookup.
    /// The reference adds the request origin host to the allowed hostnames for
    /// `OPTIONS` (`allowedHostnames` in `app/init/resources/request.php`), so a
    /// well-formed origin is echoed here too; the following request still goes
    /// through [`Self::inspect`].
    pub(crate) fn preflight(request: &Request) -> Result<Response> {
        let header = request.headers().get("origin")?.unwrap_or_default();
        let origin = Origin::parse(&header);
        let cors = Self { reflect: origin.can_reflect(&[], true).then(|| origin.header_value()), denial: None };
        let mut response = Response::empty()?.with_status(204);
        cors.apply(&mut response, request, true)?;
        Ok(response)
    }

    pub(crate) fn apply(&self, response: &mut Response, request: &Request, preflight: bool) -> Result<()> {
        let headers = response.headers_mut();
        headers.set("Access-Control-Allow-Methods", ALLOWED_METHODS)?;
        headers.set("Access-Control-Allow-Headers", ALLOWED_HEADERS)?;
        headers.set("Access-Control-Expose-Headers", EXPOSED_HEADERS)?;
        headers.set("Access-Control-Allow-Credentials", "true")?;
        headers.set("Access-Control-Max-Age", MAX_AGE)?;
        if let Some(origin) = self.allowed_origin() {
            headers.set("Access-Control-Allow-Origin", origin)?;
        } else {
            headers.delete("Access-Control-Allow-Origin")?;
        }
        if let Some(vary) = vary_with_origin(&headers.get("Vary")?.unwrap_or_default()) {
            headers.set("Vary", &vary)?;
        }
        headers.set("Server", "Appwrite")?;
        if !preflight {
            headers.set("X-Content-Type-Options", "nosniff")?;
            if request.url()?.scheme() == "https" {
                headers.set("Strict-Transport-Security", "max-age=10886400")?;
            }
        }
        Ok(())
    }

    /// The concrete origin `Access-Control-Allow-Origin` may echo. A wildcard
    /// allow-list still answers with the caller's origin, never `*`: the response
    /// also carries `Access-Control-Allow-Credentials: true`, and a browser
    /// rejects that pair with a wildcard.
    fn allowed_origin(&self) -> Option<&str> {
        self.reflect
            .as_deref()
            .filter(|origin| !origin.is_empty() && *origin != "*" && !origin.chars().any(char::is_control))
    }
}

/// The `Vary` value that adds `Origin`, unless an existing entry already makes it
/// redundant (`Origin` itself or `*`). A denied origin must vary too, otherwise a
/// cache can serve its no-`Access-Control-Allow-Origin` response to an allowed one.
fn vary_with_origin(existing: &str) -> Option<String> {
    if existing.split(',').map(str::trim).any(|header| header == "*" || header.eq_ignore_ascii_case("origin")) {
        return None;
    }
    Some(if existing.is_empty() { "Origin".to_owned() } else { format!("{existing}, Origin") })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wildcard_is_never_the_allowed_origin() {
        for reflect in [None, Some(String::new()), Some("*".to_owned()), Some("https://browser.example\r\n".to_owned())]
        {
            assert_eq!(Cors { reflect, denial: None }.allowed_origin(), None);
        }
        assert_eq!(
            Cors::site(Some("https://browser.example".to_owned())).allowed_origin(),
            Some("https://browser.example")
        );
    }

    #[test]
    fn vary_adds_origin_once() {
        assert_eq!(vary_with_origin("").as_deref(), Some("Origin"));
        assert_eq!(vary_with_origin("Accept").as_deref(), Some("Accept, Origin"));
        assert_eq!(vary_with_origin("Accept, origin").as_deref(), None);
        assert_eq!(vary_with_origin("*").as_deref(), None);
    }

    #[test]
    fn lists_match_the_reference_configuration() {
        assert_eq!(ALLOWED_METHODS, "GET, POST, PUT, PATCH, DELETE");
        assert_eq!(MAX_AGE, "86400");
        let allowed: Vec<&str> = ALLOWED_HEADERS.split(", ").collect();
        assert!(!allowed.contains(&"X-Request-Id"));
        assert!(allowed.contains(&"X-Appwrite-Project"));
        assert!(allowed.contains(&"X-Appwrite-Key"));
        assert!(allowed.contains(&"X-Fallback-Cookies"));
        assert_eq!(allowed.iter().collect::<std::collections::BTreeSet<_>>().len(), allowed.len());
        assert_eq!(EXPOSED_HEADERS.split(", ").collect::<Vec<_>>(), ["X-Appwrite-Session", "X-Fallback-Cookies"]);
    }
}
