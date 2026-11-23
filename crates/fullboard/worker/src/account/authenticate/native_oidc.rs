mod store;
mod token;

use serde::Deserialize;
use serde_json::Value;
use worker::{Date, Env, Method, Request, Response, Result, d1::D1Database};

use crate::{
    access::{self, Access, Denial, Scope},
    account::oauth2::oidc,
    http,
    project::OAuthSnapshot,
    session::SessionUser,
};

use super::{
    super::{
        abuse::{Kind, Reservation},
        lifecycle,
    },
    Grant, devices, input, invalid_parameter, policy,
};

pub(in crate::account) fn matches(method: &Method, path: &str) -> bool {
    *method == Method::Post && path == "/v1/account/sessions/id-token"
}

pub(in crate::account) async fn apple_code_claims(
    request: &Request,
    env: &Env,
    db: &D1Database,
    encoded: &str,
    client_id: &str,
) -> Result<Option<Value>> {
    Ok(token::verify_apple_code(request, env, db, encoded, client_id).await?.map(|token| token.claims))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    provider: String,
    id_token: String,
    #[serde(default)]
    nonce: String,
    #[serde(default)]
    access_token: String,
    #[serde(default)]
    access_token_expiry: u32,
    #[serde(default)]
    name: String,
}

impl Input {
    fn invalid_field(&self) -> Option<(&'static str, usize)> {
        [
            ("idToken", &self.id_token, 8192),
            ("nonce", &self.nonce, 256),
            ("accessToken", &self.access_token, 4096),
            ("name", &self.name, 128),
        ]
        .into_iter()
        .find(|(_, value, length)| value.chars().count() > *length)
        .map(|(field, _, length)| (field, length))
    }
}

pub(in crate::account) async fn respond(request: &mut Request, env: &Env) -> Result<Response> {
    if let Some(response) = lifecycle::reject_targeted_mutation(request).await? {
        return Ok(response);
    }
    let (project, active, key) = match access::require(request, env, Scope::SessionsWrite).await? {
        Access::Granted { project, session, key_digest } => (project, session, key_digest),
        Access::Denied(denial) => return denial.response(),
    };
    let input: Input = match input(request).await? {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    let Some(provider) = token::profile(request, env, &input.provider)? else {
        let choices = token::provider_choices(request, env)?;
        return invalid_parameter("provider", &format!("Value must be one of ({choices})"));
    };
    if let Some((field, max)) = input.invalid_field() {
        return invalid_parameter(field, &format!("Value must be a valid string and no longer than {max} chars"));
    }
    if input.access_token_expiry > 31_536_000 {
        return invalid_parameter("accessTokenExpiry", "Value must be between 0 and 31536000");
    }

    let db = env.d1("PLATFORM")?;
    let Some(snapshot) = OAuthSnapshot::read(&db, &project).await? else {
        return Denial::ProjectNotFound.response();
    };
    let settings = snapshot.settings(env, &project)?;
    if settings.get(&format!("{}NativeEnabled", input.provider)).and_then(Value::as_bool) != Some(true) {
        return http::error(
            412,
            "project_provider_disabled",
            "Native sign-in is disabled for this provider. Enable it from your Appwrite console to continue.",
        );
    }
    let audiences = settings
        .get(&format!("{}Appid", input.provider))
        .into_iter()
        .chain(settings.get(&format!("{}ClientIds", input.provider)).and_then(Value::as_array).into_iter().flatten())
        .filter_map(Value::as_str)
        .filter(|value| !value.is_empty() && *value != "0")
        .collect::<Vec<_>>();
    if audiences.is_empty() {
        return http::error(
            412,
            "project_provider_disabled",
            "Configure a client ID or native client IDs for this provider to accept ID tokens.",
        );
    }
    let ip = policy::client_ip(request)?;
    let now = Date::now().as_millis() as i64;
    let reservation = match Reservation::acquire(env, &db, &project, &ip, Kind::NativeOidc, key.is_some(), now).await? {
        Ok(reservation) => reservation,
        Err(response) => return Ok(response),
    };
    let verified = match token::verify(request, env, &db, provider, &input.id_token, &audiences, &input.nonce).await? {
        Ok(claims) => claims,
        Err(reason) => {
            let mut response = reason.response()?;
            reservation.headers(&mut response)?;
            return Ok(response);
        }
    };
    let policy: policy::Policy = serde_json::from_str(&snapshot.auth_policy)?;
    let device = devices::resolve(request, &db, &project).await?;
    let grant = Grant {
        limit: policy.limit.unwrap_or_default(),
        project,
        key,
        policy,
        policy_document: snapshot.auth_policy.clone(),
        now: Date::now().as_millis() as i64,
        ip,
        device,
    };
    let mut response = store::SignIn {
        snapshot,
        input,
        verified,
        active,
        grant,
        browser_refresh: None,
        oidc_binding: None,
        token_only: false,
    }
    .issue(request, env, &db, &reservation)
    .await?;
    reservation.headers(&mut response)?;
    Ok(response)
}

pub(in crate::account) struct BrowserLogin<'a> {
    pub project: String,
    pub snapshot: OAuthSnapshot,
    pub provider: String,
    pub active: Option<SessionUser>,
    pub claims: Value,
    pub valid_until_ms: f64,
    pub access_token: String,
    pub refresh_token: &'a str,
    pub oidc_binding: Option<&'a oidc::Binding>,
    pub expires_in: u32,
    pub token_only: bool,
}

impl BrowserLogin<'_> {
    pub async fn issue(
        self,
        request: &Request,
        env: &Env,
        db: &D1Database,
        reservation: &Reservation,
    ) -> Result<Response> {
        let policy: policy::Policy = serde_json::from_str(&self.snapshot.auth_policy)?;
        let grant = Grant {
            device: if self.token_only { None } else { devices::resolve(request, db, &self.project).await? },
            policy_document: self.snapshot.auth_policy.clone(),
            project: self.project,
            key: None,
            limit: policy.limit.unwrap_or_default(),
            policy,
            now: Date::now().as_millis() as i64,
            ip: policy::client_ip(request)?,
        };
        let input = Input {
            provider: self.provider,
            id_token: String::new(),
            nonce: String::new(),
            name: String::new(),
            access_token: self.access_token,
            access_token_expiry: self.expires_in,
        };
        store::SignIn {
            snapshot: self.snapshot,
            verified: token::Verified { claims: self.claims, valid_until_ms: self.valid_until_ms },
            active: self.active,
            input,
            grant,
            browser_refresh: Some(self.refresh_token),
            oidc_binding: self.oidc_binding,
            token_only: self.token_only,
        }
        .issue(request, env, db, reservation)
        .await
    }
}
