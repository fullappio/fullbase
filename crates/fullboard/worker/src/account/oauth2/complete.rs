use serde::Deserialize;
use serde_json::json;
use worker::{Date, Env, Method, Request, Response, Result, Url, d1::D1Type};

use crate::{
    access::{self, Access, Denial, Scope},
    account::{
        abuse::{Kind, Reservation},
        invalid_parameter, policy,
    },
    http,
    project::OAuthSnapshot,
    session,
};

use super::{
    SESSION, oauth_provider_ids, query_params, redirect,
    start::{State, Targets, nonces},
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
        let wire = text(&params, "state");
        let Ok(state) = serde_json::from_str::<State>(wire) else {
            return http::error(401, "user_oauth2_state_invalid", INVALID_STATE);
        };
        if state.nonce.len() != 32 || !state.nonce.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return http::error(401, "user_oauth2_state_invalid", INVALID_STATE);
        }
        let condition =
            format!("project_id=?1 AND provider=?2 AND nonce=?3 AND state_digest=?4 AND expires_at_ms>{CLOCK_MS}");
        let digest = session::digest(wire);
        let values = [&project, provider.as_ref(), &state.nonce, &digest].map(D1Type::Text);
        let Some(flow) = db
            .prepare(format!("SELECT user_id,provider_revision FROM platform_oauth2_flows WHERE {condition}"))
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
        let provider_error = text(&params, "error");
        let provider_code = text(&params, "code");
        if provider_error.is_empty() && !provider_code.is_empty() {
            return http::error(
                501,
                "general_not_implemented",
                "OAuth2 authorization code exchange is not implemented.",
            );
        }
        let removed = db
            .prepare(format!("DELETE FROM platform_oauth2_flows WHERE {condition} RETURNING nonce"))
            .bind_refs(values.iter())?
            .first::<String>(Some("nonce"))
            .await?;
        if removed.is_none() {
            return http::error(401, "user_oauth2_state_invalid", INVALID_STATE);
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

fn text<'a>(params: &'a serde_json::Map<String, serde_json::Value>, key: &str) -> &'a str {
    params.get(key).and_then(serde_json::Value::as_str).unwrap_or_default()
}

fn name(provider: &str) -> &str {
    match provider {
        "apple" => "Apple",
        "discord" => "Discord",
        "github" => "GitHub",
        "google" => "Google",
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
    let mut params: std::collections::BTreeMap<String, String> = url.query_pairs().into_owned().collect();
    if !state.state.is_empty() {
        params.insert("state".to_owned(), state.state.clone());
    }
    params.insert("error".to_owned(), json!({"message":message,"type":kind,"code":code}).to_string());
    if native {
        params.insert("project".to_owned(), project.to_owned());
        url = Url::parse(&format!("appwrite-callback-{project}://"))?;
    }
    url.set_query(None);
    url.query_pairs_mut().extend_pairs(params);
    redirect(url.as_str())
}
