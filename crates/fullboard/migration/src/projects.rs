use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, Write};

use chrono::DateTime;
use serde::Deserialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::users::secrets::{decoded_text, seal};
use crate::{Result, compute};

#[derive(Deserialize)]
struct Project {
    #[serde(rename = "$id")]
    id: String,
    name: Option<String>,
    #[serde(default)]
    apis: BTreeMap<String, bool>,
    #[serde(default)]
    services: BTreeMap<String, bool>,
    #[serde(default)]
    auths: ProjectAuth,
    #[serde(default)]
    keys: Vec<ProjectKey>,
    #[serde(default)]
    platforms: Vec<Platform>,
    #[serde(default, alias = "varsProject")]
    variables: Vec<Value>,
    #[serde(flatten)]
    metadata: Map<String, Value>,
}

#[derive(Deserialize)]
struct Platform {
    hostname: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    fingerprints: Option<Vec<String>>,
    #[serde(flatten)]
    metadata: Map<String, Value>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectAuth {
    sessions_invalidated_at: Option<String>,
    #[serde(flatten)]
    settings: Map<String, Value>,
}

#[derive(Deserialize)]
struct ProjectKey {
    secret: Value,
    scopes: Vec<String>,
    expire: Option<String>,
    #[serde(flatten)]
    metadata: Map<String, Value>,
}

struct ProjectRows {
    id: String,
    name: Option<String>,
    rest_enabled: bool,
    graphql_enabled: bool,
    locale_enabled: bool,
    account_enabled: bool,
    services: String,
    sessions_invalidated_at: Option<i64>,
    auth_policy: String,
    metadata: String,
    oauth2: Option<(String, String)>,
    keys: Vec<KeyRow>,
    platforms: Vec<PlatformRow>,
    variable_statements: Vec<String>,
}

struct KeyRow {
    id: Option<String>,
    digest: String,
    scopes_json: String,
    expires_at: Option<i64>,
    profile: String,
    sealed_secret: Option<String>,
}

struct PlatformRow {
    id: Option<String>,
    document: String,
}

pub fn write_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    let mut projects = BTreeMap::new();
    for (index, line) in input.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let project = serde_json::from_str(&line).map_err(|error| {
            format!("project record {}: invalid project JSON at column {}", index + 1, error.column())
        })?;
        let project = prepare(project, index + 1)?;
        if projects.insert(project.id.clone(), project).is_some() {
            return Err(format!("project record {}: duplicate project ID", index + 1).into());
        }
    }

    for project in projects.values() {
        let id = literal(&project.id);
        let rest = u8::from(project.rest_enabled);
        let graphql = u8::from(project.graphql_enabled);
        let locale = u8::from(project.locale_enabled);
        let account = u8::from(project.account_enabled);
        let services = literal(&project.services);
        let invalidated_at = nullable_number(project.sessions_invalidated_at);
        let policy = literal(&project.auth_policy);
        let metadata = literal(&project.metadata);
        let name = project.name.as_deref().map_or_else(|| "NULL".to_owned(), literal);
        writeln!(
            output,
            "INSERT INTO platform_projects (id, rest_enabled, graphql_enabled, locale_enabled, account_enabled, sessions_invalidated_at_ms, services, auth_policy, display_name, platform_hosts, project_metadata) VALUES ({id}, {rest}, {graphql}, {locale}, {account}, {invalidated_at}, {services}, {policy}, {name}, '[]', {metadata}) ON CONFLICT(id) DO UPDATE SET rest_enabled = excluded.rest_enabled, graphql_enabled = excluded.graphql_enabled, locale_enabled = excluded.locale_enabled, account_enabled = excluded.account_enabled, sessions_invalidated_at_ms = excluded.sessions_invalidated_at_ms, services = excluded.services, auth_policy = excluded.auth_policy, display_name = excluded.display_name, platform_hosts = excluded.platform_hosts, project_metadata = excluded.project_metadata;"
        )?;
        let mut digests = project.keys.iter().map(|key| &key.digest).collect::<Vec<_>>();
        digests.sort();
        let retained = literal(&serde_json::to_string(&digests)?);
        writeln!(
            output,
            "DELETE FROM platform_project_keys WHERE project_id = {id} AND ephemeral=0 AND secret_digest NOT IN (SELECT value FROM json_each({retained}));"
        )?;
        let mut ids = project.keys.iter().filter_map(|key| key.id.as_deref()).collect::<Vec<_>>();
        ids.sort_unstable();
        ids.dedup();
        if !ids.is_empty() {
            let ids = literal(&serde_json::to_string(&ids)?);
            writeln!(
                output,
                "DELETE FROM platform_project_keys WHERE project_id = {id} AND id IN (SELECT value FROM json_each({ids})) AND secret_digest NOT IN (SELECT value FROM json_each({retained}));"
            )?;
        }
        writeln!(output, "DELETE FROM platform_client_registrations WHERE project_id={id};")?;
        if let Some((sequence, sealed)) = &project.oauth2 {
            let sequence = literal(sequence);
            let sealed = literal(sealed);
            writeln!(
                output,
                "INSERT INTO platform_project_oauth2(project_id,project_sequence,sealed_settings) VALUES ({id},{sequence},{sealed})
                 ON CONFLICT(project_id) DO UPDATE SET project_sequence=excluded.project_sequence, sealed_settings=excluded.sealed_settings;"
            )?;
        } else {
            writeln!(output, "DELETE FROM platform_project_oauth2 WHERE project_id={id};")?;
        }
    }
    for project in projects.values() {
        let project_id = literal(&project.id);
        for statement in &project.variable_statements {
            writeln!(output, "{statement}")?;
        }
        for client in &project.platforms {
            let id = client.id.as_deref().map_or_else(|| "NULL".to_owned(), literal);
            let document = literal(&client.document);
            writeln!(
                output,
                "INSERT INTO platform_client_registrations(project_id,id,document) VALUES ({project_id},{id},{document});"
            )?;
        }
        for key in &project.keys {
            let id = key.id.as_deref().map_or_else(|| "NULL".to_owned(), literal);
            let scopes = literal(&key.scopes_json);
            let digest = &key.digest;
            let expires = nullable_number(key.expires_at);
            let profile = literal(&key.profile);
            let sealed = key.sealed_secret.as_deref().map_or_else(|| "NULL".to_owned(), literal);
            writeln!(
                output,
                "INSERT INTO platform_project_keys (project_id, id, secret_digest, scopes, expires_at_ms, profile, sealed_secret, ephemeral)
                 VALUES ({project_id}, {id}, '{digest}', {scopes}, {expires}, {profile}, {sealed}, 0)
                 ON CONFLICT(project_id, secret_digest) DO UPDATE SET id=excluded.id, scopes=excluded.scopes,
                 expires_at_ms=excluded.expires_at_ms, profile=excluded.profile, sealed_secret=excluded.sealed_secret,
                 ephemeral=0;"
            )?;
        }
    }
    output.flush()?;
    Ok(())
}

