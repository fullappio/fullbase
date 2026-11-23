use std::{
    collections::HashSet,
    io::{BufRead, Write},
};

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::{
    Result,
    databases::{Sequence, parse_sequence},
    projects::{literal, timestamp},
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Export {
    project_id: String,
    rule: Rule,
    certificate: Option<Certificate>,
    cloudflare_hostname_id: Option<String>,
    #[serde(default)]
    edge_routing_enabled: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rule {
    #[serde(rename = "$id")]
    id: String,
    #[serde(rename = "$sequence")]
    sequence: Option<Sequence>,
    #[serde(rename = "$createdAt")]
    created_at: String,
    #[serde(rename = "$updatedAt")]
    updated_at: String,
    project_id: Option<String>,
    project_internal_id: Option<Sequence>,
    domain: String,
    #[serde(rename = "type")]
    kind: String,
    trigger: Option<String>,
    redirect_url: Option<String>,
    redirect_status_code: Option<u16>,
    deployment_id: Option<String>,
    deployment_resource_type: Option<String>,
    deployment_resource_id: Option<String>,
    deployment_vcs_provider_branch: Option<String>,
    status: String,
    logs: Option<String>,
    #[serde(default)]
    records: Vec<Map<String, Value>>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Certificate {
    logs: Option<String>,
    renew_date: Option<String>,
    expire_date: Option<String>,
    status: Option<String>,
}

pub fn write_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    let mut statements = Vec::new();
    let mut domains = HashSet::new();
    let mut ids = HashSet::new();
    let mut cloudflare_ids = HashSet::new();
    for (index, line) in input.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let invalid = |reason| format!("proxy rule record {}: {reason}", index + 1);
        let Export { project_id, rule, certificate, cloudflare_hostname_id, edge_routing_enabled } =
            serde_json::from_str(&line).map_err(|_| invalid("invalid export JSON"))?;
        let cloudflare_id = cloudflare_hostname_id.map(|id| id.to_ascii_lowercase());
        if cloudflare_id.as_deref().is_some_and(|id| {
            !cloudflare_uuid(id)
                || rule.extra.get("owner").and_then(Value::as_str) == Some("Appwrite")
                || !cloudflare_ids.insert(id.to_owned())
        }) {
            return Err(invalid("invalid, duplicate or inapplicable Cloudflare hostname ID").into());
        }
        let domain = rule.domain.to_ascii_lowercase();
        if !identifier(&project_id) || rule.project_id.as_ref().is_some_and(|owner| owner != &project_id) {
            return Err(invalid("invalid project or inconsistent project ownership").into());
        }
        if !identifier(&rule.id)
            || !ids.insert(rule.id.clone())
            || !valid_domain(&domain)
            || !domains.insert(domain.clone())
        {
            return Err(invalid("invalid or duplicate rule ID or domain").into());
        }
        if !matches!(rule.kind.as_str(), "api" | "redirect" | "deployment")
            || !matches!(rule.status.as_str(), "created" | "unverified" | "verifying" | "verified")
            || (edge_routing_enabled && rule.status != "verified")
        {
            return Err(invalid("invalid rule type, verification state or routing activation").into());
        }
        let resource_type = rule.deployment_resource_type.as_deref().filter(|kind| !kind.is_empty());
        if resource_type.is_some_and(|kind| !matches!(kind, "function" | "site")) {
            return Err(invalid("invalid deployment resource type").into());
        }
        let redirect = rule.redirect_url.as_deref().unwrap_or_default();
        let redirect_code = rule.redirect_status_code.unwrap_or(301);
        if rule.kind == "redirect"
            && (!matches!(redirect_code, 301 | 302 | 307 | 308)
                || redirect.bytes().any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace())
                || !redirect.split_once("://").is_some_and(|(protocol, target)| {
                    matches!(protocol.to_ascii_lowercase().as_str(), "http" | "https") && !target.is_empty()
                }))
        {
            return Err(invalid("invalid redirect URL or status code").into());
        }
        let sequence = parse_sequence(&rule.sequence).map_err(|_| invalid("invalid historical order"))?;
        if sequence.is_some_and(|sequence| sequence <= 0) {
            return Err(invalid("historical order must be positive").into());
        }
        let project_sequence =
            parse_sequence(&rule.project_internal_id).map_err(|_| invalid("invalid project sequence"))?;
        if project_sequence.is_some_and(|sequence| sequence <= 0) {
            return Err(invalid("project sequence must be positive").into());
        }
        let created = timestamp(&rule.created_at).map_err(|_| invalid("invalid creation date"))?;
        timestamp(&rule.updated_at).map_err(|_| invalid("invalid update date"))?;

        let certificate =
            certificate.unwrap_or(Certificate { logs: None, renew_date: None, expire_date: None, status: None });
        let logs = certificate.logs.filter(|logs| !logs.is_empty() && logs != "0").or(rule.logs).unwrap_or_default();
        let records: Vec<_> = rule.records.into_iter().map(public_dns_record).collect();
        let document = json!({
            "$id": rule.id, "$createdAt": rule.created_at, "$updatedAt": rule.updated_at,
            "domain": domain, "type": rule.kind, "trigger": rule.trigger.unwrap_or_default(),
            "redirectUrl": redirect, "redirectStatusCode": redirect_code,
            "deploymentId": rule.deployment_id.unwrap_or_default(),
            "deploymentResourceType": resource_type,
            "deploymentResourceId": rule.deployment_resource_id.unwrap_or_default(),
            "deploymentVcsProviderBranch": rule.deployment_vcs_provider_branch.unwrap_or_default(),
            "status": rule.status, "logs": logs,
            "renewAt": certificate.renew_date.unwrap_or_default(),
            "expireAt": certificate.expire_date.unwrap_or_default(),
            "certificateStatus": certificate.status.unwrap_or_default(), "records": records,
        });
        let mut metadata = Map::new();
        for key in ["deploymentResourceInternalId", "deploymentInternalId", "certificateId", "owner", "region"] {
            if let Some(value @ Value::String(_)) = rule.extra.get(key) {
                metadata.insert(key.to_owned(), value.clone());
            }
        }
        if let Some(sequence) = sequence {
            metadata.insert("$sequence".to_owned(), json!(sequence));
        }
        if let Some(id) = &cloudflare_id {
            metadata.insert("nativeHostname".to_owned(), json!(1));
            metadata.insert("cloudflareHostnameId".to_owned(), json!(id));
        }
        let project = literal(&project_id);
        let owner = if let Some(sequence) = project_sequence {
            let sequence = literal(&sequence.to_string());
            metadata.insert("projectInternalId".to_owned(), json!(project_sequence));
            format!(
                "(SELECT id FROM platform_projects WHERE id={project} AND json_extract(project_metadata,'$.sourceSequence')={sequence})"
            )
        } else {
            project
        };
        let sql = format!(
            "INSERT INTO platform_proxy_rules(project_id,id,domain,route_enabled,metadata,document)
             VALUES ({owner},{},{},{},{},{})
             ON CONFLICT(id) DO UPDATE SET
               project_id=CASE WHEN project_id=excluded.project_id THEN project_id ELSE NULL END,
               domain=CASE WHEN domain=excluded.domain THEN domain ELSE NULL END,
               route_enabled=CASE WHEN EXISTS (
                 SELECT 1 FROM platform_proxy_hostnames h WHERE h.domain=excluded.domain
               ) THEN 0 ELSE excluded.route_enabled END,
               metadata=excluded.metadata,document=excluded.document;",
            literal(&rule.id),
            literal(&domain),
            u8::from(edge_routing_enabled && cloudflare_id.is_none()),
            literal(&serde_json::to_string(&metadata)?),
            literal(&document.to_string()),
        );
        if sql.len() > 100_000 {
            return Err(invalid("SQL statement exceeds 100000 bytes after escaping").into());
        }
        statements.push(((sequence.is_none(), sequence, created, rule.id), sql));
    }
    statements.sort_by(|a, b| a.0.cmp(&b.0));
    for (_, statement) in statements {
        writeln!(output, "{statement}")?;
    }
    output.flush()?;
    Ok(())
}

fn cloudflare_uuid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

fn public_dns_record(mut raw: Map<String, Value>) -> Value {
    let mut record = Map::new();
    for key in ["$id", "$createdAt", "$updatedAt", "type", "name", "expected", "status", "message"] {
        let value = raw.remove(key).filter(Value::is_string).unwrap_or_else(|| json!(""));
        record.insert(key.to_owned(), value);
    }
    let current =
        raw.remove("current").filter(|value| value.as_array().is_some_and(|items| items.iter().all(Value::is_string)));
    record.insert("current".to_owned(), current.unwrap_or_else(|| json!([])));
    record.insert(
        "required".to_owned(),
        raw.remove("required").filter(Value::is_boolean).unwrap_or_else(|| json!(false)),
    );
    Value::Object(record)
}

fn identifier(value: &str) -> bool {
    (1..=36).contains(&value.len())
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn valid_domain(value: &str) -> bool {
    value.len() <= 253
        && value.split_once('.').is_some()
        && value.parse::<std::net::IpAddr>().is_err()
        && value.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}
