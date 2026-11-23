pub(super) mod update;

use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{
    access::Scope, account::invalid_parameter, auth_secrets, collections::decode_id, database_queries::pagination, http,
};

use super::{GRANTED, Grant, model::Format, private_json};

const PURPOSE: &str = "project-oauth2";

static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/project-oauth2-providers.json")))
        .expect("invalid project OAuth2 catalogue")
});

#[derive(Deserialize)]
struct Catalog {
    known_ids: Vec<String>,
    providers: Vec<Provider>,
    native_mock_ids: Vec<String>,
}

#[derive(Deserialize)]
struct Provider {
    id: String,
    client_id: String,
    secret: String,
    prompt: Option<Vec<String>>,
    prompt_limit: usize,
    prompt_values: Vec<String>,
    native: bool,
}

#[derive(Deserialize)]
pub(crate) struct OAuthSnapshot {
    pub auth_policy: String,
    pub sequence: String,
    pub sealed_settings: Option<String>,
}

impl OAuthSnapshot {
    pub(crate) async fn read(db: &D1Database, project: &str) -> Result<Option<Self>> {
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

    pub(crate) fn settings(&self, env: &Env, project: &str) -> Result<Map<String, Value>> {
        let Some(sealed) = &self.sealed_settings else { return Ok(Map::new()) };
        let decoded = auth_secrets::open(env, project, "", PURPOSE, &self.sequence, sealed)?;
        Ok(serde_json::from_str(&decoded)?)
    }
}

#[derive(Deserialize)]
struct StoredSettings {
    sequence: String,
    sealed_settings: Option<String>,
    project_metadata: String,
    legacy_write_allowed: u8,
}

pub(super) fn has_provider(id: &str) -> bool {
    provider(id).is_some()
}

pub(crate) fn oauth_provider_ids() -> &'static [String] {
    &CATALOG.known_ids
}

fn provider(id: &str) -> Option<&'static Provider> {
    CATALOG.providers.iter().find(|provider| provider.id == id)
}

async fn settings(db: &D1Database, grant: &Grant<'_>) -> Result<Option<StoredSettings>> {
    let scopes = grant.scopes()?;
    let write_grant = legacy_write_grant(grant);
    db.prepare(format!(
        r#"SELECT coalesce(CAST(json_extract(p.project_metadata,'$.sourceSequence') AS TEXT),'') AS sequence,
                  o.sealed_settings, p.project_metadata, ({write_grant}) AS legacy_write_allowed
            FROM platform_projects p LEFT JOIN platform_project_oauth2 o
              ON o.project_id=p.id
             AND o.project_sequence=coalesce(CAST(json_extract(p.project_metadata,'$.sourceSequence') AS TEXT),'')
            WHERE p.id=?1 AND {GRANTED}"#
    ))
    .bind_refs([grant.project, grant.proof, &scopes].map(D1Type::Text).iter())?
    .first(None)
    .await
}