fn prepare(project: Project, number: usize) -> Result<ProjectRows> {
    let Project { id, name, apis, services, auths, keys, platforms, variables, mut metadata } = project;
    if id.is_empty() || id.contains('\0') {
        return Err(format!("project record {number}: invalid project ID").into());
    }
    let mut unique = BTreeSet::new();
    let mut key_rows = Vec::with_capacity(keys.len());
    for (index, key) in keys.into_iter().enumerate() {
        let bad_key = |message: &str| format!("project record {number}, key {}: {message}", index + 1);
        let secret = decoded_text(&key.secret).map_err(|_| bad_key("could not read historical key secret"))?;
        if secret.is_empty() || secret.split_once('_').is_some_and(|(kind, _)| kind != "standard") {
            return Err(bad_key("expected a standard or legacy unprefixed project key").into());
        }
        let digest = format!("{:x}", Sha256::digest(secret.as_bytes()));
        if !unique.insert(digest.clone()) {
            return Err(bad_key("duplicate project key").into());
        }
        let expires_at = key
            .expire
            .as_deref()
            .filter(|date| !date.is_empty())
            .map(|date| DateTime::parse_from_rfc3339(date).map(|date| date.timestamp_millis()))
            .transpose()
            .map_err(|_| bad_key("invalid expiration timestamp"))?;
        if expires_at.is_some_and(|date| date < 0) {
            return Err(bad_key("expiration timestamp predates the Unix epoch").into());
        }
        let mut visible = legacy_metadata(&key.metadata);
        let key_id = visible["$id"].as_str().filter(|id| !id.is_empty()).map(str::to_owned);
        let sealed_secret = key_id
            .as_deref()
            .map(|key| seal(&id, "", "project-api-key", key, &secret))
            .transpose()
            .map_err(|error| bad_key(&error.to_string()))?;
        visible["expire"] = serde_json::json!(key.expire.as_deref().unwrap_or_default());
        visible["accessedAt"] =
            serde_json::json!(key.metadata.get("accessedAt").and_then(Value::as_str).unwrap_or_default());
        visible["sdks"] =
            serde_json::json!(key.metadata.get("sdks").and_then(Value::as_array).map_or(&[][..], Vec::as_slice));
        visible["description"] =
            serde_json::json!(key.metadata.get("description").and_then(Value::as_str).unwrap_or_default());
        key_rows.push(KeyRow {
            id: key_id,
            digest,
            scopes_json: serde_json::to_string(&key.scopes)?,
            expires_at,
            profile: visible.to_string(),
            sealed_secret,
        });
    }

    let auth_policy = project_policy(auths.settings, number)?;
    let platforms = platforms.into_iter().map(platform_row).collect();
    let variable_statements = compute::variable_sql(&id, "project", "", "", &variables, &mut BTreeSet::new())
        .map_err(|error| format!("project record {number}: {error}"))?;
    let oauth_settings = decode_oauth_settings(metadata.remove("oAuthProviders"))
        .map_err(|error| format!("project record {number}: {error}"))?;
    let metadata = project_metadata(metadata, &apis, &oauth_settings)?;
    let oauth2 = if oauth_settings.is_empty() {
        None
    } else {
        let sequence = metadata["sourceSequence"].as_str().unwrap_or_default();
        let sealed = seal(&id, "", "project-oauth2", sequence, &serde_json::to_string(&oauth_settings)?)
            .map_err(|error| format!("project record {number}, OAuth2: {error}"))?;
        Some((sequence.to_owned(), sealed))
    };
    Ok(ProjectRows {
        id,
        name,
        rest_enabled: apis.get("rest").copied().unwrap_or(true),
        graphql_enabled: apis.get("graphql").copied().unwrap_or(true),
        locale_enabled: services.get("locale").copied().unwrap_or(true),
        account_enabled: services.get("account").copied().unwrap_or(true),
        services: serde_json::to_string(&services)?,
        auth_policy,
        metadata: serde_json::to_string(&metadata)?,
        oauth2,
        sessions_invalidated_at: auths
            .sessions_invalidated_at
            .as_deref()
            .filter(|date| !date.is_empty())
            .map(timestamp)
            .transpose()
            .map_err(|_| format!("project record {number}: invalid session cutoff"))?,
        keys: key_rows,
        platforms,
        variable_statements,
    })
}

