use std::{
    collections::BTreeSet,
    io::{BufRead, Write},
};

use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{Result, compute, databases::Sequence, projects::literal};

const SQL_STATEMENT_BYTES: usize = 100_000;
const MAX_PERMISSIONS: usize = 100;
const MAX_PERMISSION_BYTES: usize = 256;
const MAX_TRIGGER_BYTES: usize = 255;
const MAX_PATH_BYTES: usize = 4096;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    project_id: String,
    log: Log,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Log {
    #[serde(rename = "$id")]
    id: String,
    #[serde(rename = "$createdAt")]
    created_at: String,
    #[serde(rename = "$updatedAt")]
    updated_at: Option<String>,
    #[serde(rename = "$sequence")]
    sequence: Option<Sequence>,
    #[serde(rename = "$permissions", default)]
    permissions: Vec<String>,
    resource_id: String,
    resource_type: String,
    resource_internal_id: Sequence,
    #[serde(default)]
    deployment_id: String,
    #[serde(default)]
    trigger: String,
    status: String,
    #[serde(default)]
    request_method: String,
    #[serde(default)]
    request_path: String,
    #[serde(default)]
    request_headers: Vec<Header>,
    #[serde(default)]
    response_status_code: u16,
    #[serde(default)]
    response_headers: Vec<Header>,
    #[serde(default)]
    duration: f64,
    #[serde(default)]
    logs: String,
    #[serde(default)]
    errors: String,
    scheduled_at: Option<String>,
}

#[derive(Deserialize)]
struct Header {
    name: String,
    value: Value,
}

fn format_header(value: &Value) -> String {
    match value {
        Value::Array(values) => values.iter().map(format_header).collect::<Vec<_>>().join(", "),
        Value::String(text) => text.clone(),
        Value::Number(_) | Value::Bool(_) => value.to_string(),
        _ => String::new(),
    }
}

fn headers(values: &[Header], allowed: &[&str]) -> Vec<Value> {
    values
        .iter()
        .filter(|header| allowed.iter().any(|name| header.name.eq_ignore_ascii_case(name)))
        .map(|header| json!({"name":header.name,"value":format_header(&header.value)}))
        .collect()
}

pub fn write_sql(input: impl BufRead, output: impl Write) -> Result<()> {
    write_compute_logs(input, output, "sites", "platform_site_logs", "site")
}

pub fn write_functions_sql(input: impl BufRead, output: impl Write) -> Result<()> {
    write_compute_logs(input, output, "functions", "platform_function_executions", "function")
}

fn write_compute_logs(
    input: impl BufRead,
    mut output: impl Write,
    kind: &str,
    table: &str,
    resource: &str,
) -> Result<()> {
    let mut identities = BTreeSet::new();
    let mut statements = Vec::new();
    for (index, line) in input.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let invalid = || format!("{kind} log record {}: invalid export", index + 1);
        let Record { project_id, log } = serde_json::from_str::<Record>(&line).map_err(|_| invalid())?;
        if ![&project_id, &log.id, &log.resource_id].into_iter().all(|value| compute::id(value))
            || (!log.deployment_id.is_empty() && !compute::id(&log.deployment_id))
            || log.resource_type != kind
            || !matches!(log.status.as_str(), "waiting" | "processing" | "completed" | "failed" | "scheduled")
            || !log.duration.is_finite()
            || log.duration < 0.0
            || log.response_status_code > 599
            || !identities.insert((project_id.clone(), log.id.clone()))
            || log.permissions.len() > MAX_PERMISSIONS
            || log.permissions.iter().any(|permission| {
                permission.is_empty() || !valid_text(permission, MAX_PERMISSION_BYTES)
            })
            || !valid_text(&log.trigger, MAX_TRIGGER_BYTES)
            || !valid_method(&log.request_method)
            || !valid_text(&log.request_path, MAX_PATH_BYTES)
        {
            return Err(invalid().into());
        }
        let resource_sequence = compute::sequence(&log.resource_internal_id).ok_or_else(invalid)?;
        let created_at = parse_date(&log.created_at).map_err(|_| invalid())?;
        let updated_at = parse_date(log.updated_at.as_deref().unwrap_or(&log.created_at)).map_err(|_| invalid())?;
        let scheduled_at = log
            .scheduled_at
            .as_deref()
            .filter(|date| !date.is_empty())
            .map(parse_date)
            .transpose()
            .map_err(|_| invalid())?;
        let sequence = match &log.sequence {
            Some(sequence) => {
                compute::sequence(sequence).and_then(|value| value.parse::<i64>().ok()).ok_or_else(invalid)?
            }
            None => created_at.timestamp_micros(),
        };
        let document = json!({
            "$id":log.id,"$createdAt":stamp(created_at),"$updatedAt":stamp(updated_at),
            "$permissions":log.permissions,
            "resourceId":log.resource_id,"resourceType":kind,"deploymentId":log.deployment_id,"trigger":log.trigger,
            "status":log.status,"requestMethod":log.request_method,"requestPath":log.request_path,
            "requestHeaders":headers(&log.request_headers,&["content-type","agent","content-length","host","x-appwrite-client-ip"]),
            "responseStatusCode":log.response_status_code,"responseBody":"",
            "responseHeaders":headers(&log.response_headers,&["content-type","content-length"]),
            "logs":log.logs,"errors":log.errors,"duration":log.duration,"scheduledAt":scheduled_at.map(stamp)
        });
        let project = literal(&project_id);
        let resource_id = literal(&log.resource_id);
        let resource_sequence = literal(&resource_sequence);
        let id = literal(&log.id);
        let created = created_at.timestamp_millis();
        let document = literal(&document.to_string());
        let statement = format!(
            r#"INSERT INTO {table}(project_id,{resource}_id,{resource}_sequence,id,created_at_ms,source_order,response)
               VALUES ({project},{resource_id},{resource_sequence},{id},{created},{sequence},{document})
               ON CONFLICT(project_id,id) DO UPDATE SET
                 {resource}_sequence=CASE WHEN {resource}_sequence=excluded.{resource}_sequence
                                             AND {resource}_id=excluded.{resource}_id
                                          THEN {resource}_sequence ELSE NULL END,
                 response=CASE WHEN json_extract(excluded.response,'$."$updatedAt"')>=json_extract(response,'$."$updatedAt"')
                                 THEN excluded.response ELSE response END;"#
        );
        if statement.len() > SQL_STATEMENT_BYTES {
            return Err(format!(
                "{kind} log record {}: SQL statement exceeds {SQL_STATEMENT_BYTES} bytes after escaping",
                index + 1
            )
            .into());
        }
        statements.push(statement);
    }
    for statement in statements {
        writeln!(output, "{statement}")?;
    }
    Ok(())
}

fn stamp(date: DateTime<Utc>) -> String {
    date.to_rfc3339_opts(SecondsFormat::Millis, false)
}

fn parse_date(date: &str) -> std::result::Result<DateTime<Utc>, chrono::ParseError> {
    DateTime::parse_from_rfc3339(date).map(|date| date.with_timezone(&Utc))
}

fn valid_text(value: &str, max: usize) -> bool {
    value.len() <= max && !value.chars().any(char::is_control)
}

fn valid_method(value: &str) -> bool {
    value.is_empty() || matches!(value, "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS" | "HEAD")
}