fn legacy_write_grant(grant: &Grant<'_>) -> std::borrow::Cow<'static, str> {
    if matches!(grant.scope, Scope::ProjectsWrite) {
        GRANTED.replace("read(\"team:", "update(\"team:").into()
    } else {
        "1".into()
    }
}

pub(super) async fn read(
    request: &Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant<'_>,
    id: Option<&str>,
    format: Format,
) -> Result<Response> {
    let Some(row) = settings(db, grant).await? else {
        return grant.denied(db).await;
    };

    if let Some(id) = id {
        let Some(id) = decode_id(id).filter(|id| CATALOG.known_ids.iter().any(|known| known == id.as_ref())) else {
            return invalid_parameter(
                "providerId",
                &format!("Value must be one of ({})", CATALOG.known_ids.join(", ")),
            );
        };
        let Some(provider) = provider(&id) else {
            return http::error(
                400,
                "project_provider_unsupported",
                "The chosen OAuth provider is unsupported. Please check the <a href=\"/docs/client/account?sdk=web-default#accountCreateOAuth2Session\">Create OAuth2 Session docs</a> for the complete list of supported OAuth providers.",
            );
        };
        let model = provider.view(&row.open(env, grant.project)?);
        return private_json(&provider.format(model, format));
    }

    let count = CATALOG.providers.len();
    let (offset, limit, include_total) = match pagination(request, count) {
        Ok(page) => page,
        Err(_) => return http::error(400, "general_query_invalid", "Invalid query"),
    };
    let settings = row.open(env, grant.project)?;
    let providers: Vec<_> = CATALOG
        .providers
        .iter()
        .skip(offset)
        .take(limit)
        .map(|provider| provider.format(provider.view(&settings), format))
        .collect();
    private_json(&json!({"total": if include_total { count } else { 0 }, "providers": providers}))
}

impl StoredSettings {
    fn open(&self, env: &Env, project: &str) -> Result<Map<String, Value>> {
        let Some(sealed) = &self.sealed_settings else {
            return Ok(Map::new());
        };
        let source = auth_secrets::open(env, project, "", PURPOSE, &self.sequence, sealed)?;
        Ok(serde_json::from_str(&source)?)
    }
}

impl Provider {
    fn format(&self, mut view: Value, format: Format) -> Value {
        if self.id == "oidc" && format.before((1, 9, 4)) {
            let view = view.as_object_mut().expect("OAuth2 model is an object");
            for (current, previous) in [("tokenURL", "tokenUrl"), ("userInfoURL", "userInfoUrl")] {
                if let Some(value) = view.remove(current) {
                    view.insert(previous.to_owned(), value);
                }
            }
        }
        view
    }

    fn key(&self, suffix: &str) -> String {
        format!("{}{suffix}", self.id)
    }

    fn raw_secret<'a>(&self, settings: &'a Map<String, Value>) -> &'a str {
        settings.get(&self.key("Secret")).and_then(Value::as_str).unwrap_or_default()
    }

    fn view(&self, settings: &Map<String, Value>) -> Value {
        let mut result = json!({
            "$id": self.id,
            "enabled": settings.get(&self.key("Enabled")).and_then(Value::as_bool).unwrap_or_default(),
            self.client_id.as_str(): settings.get(&self.key("Appid")).and_then(Value::as_str).unwrap_or_default(),
            self.secret.as_str(): "",
        });
        let secret: Value = serde_json::from_str(self.raw_secret(settings)).unwrap_or(Value::Null);
        if let Some(default) = &self.prompt {
            result["prompt"] = parameter_list(secret.get("prompt")).unwrap_or_else(|| json!(default));
        }
        if self.native {
            result["nativeEnabled"] =
                json!(settings.get(&self.key("NativeEnabled")).and_then(Value::as_bool).unwrap_or_default());
            result["nativeClientIds"] =
                parameter_list(settings.get(&self.key("ClientIds"))).unwrap_or_else(|| json!([]));
        }
        for (field, storage_key) in self.extra_fields() {
            result[*field] = json!(secret[*storage_key].as_str().unwrap_or_default());
        }
        if self.id == "oidc" {
            result["maxAge"] = json!(secret["maxAge"].as_i64());
        }
        result
    }

    fn extra_fields(&self) -> &'static [(&'static str, &'static str)] {
        match self.id.as_str() {
            "apple" => &[("keyId", "keyID"), ("teamId", "teamID")],
            "auth0" => &[("endpoint", "auth0Domain")],
            "authentik" => &[("endpoint", "authentikDomain")],
            "fusionauth" => &[("endpoint", "fusionAuthDomain")],
            "gitlab" => &[("endpoint", "endpoint")],
            "keycloak" => &[("endpoint", "keycloakDomain"), ("realmName", "keycloakRealm")],
            "microsoft" => &[("tenant", "tenantID")],
            "oidc" => &[
                ("wellKnownURL", "wellKnownEndpoint"),
                ("authorizationURL", "authorizationEndpoint"),
                ("tokenURL", "tokenEndpoint"),
                ("userInfoURL", "userInfoEndpoint"),
            ],
            "okta" => &[("domain", "oktaDomain"), ("authorizationServerId", "authorizationServerId")],
            _ => &[],
        }
    }
}

fn parameter_list(value: Option<&Value>) -> Option<Value> {
    value.filter(|value| value.as_array().is_some_and(|items| items.iter().all(Value::is_string))).cloned()
}