fn project_policy(mut settings: Map<String, Value>, record: usize) -> Result<String> {
    let flags = [
        "emailPassword",
        "accountDevices",
        "emailOtp",
        "usersAuthMagicURL",
        "anonymous",
        "JWT",
        "invalidateSessions",
        "invites",
        "realtimeGuests",
        "membershipsUserName",
        "membershipsUserEmail",
        "membershipsUserId",
        "membershipsUserPhone",
        "membershipsMfa",
        "membershipsUserAccessedAt",
        "passwordDictionary",
        "personalDataCheck",
        "disposableEmails",
        "canonicalEmails",
        "freeEmails",
        "corporateEmails",
        "sessionAlerts",
        "phone",
        "passkey",
        "LDAP",
    ];
    let ranges =
        [("duration", 60..=31_536_000), ("limit", 0..=10_000), ("maxSessions", 0..=100), ("passwordHistory", 0..=20)];
    let lists = ["passwordDictionaryDenyList", "personalDataDenyList", "passkeyOrigins"];
    let objects = ["passwordPwned", "passwordRotation", "passwordStrength", "mfaFactors"];
    settings.retain(|key, value| {
        !value.is_null()
            && (flags.contains(&key.as_str())
                || lists.contains(&key.as_str())
                || objects.contains(&key.as_str())
                || ranges.iter().any(|(field, _)| *field == key)
                || matches!(key.as_str(), "passwordsInvalidatedAt" | "passkeyRpId" | "mockNumbers"))
    });
    for (field, value) in &mut settings {
        let field = field.as_str();
        let valid = if field == "mockNumbers" {
            value.is_array()
        } else if flags.contains(&field) {
            value.is_boolean()
        } else if let Some((_, bounds)) = ranges.iter().find(|(name, _)| *name == field) {
            value.as_u64().is_some_and(|value| bounds.contains(&value))
        } else if lists.contains(&field) {
            value.as_array().is_some_and(|terms| terms.iter().all(Value::is_string))
        } else if objects.contains(&field) {
            if value.as_array().is_some_and(Vec::is_empty) {
                *value = Value::Object(Map::new())
            }
            value.as_object().is_some_and(|settings| field != "mfaFactors" || settings.values().all(Value::is_boolean))
        } else if field == "passkeyRpId" {
            value.as_str().is_some_and(|id| id.len() <= 253)
        } else {
            value.as_str().is_some_and(|date| timestamp(date).is_ok())
        };
        if !valid {
            return Err(format!("project record {record}: invalid authentication policy {field}").into());
        }
    }
    Ok(serde_json::to_string(&settings)?)
}

