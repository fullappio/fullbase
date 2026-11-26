pub(super) mod provider;

use serde::Deserialize;
use serde_json::{Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result, Url,
    d1::{D1Database, D1Type},
};

use crate::{
    access::{self, Access, Denial, Scope},
    account::{
        abuse::{Kind, Reservation},
        authenticate::native_oidc::BrowserLogin,
        invalid_parameter, policy,
    },
    http,
    project::OAuthSnapshot,
    session,
};

use super::{
    CALLBACK, SESSION, decode_state, oauth_provider_ids, oidc, pkce, query_params, redirect, request_origin,
    start::{State, Targets, nonces},
    transport::Transport,
    validate_fields,
};

const INVALID_STATE: &str = "The OAuth2 sign-in was not started from this browser, or it took too long to complete. Please start the sign-in again.";
const UNCONFIGURED: &str =
    "This provider is disabled. Please enable the provider from your Appwrite console to continue.";
const CLOCK_MS: &str = "CAST(unixepoch('subsec')*1000 AS INTEGER)";

pub(in crate::account) struct Return<'a>(&'a str);

#[derive(Deserialize)]
struct Flow {
    user_id: Option<String>,
    provider_revision: String,
    callback_uri: String,
    scopes: String,
    expires_at_ms: f64,
    sealed_verifier: Option<String>,
    sealed_oidc_endpoints: Option<String>,
}

