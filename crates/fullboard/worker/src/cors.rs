use worker::{Env, Method, Request, Response, Result, d1::D1Type};

use crate::{
    access,
    origin::{self, Origin},
    project,
};

const ALLOWED_HEADERS: &str = concat!(
    "Accept, Origin, Cookie, Set-Cookie, Content-Type, Content-Range, ",
    "X-Appwrite-Project, X-Appwrite-Key, X-Appwrite-Locale, X-Appwrite-Mode, X-Appwrite-JWT, ",
    "X-Appwrite-Organization, X-Appwrite-Environment, X-Appwrite-Response-Format, X-Appwrite-Timeout, ",
    "X-Appwrite-ID, X-Appwrite-Timestamp, X-Appwrite-Session, X-Appwrite-Platform, ",
    "X-Appwrite-Impersonate-User-Id, X-Appwrite-Impersonate-User-Email, X-Appwrite-Impersonate-User-Phone, ",
    "X-Appwrite-Reason, X-SDK-Version, X-SDK-Name, X-SDK-Language, X-SDK-Platform, X-SDK-GraphQL, ",
    "X-SDK-Profile, Range, Cache-Control, Expires, Pragma, X-Fallback-Cookies, X-Requested-With, ",
    "X-Forwarded-For, X-Forwarded-User-Agent, X-Request-Id",
);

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
        headers.set("Access-Control-Allow-Methods", "GET, POST, PUT, PATCH, DELETE")?;
        headers.set("Access-Control-Allow-Headers", ALLOWED_HEADERS)?;
        headers.set("Access-Control-Expose-Headers", "X-Appwrite-Session, X-Fallback-Cookies, X-Request-Id")?;
        headers.set("Access-Control-Allow-Credentials", "true")?;
        headers.set("Access-Control-Max-Age", "86400")?;
        if let Some(reflect) = &self.reflect {
            headers.set("Access-Control-Allow-Origin", reflect)?;
        } else {
            headers.delete("Access-Control-Allow-Origin")?;
        }
        let vary = headers.get("Vary")?.unwrap_or_default();
        if !vary.split(',').map(str::trim).any(|header| header == "*" || header.eq_ignore_ascii_case("origin")) {
            let value = if vary.is_empty() { "Origin".to_owned() } else { format!("{vary}, Origin") };
            headers.set("Vary", &value)?;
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
}
