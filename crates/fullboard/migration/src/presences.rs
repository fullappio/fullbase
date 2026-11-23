use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::{BufRead, Write},
};

use crate::{
    Result,
    databases::{Sequence, parse_sequence},
    projects::{literal, timestamp},
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    project_id: String,
    presence: Presence,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Presence {
    #[serde(rename = "$id")]
    id: String,
    #[serde(rename = "$sequence")]
    sequence: Option<Sequence>,
    #[serde(rename = "$createdAt")]
    created_at: String,
    #[serde(rename = "$updatedAt")]
    updated_at: String,
    #[serde(rename = "$permissions")]
    permissions: Vec<String>,
    user_id: String,
    source: String,
    expires_at: String,
    status: Option<String>,
    #[serde(default)]
    metadata: Value,
}

pub fn write_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    let mut records = Vec::new();
    let mut ids = BTreeSet::new();
    let mut owners = BTreeSet::new();
    for (index, line) in input.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let invalid = |reason| format!("presence record {}: {reason}", index + 1);
        let Record { project_id, presence } = serde_json::from_str(&line).map_err(|_| invalid("invalid JSON"))?;
        if ![&project_id, &presence.id, &presence.user_id].into_iter().all(|value| identifier(value))
            || !ids.insert((project_id.clone(), presence.id.clone()))
            || !owners.insert((project_id.clone(), presence.user_id.clone()))
        {
            return Err(invalid("invalid or duplicate identity").into());
        }
        if !matches!(presence.source.as_str(), "rest" | "graphql" | "realtime") {
            return Err(invalid("unsupported presence source").into());
        }
        let sequence = parse_sequence(&presence.sequence).map_err(|_| invalid("invalid sequence"))?;
        if sequence.is_some_and(|sequence| sequence <= 0) {
            return Err(invalid("sequence must be positive").into());
        }
        let created = timestamp(&presence.created_at).map_err(|_| invalid("invalid creation date"))?;
        timestamp(&presence.updated_at).map_err(|_| invalid("invalid update date"))?;
        let expiry = timestamp(&presence.expires_at).map_err(|_| invalid("invalid expiry date"))?;
        let metadata = match presence.metadata {
            Value::Array(values) if values.is_empty() => json!({}),
            metadata @ (Value::Null | Value::Object(_)) => metadata,
            _ => return Err(invalid("metadata must be an object or null").into()),
        };
        let mut payload = json!({
            "$id":presence.id, "$createdAt":presence.created_at, "$updatedAt":presence.updated_at,
            "$permissions":presence.permissions, "userId":presence.user_id, "source":presence.source,
            "expiresAt":presence.expires_at, "metadata":metadata,
        });
        if let Some(status) = &presence.status {
            payload["status"] = json!(status);
        }
        records.push((
            project_id,
            sequence,
            created,
            presence.id,
            presence.user_id,
            expiry,
            serde_json::to_string(&payload)?,
        ));
    }
    records.sort_by(|a, b| (&a.0, a.1.is_none(), a.1, a.2, &a.3).cmp(&(&b.0, b.1.is_none(), b.1, b.2, &b.3)));
    for (index, (project, _, _, id, user, expiry, payload)) in records.into_iter().enumerate() {
        let generation = literal(&format!("presence-import-{index}"));
        let (project, id, user, payload) = (literal(&project), literal(&id), literal(&user), literal(&payload));
        let sql = format!(
            "INSERT INTO platform_presences (project_id,id,user_id,generation,revision,expires_at_ms,response)
             VALUES ({project},{id},{user},{generation},{generation},{expiry},{payload})
             ON CONFLICT(project_id,id) DO UPDATE SET user_id=excluded.user_id, generation=excluded.generation,
                 revision=excluded.revision, expires_at_ms=excluded.expires_at_ms, response=excluded.response;"
        );
        if sql.len() > 100_000 {
            return Err(format!("presence SQL statement {} exceeds 100000 bytes after escaping", index + 1).into());
        }
        writeln!(output, "{sql}")?;
    }
    output.flush()?;
    Ok(())
}

fn identifier(value: &str) -> bool {
    (1..=36).contains(&value.len())
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}
