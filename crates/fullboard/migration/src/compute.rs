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
        let mut document = compute_models::document(kind, &resource.profile);
        document.insert("$id".to_owned(), resource.id.as_str().into());
        if let Some(timeout) = resource.timeout {
            document.insert("timeout".to_owned(), timeout.into());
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
            statements.push(format!(
                "INSERT INTO platform_compute_deployments(
                     project_id,id,resource_kind,resource_id,resource_sequence,source_sequence,created_at_ms,provider_branch,installation_id,status,adapter,fallback_file,document,build_started_at_ms,build_ended_at_ms
                 ) VALUES ({project},{build_id},'{kind}',{resource_id},{resource_sequence},{build_sequence},{created_at},{branch},{installation},{status},{adapter},{fallback},{document},{started},{ended})
                 ON CONFLICT(project_id,id) DO UPDATE SET
                     resource_id=CASE WHEN resource_id=excluded.resource_id AND resource_kind=excluded.resource_kind
                         AND resource_sequence=excluded.resource_sequence AND source_sequence=excluded.source_sequence
                         THEN resource_id ELSE NULL END,
                     created_at_ms=excluded.created_at_ms,provider_branch=excluded.provider_branch,
                     installation_id=excluded.installation_id,status=excluded.status,adapter=excluded.adapter,
                     fallback_file=excluded.fallback_file,document=excluded.document,
                     build_started_at_ms=excluded.build_started_at_ms,build_ended_at_ms=excluded.build_ended_at_ms;"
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
