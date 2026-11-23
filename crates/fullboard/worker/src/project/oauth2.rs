use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{account::invalid_parameter, auth_secrets, collections::decode_id, database_queries::pagination, http};

use super::{GRANTED, Grant, private_json};

static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/project-oauth2-providers.json")))
        .expect("invalid project OAuth2 catalogue")
});

#[derive(Deserialize)]
struct Catalog {
    known_ids: Vec<String>,
    providers: Vec<Provider>,
}

#[derive(Deserialize)]
struct Provider {
    id: String,
    client_id: String,
    secret: String,
    prompt: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct StoredSettings {
    sequence: String,
    sealed_settings: Option<String>,
}

pub(super) async fn read(
    request: &Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant<'_>,
    id: Option<&str>,
) -> Result<Response> {
    let scopes = grant.scopes()?;
    let row = db
        .prepare(format!(
            r#"SELECT coalesce(json_extract(p.project_metadata,'$.sourceSequence'),'') AS sequence, o.sealed_settings
            FROM platform_projects p LEFT JOIN platform_project_oauth2 o
              ON o.project_id=p.id
             AND o.project_sequence=coalesce(json_extract(p.project_metadata,'$.sourceSequence'),'')
            WHERE p.id=?1 AND {GRANTED}"#
        ))
        .bind_refs([grant.project, grant.proof, &scopes].map(D1Type::Text).iter())?
        .first::<StoredSettings>(None)
        .await?;
    let Some(row) = row else {
        return grant.denied(db).await;
    };

    if let Some(id) = id {
        let Some(id) = decode_id(id).filter(|id| CATALOG.known_ids.iter().any(|known| known == id.as_ref())) else {
            return invalid_parameter(
                "providerId",
                &format!("Value must be one of ({})", CATALOG.known_ids.join(", ")),
            );
        };
        let Some(provider) = CATALOG.providers.iter().find(|provider| provider.id == id) else {
            return http::error(
                400,
                "project_provider_unsupported",
                "The chosen OAuth provider is unsupported. Please check the <a href=\"/docs/client/account?sdk=web-default#accountCreateOAuth2Session\">Create OAuth2 Session docs</a> for the complete list of supported OAuth providers.",
            );
        };
        return private_json(&provider.view(&row.open(env, grant.project)?));
    }

    let count = CATALOG.providers.len();
    let (offset, limit, include_total) = match pagination(request, count) {
        Ok(page) => page,
        Err(_) => return http::error(400, "general_query_invalid", "Invalid query"),
    };
    let settings = row.open(env, grant.project)?;
    let providers: Vec<_> =
        CATALOG.providers.iter().skip(offset).take(limit).map(|provider| provider.view(&settings)).collect();
    private_json(&json!({"total": if include_total { count } else { 0 }, "providers": providers}))
}

impl StoredSettings {
    fn open(&self, env: &Env, project: &str) -> Result<Map<String, Value>> {
        let Some(sealed) = &self.sealed_settings else {
            return Ok(Map::new());
        };
        let source = auth_secrets::open(env, project, "", "project-oauth2", &self.sequence, sealed)?;
        Ok(serde_json::from_str(&source)?)
    }
}

impl Provider {
    fn view(&self, settings: &Map<String, Value>) -> Value {
        let key = |suffix| format!("{}{suffix}", self.id);
        let mut result = json!({
            "$id": self.id,
            "enabled": settings.get(&key("Enabled")).and_then(Value::as_bool).unwrap_or_default(),
            self.client_id.as_str(): settings.get(&key("Appid")).and_then(Value::as_str).unwrap_or_default(),
            self.secret.as_str(): "",
        });
        let secret: Value = settings
            .get(&key("Secret"))
            .and_then(Value::as_str)
            .and_then(|encoded| serde_json::from_str(encoded).ok())
            .unwrap_or(Value::Null);
        if let Some(default) = &self.prompt {
            result["prompt"] = parameter_list(secret.get("prompt")).unwrap_or_else(|| json!(default));
        }
        if matches!(self.id.as_str(), "apple" | "google") {
            result["nativeEnabled"] =
                json!(settings.get(&key("NativeEnabled")).and_then(Value::as_bool).unwrap_or_default());
            result["nativeClientIds"] = parameter_list(settings.get(&key("ClientIds"))).unwrap_or_else(|| json!([]));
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
