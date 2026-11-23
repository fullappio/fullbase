use std::collections::BTreeMap;
use std::io::{BufRead, Write};

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::{
    Result,
    projects::{literal, timestamp},
    users::secrets::decoded_text,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    project_id: String,
    device: Document,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Document {
    #[serde(rename = "$id")]
    id: String,
    #[serde(rename = "$createdAt")]
    created_at: String,
    #[serde(rename = "$updatedAt")]
    updated_at: String,
    secret: Value,
    expire: String,
    active_session_id: Option<String>,
    #[serde(flatten)]
    fields: Map<String, Value>,
}

pub fn write_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    let mut records = BTreeMap::new();
    for (index, raw) in input.lines().enumerate() {
        let line = raw?;
        if line.trim().is_empty() {
            continue;
        }
        let record = index + 1;
        let field_error = |field| format!("device record {record}: invalid {field}");
        let Record { project_id, device } = serde_json::from_str(&line).map_err(|_| field_error("document"))?;
        let Document { id, created_at, updated_at, secret, expire, active_session_id, mut fields } = device;
        if project_id.is_empty() || id.is_empty() || project_id.contains('\0') || id.contains('\0') {
            return Err(field_error("project or device identifier").into());
        }
        let digest = decoded_text(&secret).map_err(|_| field_error("historical secret digest"))?;
        if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(field_error("SHA-256 digest").into());
        }
        let created = timestamp(&created_at).map_err(|_| field_error("creation timestamp"))?;
        let updated = timestamp(&updated_at).map_err(|_| field_error("update timestamp"))?;
        let expiry = timestamp(&expire).map_err(|_| field_error("expiration timestamp"))?;
        let active = active_session_id.unwrap_or_default();
        if active.contains('\0') {
            return Err(field_error("active session identifier").into());
        }
        fields.retain(|key, _| {
            matches!(
                key.as_str(),
                "userAgent"
                    | "ip"
                    | "countryCode"
                    | "osCode"
                    | "osName"
                    | "osVersion"
                    | "clientType"
                    | "clientCode"
                    | "clientName"
                    | "clientVersion"
                    | "clientEngine"
                    | "clientEngineVersion"
                    | "deviceName"
                    | "deviceBrand"
                    | "deviceModel"
            )
        });
        if fields.values().any(|value| !value.is_null() && !value.is_string()) {
            return Err(field_error("client metadata").into());
        }
        let metadata = Value::Object(fields).to_string();
        if records
            .insert((project_id, id), (digest.to_ascii_lowercase(), created, updated, expiry, active, metadata))
            .is_some()
        {
            return Err(field_error("duplicate device identifier").into());
        }
    }

    for ((project, id), (digest, created, updated, expiry, active, metadata)) in records {
        let [project, id, digest, metadata, active] =
            [project, id, digest, metadata, active].map(|value| literal(&value));
        writeln!(output, "INSERT INTO platform_auth_devices
            (project_id,id,secret_digest,created_at_ms,updated_at_ms,expires_at_ms,active_user_id,active_session_id,client_metadata)
            VALUES ({project},{id},{digest},{created},{updated},{expiry},NULL,NULL,{metadata})
            ON CONFLICT(project_id,id) DO UPDATE SET secret_digest=excluded.secret_digest,
               created_at_ms=excluded.created_at_ms,updated_at_ms=excluded.updated_at_ms,expires_at_ms=excluded.expires_at_ms,
               active_user_id=NULL,active_session_id=NULL,client_metadata=excluded.client_metadata;")?;
        writeln!(output, "UPDATE platform_auth_devices SET active_user_id=(SELECT min(user_id) FROM platform_sessions
                WHERE project_id={project} AND device_id={id} AND id={active}),
                active_session_id={active}
            WHERE project_id={project} AND id={id} AND {active}<>''
                AND (SELECT count(*) FROM platform_sessions WHERE project_id={project} AND device_id={id} AND id={active})=1;")?;
    }
    output.flush()?;
    Ok(())
}