pub fn timestamp(date: &str) -> std::result::Result<i64, chrono::ParseError> {
    DateTime::parse_from_rfc3339(date).map(|date| date.timestamp_millis())
}

pub fn nullable_number(value: Option<i64>) -> String {
    value.map_or_else(|| "NULL".to_owned(), |value| value.to_string())
}

pub fn literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn project_metadata(
    mut raw: Map<String, Value>,
    apis: &BTreeMap<String, bool>,
    oauth_settings: &Map<String, Value>,
) -> Result<Map<String, Value>> {
    const SMTP: &[&str] = &[
        "enabled",
        "senderEmail",
        "senderName",
        "replyToName",
        "replyToEmail",
        "replyTo",
        "host",
        "port",
        "username",
        "secure",
    ];
    const LDAP: &[&str] = &[
        "hosts",
        "port",
        "encryption",
        "verification",
        "certificate",
        "timeout",
        "baseDn",
        "bindDn",
        "userFilter",
        "requiredGroupDn",
        "idAttribute",
        "emailAttribute",
        "nameAttribute",
        "phoneAttribute",
    ];
    let mut properties = [
        "$permissions",
        "$createdAt",
        "$updatedAt",
        "teamId",
        "teamInternalId",
        "region",
        "pingCount",
        "pingedAt",
        "labels",
        "prefs",
        "status",
        "onboarding",
        "blocks",
        "accessedAt",
        "wafEnabled",
        "description",
        "logo",
        "url",
        "legalName",
        "legalCountry",
        "legalState",
        "legalCity",
        "legalAddress",
        "legalTaxId",
    ]
    .into_iter()
    .filter_map(|key| raw.remove(key).map(|value| (key.to_owned(), value)))
    .collect::<Map<_, _>>();
    if let Some(sequence) = raw.remove("$sequence") {
        let sequence = match sequence {
            Value::Null => None,
            Value::String(sequence) if sequence.is_empty() => None,
            Value::String(sequence) => Some(sequence),
            Value::Number(sequence) if sequence.is_i64() || sequence.is_u64() => Some(sequence.to_string()),
            _ => return Err("invalid historical project sequence".into()),
        };
        if let Some(sequence) = sequence {
            properties.insert("sourceSequence".to_owned(), Value::String(sequence));
        }
    }
    for (name, allowed) in [("smtp", SMTP), ("ldap", LDAP)] {
        let Some(config) =
            raw.remove(name).filter(|value| !value.is_null() && value.as_array().is_none_or(|v| !v.is_empty()))
        else {
            continue;
        };
        let config = if config.is_object() && config.get("method").is_none() {
            config
        } else {
            let opened = decoded_text(&config).map_err(|_| format!("could not open historical {name} settings"))?;
            serde_json::from_str(&opened).map_err(|_| format!("invalid historical {name} settings"))?
        };
        let mut config = match config {
            Value::Object(config) => config,
            Value::Array(values) if values.is_empty() => continue,
            _ => return Err(format!("{name} settings must be a document").into()),
        };
        config.retain(|key, value| allowed.contains(&key.as_str()) && visible_setting(key, value));
        if !config.is_empty() {
            properties.insert(name.to_owned(), Value::Object(config));
        }
    }
    let mut oauth = Map::new();
    for (key, value) in oauth_settings {
        if let Some(id) = key.strip_suffix("Appid").filter(|_| value.is_string()) {
            oauth.entry(id.to_owned()).or_insert_with(|| serde_json::json!({}))["appId"] = value.clone();
        } else if let Some(id) = key.strip_suffix("Enabled").filter(|_| value.is_boolean()) {
            oauth.entry(id.to_owned()).or_insert_with(|| serde_json::json!({}))["enabled"] = value.clone();
        }
    }
    let webhooks: Vec<_> = raw
        .get("webhooks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .map(|raw| {
            let mut visible = legacy_metadata(raw);
            for field in ["url", "logs"] {
                visible[field] = serde_json::json!(raw.get(field).and_then(Value::as_str).unwrap_or_default());
            }
            visible["authUsername"] =
                serde_json::json!(raw.get("httpUser").and_then(Value::as_str).unwrap_or_default());
            for (field, source) in [("enabled", "enabled"), ("tls", "security")] {
                visible[field] = serde_json::json!(raw.get(source).and_then(Value::as_bool).unwrap_or(true));
            }
            visible["events"] =
                serde_json::json!(raw.get("events").and_then(Value::as_array).map_or(&[][..], Vec::as_slice));
            visible["attempts"] = serde_json::json!(raw.get("attempts").and_then(Value::as_u64).unwrap_or_default());
            visible["authPassword"] = serde_json::json!("");
            visible["secret"] = serde_json::json!("");
            visible
        })
        .collect();
    let websocket = apis.get("websocket").or_else(|| apis.get("realtime")).copied().unwrap_or(true);
    properties.insert("websocketEnabled".to_owned(), Value::Bool(websocket));
    properties.insert("webhooks".to_owned(), Value::Array(webhooks));
    properties.insert("oAuthProviders".to_owned(), Value::Object(oauth));
    Ok(properties)
}