impl<'a> Return<'a> {
    pub(in crate::account) fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        if *method != Method::Get {
            return None;
        }
        let provider = path.strip_prefix(SESSION)?.strip_prefix('/')?.strip_suffix("/redirect")?;
        (!provider.is_empty() && !provider.contains('/')).then_some(Self(provider))
    }

    pub(in crate::account) async fn respond(self, request: &Request, env: &Env) -> Result<Response> {
        let provider = percent_encoding::percent_decode_str(self.0).decode_utf8().unwrap_or_default();
        if !oauth_provider_ids().iter().any(|id| id == provider.as_ref()) {
            return invalid_parameter(
                "provider",
                &format!("Value must be one of ({})", oauth_provider_ids().join(", ")),
            );
        }
        let (project, caller, trusted) = match access::require(request, env, Scope::Public).await? {
            Access::Granted { project, session, key_digest } => (project, session, key_digest.is_some()),
            Access::Denied(denial) => return denial.response(),
        };
        let url = request.url()?;
        let params = query_params(&url);
        if let Some(response) = validate_fields(&params)? {
            return Ok(response);
        }
        let db = env.d1("PLATFORM")?;
        let ip = policy::client_ip(request)?;
        let limiter = match Reservation::acquire(
            env,
            &db,
            &project,
            &ip,
            Kind::AccountDevice("oauth2-redirect", 50),
            trusted,
            Date::now().as_millis() as i64,
        )
        .await?
        {
            Ok(limiter) => limiter,
            Err(response) => return Ok(response),
        };
        let Some(snapshot) = OAuthSnapshot::read(&db, &project).await? else {
            return Denial::ProjectNotFound.response();
        };
        let wire = decode_state(&provider, text(&params, "state"));
        let Ok(state) = serde_json::from_str::<State>(&wire) else {
            return http::error(401, "user_oauth2_state_invalid", INVALID_STATE);
        };
        if state.nonce.len() != 32 || !state.nonce.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return http::error(401, "user_oauth2_state_invalid", INVALID_STATE);
        }
        let condition =
            format!("project_id=?1 AND provider=?2 AND nonce=?3 AND state_digest=?4 AND expires_at_ms>{CLOCK_MS}");
        let digest = session::digest(&wire);
        let values = [&project, provider.as_ref(), &state.nonce, &digest].map(D1Type::Text);
        let Some(flow) = db
            .prepare(format!(
                "SELECT user_id,provider_revision,callback_uri,scopes,expires_at_ms,sealed_verifier,sealed_oidc_endpoints
                FROM platform_oauth2_flows WHERE {condition}"
            ))
            .bind_refs(values.iter())?
            .first::<Flow>(None)
            .await?
        else {
            return http::error(401, "user_oauth2_state_invalid", INVALID_STATE);
        };
        let mut targets = Targets::read(env, &db, &project, &url).await?;
        if !targets.allows(&state.success).await? {
            return http::error(400, "project_invalid_success_url", "Invalid redirect URL for OAuth success.");
        }
        if !targets.allows(&state.failure).await? {
            return http::error(400, "project_invalid_failure_url", "Invalid redirect URL for OAuth failure.");
        }
        let settings = snapshot.settings(env, &project)?;
        let enabled = settings.get(&format!("{provider}Enabled")).and_then(serde_json::Value::as_bool) == Some(true);
        if !enabled {
            return failure(&targets, &project, &state, 412, "project_provider_disabled", UNCONFIGURED);
        }
        if flow.provider_revision != session::digest(snapshot.sealed_settings.as_deref().unwrap_or_default()) {
            return failure(&targets, &project, &state, 401, "user_oauth2_state_invalid", INVALID_STATE);
        }
        let browser_nonce = nonces(request, &project)?;
        let bound = browser_nonce.split(',').take(5).any(|nonce| nonce == state.nonce)
            && flow.user_id.as_deref() == caller.as_ref().map(|user| user.user_id.as_str());
        // Only a token flow may return from another browser, with no session linking.
        if !bound && !state.token {
            return failure(&targets, &project, &state, 401, "user_oauth2_state_invalid", INVALID_STATE);
        }
        let caller = caller.filter(|_| bound);
        let provider_error = text(&params, "error");
        let provider_code = text(&params, "code");
        let has_code = provider_error.is_empty() && !provider_code.is_empty();
        if has_code {
            let mut callback = request_origin(request, env)?;
            callback.set_path(&format!("{CALLBACK}{provider}/{project}"));
            if callback.as_str() != flow.callback_uri {
                return failure(&targets, &project, &state, 401, "user_oauth2_state_invalid", INVALID_STATE);
            }
        }
        let removed = db
            .prepare(format!(
                "DELETE FROM platform_oauth2_flows WHERE {condition}
               AND provider_revision=?5 AND EXISTS (SELECT 1 FROM platform_projects p
                  WHERE p.id=?1 AND coalesce(CAST(json_extract(p.project_metadata,'$.sourceSequence') AS TEXT),'')=?6
                    AND (SELECT sealed_settings FROM platform_project_oauth2 o
                         WHERE o.project_id=p.id AND o.project_sequence=?6) IS ?7)
               RETURNING nonce"
            ))
            .bind_refs(values.iter().chain([
                &D1Type::Text(&flow.provider_revision),
                &D1Type::Text(&snapshot.sequence),
                &snapshot.sealed_settings.as_deref().map_or(D1Type::Null, D1Type::Text),
            ]))?
            .first::<String>(Some("nonce"))
            .await?;
        if removed.is_none() {
            return http::error(401, "user_oauth2_state_invalid", INVALID_STATE);
        }
        if has_code {
            let transport = Transport::for_request(request, env)?;
            let scopes = serde_json::from_str::<Vec<String>>(&flow.scopes)?.join(" ");
            let verifier = if pkce::Provider::get(&provider).is_some() {
                let Some(sealed) = flow.sealed_verifier.as_deref() else {
                    return failure(&targets, &project, &state, 401, "user_oauth2_state_invalid", INVALID_STATE);
                };
                Some(pkce::open(
                    env,
                    &project,
                    flow.user_id.as_deref().unwrap_or_default(),
                    &provider,
                    &state.nonce,
                    sealed,
                )?)
            } else {
                None
            };
            let oidc = if provider == "oidc" {
                let Some(sealed) = flow.sealed_oidc_endpoints.as_deref() else {
                    return failure(&targets, &project, &state, 401, "user_oauth2_state_invalid", INVALID_STATE);
                };
                Some(oidc::Exchange::open(
                    env,
                    &project,
                    flow.user_id.as_deref().unwrap_or_default(),
                    &state.nonce,
                    sealed,
                )?)
            } else {
                None
            };
            let code = provider::Code {
                provider: &provider,
                code: provider_code,
                app_id: settings.get(&format!("{provider}Appid")).and_then(Value::as_str).unwrap_or_default(),
                secret: settings.get(&format!("{provider}Secret")).and_then(Value::as_str).unwrap_or("{}"),
                callback: &flow.callback_uri,
                scopes: &scopes,
                user: text(&params, "user"),
                transport: &transport,
                verifier: verifier.as_deref(),
                oidc: oidc.as_ref(),
                device: text(&params, "device_id"),
                wire_state: text(&params, "state"),
            };
            let issued = match code.exchange(request, env, &db).await? {
                Ok(identity) => identity,
                Err(provider::Failure::MissingSubject) => {
                    return failure(
                        &targets,
                        &project,
                        &state,
                        400,
                        "user_missing_id",
                        "Missing ID from OAuth2 provider.",
                    );
                }
                Err(provider::Failure::Unsupported) => {
                    return failure(
                        &targets,
                        &project,
                        &state,
                        400,
                        "project_provider_unsupported",
                        "The chosen OAuth provider is unsupported.",
                    );
                }
                Err(provider::Failure::Rejected(reason)) => {
                    let message =
                        format!("{} couldn't complete sign-in ({reason}). Please try again.", name(&provider));
                    return failure(&targets, &project, &state, 424, "user_oauth2_provider_failure", &message);
                }
            };
            if matches!(provider.as_ref(), "mock-link-only" | "bird") && caller.is_none() {
                return failure(
                    &targets,
                    &project,
                    &state,
                    401,
                    "user_unauthorized",
                    "The current user is not authorized to perform the requested action.",
                );
            }
            let login = BrowserLogin {
                project: project.clone(),
                snapshot,
                provider: provider.into_owned(),
                active: caller,
                claims: issued.claims,
                valid_until_ms: flow.expires_at_ms,
                access_token: issued.access,
                refresh_token: &issued.refresh,
                oidc_binding: oidc.as_ref().map(|exchange| &exchange.binding),
                expires_in: issued.expires_in,
                token_only: state.token,
            };
            let mut response = finish_login(request, env, &db, &limiter, &targets, &state, login).await?;
            limiter.headers(&mut response)?;
            return Ok(response);
        }
        let message = if provider_error.is_empty() {
            "Missing OAuth2 code. Please contact the Appwrite team for additional support.".to_owned()
        } else {
            let mut message = format!("The {} OAuth2 provider returned an error: {provider_error}", name(&provider));
            let description = text(&params, "error_description");
            if !description.is_empty() {
                message.push_str(": ");
                message.push_str(description);
            }
            message
        };
        let mut response = failure(&targets, &project, &state, 424, "user_oauth2_provider_error", &message)?;
        limiter.headers(&mut response)?;
        Ok(response)
    }
}

