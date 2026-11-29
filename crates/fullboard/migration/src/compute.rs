use std::{
    collections::BTreeSet,
    io::{BufRead, Write},
};

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::{
    Result, compute_models,
    databases::Sequence,
    projects::{literal, timestamp},
    users::secrets,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    project_id: String,
    resource_type: String,
    resource: Resource,
    #[serde(default)]
    deployments: Vec<Deployment>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Resource {
    #[serde(rename = "$id")]
    id: String,
    #[serde(rename = "$sequence")]
    sequence: Sequence,
    deployment_id: Option<String>,
    enabled: Option<bool>,
    timeout: Option<u32>,
    #[serde(default)]
    execute: Vec<String>,
    #[serde(flatten)]
    profile: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Deployment {
    #[serde(rename = "$id")]
    id: String,
    #[serde(rename = "$sequence")]
    sequence: Sequence,
    #[serde(rename = "$createdAt")]
    created_at: String,
    resource_id: String,
    resource_type: Option<String>,
    resource_internal_id: Sequence,
    provider_branch: Option<String>,
    installation_id: Option<String>,
    status: String,
    adapter: Option<String>,
    fallback_file: Option<String>,
    #[serde(flatten)]
    profile: Map<String, Value>,
}

pub fn write_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    let mut resources = BTreeSet::new();
    let mut deployments = BTreeSet::new();
    let mut variables = BTreeSet::new();
    let mut statements = Vec::new();
    for (index, line) in input.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let invalid = |reason| format!("compute record {}: {reason}", index + 1);
        let Record { project_id, resource_type, resource, deployments: builds } =
            serde_json::from_str(&line).map_err(|_| invalid("invalid JSON"))?;
        let kind = kind(&resource_type).ok_or_else(|| invalid("unknown resource type"))?;
        let active = resource.deployment_id.as_deref().unwrap_or_default();
        if !id(&project_id)
            || !id(&resource.id)
            || (!active.is_empty() && !id(active))
            || !resources.insert((project_id.clone(), kind, resource.id.clone()))
        {
            return Err(invalid("invalid or repeated project, resource or active deployment ID").into());
        }
        let generation = sequence(&resource.sequence).ok_or_else(|| invalid("invalid resource sequence"))?;
        let project = literal(&project_id);
        let resource_id = literal(&resource.id);
        let resource_sequence = literal(&generation);
        let active = literal(active);
        let enabled = u8::from(resource.enabled.unwrap_or(true));
        let timeout = resource.timeout.unwrap_or(if kind == "function" { 900 } else { 30 });
        if timeout == 0 {
            return Err(invalid("invalid resource timeout").into());
        }
        if resource.execute.len() > 100 || resource.execute.iter().any(|role| role.is_empty() || role.len() > 255) {
            return Err(invalid("invalid execute roles").into());
        }
        let execute = literal(&serde_json::to_string(&resource.execute)?);
        // fullbase runs only the v5 function contract: a v2 function read its call's
        // trigger, caller and data from its environment, which no longer exists.
        if kind == "function" && resource.profile.get("version").and_then(Value::as_str) == Some("v2") {
            return Err(invalid("v2 functions are not supported: redeploy the function on a v5 runtime first").into());
        }
        let mut document = compute_models::document(kind, &resource.profile);
        document.insert("$id".to_owned(), resource.id.as_str().into());
        if let Some(timeout) = resource.timeout {
            document.insert("timeout".to_owned(), timeout.into());
        }
        // The reference `functions` collection declares `interval` with
        // `default: 0` (app/config/collections/projects.php), and
        // `Database::encode()` stores that default for a missing or null value.
        if kind == "function" && document.get("interval").is_none_or(Value::is_null) {
            document.insert("interval".to_owned(), 0.into());
        }
        for field in ["scheduleNext", "schedulePrevious"] {
            if let Some(value) = resource.profile.get(field).and_then(Value::as_str) {
                document.insert(field.to_owned(), value.into());
            }
        }
        let document = literal(&serde_json::to_string(&document)?);
        statements.push(format!(
            "INSERT INTO platform_compute_resources(project_id,kind,id,source_sequence,active_deployment_id,enabled,request_timeout_seconds,execute_roles,document)
             VALUES ({project},'{kind}',{resource_id},{resource_sequence},{active},{enabled},{timeout},{execute},{document})
             ON CONFLICT(project_id,kind,id) DO UPDATE SET
                 source_sequence=CASE WHEN source_sequence=excluded.source_sequence THEN source_sequence ELSE NULL END,
                 active_deployment_id=excluded.active_deployment_id,enabled=excluded.enabled,
                 request_timeout_seconds=excluded.request_timeout_seconds,execute_roles=excluded.execute_roles,
                 document=excluded.document;"
        ));
        if let Some(items) = resource.profile.get("vars").and_then(Value::as_array) {
            statements.extend(
                variable_sql(&project_id, kind, &resource.id, &generation, items, &mut variables)
                    .map_err(|error| format!("compute record {}: {error}", index + 1))?,
            );
            statements.push(format!(
                "UPDATE platform_compute_resources
                 SET document=json_set(document,'$.vars',json((
                     SELECT json_group_array(json(response)) FROM (
                         SELECT response FROM platform_compute_variable_views
                         WHERE (project_id,resource_kind,resource_id,resource_sequence)
                             =({project},'{kind}',{resource_id},{resource_sequence}) ORDER BY sequence
                     )
                 )))
                 WHERE (project_id,kind,id,source_sequence)=({project},'{kind}',{resource_id},{resource_sequence});"
            ));
        }
        for build in builds {
            let type_name = build.resource_type.as_deref().unwrap_or_default();
            let typed = self::kind(type_name) == Some(kind);
            let legacy_function = type_name.is_empty() && kind == "function";
            if !id(&build.id)
                || build.resource_id != resource.id
                || !(typed || legacy_function)
                || sequence(&build.resource_internal_id).as_ref() != Some(&generation)
                || !deployments.insert((project_id.clone(), build.id.clone()))
            {
                return Err(invalid("deployment is repeated or is not owned by this resource").into());
            }
            let created_at = timestamp(&build.created_at).map_err(|_| invalid("invalid deployment creation date"))?;
            let build_time = |field| {
                build
                    .profile
                    .get(field)
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty())
                    .and_then(|value| timestamp(value).ok())
                    .map_or_else(|| "NULL".to_owned(), |time| time.to_string())
            };
            let started = build_time("buildStartedAt");
            let ended = build_time("buildEndedAt");
            let branch = build.provider_branch.as_deref().unwrap_or_default();
            let installation = build.installation_id.as_deref().unwrap_or_default();
            if branch.chars().count() > 255
                || branch.contains('\0')
                || (!installation.is_empty() && !id(installation))
                || build.status.is_empty()
                || build.status.len() > 16
                || build.status.contains('\0')
            {
                return Err(invalid("invalid branch, installation or deployment state").into());
            }
            let build_sequence =
                literal(&sequence(&build.sequence).ok_or_else(|| invalid("invalid deployment sequence"))?);
            let (build_id, branch, installation, status) =
                (literal(&build.id), literal(branch), literal(installation), literal(&build.status));
            let adapter = build.adapter.as_deref().unwrap_or_default();
            let fallback = build.fallback_file.as_deref().unwrap_or_default();
            let fallback = fallback.trim_start_matches('/');
            if adapter.contains('\0') || fallback.contains('\0') || fallback.chars().count() > 255 {
                return Err(invalid("invalid build adapter or fallback file").into());
            }
            let (adapter, fallback) = (literal(adapter), literal(fallback));
            let mut document = compute_models::document("deployment", &build.profile);
            document.insert("$id".to_owned(), build.id.as_str().into());
            document.insert("$createdAt".to_owned(), build.created_at.as_str().into());
            document.insert(
                "resourceType".to_owned(),
                if legacy_function { "".to_owned() } else { format!("{kind}s") }.into(),
            );
            let document = literal(&serde_json::to_string(&document)?);
            let runtime_metadata =
                Map::from_iter(["providerRepositoryId", "providerRootDirectory"].into_iter().filter_map(|field| {
                    build.profile.get(field).and_then(Value::as_str).map(|value| (field.to_owned(), Value::from(value)))
                }));
            let runtime_metadata = literal(&serde_json::to_string(&runtime_metadata)?);
            statements.push(format!(
                "INSERT INTO platform_compute_deployments(
                     project_id,id,resource_kind,resource_id,resource_sequence,source_sequence,created_at_ms,provider_branch,installation_id,status,adapter,fallback_file,document,build_started_at_ms,build_ended_at_ms,runtime_metadata
                 ) VALUES ({project},{build_id},'{kind}',{resource_id},{resource_sequence},{build_sequence},{created_at},{branch},{installation},{status},{adapter},{fallback},{document},{started},{ended},{runtime_metadata})
                 ON CONFLICT(project_id,id) DO UPDATE SET
                     resource_id=CASE WHEN resource_id=excluded.resource_id AND resource_kind=excluded.resource_kind
                         AND resource_sequence=excluded.resource_sequence AND source_sequence=excluded.source_sequence
                         THEN resource_id ELSE NULL END,
                     created_at_ms=excluded.created_at_ms,provider_branch=excluded.provider_branch,
                     installation_id=excluded.installation_id,status=excluded.status,adapter=excluded.adapter,
                     fallback_file=excluded.fallback_file,document=excluded.document,
                     build_started_at_ms=excluded.build_started_at_ms,build_ended_at_ms=excluded.build_ended_at_ms,
                     runtime_metadata=excluded.runtime_metadata;"
            ));
        }
    }
    for statement in statements {
        writeln!(output, "{statement}")?;
    }
    output.flush()?;
    Ok(())
}

