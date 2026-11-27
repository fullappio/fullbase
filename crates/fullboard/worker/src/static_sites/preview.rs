use percent_encoding::percent_decode_str;
use serde::Deserialize;
use worker::{
    Date, Env, Request, Response, Result, Url,
    d1::{D1Database, D1Type},
};

use crate::{access, origin, permissions};

const COOKIE: &str = "a_jwt_console";

pub(super) async fn authorized(request: &Request, env: &Env, db: &D1Database, project: &str) -> Result<bool> {
    let cookies = request.headers().get("Cookie")?.unwrap_or_default();
    let token = cookies
        .split(';')
        .filter_map(|cookie| cookie.trim().split_once('='))
        .find(|(name, _)| *name == COOKIE)
        .and_then(|(_, value)| percent_decode_str(value.trim_matches('"')).decode_utf8().ok());
    match token {
        Some(token) => has_project_access(env, db, project, &token).await,
        None => Ok(false),
    }
}

#[derive(Deserialize)]
struct ProjectAccess {
    team: Option<String>,
    grants: Option<String>,
}

async fn has_project_access(env: &Env, db: &D1Database, project: &str, token: &str) -> Result<bool> {
    let Ok(Some((user, _))) = access::resolve_jwt(env, db, "console", token).await? else {
        return Ok(false);
    };
    if !user.has_session() || user.enabled == 0 || user.factors < u32::from(user.minimum_factors) {
        return Ok(false);
    }
    let Some(target) = db
        .prepare(
            r#"
        SELECT json_extract(project_metadata,'$.teamId') AS team,
               json_extract(project_metadata,'$."$permissions"') AS grants
        FROM platform_projects WHERE id=?1 AND id<>'console'
    "#,
        )
        .bind_refs([&D1Type::Text(project)])?
        .first::<ProjectAccess>(None)
        .await?
    else {
        return Ok(false);
    };
    let roles = permissions::caller_roles(Some(&user))?;
    if let Some(grants) = target.grants {
        let grants: Vec<String> = serde_json::from_str(&grants)?;
        return Ok(roles.iter().any(|role| grants.contains(&permissions::format("read", role))));
    }
    let Some(team) = target.team else {
        return Ok(false);
    };
    let prefix = format!("team:{team}/");
    let project_owner = format!("project-{project}-owner");
    let project_developer = format!("project-{project}-developer");
    Ok(roles
        .iter()
        .filter_map(|role| role.strip_prefix(&prefix))
        .any(|role| matches!(role, "owner" | "developer") || role == project_owner || role == project_developer))
}

pub(super) async fn exchange(
    request: &Request,
    env: &Env,
    db: &D1Database,
    url: &Url,
    project: &str,
) -> Result<Response> {
    let mut token = None;
    let mut target = None;
    for (name, value) in url.query_pairs() {
        match name.as_ref() {
            "jwt" => token = Some(value),
            "path" => target = Some(value),
            _ => (),
        }
    }
    let path = target.as_deref().filter(|value| !value.is_empty()).unwrap_or("/");
    let origin = site_origin(url);
    let destination = Url::parse(&format!("{origin}{path}"));
    if !path.starts_with('/')
        || path.starts_with("//")
        || path.starts_with("/\\")
        || path.chars().any(char::is_control)
        || destination.is_err()
    {
        // `/_appwrite/authorize` is not a `/v1` route, so its error is the HTML view (general.php:1574-1577).
        let mut response = super::error_view::page(
            request,
            env,
            400,
            "general_argument_invalid",
            "Path must be relative to the site root",
            &[],
        )
        .await?;
        private_cache_headers(&mut response)?;
        return Ok(response);
    }
    let location = destination?;
    // `Response::redirect()` defaults to 301 (packages/http/src/Response.php); general.php passes no status.
    let mut response = super::redirect(location.as_str(), 301)?;
    private_cache_headers(&mut response)?;
    if let Some(token) = token.as_deref().filter(|token| {
        !token.is_empty()
            && token.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    }) && has_project_access(env, db, project, token).await?
    {
        let date = chrono::DateTime::from_timestamp((Date::now().as_millis() / 1000) as i64 + 86400, 0)
            .ok_or_else(|| worker::Error::RustError("invalid preview cookie expiration".into()))?
            .format("%a, %d %b %Y %H:%M:%S GMT");
        let secure = if url.scheme() == "https" { "; Secure" } else { "" };
        response
            .headers_mut()
            .append("Set-Cookie", &format!("{COOKIE}={token}; Expires={date}; Path=/; HttpOnly{secure}"))?;
    }
    Ok(response)
}

pub(super) fn redirect_to_console(env: &Env, url: &Url, project: &str) -> Result<Response> {
    let console = origin::variable(env, "_APP_CONSOLE_URL").unwrap_or_else(|| origin::default_console_url(env));
    let mut target = Url::parse(&console)?;
    if !matches!(target.scheme(), "http" | "https") || !target.username().is_empty() || target.password().is_some() {
        return Err(worker::Error::RustError("invalid console URL for site previews".into()));
    }
    let path = target.path().trim_end_matches('/').to_owned();
    target.set_path(&format!("{path}/auth/preview"));
    target.set_query(None);
    target.set_fragment(None);
    let original = url.query().map_or_else(|| url.path().to_owned(), |query| format!("{}?{query}", url.path()));
    target
        .query_pairs_mut()
        .append_pair("projectId", project)
        .append_pair("origin", &site_origin(url))
        .append_pair("path", &original);
    // `Response::redirect()` defaults to 301 (packages/http/src/Response.php); general.php passes no status.
    let mut response = super::redirect(target.as_str(), 301)?;
    private_cache_headers(&mut response)?;
    Ok(response)
}

fn site_origin(url: &Url) -> String {
    format!("{}://{}", url.scheme(), url.host_str().unwrap_or_default())
}

pub(super) fn private_cache_headers(response: &mut Response) -> Result<()> {
    let headers = response.headers_mut();
    headers.set("Cache-Control", "no-store, no-cache, must-revalidate, max-age=0")?;
    headers.set("CDN-Cache-Control", "no-store")?;
    headers.set("Pragma", "no-cache")?;
    headers.set("Referrer-Policy", "no-referrer")?;
    Ok(())
}
