mod store;
mod token;

use serde::Deserialize;
use serde_json::{Map, Value};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{
    access::{self, Access, Denial, Scope},
    auth_secrets, http,
    project::OAUTH2_SETTINGS_PURPOSE,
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

#[derive(Deserialize)]
struct Project {
    auth_policy: String,
    sequence: String,
    sealed_settings: Option<String>,
}

impl Project {
    async fn read(db: &D1Database, project: &str) -> Result<Option<Self>> {
        db.prepare(
            r#"SELECT p.auth_policy,
                   coalesce(CAST(json_extract(p.project_metadata,'$.sourceSequence') AS TEXT),'') AS sequence,
                   o.sealed_settings FROM platform_projects p
             LEFT JOIN platform_project_oauth2 o ON o.project_id=p.id
              AND o.project_sequence=coalesce(CAST(json_extract(p.project_metadata,'$.sourceSequence') AS TEXT),'')
             WHERE p.id=?1"#,
        )
        .bind_refs([&D1Type::Text(project)])?
        .first(None)
        .await
    }

    fn settings(&self, env: &Env, project: &str) -> Result<Map<String, Value>> {
        let Some(sealed) = &self.sealed_settings else { return Ok(Map::new()) };
        let decoded = auth_secrets::open(env, project, "", OAUTH2_SETTINGS_PURPOSE, &self.sequence, sealed)?;
        Ok(serde_json::from_str(&decoded)?)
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
    let Some(snapshot) = Project::read(&db, &project).await? else {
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
    let mut response =
        store::SignIn { snapshot, input, verified, active, grant }.issue(request, env, &db, &reservation).await?;
    reservation.headers(&mut response)?;
    Ok(response)
}
