mod authorization;

use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2_11::Sha256;
use worker::{
    Date, Env, Method, Request, Response, Result, Url,
    d1::{D1Database, D1Type},
};

use crate::{
    access::{self, Access, Denial, Scope},
    auth_secrets, http, identifiers, origin,
    project::{self, OAuthSnapshot},
    session,
};

use super::{CALLBACK, SESSION, oauth_provider_ids, oidc, pkce, redirect, request_origin, transport::Transport};
use crate::account::{
    abuse::{Kind, Reservation},
    invalid_parameter, policy, tokens,
};

const TOKEN: &str = "/v1/account/tokens/oauth2/";
const TTL_MS: u64 = 3_600_000;

pub(in crate::account) struct Start<'a> {
    provider: &'a str,
    token: bool,
}

#[derive(Serialize, Deserialize)]
pub(super) struct State {
    pub(super) success: String,
    pub(super) failure: String,
    pub(super) token: bool,
    pub(super) nonce: String,
    binding: String,
    pub(super) state: String,
}

impl<'a> Start<'a> {
    pub(in crate::account) fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        if *method != Method::Get {
            return None;
        }
        let (provider, token) = if let Some(tail) = path.strip_prefix(TOKEN) {
            (tail, true)
        } else {
            (path.strip_prefix(SESSION)?.strip_prefix('/')?, false)
        };
        (!provider.is_empty() && !provider.contains('/')).then_some(Self { provider, token })
    }

    pub(in crate::account) async fn respond(self, request: &Request, env: &Env) -> Result<Response> {
        let provider = percent_encoding::percent_decode_str(self.provider).decode_utf8().unwrap_or_default();
        if !oauth_provider_ids().iter().any(|id| id == provider.as_ref()) {
            return invalid_parameter(
                "provider",
                &format!("Value must be one of ({})", oauth_provider_ids().join(", ")),
            );
        }
        let (project, user, trusted) = match access::require(request, env, Scope::SessionsWrite).await? {
            Access::Granted { project, session, key_digest } => (project, session, key_digest.is_some()),
            Access::Denied(denial) => return denial.response(),
        };
        let request_url = request.url()?;
        let mut params = super::query_params(&request_url);
        let opaque = take_param(&mut params, "state");
        if opaque.len() > 256 || !opaque.bytes().all(|byte| (0x20..=0x7e).contains(&byte)) {
            return invalid_parameter("state", "Value must be a valid string and no longer than 256 chars");
        }
        let scopes = match scopes(&request_url) {
            Some(scopes) => scopes,
            None => return invalid_parameter("scopes", "Value must be an array of at most 100 strings"),
        };
        let db = env.d1("PLATFORM")?;
        let mut callback = request_origin(request, env)?;
        callback.set_path(&format!("{CALLBACK}{provider}/{project}"));
        let secure = callback.scheme() == "https";
        let mut targets = Targets::read(env, &db, &project, &request_url).await?;
        let success = take_param(&mut params, "success");
        let failure = take_param(&mut params, "failure");
        if !success.is_empty() && !targets.allows(&success).await? {
            return invalid_uri("success", &success);
        }
        if !failure.is_empty() && !targets.allows(&failure).await? {
            return invalid_uri("failure", &failure);
        }
        let now = Date::now().as_millis();
        let ip = policy::client_ip(request)?;
        let limiter = match Reservation::acquire(
            env,
            &db,
            &project,
            &ip,
            Kind::AccountDevice(if self.token { "oauth2-token" } else { "oauth2-session" }, 50),
            trusted,
            now as i64,
        )
        .await?
        {
            Ok(limiter) => limiter,
            Err(response) => return Ok(response),
        };
        let Some(snapshot) = OAuthSnapshot::read(&db, &project).await? else {
            return Denial::ProjectNotFound.response();
        };
        let settings = snapshot.settings(env, &project)?;
        if settings.get(&format!("{provider}Enabled")).and_then(Value::as_bool) != Some(true) {
            return http::error(
                412,
                "project_provider_disabled",
                "This provider is disabled. Please enable the provider from your Appwrite console to continue.",
            );
        }
        let app_id = settings.get(&format!("{provider}Appid")).and_then(Value::as_str).unwrap_or_default();
        let secret = settings.get(&format!("{provider}Secret")).and_then(Value::as_str).unwrap_or("{}");
        if app_id.is_empty() || app_id == "0" || secret.is_empty() || secret == "0" {
            return http::error(
                412,
                "project_provider_disabled",
                "This provider is disabled. Please configure the provider app ID and app secret key from your Appwrite console to continue.",
            );
        }
        let Some(profile) = authorization::Profile::get(env, &request_url, &provider) else {
            return http::error(400, "project_provider_unsupported", "The chosen OAuth provider is unsupported.");
        };
        let actor = user.as_ref().map(|user| user.user_id.as_str());
        let nonce = identifiers::mutation_token()?;
        let pkce = pkce::Provider::get(&provider)
            .map(|_| pkce::Proof::new(env, &project, actor.unwrap_or_default(), &provider, &nonce))
            .transpose()?;
        let (oidc_authorization, sealed_oidc_endpoints) = if provider == "oidc" {
            let transport = Transport::for_request(request, env)?;
            let Some(discovered) = oidc::Discovery::resolve(&transport, app_id, secret).await else {
                return http::error(400, "user_oauth2_bad_request", "Invalid OpenID Connect provider endpoints.");
            };
            let sealed = discovered.exchange.seal(env, &project, actor.unwrap_or_default(), &nonce)?;
            (Some(discovered.authorization), Some(sealed))
        } else {
            (None, None)
        };
        let state = State {
            success: if success.is_empty() { targets.console("/auth/oauth2/success")? } else { success },
            failure: if failure.is_empty() { targets.console("/auth/oauth2/failure")? } else { failure },
            token: self.token,
            binding: binding(env, &nonce, actor.unwrap_or_default())?,
            nonce,
            state: opaque,
        };
        let wire = serde_json::to_string(&state)?;
        if wire.chars().count() > 2560 {
            return invalid_parameter("state", "Login state params exceed 2560 chars");
        }
        let scopes = profile.scopes(&scopes);
        let Some(location) = profile.url(
            app_id,
            secret,
            &callback,
            &scopes,
            &wire,
            pkce.as_ref().map(|proof| proof.challenge.as_str()),
            oidc_authorization,
        )?
        else {
            let message = if provider == "microsoft" {
                "Microsoft tenant is required."
            } else {
                "Invalid OAuth2 provider endpoint."
            };
            return http::error(400, "user_oauth2_bad_request", message);
        };
        if location.query_pairs().any(|(key, value)| key == "state" && value.chars().count() > 2560) {
            return invalid_parameter("state", "Login state params exceed 2560 chars");
        }
        let mut response = redirect(location.as_str())?;
        write_nonce_cookie(&mut response, request, &project, &state.nonce, secure, now + TTL_MS)?;
        limiter.headers(&mut response)?;
        let rows = db
            .prepare(
                "INSERT INTO platform_oauth2_flows(project_id,provider,nonce,state_digest,user_id,provider_revision,expires_at_ms,
                                                   callback_uri,scopes,sealed_verifier,sealed_oidc_endpoints)
                 SELECT id,?2,?3,?4,?5,?6,?7,?10,?11,?12,?13 FROM platform_projects
                 WHERE id=?1 AND coalesce(CAST(json_extract(project_metadata,'$.sourceSequence') AS TEXT),'')=?8
                   AND (SELECT sealed_settings FROM platform_project_oauth2
                        WHERE project_id=?1 AND project_sequence=?8) IS ?9
                 RETURNING nonce",
            )
            .bind_refs([
                &D1Type::Text(&project),
                &D1Type::Text(&provider),
                &D1Type::Text(&state.nonce),
                &D1Type::Text(&session::digest(&wire)),
                &actor.map_or(D1Type::Null, D1Type::Text),
                &D1Type::Text(&session::digest(snapshot.sealed_settings.as_deref().unwrap_or_default())),
                &D1Type::Real((now + TTL_MS) as f64),
                &D1Type::Text(&snapshot.sequence),
                &snapshot.sealed_settings.as_deref().map_or(D1Type::Null, D1Type::Text),
                &D1Type::Text(callback.as_str()),
                &D1Type::Text(&serde_json::to_string(&scopes)?),
                &pkce.as_ref().map_or(D1Type::Null,|proof| D1Type::Text(&proof.sealed)),
                &sealed_oidc_endpoints.as_deref().map_or(D1Type::Null,D1Type::Text),
            ])?
            .first::<String>(Some("nonce"))
            .await?;
        if rows.is_none() {
            return http::error(409, "general_conflict", "The OAuth2 provider settings changed. Retry the request.");
        }
        Ok(response)
    }
}

