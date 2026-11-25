//! Seal the SMTP and LDAP passwords that predate the at-rest envelope (P-06).
//!
//! The worker keeps a project credential in a sibling field so the clear slot
//! can stay empty (`platform_project_plaintext_secrets` in migration `0141`):
//!
//! ```text
//! smtp.password      -> smtp.sealedPassword      AAD (project,"","project-metadata","smtp.password")
//! ldap.bindPassword  -> ldap.sealedBindPassword  AAD (project,"","project-metadata","ldap.bindPassword")
//! ```
//!
//! Input is JSONL, one row per project, in the shape a D1 dump produces:
//!
//! ```text
//! {"id":"<project>","project_metadata":"{\"smtp\":{\"password\":\"…\"}}"}
//! ```
//!
//! `{"projectId":"<project>","metadata":{…}}` is accepted too.
//!
//! Output is SQL for `wrangler d1 execute --file`, one `UPDATE` per row that
//! still holds a clear value or an envelope at an older key version. The update
//! is guarded by the row's `$updatedAt` stamp, never by the stored metadata
//! itself: the clear value must not appear in the generated file or its logs.
//! A row without the stamp is updated unguarded and marked as such.
//!
//! The command is idempotent: a row sealed at the current version emits nothing.
//! `sealed:unavailable` is preserved, a malformed envelope is refused instead of
//! being dropped, and a missing or placeholder instance key aborts the command
//! before any SQL is printed.
//!
//! Rotation: `_APP_OPENSSL_KEY_CURRENT` selects the version written; an older
//! value is opened with `_APP_OPENSSL_KEY_V<version>` and resealed, so running
//! the command after bumping the current version rotates these fields.

use std::collections::BTreeSet;
use std::env;
use std::io::{BufRead, Write};

use serde_json::{Map, Value};
use utopia_auth::secrets::{Sealed, associated_data};

use crate::{Result, projects::literal};

const PURPOSE: &str = "project-metadata";

/// Placeholder for a credential an import could not carry. Not an envelope.
const SEALED_UNAVAILABLE: &str = "sealed:unavailable";

/// Keys shipped in `.env` examples that must never protect stored data.
const PLACEHOLDERS: &[&str] = &["your-secret-key"];

struct Field {
    /// Associated-data name and the ledger row's `field`.
    name: &'static str,
    /// Metadata section that owns the value.
    section: &'static str,
    /// Clear slot written before this migration.
    clear: &'static str,
    /// Sealed slot written by the backfill and, from now on, by the worker.
    sealed: &'static str,
}

const FIELDS: [Field; 2] = [
    Field { name: "smtp.password", section: "smtp", clear: "password", sealed: "sealedPassword" },
    Field { name: "ldap.bindPassword", section: "ldap", clear: "bindPassword", sealed: "sealedBindPassword" },
];

pub fn write_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    let mut statements = Vec::new();
    let mut projects = BTreeSet::new();
    for (index, raw) in input.lines().enumerate() {
        let line = index + 1;
        let raw = raw?;
        if raw.trim().is_empty() {
            continue;
        }
        let (project, metadata) = parse_row(line, &raw)?;
        if !projects.insert(project.clone()) {
            return Err(format!("project secrets record {line}: duplicate project ID").into());
        }
        let before = metadata.clone();
        let mut fields = Vec::new();
        let metadata = prepare(line, &project, metadata, &mut fields)?;
        if metadata == before {
            continue;
        }
        let encoded =
            serde_json::to_string(&metadata).map_err(|_| format!("project secrets record {line}: metadata"))?;
        if encoded.contains('\0') || project.contains('\0') {
            return Err(format!("project secrets record {line}: metadata contains a NUL byte").into());
        }
        let comment = fields.join(",");
        match metadata.get("$updatedAt").and_then(Value::as_str) {
            Some(stamp) => statements.push(format!(
                "-- {project}: sealed {comment}\nUPDATE platform_projects SET project_metadata={} WHERE id={} AND json_extract(project_metadata,'$.$updatedAt')={};",
                literal(&encoded),
                literal(&project),
                literal(stamp)
            )),
            None => statements.push(format!(
                "-- {project}: sealed {comment} (unguarded: no $updatedAt stamp)\nUPDATE platform_projects SET project_metadata={} WHERE id={};",
                literal(&encoded),
                literal(&project)
            )),
        }
    }
    for statement in statements {
        writeln!(output, "{statement}")?;
    }
    output.flush()?;
    Ok(())
}

fn parse_row(line: usize, raw: &str) -> Result<(String, Map<String, Value>)> {
    let record: Map<String, Value> =
        serde_json::from_str(raw).map_err(|error| format!("project secrets record {line}: invalid JSON: {error}"))?;
    let project = match record.get("id").or_else(|| record.get("projectId")) {
        Some(Value::String(project)) if !project.is_empty() && !project.contains('\0') => project.clone(),
        _ => return Err(format!("project secrets record {line}: a project ID is required").into()),
    };
    match record.get("project_metadata").or_else(|| record.get("metadata")) {
        Some(Value::String(text)) => {
            let metadata = serde_json::from_str(text)
                .map_err(|_| format!("project secrets record {line}: project_metadata is not JSON"))?;
            match metadata {
                Value::Object(metadata) => Ok((project, metadata)),
                _ => Err(format!("project secrets record {line}: project_metadata is not an object").into()),
            }
        }
        Some(Value::Object(metadata)) => Ok((project, metadata.clone())),
        _ => Err(format!("project secrets record {line}: project_metadata is required").into()),
    }
}