async fn finish_login(
    request: &Request,
    env: &Env,
    db: &D1Database,
    limiter: &Reservation,
    targets: &Targets<'_>,
    state: &State,
    login: BrowserLogin<'_>,
) -> Result<Response> {
    let project = login.project.clone();
    let mut issued = login.issue(request, env, db, limiter).await?;
    let status = issued.status_code();
    if status != 201 {
        let body: Value = issued.json().await?;
        return failure(
            targets,
            &project,
            state,
            status,
            body["type"].as_str().unwrap_or("general_server_error"),
            body["message"].as_str().unwrap_or("An internal server error occurred."),
        );
    }
    const SUCCESS: &str = "/auth/oauth2/success";
    let mut url = Url::parse(&state.success)?;
    let console = Url::parse(&targets.console(SUCCESS)?)?;
    let mut params = Query::parse(&url);
    let mut native = false;
    if state.token {
        let token: serde_json::Map<String, Value> = issued.json().await?;
        for field in ["secret", "userId"] {
            let value = text(&token, field);
            if value.is_empty() {
                return Err(worker::Error::RustError("OAuth2 login token response is incomplete".to_owned()));
            }
            params.set(field, value.to_owned());
        }
    } else if url.host_str() == console.host_str() && url.path() == SUCCESS {
        let key = session::cookie_name(&project);
        let fallback: Value = serde_json::from_str(&issued.headers().get("X-Fallback-Cookies")?.unwrap_or_default())?;
        let credential = fallback[&key].as_str().ok_or_else(|| {
            worker::Error::RustError("OAuth2 session did not provide a browser credential".to_owned())
        })?;
        params.set("project", project.clone());
        params.set("key", key);
        params.set("secret", credential.to_owned());
        url = Url::parse(&format!("appwrite-callback-{project}://"))?;
        native = true;
    }
    if !state.state.is_empty() {
        params.set("state", state.state.clone());
    }
    let mut response = redirect(&params.unparse(url, native))?;
    for cookie in issued.headers().get_all("Set-Cookie")? {
        response.headers_mut().append("Set-Cookie", &cookie)?;
    }
    if let Some(fallback) = issued.headers().get("X-Fallback-Cookies")? {
        response.headers_mut().set("X-Fallback-Cookies", &fallback)?;
    }
    Ok(response)
}

fn text<'a>(params: &'a serde_json::Map<String, serde_json::Value>, key: &str) -> &'a str {
    params.get(key).and_then(serde_json::Value::as_str).unwrap_or_default()
}