fn take_param(params: &mut serde_json::Map<String, Value>, key: &str) -> String {
    params.shift_remove(key).and_then(|value| value.as_str().map(str::to_owned)).unwrap_or_default()
}

fn scopes(url: &Url) -> Option<Vec<String>> {
    let mut values: Vec<(u32, String)> = Vec::new();
    let mut next = 0_u32;
    for (key, value) in url.query_pairs() {
        if key == "scopes" {
            return None;
        }
        let Some(index) = key.strip_prefix("scopes[").and_then(|index| index.strip_suffix(']')) else { continue };
        if value.chars().count() > 4096 {
            return None;
        }
        let index: u32 = if index.is_empty() { next } else { index.parse().ok()? };
        next = next.max(index.checked_add(1)?);
        if let Some((_, old)) = values.iter_mut().find(|(old, _)| *old == index) {
            *old = value.into_owned();
        } else {
            values.push((index, value.into_owned()));
            if values.len() > 100 {
                return None;
            }
        }
    }
    Some(values.into_iter().map(|(_, value)| value).collect())
}

fn binding(env: &Env, nonce: &str, user: &str) -> Result<String> {
    let key = auth_secrets::instance_key(env, tokens::key_version(env, "_APP_OPENSSL_KEY_CURRENT"))?;
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("HMAC accepts any key size");
    mac.update(nonce.as_bytes());
    mac.update(b":");
    mac.update(user.as_bytes());
    let mut proof = String::with_capacity(64);
    for byte in mac.finalize().into_bytes() {
        use std::fmt::Write;
        write!(proof, "{byte:02x}").expect("writing to a string cannot fail");
    }
    Ok(proof)
}

