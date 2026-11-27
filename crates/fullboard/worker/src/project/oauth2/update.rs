mod verify;

use serde_json::{Map, Value, json};
use worker::{
    Date, Env, Request, Response, Result, Url,
    d1::{D1Database, D1Type},
};

use crate::{
    access::{self, Denial, Scope},
    account::{input_named_fields, invalid_parameter},
    auth_secrets,
    databases::valid_id,
    http,
};

use super::{
    super::{COLUMNS, Project, console_proof},
    CATALOG, Format, GRANTED, Grant, PURPOSE, Provider, StoredSettings, legacy_write_grant, private_json, provider,
    settings,
};

pub(in crate::project) async fn respond(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant<'_>,
    provider_id: &str,
    format: Format,
) -> Result<Response> {
    let provider = provider(provider_id).expect("routed OAuth2 provider");
    let Some(mut row) = settings(db, grant).await? else {
        return grant.denied(db).await;
    };
    let fields = provider.fields();
    let input = match input_named_fields(request, &fields, 32_768).await? {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    let patch = match Patch::new(provider, &input) {
        Ok(patch) => patch,
        Err(message) => return http::error(400, "general_argument_invalid", &message),
    };

    for attempt in 0..4 {
        if attempt > 0 {
            let Some(latest) = settings(db, grant).await? else {
                return grant.denied(db).await;
            };
            row = latest;
        }
        let mut config = row.open(env, grant.project)?;
        if let Err(message) = patch.apply(provider, &mut config).await {
            return http::error(400, "general_argument_invalid", &message);
        }
        let result = provider.view(&config);
        match persist(env, db, grant, &row, &provider.id, &config, Some(&result)).await? {
            Write::Updated(_) => return private_json(&provider.format(result, format)),
            Write::TooLarge => return too_large(),
            Write::Retry => (),
        }
    }
    http::error(409, "general_conflict", "The project settings changed concurrently. Retry the request.")
}

pub(in crate::project) async fn legacy(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant<'_>,
    format: Format,
) -> Result<Response> {
    let input = match input_named_fields(request, &["provider", "appId", "secret", "enabled"], 16_384).await? {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    let Some(provider) =
        input.get("provider").and_then(Value::as_str).filter(|id| CATALOG.known_ids.iter().any(|known| known == *id))
    else {
        return invalid_parameter("provider", &format!("Value must be one of ({})", CATALOG.known_ids.join(", ")));
    };
    let changes =
        (|| Ok::<_, String>((text(&input, "appId", 256)?, text(&input, "secret", 512)?, boolean(&input, "enabled")?)))(
        );
    let (app_id, secret, enabled) = match changes {
        Ok(changes) => changes,
        Err(message) => return http::error(400, "general_argument_invalid", &message),
    };
    let changes = [("Appid", json!(app_id)), ("Secret", json!(secret)), ("Enabled", json!(enabled))];
    for _ in 0..4 {
        let Some(row) = settings(db, grant).await? else {
            // A console member outside the project's organization is refused
            // before the project is looked up (app/controllers/shared/api.php:317).
            return grant.denied(db).await;
        };
        if row.legacy_write_allowed == 0 {
            return Denial::Unauthorized.response();
        }
        let mut config = row.open(env, grant.project)?;
        for (suffix, value) in &changes {
            if !value.is_null() {
                config.insert(format!("{provider}{suffix}"), value.clone());
            }
        }
        match persist(env, db, grant, &row, provider, &config, None).await? {
            Write::Updated(project) => {
                let auth = serde_json::from_str(&project.auth_policy)?;
                return project.response(env, db, grant, &auth, format).await;
            }
            Write::TooLarge => return too_large(),
            Write::Retry => (),
        }
    }
    http::error(409, "general_conflict", "The project settings changed concurrently. Retry the request.")
}

pub(crate) async fn configure_mock_native(request: &mut Request, env: &Env) -> Result<Response> {
    if access::request_project(request)? != "console" {
        return http::error(401, "general_access_forbidden", "Access to this API is forbidden.");
    }
    let db = env.d1("PLATFORM")?;
    let (proof, actor) = match console_proof(request, &db).await? {
        Ok(proof) => proof,
        Err(denial) => return denial.response(),
    };
    let input = match input_named_fields(request, &["projectId", "provider", "enabled", "appId", "clientIds[]"], 16_384)
        .await?
    {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    let Some(project) = input.get("projectId").and_then(Value::as_str).filter(|id| valid_id(id)) else {
        return invalid_parameter("projectId", "Value is not a valid identifier");
    };
    let provider = match input.get("provider") {
        None => "mock",
        Some(Value::String(provider)) if CATALOG.native_mock_ids.contains(provider) => provider,
        _ => {
            return invalid_parameter(
                "provider",
                &format!("Value must be one of ({})", CATALOG.native_mock_ids.join(", ")),
            );
        }
    };
    let changes = (|| {
        Ok::<_, String>((text(&input, "appId", 256)?, boolean(&input, "enabled")?, strings(&input, "clientIds", 20)?))
    })();
    let (app_id, enabled, ids) = match changes {
        Ok(changes) => changes,
        Err(message) => return http::error(400, "general_argument_invalid", &message),
    };
    let grant = Grant {
        project,
        proof: &proof,
        actor: &actor,
        scope: Scope::ProjectsWrite,
        has_jwt: false,
        names: None,
        trusted: false,
    };
    for _ in 0..4 {
        let Some(row) = settings(&db, &grant).await? else {
            return Denial::ProjectNotFound.response();
        };
        if row.legacy_write_allowed == 0 {
            return Denial::Unauthorized.response();
        }
        let mut config = row.open(env, project)?;
        if let Some(app_id) = &app_id {
            config.insert(format!("{provider}Appid"), json!(app_id));
        }
        config.insert(format!("{provider}NativeEnabled"), json!(enabled.unwrap_or_default()));
        config.insert(format!("{provider}ClientIds"), json!(ids.as_deref().unwrap_or_default()));
        match persist(env, &db, &grant, &row, provider, &config, None).await? {
            Write::Updated(_) => return Ok(Response::empty()?.with_status(204)),
            Write::TooLarge => return too_large(),
            Write::Retry => (),
        }
    }
    http::error(409, "general_conflict", "The project settings changed concurrently. Retry the request.")
}

impl Provider {
    fn fields(&self) -> Vec<&str> {
        let mut fields = vec![self.client_id.as_str(), self.secret.as_str(), "enabled"];
        fields.extend(self.extra_fields().iter().map(|(name, _)| *name));
        if self.prompt.is_some() {
            fields.push("prompt[]");
        }
        if self.native {
            fields.extend(["nativeEnabled", "nativeClientIds[]"]);
        }
        if self.id == "oidc" {
            fields.extend(["maxAge", "tokenUrl", "userInfoUrl"]);
        }
        fields
    }
}

struct Patch {
    client_id: Option<String>,
    credential: Option<String>,
    enabled: Option<bool>,
    native_enabled: Option<bool>,
    native_ids: Option<Vec<String>>,
    secret_fields: Map<String, Value>,
}

impl Patch {
    fn new(provider: &Provider, data: &Map<String, Value>) -> std::result::Result<Self, String> {
        let apple = provider.id == "apple";
        let client_id = text(data, &provider.client_id, 256)?;
        let credential = text(data, &provider.secret, if apple { 4096 } else { 512 })?;
        let enabled = boolean(data, "enabled")?;
        let native_enabled = if provider.native { boolean(data, "nativeEnabled")? } else { None };
        let native_ids = if provider.native { strings(data, "nativeClientIds", 20)? } else { None };
        let mut secret_fields = Map::new();
        for (field, key) in provider.extra_fields() {
            let value = supplied(data, field);
            let alias = match *field {
                "tokenURL" => supplied(data, "tokenUrl"),
                "userInfoURL" => supplied(data, "userInfoUrl"),
                _ => None,
            };
            let Some(value) = value.or(alias) else { continue };
            let value = value.as_str().ok_or_else(|| invalid(field, "Value must be a valid string"))?;
            if matches!(*field, "wellKnownURL" | "authorizationURL" | "tokenURL" | "userInfoURL")
                || (provider.id == "gitlab" && *field == "endpoint")
            {
                if !value.is_empty()
                    && !Url::parse(value).is_ok_and(|url| {
                        matches!(url.scheme(), "http" | "https")
                            && url.host_str().is_some()
                            && url.username().is_empty()
                            && url.password().is_none()
                    })
                {
                    return Err(invalid(field, "Value must be a valid URL"));
                }
            } else if value.chars().count() > 256 {
                return Err(invalid(field, "Value must be a valid string and no longer than 256 chars"));
            } else if *field == "domain" && !value.is_empty() && utopia_domains::Domain::new(value).is_err() {
                return Err(invalid(field, "Value must be a valid domain"));
            }
            secret_fields.insert((*key).to_owned(), json!(value));
        }
        if provider.prompt.is_some()
            && let Some(prompt) = strings(data, "prompt", provider.prompt_limit)?
        {
            if prompt.iter().any(|value| !provider.prompt_values.contains(value)) {
                return Err(invalid(
                    "prompt",
                    &format!("Value must be one of ({})", provider.prompt_values.join(", ")),
                ));
            }
            if prompt.len() > 1 && prompt.iter().any(|value| value == "none") {
                return Err("When \"none\" is used as a prompt value, it must be the only element in the array.".into());
            }
            if provider.id == "google" && prompt.is_empty() {
                return Err("Prompt array cannot be empty.".into());
            }
            secret_fields.insert("prompt".to_owned(), json!(prompt));
        }
        if provider.id == "oidc"
            && let Some(max) = supplied(data, "maxAge")
        {
            let max = max
                .as_i64()
                .or_else(|| max.as_str()?.parse().ok())
                .filter(|value| *value >= 0)
                .ok_or_else(|| invalid("maxAge", "Value must be an integer between 0 and 9223372036854775807"))?;
            secret_fields.insert("maxAge".to_owned(), json!(max));
        }
        Ok(Self { client_id, credential, enabled, native_enabled, native_ids, secret_fields })
    }

    async fn apply(&self, provider: &Provider, config: &mut Map<String, Value>) -> std::result::Result<(), String> {
        let id = &provider.id;
        let mut secret: Value = serde_json::from_str(provider.raw_secret(config)).unwrap_or(Value::Null);
        if !secret.is_object() {
            let legacy = provider.raw_secret(config);
            secret = if (provider.extra_fields().is_empty() || id == "google") && !legacy.is_empty() {
                json!({"clientSecret": legacy})
            } else {
                json!({})
            };
        }
        let require_new_secret =
            matches!(id.as_str(), "auth0" | "authentik" | "fusionauth" | "gitlab" | "keycloak" | "oidc" | "okta");
        if require_new_secret
            && self.credential.is_none()
            && nonempty(&secret["clientSecret"])
            && provider.extra_fields().iter().any(|(_, key)| {
                self.secret_fields
                    .get(*key)
                    .is_some_and(|new| new.as_str() != Some(secret[*key].as_str().unwrap_or_default()))
            })
        {
            return Err(format!("Param \"{}\" is required when changing the provider endpoint.", provider.secret));
        }

        let always_wrap =
            matches!(id.as_str(), "authentik" | "fusionauth" | "google" | "keycloak" | "microsoft" | "oidc");
        let wrap = provider.prompt.is_some() || !provider.extra_fields().is_empty();
        if wrap && (always_wrap || self.credential.is_some() || !self.secret_fields.is_empty()) {
            secret.as_object_mut().expect("OAuth2 secret object").extend(self.secret_fields.clone());
            let credential = if id == "apple" { "p8" } else { "clientSecret" };
            if let Some(value) = &self.credential {
                secret[credential] = json!(value);
            } else if secret[credential].is_null() {
                secret[credential] = json!("");
            }
            if let Some(default) = &provider.prompt
                && secret["prompt"].is_null()
            {
                secret["prompt"] = if id == "google" { json!(default) } else { json!([]) };
            }
            config.insert(provider.key("Secret"), json!(secret.to_string()));
        } else if let Some(credential) = &self.credential {
            config.insert(provider.key("Secret"), json!(credential));
        }
        if let Some(id) = &self.client_id {
            config.insert(provider.key("Appid"), json!(id));
        }
        if let Some(ids) = &self.native_ids {
            config.insert(provider.key("ClientIds"), json!(ids));
        }
        if let Some(enabled) = self.native_enabled {
            config.insert(provider.key("NativeEnabled"), json!(enabled));
        }
        let id_key = provider.key("Appid");
        let enabled_key = provider.key("Enabled");
        if let Some(enabled) = self.enabled {
            config.insert(enabled_key.clone(), json!(enabled));
        }
        let app_id = config.get(&id_key).and_then(Value::as_str).unwrap_or_default();
        if self.native_enabled == Some(true)
            && php_empty(app_id)
            && !config
                .get(&provider.key("ClientIds"))
                .and_then(Value::as_array)
                .is_some_and(|list| list.iter().any(nonempty))
        {
            return Err("A client ID or at least one native client ID is required when enabling native sign-in, so tokens can be matched to your app.".into());
        }
        if self.enabled == Some(true) {
            if id == "oidc"
                && !nonempty(&secret["wellKnownEndpoint"])
                && !["authorizationEndpoint", "tokenEndpoint", "userInfoEndpoint"]
                    .iter()
                    .all(|key| nonempty(&secret[*key]))
            {
                return Err("Enabling OpenID Connect requires either wellKnownURL, or all of authorizationURL, tokenURL, and userInfoURL.".into());
            }
            if id == "okta" && !nonempty(&secret["oktaDomain"]) {
                return Err("Domain is required when enabling Okta OAuth2 provider.".into());
            }
        }
        let implicit_enable = self.enabled.is_none() && self.native_enabled.is_none() && self.native_ids.is_none();
        if self.enabled == Some(true) || implicit_enable {
            let raw_secret = provider.raw_secret(config);
            let decoded: Value = serde_json::from_str(raw_secret).unwrap_or(Value::Null);
            let credential = match decoded.get("clientSecret") {
                Some(value) => value.as_str().unwrap_or_default(),
                None => raw_secret,
            };
            let checked = if php_empty(app_id) || php_empty(credential) {
                Err("Client ID and Client Secret are required when enabling OAuth2 provider.")
            } else {
                verify::credentials(id, app_id, credential, &decoded).await
            };
            match checked {
                Ok(()) => {
                    config.insert(enabled_key, json!(true));
                }
                Err(message) if self.enabled == Some(true) => {
                    return Err(format!("Could not enable OAuth2 provider: {message}"));
                }
                Err(_) => (),
            }
        }
        Ok(())
    }
}

enum Write {
    Updated(Project),
    TooLarge,
    Retry,
}

async fn persist(
    env: &Env,
    db: &D1Database,
    grant: &Grant<'_>,
    previous: &StoredSettings,
    provider_id: &str,
    config: &Map<String, Value>,
    audit_view: Option<&Value>,
) -> Result<Write> {
    let encoded = serde_json::to_string(config)?;
    if encoded.chars().count() > 16_384 {
        return Ok(Write::TooLarge);
    }
    let stamp = crate::account::iso(Date::now().as_millis() as i64)?;
    let sealed = auth_secrets::seal(env, grant.project, "", PURPOSE, &previous.sequence, &encoded)?;
    let scopes = grant.scopes()?;
    let mut metadata: Value = serde_json::from_str(&previous.project_metadata)?;
    if !metadata["oAuthProviders"].is_object() {
        metadata["oAuthProviders"] = json!({});
    }
    metadata["oAuthProviders"][provider_id] = json!({
        "appId": config.get(&format!("{provider_id}Appid")).and_then(Value::as_str).unwrap_or_default(),
        "enabled": config.get(&format!("{provider_id}Enabled")).and_then(Value::as_bool).unwrap_or_default(),
    });
    metadata["$updatedAt"] = json!(stamp);
    let metadata = metadata.to_string();
    let write_grant = legacy_write_grant(grant);
    let update = db
        .prepare(format!(
            r#"INSERT INTO platform_project_oauth2(project_id,project_sequence,sealed_settings)
            SELECT p.id,?4,?5 FROM platform_projects p
            LEFT JOIN platform_project_oauth2 o ON o.project_id=p.id AND o.project_sequence=?4
            WHERE p.id=?1 AND {GRANTED} AND ({write_grant})
              AND p.project_metadata=?6 AND o.sealed_settings IS ?7
            ON CONFLICT(project_id) DO UPDATE SET project_sequence=excluded.project_sequence,sealed_settings=excluded.sealed_settings"#
        ))
        .bind_refs(
            [grant.project, grant.proof, &scopes, &previous.sequence, &sealed, &previous.project_metadata]
                .map(D1Type::Text).iter()
                .chain([&previous.sealed_settings.as_deref().map_or(D1Type::Null, D1Type::Text)]),
        )?;
    let projection = db
        .prepare(format!(
            "UPDATE platform_projects SET project_metadata=?2 WHERE id=?1 AND changes()=1 RETURNING {COLUMNS}"
        ))
        .bind_refs([grant.project, &metadata].map(D1Type::Text).iter())?;
    let mut statements = vec![update, projection];
    if let Some(view) = audit_view {
        let event = format!("oauth2.{provider_id}.update");
        let audit = format!("project.{event}");
        let resource = format!("project.oauth2/{provider_id}");
        let payload = view.to_string();
        statements.push(
            db.prepare(
                "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
                 SELECT ?1,?2,?3,?4,?5,?6,?7 WHERE changes()=1",
            )
            .bind_refs(
                [grant.project, grant.actor, &event, &audit, &resource, &payload, &stamp].map(D1Type::Text).iter(),
            )?,
        );
    }
    let result = db.batch(statements).await?;
    let updated = result
        .get(1)
        .ok_or_else(|| worker::Error::RustError("missing OAuth2 mutation result".into()))?
        .results::<Project>()?
        .into_iter()
        .next();
    Ok(updated.map_or(Write::Retry, Write::Updated))
}

fn too_large() -> Result<Response> {
    http::error(
        400,
        "general_argument_invalid",
        "Value for `oAuthProviders` is too long. It must be at most 16384 characters.",
    )
}

fn invalid(field: &str, reason: &str) -> String {
    format!("Invalid `{field}` param: {reason}")
}

fn supplied<'a>(data: &'a Map<String, Value>, name: &str) -> Option<&'a Value> {
    data.get(name).filter(|value| !value.is_null())
}

fn text(data: &Map<String, Value>, name: &str, limit: usize) -> std::result::Result<Option<String>, String> {
    supplied(data, name)
        .map(|value| {
            value
                .as_str()
                .filter(|value| value.chars().count() <= limit)
                .map(str::to_owned)
                .ok_or_else(|| invalid(name, &format!("Value must be a valid string and no longer than {limit} chars")))
        })
        .transpose()
}

fn boolean(data: &Map<String, Value>, name: &str) -> std::result::Result<Option<bool>, String> {
    supplied(data, name)
        .map(|value| match value {
            Value::Bool(value) => Ok(*value),
            Value::String(value) if value == "true" || value == "1" => Ok(true),
            Value::String(value) if value == "false" || value == "0" => Ok(false),
            _ => Err(invalid(name, "Value must be a valid boolean")),
        })
        .transpose()
}

fn strings(data: &Map<String, Value>, name: &str, limit: usize) -> std::result::Result<Option<Vec<String>>, String> {
    supplied(data, name)
        .map(|value| {
            let err = || invalid(name, &format!("Value must be an array with no more than {limit} items"));
            value
                .as_array()
                .filter(|items| items.len() <= limit)
                .ok_or_else(err)?
                .iter()
                .map(|value| {
                    value.as_str().filter(|text| text.chars().count() <= 256).map(str::to_owned).ok_or_else(err)
                })
                .collect()
        })
        .transpose()
}

fn php_empty(value: &str) -> bool {
    value.is_empty() || value == "0"
}

fn nonempty(value: &Value) -> bool {
    value.as_str().is_some_and(|value| !php_empty(value))
}
