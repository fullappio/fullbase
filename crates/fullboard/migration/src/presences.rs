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
        if presence.status.as_ref().is_some_and(|status| status.is_empty() || status.len() > 2048 || status.contains('\0'))
        {
            return Err(invalid("presence status must be between 1 and 2048 bytes").into());
        }
        if presence.permissions.len() > 100 || presence.permissions.iter().any(|permission| !permission_string(permission)) {
            return Err(invalid("invalid presence permission").into());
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

fn permission_string(value: &str) -> bool {
    let Some((kind, role)) = value.split_once('(').and_then(|(kind, rest)| rest.strip_suffix(')').map(|role| (kind, role)))
    else {
        return false;
    };
    // The database grammar quotes the role: `read("any")`, `write("team:one/member")`.
    let Some(role) = role.strip_prefix('"').and_then(|role| role.strip_suffix('"')) else {
        return false;
    };
    matches!(kind, "read" | "update" | "delete" | "write")
        && !role.is_empty()
        && role.len() <= 256
        && !role.contains(['"', '\0', '\n', '\r'])
}

/// Presence projection shared by the reference and candidate parity harness.
///
/// The reference removes its storage attributes from the response, but historical rows and
/// event payloads can still carry internal fields (`$sequence`, `hostname`, `connections`, …).
/// Comparing only the published contract, with permissions in a stable order, keeps the diff
/// on the fields both implementations promise instead of on storage details.
pub fn contract_view(presence: &Value) -> Result<Value> {
    let Some(mut view) = presence.as_object().cloned() else {
        return Err("presence payload is not an object".into());
    };
    for attribute in ["$sequence", "$collection", "$tenant", "hostname", "permissionsHash", "userInternalId"] {
        view.remove(attribute);
    }
    if let Some(Value::Array(permissions)) = view.get_mut("$permissions") {
        if permissions.iter().all(Value::is_string) {
            permissions.sort_by(|left, right| left.as_str().cmp(&right.as_str()));
        }
    }
    Ok(Value::Object(view))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contract_view_strips_internal_attributes_and_orders_permissions() {
        let presence = json!({
            "$id": "presence", "$sequence": 3, "$collection": "presences", "hostname": "worker-1",
            "$permissions": ["update(\"user:one\")", "read(\"any\")"], "userId": "one",
            "source": "rest", "status": "online", "expiresAt": "2099-01-01T00:00:00.000+00:00",
        });
        let view = contract_view(&presence).unwrap();
        assert_eq!(view["$id"], json!("presence"));
        assert_eq!(view["$permissions"], json!(["read(\"any\")", "update(\"user:one\")"]));
        assert!(view.get("$sequence").is_none());
        assert!(view.get("hostname").is_none());
    }

    #[test]
    fn permission_strings_follow_the_database_grammar() {
        assert!(permission_string("read(\"any\")"));
        assert!(permission_string("write(\"team:one/member\")"));
        assert!(!permission_string("read(any)"));
        assert!(!permission_string("execute(\"any\")"));
        assert!(!permission_string("read(\"\")"));
    }
}