fn write_nonce_cookie(
    response: &mut Response,
    request: &Request,
    project: &str,
    nonce: &str,
    secure: bool,
    expiry: u64,
) -> Result<()> {
    let name = format!("a_oauth2_{project}");
    let previous = nonces(request, project)?;
    let held: Vec<&str> = std::iter::once(nonce)
        .chain(
            previous.split(',').filter(|value| value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit())),
        )
        .take(5)
        .collect();
    let value = held.join("%2C");
    let expiry = worker::js_sys::Date::new(&worker::wasm_bindgen::JsValue::from_f64(expiry as f64)).to_utc_string();
    let secure = if secure { "; Secure" } else { "" };
    response
        .headers_mut()
        .append("Set-Cookie", &format!("{name}={value}; Expires={expiry}; Path=/; HttpOnly; SameSite=Lax{secure}"))
}

pub(super) fn nonces(request: &Request, project: &str) -> Result<String> {
    let name = format!("a_oauth2_{project}");
    let cookie = request.headers().get("cookie")?.unwrap_or_default();
    let value = cookie
        .split(';')
        .find_map(|pair| {
            let (key, value) = pair.trim().split_once('=')?;
            (key == name).then_some(value)
        })
        .unwrap_or_default();
    Ok(percent_encoding::percent_decode_str(value).decode_utf8_lossy().into_owned())
}

pub(super) struct Targets<'a> {
    env: &'a Env,
    db: &'a D1Database,
    project: &'a str,
    hosts: Vec<String>,
    request_port: Option<u16>,
}

impl<'a> Targets<'a> {
    pub(super) async fn read(env: &'a Env, db: &'a D1Database, project: &'a str, request_url: &Url) -> Result<Self> {
        let configured: Option<String> = db
            .prepare("SELECT platform_hosts FROM platform_projects WHERE id=?1")
            .bind_refs([&D1Type::Text(project)])?
            .first(Some("platform_hosts"))
            .await?;
        let mut hosts = origin::deployment_hosts(env, request_url);
        if let Some(configured) = configured {
            hosts.extend(super::super::email_tokens::allowed_hosts(env, project, &configured)?);
        }
        Ok(Self { env, db, project, hosts, request_port: request_url.port() })
    }

    pub(super) async fn allows(&mut self, raw: &str) -> Result<bool> {
        let Ok(url) = Url::parse(raw) else { return Ok(false) };
        if raw.len() > 2048 || !url.username().is_empty() || url.password().is_some() {
            return Ok(false);
        }
        if !matches!(url.scheme(), "http" | "https") {
            if !raw.split_once(':').is_some_and(|(_, tail)| tail.starts_with("//"))
                || matches!(url.scheme(), "javascript" | "data" | "file" | "vbscript")
            {
                return Ok(false);
            }
            return project::allows_origin_scheme(self.db, self.project, url.scheme()).await;
        }
        if let Some(host) = url.host_str()
            && !self.hosts.iter().any(|name| name == host)
            && project::proxy::allows_origin(self.env, self.db, host, self.project, false).await?
        {
            self.hosts.push(host.to_owned());
        }
        Ok(http::registered_redirect(raw, &self.hosts).is_some())
    }

    pub(super) fn console(&self, suffix: &str) -> Result<String> {
        let explicit = origin::variable(self.env, "_APP_CONSOLE_URL");
        let base = explicit.clone().unwrap_or_else(|| origin::default_console_url(self.env));
        let mut url = Url::parse(&format!("{}{suffix}", base.trim_end_matches('/')))?;
        if explicit.is_none() && self.request_port.is_some() {
            url.set_port(self.request_port)
                .map_err(|()| worker::Error::RustError("invalid console port".to_owned()))?;
        }
        Ok(url.into())
    }
}

fn invalid_uri(name: &str, raw: &str) -> Result<Response> {
    let url = origin::Origin::parse(raw);
    let message = url.denial().replace("Invalid Origin.", "Invalid URI.");
    invalid_parameter(name, &message)
}

pub(crate) async fn prune(env: &Env) -> Result<()> {
    env.d1("PLATFORM")?
        .prepare("DELETE FROM platform_oauth2_flows WHERE expires_at_ms<=CAST(unixepoch('subsec')*1000 AS INTEGER)")
        .run()
        .await?;
    Ok(())
}