fn kind(value: &str) -> Option<&'static str> {
    match value {
        "functions" | "function" => Some("function"),
        "sites" | "site" => Some("site"),
        _ => None,
    }
}

pub(crate) fn sequence(value: &Sequence) -> Option<String> {
    match value {
        Sequence::Integer(value) if *value > 0 => Some(value.to_string()),
        Sequence::Text(value)
            if (1..=128).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_alphanumeric()) =>
        {
            let numeric = value.bytes().all(|byte| byte.is_ascii_digit());
            if numeric {
                let value = value.trim_start_matches('0');
                (!value.is_empty()).then(|| value.to_owned())
            } else {
                Some(value.to_owned())
            }
        }
        _ => None,
    }
}

pub(crate) fn id(value: &str) -> bool {
    value.len() <= 36
        && value.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

pub(crate) fn variable_sql(
    project_id: &str,
    kind: &str,
    resource: &str,
    generation: &str,
    items: &[Value],
    variables: &mut BTreeSet<(String, String)>,
) -> Result<Vec<String>> {
    let mut statements = Vec::new();
    let project = literal(project_id);
    let resource_id = literal(resource);
    let resource_sequence = literal(generation);
    let context = format!("{kind}/{resource}/{generation}");
    for item in items {
        let variable_id = item["$id"].as_str().filter(|value| id(value)).ok_or("invalid variable ID")?;
        let key = item["key"]
            .as_str()
            .filter(|key| !key.is_empty() && key.len() <= 255 && !key.contains('\0'))
            .ok_or("invalid variable key")?;
        if !variables.insert((project_id.to_owned(), variable_id.to_owned()))
            || item.get("resourceId").and_then(Value::as_str).is_some_and(|id| id != resource)
            || item.get("resourceType").and_then(Value::as_str).is_some_and(|owner| owner != kind)
        {
            return Err("variable is repeated or belongs to another resource".into());
        }
        let plain = match item.get("encryptedValue").filter(|value| !value.is_null()) {
            Some(encoded) => Some(secrets::decoded_text(encoded).map_err(|_| "variable could not be decrypted")?),
            None => item["value"].as_str().map(str::to_owned),
        };
        let secret = match item.get("secret") {
            None | Some(Value::Bool(false) | Value::Null) => false,
            Some(Value::Bool(true)) => true,
            _ => return Err("invalid secret variable flag".into()),
        };
        let sealed = if secret {
            plain
                .as_deref()
                .map(|value| secrets::seal(project_id, &context, "compute-variable", variable_id, value))
                .transpose()?
                .map_or_else(|| "NULL".to_owned(), |sealed| literal(&sealed))
        } else {
            "NULL".to_owned()
        };
        let value =
            if secret { "NULL".to_owned() } else { literal(plain.as_deref().ok_or("visible variable has no value")?) };
        let row_id = literal(variable_id);
        let key = literal(key);
        let description = literal(item["description"].as_str().unwrap_or_default());
        let created = literal(item["$createdAt"].as_str().unwrap_or_default());
        let updated = literal(item["$updatedAt"].as_str().unwrap_or_default());
        let secret = u8::from(secret);
        statements.push(format!(
            "INSERT INTO platform_compute_variables(project_id,resource_kind,resource_id,resource_sequence,id,key,description,secret,value,sealed,created_at,updated_at)
             VALUES ({project},'{kind}',{resource_id},{resource_sequence},{row_id},{key},{description},{secret},{value},{sealed},{created},{updated})
             ON CONFLICT(project_id,id) DO UPDATE SET resource_id=CASE WHEN
                 (resource_kind,resource_id,resource_sequence)=(excluded.resource_kind,excluded.resource_id,excluded.resource_sequence)
                 THEN resource_id ELSE NULL END,
                 key=excluded.key,description=excluded.description,secret=excluded.secret,value=excluded.value,
                 sealed=CASE WHEN excluded.secret=1 THEN coalesce(excluded.sealed,sealed) END,
                 created_at=excluded.created_at,updated_at=excluded.updated_at,revision=lower(hex(randomblob(16)));"
        ));
    }
    Ok(statements)
}
