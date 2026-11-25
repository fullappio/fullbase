use serde_json::{Map, Value, json};
use worker::{
    Date, Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{Grant, Project, authorize_named, model::Format};
use crate::{
    access::Scope,
    account::{input_named_fields, invalid_parameter, iso},
    http,
};

pub(super) const WRITE: &[&str] = &["project.ldap.write"];

#[derive(Clone, Copy)]
pub(crate) enum Route {
    Update,
    Test,
}

impl Route {
    pub(super) fn lookup(method: &worker::Method, action: &str) -> Option<Self> {
        match (method, action) {
            (worker::Method::Patch, "ldap") => Some(Self::Update),
            (worker::Method::Post, "ldap/tests") => Some(Self::Test),
            _ => None,
        }
    }

    pub(super) fn scope(self) -> Scope {
        Scope::ProjectWrite
    }

    pub(super) async fn respond(
        self,
        request: &mut Request,
        env: &Env,
        db: &D1Database,
        target: &str,
        format: Format,
    ) -> Result<Response> {
        let (proof, actor) = match authorize_named(request, env, db, target, WRITE).await? {
            Ok(identity) => identity,
            Err(response) => return Ok(response),
        };
        let grant = Grant {
            project: target,
            proof: &proof,
            actor: &actor,
            scope: Scope::ProjectWrite,
            has_jwt: false,
            names: Some(WRITE),
            trusted: false,
        };
        match self {
            Self::Update => update(request, env, db, &grant, format).await,
            Self::Test => test(request, db, &grant).await,
        }
    }
}

const FIELDS: &[&str] = &[
    "enabled",
    "hosts",
    "port",
    "encryption",
    "verification",
    "certificate",
    "timeout",
    "baseDn",
    "bindDn",
    "bindPassword",
    "userFilter",
    "requiredGroupDn",
    "idAttribute",
    "emailAttribute",
    "nameAttribute",
    "phoneAttribute",
];

async fn update(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant<'_>,
    format: Format,
) -> Result<Response> {
    let input = match input_named_fields(request, FIELDS, 16_384).await? {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    let changes = match validate(&input) {
        Ok(changes) => changes,
        Err(message) => return http::error(400, "general_argument_invalid", &message),
    };
    for _ in 0..4 {
        let Some(project) = grant.read(db).await? else {
            return grant.denied(db).await;
        };
        let mut metadata: Value = serde_json::from_str(&project.project_metadata)?;
        let mut auth: Value = serde_json::from_str(&project.auth_policy)?;
        let mut ldap = metadata["ldap"].as_object().cloned().unwrap_or_default();
        let stored_port =
            ldap.get("port").and_then(Value::as_i64).filter(|port| *port != 0).unwrap_or_else(|| {
                if ldap.get("encryption").and_then(Value::as_str) == Some("ldaps") { 636 } else { 389 }
            });
        let server_changed = (changes.contains_key("hosts") && changes.get("hosts") != ldap.get("hosts"))
            || (changes.get("port").and_then(Value::as_i64) != Some(stored_port) && changes.contains_key("port"))
            || (changes.contains_key("encryption") && changes.get("encryption") != ldap.get("encryption"))
            || (changes.contains_key("verification")
                && changes.get("verification").and_then(Value::as_bool)
                    != Some(ldap.get("verification").and_then(Value::as_bool).unwrap_or(true)))
            || (changes.contains_key("certificate")
                && changes.get("certificate").and_then(Value::as_str).map(str::trim)
                    != Some(ldap.get("certificate").and_then(Value::as_str).unwrap_or_default().trim()))
            || (changes.contains_key("bindDn") && changes.get("bindDn") != ldap.get("bindDn"));
        if server_changed
            && !changes.contains_key("bindPassword")
            && ldap.get("bindPassword").and_then(Value::as_str).is_some_and(|password| !password.is_empty())
        {
            return http::error(
                400,
                "general_argument_invalid",
                "Param \"bindPassword\" is required when changing hosts, port, encryption, verification, certificate or bindDn.",
            );
        }
        for (field, value) in &changes {
            ldap.insert((*field).to_owned(), value.clone());
        }
        for (field, default) in [
            ("hosts", json!([])),
            ("port", json!(0)),
            ("encryption", json!("ldaps")),
            ("verification", json!(true)),
            ("certificate", json!("")),
            ("timeout", json!(10)),
            ("baseDn", json!("")),
            ("bindDn", json!("")),
            ("bindPassword", json!("")),
            ("userFilter", json!("")),
            ("requiredGroupDn", json!("")),
            ("idAttribute", json!("entryUUID")),
            ("emailAttribute", json!("mail")),
            ("nameAttribute", json!("cn")),
            ("phoneAttribute", json!("")),
        ] {
            ldap.entry(field.to_owned()).or_insert(default);
        }
        let enabled =
            changes.get("enabled").and_then(Value::as_bool).unwrap_or_else(|| auth["LDAP"].as_bool().unwrap_or(false));
        if enabled {
            for field in ["hosts", "baseDn"] {
                let empty = match ldap.get(field) {
                    Some(Value::Array(hosts)) => hosts.is_empty(),
                    Some(Value::String(base)) => base.is_empty(),
                    _ => true,
                };
                if empty {
                    return http::error(
                        400,
                        "project_ldap_config_invalid",
                        &format!("Param \"{field}\" is required to enable LDAP."),
                    );
                }
            }
        }
        auth["LDAP"] = json!(enabled);
        if metadata["ldap"].is_null() {
            metadata["ldap"] = json!({});
        }
        metadata["ldap"] = Value::Object(ldap);
        let stamp = iso(Date::now().as_millis() as i64)?;
        metadata["$updatedAt"] = json!(stamp);
        let encoded = metadata.to_string();
        let names = grant.scopes()?;
        let update = db
            .prepare(format!(
                "UPDATE platform_projects SET project_metadata=?5,auth_policy=?6
                 WHERE id=?1 AND {GRANTED} AND project_metadata=?4 AND auth_policy=?7
                 RETURNING id,display_name,auth_policy,services,project_metadata,
                   rest_enabled,graphql_enabled,account_enabled,locale_enabled"
            ))
            .bind_refs(
                [
                    grant.project,
                    grant.proof,
                    &names,
                    &project.project_metadata,
                    &encoded,
                    &auth.to_string(),
                    &project.auth_policy,
                ]
                .map(D1Type::Text)
                .iter(),
            )?;
        let resource = format!("project.ldap/{}", grant.project);
        let payload = json!({"$id": grant.project}).to_string();
        let outbox = db
            .prepare(
                "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
                 SELECT ?1,?2,'project.ldap.update','project.ldap.update',?3,?4,?5 WHERE changes()=1",
            )
            .bind_refs([grant.project, grant.actor, &resource, &payload, &stamp].map(D1Type::Text).iter())?;
        let results = db.batch(vec![update, outbox]).await?;
        if let Some(project) = results[0].results::<Project>()?.into_iter().next() {
            let auth = serde_json::from_str(&project.auth_policy)?;
            return project.response(env, db, grant, &auth, format).await;
        }
    }
    http::error(409, "general_conflict", "The project settings changed concurrently. Retry the request.")
}

fn validate(input: &Map<String, Value>) -> std::result::Result<Map<String, Value>, String> {
    let mut changes = Map::new();
    if let Some(value) = input.get("enabled").filter(|value| !value.is_null()) {
        let Some(enabled) = value.as_bool() else {
            return Err("Param \"enabled\" must be a boolean".to_owned());
        };
        changes.insert("enabled".to_owned(), json!(enabled));
    }
    if let Some(value) = input.get("hosts").filter(|value| !value.is_null()) {
        let Some(hosts) = value.as_array() else {
            return Err("Param \"hosts\" must be an array of hostnames".to_owned());
        };
        if hosts.len() > 20 {
            return Err("Param \"hosts\" must contain at most 20 entries".to_owned());
        }
        let mut normalized = Vec::new();
        for host in hosts {
            let Some(host) = host.as_str() else {
                return Err("Param \"hosts\" must be an array of hostnames".to_owned());
            };
            let host = host.trim().trim_start_matches('[').trim_end_matches(']');
            if host.is_empty() || host.len() > 253 || host.contains(['/', ' ', '\\']) {
                return Err("Param \"hosts\" contains an invalid host".to_owned());
            }
            normalized.push(json!(host));
        }
        changes.insert("hosts".to_owned(), Value::Array(normalized));
    }
    for (field, max) in [
        ("baseDn", 512usize),
        ("bindDn", 512),
        ("bindPassword", 256),
        ("userFilter", 1024),
        ("requiredGroupDn", 1024),
        ("certificate", 16384),
        ("idAttribute", 128),
        ("emailAttribute", 128),
        ("nameAttribute", 128),
        ("phoneAttribute", 128),
    ] {
        let Some(value) = input.get(field) else { continue };
        if value.is_null() {
            continue;
        }
        let Some(text) = value.as_str() else {
            return Err(format!("Param \"{field}\" must be a string"));
        };
        if text.chars().count() > max {
            return Err(format!("Param \"{field}\" must be at most {max} characters"));
        }
        if field == "userFilter" && !text.trim().is_empty() && !text.contains("{username}") {
            return Err("Param \"userFilter\" must contain {username}".to_owned());
        }
        if field == "certificate" && !text.trim().is_empty() && !text.contains("-----BEGIN CERTIFICATE-----") {
            return Err("Param \"certificate\" must be a PEM certificate".to_owned());
        }
        changes.insert(field.to_owned(), json!(text));
    }
    if let Some(value) = input.get("port").filter(|value| !value.is_null()) {
        let Some(port) = value.as_i64().or_else(|| value.as_str().and_then(|value| value.parse().ok())) else {
            return Err("Param \"port\" must be a valid integer".to_owned());
        };
        if !(1..=65535).contains(&port) {
            return Err("Param \"port\" must be between 1 and 65535".to_owned());
        }
        changes.insert("port".to_owned(), json!(port));
    }
    if let Some(value) = input.get("timeout").filter(|value| !value.is_null()) {
        let Some(timeout) = value.as_i64().or_else(|| value.as_str().and_then(|value| value.parse().ok())) else {
            return Err("Param \"timeout\" must be a valid integer".to_owned());
        };
        if !(1..=60).contains(&timeout) {
            return Err("Param \"timeout\" must be between 1 and 60".to_owned());
        }
        changes.insert("timeout".to_owned(), json!(timeout));
    }
    if let Some(value) = input.get("encryption").filter(|value| !value.is_null()) {
        let Some(encryption) = value.as_str() else {
            return Err("Param \"encryption\" must be a string".to_owned());
        };
        if !matches!(encryption, "none" | "ldaps" | "starttls") {
            return Err("Param \"encryption\" must be one of (none, ldaps, starttls)".to_owned());
        }
        changes.insert("encryption".to_owned(), json!(encryption));
    }
    if let Some(value) = input.get("verification").filter(|value| !value.is_null()) {
        let Some(verification) = value.as_bool() else {
            return Err("Param \"verification\" must be a boolean".to_owned());
        };
        changes.insert("verification".to_owned(), json!(verification));
    }
    Ok(changes)
}

async fn test(request: &mut Request, db: &D1Database, grant: &Grant<'_>) -> Result<Response> {
    let input = match input_named_fields(request, &["username", "password"], 16_384).await? {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    let Some(project) = grant.read(db).await? else {
        return grant.denied(db).await;
    };
    let metadata: Value = serde_json::from_str(&project.project_metadata)?;
    let ldap = &metadata["ldap"];
    if ldap["hosts"].as_array().is_none_or(Vec::is_empty) {
        return http::error(
            400,
            "project_ldap_config_invalid",
            "Param \"hosts\" must be configured on the project to test LDAP.",
        );
    }
    if ldap["baseDn"].as_str().is_none_or(str::is_empty) {
        return http::error(
            400,
            "project_ldap_config_invalid",
            "Param \"baseDn\" must be configured on the project to test LDAP.",
        );
    }
    for (field, maximum) in [("username", 256usize), ("password", 256)] {
        let Some(value) = input.get(field).filter(|value| !value.is_null()) else { continue };
        let Some(text) = value.as_str() else {
            return invalid_parameter(
                field,
                &format!("Value must be a valid string and no longer than {maximum} chars"),
            );
        };
        if text.chars().count() > maximum {
            return invalid_parameter(
                field,
                &format!("Value must be a valid string and no longer than {maximum} chars"),
            );
        }
    }
    // The Worker runtime has no LDAP transport. Config presence is validated so the
    // console learns about an unusable configuration before relying on it, and the
    // missing directory round-trip is reported instead of a false success.
    worker::console_warn!(
        "project LDAP test for {} cannot bind to the directory; the Worker runtime has no LDAP transport",
        grant.project
    );
    http::error(
        501,
        "general_service_unsupported",
        "Testing the project's LDAP directory requires an LDAP transport, which this Worker runtime does not provide.",
    )
}

const GRANTED: &str = super::GRANTED;