fn name(provider: &str) -> &str {
    if let Some(profile) = pkce::Provider::get(provider) {
        return profile.name;
    }
    match provider {
        "amazon" => "Amazon",
        "apple" => "Apple",
        "auth0" => "Auth0",
        "authentik" => "Authentik",
        "fusionauth" => "FusionAuth",
        "keycloak" => "Keycloak",
        "okta" => "Okta",
        "oidc" => "OpenID Connect",
        "instagram" => "Instagram",
        "kakao" => "Kakao",
        "paypal" => "PayPal",
        "paypalSandbox" => "PayPal Sandbox",
        "salesforce" => "Salesforce",
        "stripe" => "Stripe",
        "tradeshift" => "Tradeshift",
        "tradeshiftBox" => "Tradeshift Sandbox",
        "vipps" => "Vipps MobilePay",
        "vippsSandbox" => "Vipps MobilePay Sandbox",
        "tiktok" => "TikTok",
        "workos" => "WorkOS",
        "yammer" => "Yammer",
        "zoho" => "Zoho",
        "autodesk" => "Autodesk",
        "bitly" => "Bitly",
        "dailymotion" => "Dailymotion",
        "disqus" => "Disqus",
        "netlify" => "Netlify",
        "podio" => "Podio",
        "webflow" => "Webflow",
        "yahoo" => "Yahoo",
        "yandex" => "Yandex",
        "facebook" => "Facebook",
        "huggingface" => "Hugging Face",
        "naver" => "Naver",
        "strava" => "Strava",
        "wordpress" => "WordPress",
        "zoom" => "Zoom",
        "atlassian" => "Atlassian",
        "dropbox" => "Dropbox",
        "figma" => "Figma",
        "notion" => "Notion",
        "patreon" => "Patreon",
        "bitbucket" => "Bitbucket",
        "box" => "Box",
        "discord" => "Discord",
        "github" => "GitHub",
        "gitlab" => "GitLab",
        "google" => "Google",
        "linkedin" => "LinkedIn",
        "microsoft" => "Microsoft",
        "reddit" => "Reddit",
        "slack" => "Slack",
        "spotify" => "Spotify",
        "twitch" => "Twitch",
        "mock" => "Mock",
        "mock-link-only" => "MockLinkOnly",
        "mock-no-email" => "MockNoEmail",
        "mock-unverified" => "MockUnverified",
        _ => provider,
    }
}

fn failure(
    targets: &Targets<'_>,
    project: &str,
    state: &State,
    code: u16,
    kind: &str,
    message: &str,
) -> Result<Response> {
    const FAILURE: &str = "/auth/oauth2/failure";
    let mut url = Url::parse(&state.failure)?;
    let console = Url::parse(&targets.console(FAILURE)?)?;
    let native = url.host_str() == console.host_str() && url.path() == FAILURE;
    let mut params = Query::parse(&url);
    if !state.state.is_empty() {
        params.set("state", state.state.clone());
    }
    params.set("error", json!({"message":message,"type":kind,"code":code}).to_string());
    if native {
        params.set("project", project.to_owned());
        url = Url::parse(&format!("appwrite-callback-{project}://"))?;
    }
    redirect(&params.unparse(url, native))
}

/// The redirect query as the reference `URL::parseQuery` holds it: a repeated
/// key keeps its first position and its last value, and a later assignment
/// replaces a key in place or appends it.
struct Query(Vec<(String, String)>);

impl Query {
    fn parse(url: &Url) -> Self {
        let mut query = Self(Vec::new());
        for (key, value) in url.query_pairs() {
            query.set(&key, value.into_owned());
        }
        query
    }

    fn set(&mut self, key: &str, value: String) {
        match self.0.iter_mut().find(|(name, _)| name == key) {
            Some(entry) => entry.1 = value,
            None => self.0.push((key.to_owned(), value)),
        }
    }

    /// `URL::unparse` writes the fragment of every URL that went through
    /// `URL::parse`, which defaults it to `''`, so the redirect ends in `#`
    /// when the application URL had none. The native callback is built from a
    /// scheme alone and carries no fragment.
    fn unparse(self, mut url: Url, native: bool) -> String {
        url.set_query(None);
        if !self.0.is_empty() {
            url.query_pairs_mut().extend_pairs(self.0);
        }
        if !native && url.fragment().is_none() {
            url.set_fragment(Some(""));
        }
        url.into()
    }
}