fn decode_oauth_settings(value: Option<Value>) -> Result<Map<String, Value>> {
    let value = match value {
        None | Some(Value::Null) => return Ok(Map::new()),
        Some(Value::String(text)) => {
            serde_json::from_str(&text).map_err(|_| "invalid historical OAuth provider settings")?
        }
        Some(value) => value,
    };
    let value = if value.get("method").is_some() {
        let opened = decoded_text(&value).map_err(|_| "could not open historical OAuth provider settings")?;
        serde_json::from_str(&opened).map_err(|_| "invalid historical OAuth provider settings")?
    } else {
        value
    };
    match value {
        Value::Object(settings) => Ok(settings),
        Value::Array(values) if values.is_empty() => Ok(Map::new()),
        _ => Err("OAuth provider settings must be a document".into()),
    }
}

fn platform_row(platform: Platform) -> PlatformRow {
    let mut document = legacy_metadata(&platform.metadata);
    let id = document["$id"].as_str().filter(|value| !value.is_empty()).map(str::to_owned);
    // The reference seeder stores `web` for a platform without a string type
    // (`seed-reference.php`), so both sides start from the same document.
    document["type"] = serde_json::json!(platform.kind.as_deref().unwrap_or("web"));
    document["hostname"] = serde_json::json!(platform.hostname.as_deref().unwrap_or_default());
    document["fingerprints"] = serde_json::json!(platform.fingerprints.unwrap_or_default());
    document["key"] = serde_json::json!(platform.metadata.get("key").and_then(Value::as_str).unwrap_or_default());
    PlatformRow { id, document: document.to_string() }
}

fn legacy_metadata(raw: &Map<String, Value>) -> Value {
    Value::Object(
        ["$id", "$createdAt", "$updatedAt", "name"]
            .into_iter()
            .map(|key| (key.to_owned(), serde_json::json!(raw.get(key).and_then(Value::as_str).unwrap_or_default())))
            .collect(),
    )
}

fn visible_setting(key: &str, value: &Value) -> bool {
    match key {
        "enabled" | "verification" => value.is_boolean(),
        "port" | "timeout" => {
            value.as_u64().is_some() || value.as_str().is_some_and(|number| number.parse::<u64>().is_ok())
        }
        "hosts" => value.as_array().is_some_and(|hosts| hosts.iter().all(Value::is_string)),
        _ => value.is_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn platform(value: Value) -> Value {
        let row = platform_row(serde_json::from_value(value).expect("platform fixture"));
        serde_json::from_str(&row.document).expect("platform document")
    }

    #[test]
    fn platform_without_type_defaults_to_web_like_the_reference_seeder() {
        let document = platform(serde_json::json!({"$id": "web-default", "name": "Default", "hostname": "localhost"}));
        assert_eq!(document["type"], "web");
        assert_eq!(platform(serde_json::json!({"$id": "null-type", "name": "Null", "type": null}))["type"], "web");
    }

    #[test]
    fn platform_keeps_an_explicit_type() {
        let document =
            platform(serde_json::json!({"$id": "ios", "name": "iOS", "type": "apple-ios", "key": "app.bundle"}));
        assert_eq!(document["type"], "apple-ios");
        assert_eq!(document["key"], "app.bundle");
        assert_eq!(platform(serde_json::json!({"$id": "empty", "name": "Empty", "type": ""}))["type"], "");
    }
}