/// Seal every clear value and reseal every older envelope. Returns the metadata
/// document to write; `fields` receives the names that changed for the comment.
fn prepare(
    line: usize,
    project: &str,
    mut metadata: Map<String, Value>,
    fields: &mut Vec<&'static str>,
) -> Result<Map<String, Value>> {
    let current = current_version(line)?;
    for field in &FIELDS {
        let Some(section) = metadata.get_mut(field.section) else { continue };
        let Some(section) = section.as_object_mut() else {
            return Err(format!("project secrets record {line}: {} is not an object", field.section).into());
        };
        let mut clear = None;
        match section.remove(field.clear) {
            None | Some(Value::Null) => {}
            Some(Value::String(value)) if value.is_empty() => {}
            Some(Value::String(value)) if value == SEALED_UNAVAILABLE => {
                // Mark the field unusable only if no sealed value already exists:
                // a usable envelope wins over a stale placeholder.
                if section.get(field.sealed).and_then(Value::as_str).is_none_or(str::is_empty) {
                    section.insert(field.sealed.to_owned(), Value::String(value));
                    fields.push(field.name);
                }
            }
            Some(Value::String(value)) if is_sealed(&value) => {
                return Err(format!(
                    "project secrets record {line}: {} already holds an envelope; move it to {}",
                    field.name, field.sealed
                )
                .into());
            }
            Some(Value::String(value)) => clear = Some(value),
            Some(_) => return Err(format!("project secrets record {line}: {} is not a string", field.name).into()),
        }
        if let Some(value) = clear {
            section.insert(field.sealed.to_owned(), Value::String(seal(project, field.name, &value, line)?));
            fields.push(field.name);
        }
        let Some(sealed) = section.get(field.sealed) else { continue };
        let Value::String(sealed) = sealed else {
            return Err(format!("project secrets record {line}: {} is not a string", field.sealed).into());
        };
        if sealed.is_empty() || sealed == SEALED_UNAVAILABLE {
            continue;
        }
        let Some(rotated) = inspect(project, field.name, current, sealed, line)? else { continue };
        section.insert(field.sealed.to_owned(), Value::String(rotated));
        if !fields.contains(&field.name) {
            fields.push(field.name);
        }
    }
    Ok(metadata)
}

/// Authenticate a stored envelope with its record identity.
///
/// Returns `Some(value)` when it names an older key version and was resealed;
/// `None` when it already uses the current version. A wrong key, a wrong
/// project/field binding, a tampered value or a version newer than the current
/// key are errors: the backfill refuses the row instead of skipping it.
fn inspect(project: &str, field: &str, current: u32, value: &str, line: usize) -> Result<Option<String>> {
    let sealed: Sealed = serde_json::from_str(value)
        .map_err(|_| format!("project secrets record {line}: {field} is neither an envelope nor sealed:unavailable"))?;
    if sealed.version == 0 {
        return Err(format!("project secrets record {line}: {field} names key version 0").into());
    }
    if sealed.version > current {
        return Err(format!(
            "project secrets record {line}: {field} names key version {} but _APP_OPENSSL_KEY_CURRENT is {current}",
            sealed.version
        )
        .into());
    }
    let context = associated_data(project, "", PURPOSE, field);
    let opened = sealed
        .open(&key(sealed.version, line)?, &context)
        .ok_or_else(|| format!("project secrets record {line}: {field} could not be opened with its key version"))?;
    if sealed.version == current {
        return Ok(None);
    }
    let resealed = Sealed::seal(current, &key(current, line)?, &context, &opened)
        .ok_or_else(|| format!("project secrets record {line}: {field} could not be resealed"))?;
    Ok(Some(
        serde_json::to_string(&resealed)
            .map_err(|_| format!("project secrets record {line}: {field} could not be encoded"))?,
    ))
}

fn seal(project: &str, field: &str, value: &str, line: usize) -> Result<String> {
    let version = current_version(line)?;
    let context = associated_data(project, "", PURPOSE, field);
    let sealed = Sealed::seal(version, &key(version, line)?, &context, value.as_bytes())
        .ok_or_else(|| format!("project secrets record {line}: {field} could not be sealed"))?;
    Ok(serde_json::to_string(&sealed)?)
}

fn current_version(line: usize) -> Result<u32> {
    match env::var("_APP_OPENSSL_KEY_CURRENT") {
        Ok(value) => match value.parse::<u32>() {
            Ok(version) if version > 0 => Ok(version),
            _ => Err(format!(
                "project secrets record {line}: _APP_OPENSSL_KEY_CURRENT is not a positive whole number"
            )
            .into()),
        },
        Err(_) => Ok(1),
    }
}

fn key(version: u32, line: usize) -> Result<String> {
    env::var(format!("_APP_OPENSSL_KEY_V{version}"))
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty() && !PLACEHOLDERS.contains(&value.as_str()))
        .ok_or_else(|| {
            format!("project secrets record {line}: _APP_OPENSSL_KEY_V{version} is missing or a placeholder").into()
        })
}

fn is_sealed(value: &str) -> bool {
    serde_json::from_str::<Sealed>(value).is_ok_and(|sealed| sealed.version > 0)
}