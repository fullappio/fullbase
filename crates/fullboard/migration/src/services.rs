//! JSONL importers for the platform service tables added by migrations 0106-0119.
//!
//! Every command reads one JSON object per line from stdin and writes idempotent
//! `INSERT ... ON CONFLICT ... DO UPDATE` statements to stdout. The first key of
//! a line is the tenant, `projectId`; the remaining keys carry one resource (or
//! a resource plus its children) in the shape the reference API returns:
//!
//! ```text
//! webhooks-sql       {"projectId":"p","webhook":{...}}
//! videos-sql         {"projectId":"p","profile":{...}}
//!                    {"projectId":"p","video":{...},"renditions":[...],"renditionSegments":[...],
//!                     "captions":[...],"captionSegments":[...],"timelines":[...]}
//! migrations-sql     {"projectId":"p","migration":{...}}
//! reviews-sql        {"projectId":"p","installation":{...}}
//!                    {"projectId":"p","repository":{...}}
//!                    {"projectId":"p","review":{...},"findings":[...],"events":[...],"usage":[...]}
//!                    {"projectId":"p","learning":{...}}
//!                    {"projectId":"p","report":{...},"insights":[...]}
//! reports-sql        same report/insight shape as reviews-sql
//! notifications-sql  {"projectId":"console","notification":{...}}
//! usage-sql          {"projectId":"p","event":{...}}
//!                    {"projectId":"p","gauge":{...}}
//! alerts-sql         {"projectId":"p","monitor":{...}}
//!                    {"projectId":"p","alert":{...}}
//! monitors-sql       alias of alerts-sql
//! schedules-sql      {"projectId":"p","schedule":{...}}
//! project-transfers-sql {"projectId":"p","transfer":{...}}
//! avatars-sql        {"kind":"user|team","projectId":"p","photo":{ownerId,photoId,mimeType,size,updatedAt}}
//! vcs-sql            {"projectId":"p","installation":{...}}
//!                    {"projectId":"p","repository":{...}}
//!                    {"projectId":"p","detection":{...}}
//! ```
//!
//! `migration-jobs-sql` is an alias of `migrations-sql`. Projects (and the
//! teams or users a row points at) must already exist. These importers emit
//! data rows only; they never create a project, team or user. `vcs-sql` writes
//! the matching `platform_review_installations` row, because the reference has
//! one installations collection and the port has two tables.
//!
//! Video inserts fire the outbox triggers in `0107_videos.sql`. The importer
//! deletes the exact outbox rows those inserts produce (and the delivery rows
//! they cascade to), so a historical import never delivers old events to a
//! webhook or a function. Apply the import with the instance closed to writes;
//! a worker draining the outbox between the INSERT and its DELETE is the only
//! way an event can still escape.
//!
//! # Secrets
//!
//! Webhook signing secrets, webhook basic-auth passwords and VCS installation
//! tokens are sealed with the instance key. An export may carry:
//!
//! * a platform sealed envelope, `{"version":N,"nonce":"...","data":"..."}` or
//!   that JSON encoded as a string, accepted verbatim;
//! * a reference `aes-128-gcm` envelope (`data`, `method`, `iv`, `tag`,
//!   `version`), opened with `_APP_OPENSSL_KEY_V<N>` and resealed with the
//!   current instance key;
//! * the literal `sealed:unavailable` (or `{"unavailable":true}`), stored as the
//!   documented placeholder so the row can be imported and the credential
//!   rotated afterwards.
//!
//! A plaintext value is refused: the importer exits without writing SQL rather
//! than storing an unsealed credential. Optional secrets (a webhook password or
//! VCS refresh token) may be absent or empty, which means "not configured".

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::Command;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::{
    Result,
    projects::{literal, timestamp},
    users::secrets::{decoded_text, seal},
    write_record,
};

/// Stored when an exported credential is known to be unavailable. It is not a
/// valid sealed envelope, so the worker refuses to use it until it is rotated.
pub(crate) const SEALED_UNAVAILABLE: &str = "sealed:unavailable";

// ---------------------------------------------------------------------------
// Shared parsing helpers
// ---------------------------------------------------------------------------

fn fail<T>(kind: &str, line: usize, message: impl AsRef<str>) -> Result<T> {
    Err(format!("{kind} record {line}: {}", message.as_ref()).into())
}

fn parse_object(raw: &str, kind: &str, line: usize) -> Result<Map<String, Value>> {
    serde_json::from_str(raw)
        .map_err(|error| format!("{kind} record {line}: invalid JSON at column {}", error.column()).into())
}

fn value_in<'a>(map: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|key| map.get(*key).filter(|value| !value.is_null()))
}

fn take_project(map: &mut Map<String, Value>, kind: &str, line: usize) -> Result<String> {
    match map.remove("projectId") {
        Some(Value::String(project)) if !project.is_empty() && !project.contains('\0') => Ok(project),
        Some(_) => fail(kind, line, "projectId must be a non-empty string"),
        None => fail(kind, line, "projectId is required"),
    }
}

fn take_object(
    map: &mut Map<String, Value>,
    key: &str,
    kind: &str,
    line: usize,
    required: bool,
) -> Result<Option<Map<String, Value>>> {
    match map.remove(key) {
        None | Some(Value::Null) if !required => Ok(None),
        None | Some(Value::Null) => fail(kind, line, format!("{key} is required")),
        Some(Value::Object(document)) => Ok(Some(document)),
        Some(_) => fail(kind, line, format!("{key} must be an object")),
    }
}

fn take_objects(map: &mut Map<String, Value>, key: &str, kind: &str, line: usize) -> Result<Vec<Map<String, Value>>> {
    match map.remove(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(values)) => values
            .into_iter()
            .enumerate()
            .map(|(index, value)| match value {
                Value::Object(document) => Ok(document),
                _ => fail(kind, line, format!("{key}[{index}] must be an object")),
            })
            .collect(),
        Some(_) => fail(kind, line, format!("{key} must be an array")),
    }
}

fn text_field(map: &Map<String, Value>, keys: &[&str], kind: &str, line: usize, label: &str) -> Result<Option<String>> {
    match value_in(map, keys) {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => fail(kind, line, format!("{label} must be a string")),
    }
}

fn required_text(map: &Map<String, Value>, keys: &[&str], kind: &str, line: usize, label: &str) -> Result<String> {
    match text_field(map, keys, kind, line, label)? {
        Some(value) if !value.is_empty() => Ok(value),
        Some(_) => fail(kind, line, format!("{label} must not be empty")),
        None => fail(kind, line, format!("{label} is required")),
    }
}

fn text_or_empty(map: &Map<String, Value>, keys: &[&str], kind: &str, line: usize, label: &str) -> Result<String> {
    Ok(text_field(map, keys, kind, line, label)?.unwrap_or_default())
}

fn identifier(map: &Map<String, Value>, keys: &[&str], kind: &str, line: usize, label: &str) -> Result<String> {
    let id = required_text(map, keys, kind, line, label)?;
    if id.contains('\0') {
        return fail(kind, line, format!("{label} must not contain NUL"));
    }
    Ok(id)
}

fn integer_value(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => {
            number.as_i64().or_else(|| number.as_u64().and_then(|value| i64::try_from(value).ok())).or_else(|| {
                number.as_f64().filter(|value| value.is_finite() && value.fract() == 0.0).map(|value| value as i64)
            })
        }
        Value::String(text) => text.parse().ok(),
        _ => None,
    }
}

fn real_value(value: &Value) -> Option<f64> {
    let value = match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.parse().ok(),
        _ => None,
    }?;
    value.is_finite().then_some(value)
}

fn integer_field(map: &Map<String, Value>, keys: &[&str], kind: &str, line: usize, label: &str) -> Result<Option<i64>> {
    match value_in(map, keys) {
        None => Ok(None),
        Some(value) => match integer_value(value) {
            Some(parsed) => Ok(Some(parsed)),
            None => fail(kind, line, format!("{label} must be an integer")),
        },
    }
}

fn required_integer(map: &Map<String, Value>, keys: &[&str], kind: &str, line: usize, label: &str) -> Result<i64> {
    integer_field(map, keys, kind, line, label)?.map_or_else(|| fail(kind, line, format!("{label} is required")), Ok)
}

fn real_field(map: &Map<String, Value>, keys: &[&str], kind: &str, line: usize, label: &str) -> Result<Option<f64>> {
    match value_in(map, keys) {
        None => Ok(None),
        Some(value) => match real_value(value) {
            Some(parsed) => Ok(Some(parsed)),
            None => fail(kind, line, format!("{label} must be a finite number")),
        },
    }
}

fn required_real(map: &Map<String, Value>, keys: &[&str], kind: &str, line: usize, label: &str) -> Result<f64> {
    real_field(map, keys, kind, line, label)?.map_or_else(|| fail(kind, line, format!("{label} is required")), Ok)
}

fn boolean_field(
    map: &Map<String, Value>,
    keys: &[&str],
    kind: &str,
    line: usize,
    label: &str,
    default: bool,
) -> Result<bool> {
    match value_in(map, keys) {
        None => Ok(default),
        Some(Value::Bool(value)) => Ok(*value),
        Some(Value::Number(value)) if value.as_i64() == Some(0) => Ok(false),
        Some(Value::Number(value)) if value.as_i64() == Some(1) => Ok(true),
        Some(Value::String(value)) if value == "false" => Ok(false),
        Some(Value::String(value)) if value == "true" => Ok(true),
        Some(_) => fail(kind, line, format!("{label} must be a boolean")),
    }
}

/// The reference `InsightCTA` model (label, service, method, params) of each
/// exported call to action: other keys are not part of the model, missing ones
/// take its defaults.
fn insight_ctas(ctas: Vec<Value>) -> Vec<Value> {
    ctas.into_iter()
        .map(|cta| {
            let text = |key: &str| cta.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
            let params = cta.get("params").filter(|params| params.is_object()).cloned().unwrap_or_else(|| json!({}));
            json!({ "label": text("label"), "service": text("service"), "method": text("method"), "params": params })
        })
        .collect()
}

fn array_field(map: &Map<String, Value>, keys: &[&str], kind: &str, line: usize, label: &str) -> Result<Vec<Value>> {
    match value_in(map, keys) {
        None => Ok(Vec::new()),
        Some(Value::Array(values)) => Ok(values.clone()),
        Some(_) => fail(kind, line, format!("{label} must be an array")),
    }
}

fn string_array_field(
    map: &Map<String, Value>,
    keys: &[&str],
    kind: &str,
    line: usize,
    label: &str,
) -> Result<Vec<String>> {
    array_field(map, keys, kind, line, label)?
        .into_iter()
        .enumerate()
        .map(|(index, value)| match value {
            Value::String(value) => Ok(value),
            _ => fail(kind, line, format!("{label}[{index}] must be a string")),
        })
        .collect()
}

fn integer_array_field(
    map: &Map<String, Value>,
    keys: &[&str],
    kind: &str,
    line: usize,
    label: &str,
) -> Result<Vec<i64>> {
    array_field(map, keys, kind, line, label)?
        .into_iter()
        .enumerate()
        .map(|(index, value)| match integer_value(&value) {
            Some(value) => Ok(value),
            None => fail(kind, line, format!("{label}[{index}] must be an integer")),
        })
        .collect()
}

fn object_field(map: &Map<String, Value>, keys: &[&str], kind: &str, line: usize, label: &str) -> Result<Value> {
    match value_in(map, keys) {
        None => Ok(Value::Object(Map::new())),
        Some(Value::Object(object)) => Ok(Value::Object(object.clone())),
        Some(_) => fail(kind, line, format!("{label} must be an object")),
    }
}

fn json_field(map: &Map<String, Value>, keys: &[&str], kind: &str, line: usize, label: &str) -> Result<Value> {
    value_in(map, keys).cloned().ok_or_else(|| format!("{kind} record {line}: {label} is required").into())
}

fn sequence_field(map: &Map<String, Value>, keys: &[&str], kind: &str, line: usize) -> Result<Option<i64>> {
    let Some(value) = value_in(map, keys) else {
        return Ok(None);
    };
    match integer_value(value) {
        Some(sequence) if sequence > 0 => Ok(Some(sequence)),
        Some(_) => fail(kind, line, "sequence must be positive"),
        None => fail(kind, line, "sequence must be an integer"),
    }
}

fn required_sequence(map: &Map<String, Value>, keys: &[&str], kind: &str, line: usize) -> Result<i64> {
    sequence_field(map, keys, kind, line)?
        .map_or_else(|| fail(kind, line, "sequence is required to preserve the reference order"), Ok)
}

fn millis(value: &str, kind: &str, line: usize, label: &str) -> Result<i64> {
    timestamp(value).map_err(|_| format!("{kind} record {line}: invalid {label} timestamp").into())
}

fn timestamp_value(
    map: &Map<String, Value>,
    keys: &[&str],
    kind: &str,
    line: usize,
    label: &str,
    required: bool,
) -> Result<Option<(String, i64)>> {
    match text_field(map, keys, kind, line, label)? {
        Some(value) if !value.is_empty() => {
            let parsed = millis(&value, kind, line, label)?;
            Ok(Some((value, parsed)))
        }
        Some(_) if required => fail(kind, line, format!("{label} must not be empty")),
        Some(_) => Ok(None),
        None if required => fail(kind, line, format!("{label} is required")),
        None => Ok(None),
    }
}

fn bool_sql(value: bool) -> &'static str {
    if value { "1" } else { "0" }
}

fn int_sql(value: Option<i64>) -> String {
    value.map_or_else(|| "NULL".to_owned(), |value| value.to_string())
}

fn real_sql(value: Option<f64>) -> String {
    value.map_or_else(|| "NULL".to_owned(), |value| value.to_string())
}

fn text_sql(value: &str) -> String {
    literal(value)
}

fn option_sql(value: Option<&str>) -> String {
    value.map_or_else(|| "NULL".to_owned(), literal)
}

fn json_array_sql(values: &[String]) -> String {
    text_sql(&serde_json::to_string(values).expect("string arrays are serializable"))
}

fn response_document(document: &Map<String, Value>, strip: &[&str]) -> Result<String> {
    let mut response = document.clone();
    for key in strip {
        response.remove(*key);
    }
    Ok(serde_json::to_string(&Value::Object(response))?)
}

#[derive(Deserialize)]
struct SealedEnvelope {
    version: u32,
    nonce: String,
    data: String,
}

fn plaintext_secret<T>(kind: &str, line: usize, label: &str) -> Result<T> {
    fail(
        kind,
        line,
        format!(
            "{label} is plaintext and was refused. Export its sealed ciphertext \
             ({{\"version\":N,\"nonce\":\"...\",\"data\":\"...\"}}) or a reference aes-128-gcm \
             envelope, or set it to \"{SEALED_UNAVAILABLE}\" and rotate the credential after import"
        ),
    )
}

/// Returns the value to store in a sealed-secret column.
///
/// A platform `Sealed` envelope is kept verbatim. A reference `aes-128-gcm`
/// envelope is opened with its historical instance key and resealed with the
/// current one. Plaintext is refused. `None` and the empty string mean the
/// optional credential is not configured.
fn sealed_secret(
    project: &str,
    id: &str,
    purpose: &str,
    value: Option<&Value>,
    required: bool,
    kind: &str,
    line: usize,
    label: &str,
) -> Result<String> {
    let Some(value) = value else {
        return if required {
            fail(
                kind,
                line,
                format!(
                    "{label} is required. Export the sealed ciphertext, or set it to \
                     \"{SEALED_UNAVAILABLE}\" and rotate the credential after import"
                ),
            )
        } else {
            Ok(String::new())
        };
    };
    let value = match value {
        Value::Null if !required => return Ok(String::new()),
        Value::Null => {
            return fail(
                kind,
                line,
                format!(
                    "{label} is required. Export the sealed ciphertext, or set it to \
                     \"{SEALED_UNAVAILABLE}\" and rotate the credential after import"
                ),
            );
        }
        Value::String(raw) if raw.is_empty() && !required => return Ok(String::new()),
        Value::String(raw) if raw.is_empty() => {
            return fail(
                kind,
                line,
                format!(
                    "{label} is required. Export the sealed ciphertext, or set it to \
                     \"{SEALED_UNAVAILABLE}\" and rotate the credential after import"
                ),
            );
        }
        Value::String(raw) if raw == SEALED_UNAVAILABLE => return Ok(SEALED_UNAVAILABLE.to_owned()),
        Value::String(raw) => match serde_json::from_str::<Value>(raw) {
            Ok(value @ Value::Object(_)) => value,
            _ => return plaintext_secret(kind, line, label),
        },
        Value::Object(_) => value.clone(),
        _ => return plaintext_secret(kind, line, label),
    };
    let object = value.as_object().expect("secret envelopes are objects");
    if object.get("unavailable").and_then(Value::as_bool) == Some(true) {
        return Ok(SEALED_UNAVAILABLE.to_owned());
    }
    if object.get("method").is_some() {
        let opened = decoded_text(&value).map_err(|_| {
            format!("{kind} record {line}: {label} could not be opened with its historical instance key")
        })?;
        return seal(project, "", purpose, id, &opened).map_err(|_| {
            format!("{kind} record {line}: {label} could not be resealed with the current instance key").into()
        });
    }
    match serde_json::from_value::<SealedEnvelope>(value) {
        Ok(envelope) if envelope.version > 0 && !envelope.nonce.is_empty() && !envelope.data.is_empty() => {
            Ok(serde_json::to_string(&serde_json::json!({
                "version": envelope.version,
                "nonce": envelope.nonce,
                "data": envelope.data,
            }))?)
        }
        _ => fail(
            kind,
            line,
            format!(
                "{label} is not a recognized sealed envelope. Expected \
                 {{\"version\":N,\"nonce\":\"...\",\"data\":\"...\"}} or \
                 \"{SEALED_UNAVAILABLE}\""
            ),
        ),
    }
}

fn legacy_envelope(value: &Value) -> bool {
    value.as_object().and_then(|object| object.get("method")).and_then(Value::as_str) == Some("aes-128-gcm")
}

fn secret_input<'a>(map: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    value_in(map, keys)
}

/// A reference export of the platform `webhooks` collection has no signing
/// material. Generate a fresh 64-byte hex key and seal it, as the reference
/// destination does, rather than importing a webhook that cannot sign.
fn webhook_secret(project: &str, id: &str, value: Option<&Value>, kind: &str, line: usize) -> Result<String> {
    let missing = match value {
        None | Some(Value::Null) => true,
        Some(Value::String(value)) => value.is_empty(),
        _ => false,
    };
    if !missing {
        return sealed_secret(project, id, "webhook-signature", value, true, kind, line, "secret");
    }
    let secret: String = utopia_auth::random_bytes(64).iter().map(|byte| format!("{byte:02x}")).collect();
    seal(project, "", "webhook-signature", id, &secret)
        .map_err(|_| format!("{kind} record {line}: could not seal a generated webhook secret").into())
}

// ---------------------------------------------------------------------------
// Webhooks
// ---------------------------------------------------------------------------

struct WebhookRow {
    project: String,
    id: String,
    sequence: i64,
    revision: i64,
    name: String,
    description: String,
    url: String,
    events: Vec<String>,
    enabled: bool,
    tls: bool,
    http_user: String,
    http_pass: String,
    secret: String,
    logs: String,
    attempts: i64,
    created_at: String,
    created_at_ms: i64,
    updated_at: String,
}

pub fn write_webhooks_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    const KIND: &str = "webhook";
    let mut rows = Vec::new();
    let mut identities = BTreeSet::new();
    let mut sequences = BTreeSet::new();
    for (index, raw) in input.lines().enumerate() {
        let line = index + 1;
        let raw = raw?;
        if raw.trim().is_empty() {
            continue;
        }
        let mut wrapper = parse_object(&raw, KIND, line)?;
        let project = take_project(&mut wrapper, KIND, line)?;
        let document = take_object(&mut wrapper, "webhook", KIND, line, true)?.expect("required webhook");
        let id = identifier(&document, &["$id", "id"], KIND, line, "webhook ID")?;
        if !identities.insert((project.clone(), id.clone())) {
            return fail(KIND, line, "duplicate webhook ID in project");
        }
        let sequence = required_sequence(&document, &["$sequence", "sequence"], KIND, line)?;
        if !sequences.insert((project.clone(), sequence)) {
            return fail(KIND, line, "duplicate webhook sequence in project");
        }
        let name = required_text(&document, &["name"], KIND, line, "name")?;
        if name.chars().count() > 128 {
            return fail(KIND, line, "name must be at most 128 characters");
        }
        let description = text_or_empty(&document, &["description"], KIND, line, "description")?;
        if description.chars().count() > 1024 {
            return fail(KIND, line, "description must be at most 1024 characters");
        }
        let url = required_text(&document, &["url"], KIND, line, "url")?;
        if url.chars().count() > 2048 {
            return fail(KIND, line, "url must be at most 2048 characters");
        }
        let events = string_array_field(&document, &["events"], KIND, line, "events")?;
        let enabled = boolean_field(&document, &["enabled"], KIND, line, "enabled", true)?;
        let tls = boolean_field(&document, &["tls", "security"], KIND, line, "tls", false)?;
        let http_user = text_or_empty(&document, &["authUsername", "httpUser"], KIND, line, "authUsername")?;
        if http_user.chars().count() > 255 {
            return fail(KIND, line, "authUsername must be at most 255 characters");
        }
        let http_pass = sealed_secret(
            &project,
            &id,
            "webhook-password",
            secret_input(&document, &["authPassword", "httpPass"]),
            false,
            KIND,
            line,
            "authPassword",
        )?;
        let secret = webhook_secret(&project, &id, secret_input(&document, &["secret", "signatureKey"]), KIND, line)?;
        let logs = text_or_empty(&document, &["logs"], KIND, line, "logs")?;
        let attempts = integer_field(&document, &["attempts"], KIND, line, "attempts")?.unwrap_or(0);
        if attempts < 0 {
            return fail(KIND, line, "attempts must not be negative");
        }
        let revision = integer_field(&document, &["revision", "$revision"], KIND, line, "revision")?.unwrap_or(0);
        if revision < 0 {
            return fail(KIND, line, "revision must not be negative");
        }
        let (created_at, created_at_ms) =
            timestamp_value(&document, &["$createdAt", "createdAt"], KIND, line, "creation", true)?
                .expect("required creation timestamp");
        let created_at_ms =
            integer_field(&document, &["createdAtMs"], KIND, line, "createdAtMs")?.unwrap_or(created_at_ms);
        let updated_at = timestamp_value(&document, &["$updatedAt", "updatedAt"], KIND, line, "update", false)?
            .map_or_else(|| created_at.clone(), |(value, _)| value);
        rows.push(WebhookRow {
            project,
            id,
            sequence,
            revision,
            name,
            description,
            url,
            events,
            enabled,
            tls,
            http_user,
            http_pass,
            secret,
            logs,
            attempts,
            created_at,
            created_at_ms,
            updated_at,
        });
    }
    rows.sort_by(|left, right| {
        (&left.project, left.sequence, &left.id).cmp(&(&right.project, right.sequence, &right.id))
    });
    for row in rows {
        let project = text_sql(&row.project);
        let id = text_sql(&row.id);
        let name = text_sql(&row.name);
        let description = text_sql(&row.description);
        let url = text_sql(&row.url);
        let events = json_array_sql(&row.events);
        let enabled = bool_sql(row.enabled);
        let tls = bool_sql(row.tls);
        let http_user = text_sql(&row.http_user);
        let http_pass = text_sql(&row.http_pass);
        let secret = text_sql(&row.secret);
        let logs = text_sql(&row.logs);
        let sequence = row.sequence;
        let revision = row.revision;
        let attempts = row.attempts;
        let created_at = text_sql(&row.created_at);
        let created_at_ms = row.created_at_ms;
        let updated_at = text_sql(&row.updated_at);
        writeln!(
            output,
            "INSERT INTO platform_webhooks
               (project_id,id,sequence,name,description,url,events,enabled,tls,http_user,http_pass,
                secret,logs,attempts,created_at,created_at_ms,updated_at,revision)
             VALUES ({project},{id},{sequence},{name},{description},{url},{events},{enabled},{tls},
                     {http_user},{http_pass},{secret},{logs},{attempts},{created_at},{created_at_ms},
                     {updated_at},{revision})
             ON CONFLICT(project_id,id) DO UPDATE SET
               sequence=excluded.sequence,name=excluded.name,description=excluded.description,
               url=excluded.url,events=excluded.events,enabled=excluded.enabled,tls=excluded.tls,
               http_user=excluded.http_user,http_pass=excluded.http_pass,secret=excluded.secret,
               logs=excluded.logs,attempts=excluded.attempts,created_at=excluded.created_at,
               created_at_ms=excluded.created_at_ms,updated_at=excluded.updated_at,
               revision=excluded.revision;"
        )?;
    }
    output.flush()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Videos
// ---------------------------------------------------------------------------

struct VideoProfileRow {
    project: String,
    id: String,
    name: String,
    codec: String,
    width: i64,
    height: i64,
    video_bit_rate: i64,
    audio_bit_rate: i64,
    created_at: String,
    updated_at: String,
}

struct VideoRow {
    project: String,
    id: String,
    sequence: i64,
    revision: i64,
    bucket_id: String,
    file_id: String,
    name: String,
    size: i64,
    format: String,
    duration: i64,
    width: i64,
    height: i64,
    video_codec: String,
    video_bit_rate: i64,
    audio_codec: String,
    audio_bit_rate: i64,
    timeline_status: String,
    search: String,
    created_at: String,
    updated_at: String,
    created_at_ms: i64,
    updated_at_ms: i64,
    response: String,
}

struct VideoRenditionRow {
    project: String,
    id: String,
    sequence: i64,
    revision: i64,
    video_id: String,
    profile_id: String,
    output: String,
    codec: String,
    status: String,
    name: String,
    width: i64,
    height: i64,
    video_bit_rate: i64,
    audio_bit_rate: i64,
    progress: String,
    target_duration: String,
    size: i64,
    metadata: String,
    started_at: String,
    ended_at: String,
    created_at: String,
    updated_at: String,
    created_at_ms: i64,
    updated_at_ms: i64,
    response: String,
}

struct VideoSegmentRow {
    project: String,
    id: String,
    sequence: i64,
    owner_id: String,
    stream_id: i64,
    is_init: bool,
    file_name: String,
    path: String,
    duration: String,
    response: String,
}

struct VideoCaptionRow {
    project: String,
    id: String,
    sequence: i64,
    revision: i64,
    video_id: String,
    bucket_id: String,
    file_id: String,
    file_object_key: String,
    name: String,
    code: String,
    default_flag: bool,
    status: String,
    target_duration: String,
    size: i64,
    path: String,
    error: String,
    created_at: String,
    updated_at: String,
    created_at_ms: i64,
    updated_at_ms: i64,
    response: String,
}

struct VideoTimelineRow {
    project: String,
    id: String,
    sequence: i64,
    video_id: String,
    name: String,
    path: String,
    size: i64,
    response: String,
}

#[derive(Default)]
struct VideosImport {
    profiles: Vec<VideoProfileRow>,
    videos: Vec<VideoRow>,
    renditions: Vec<VideoRenditionRow>,
    rendition_segments: Vec<VideoSegmentRow>,
    captions: Vec<VideoCaptionRow>,
    caption_segments: Vec<VideoSegmentRow>,
    timelines: Vec<VideoTimelineRow>,
    identities: BTreeSet<(String, &'static str, String)>,
    sequences: BTreeSet<(String, &'static str, i64)>,
    high_water: BTreeMap<(String, &'static str), i64>,
}

impl VideosImport {
    fn identity(&mut self, project: &str, kind: &'static str, id: &str, line: usize) -> Result<()> {
        if !self.identities.insert((project.to_owned(), kind, id.to_owned())) {
            return fail("video", line, format!("duplicate {kind} ID in project"));
        }
        Ok(())
    }

    fn sequence(&mut self, project: &str, kind: &'static str, sequence: i64, line: usize) -> Result<()> {
        if !self.sequences.insert((project.to_owned(), kind, sequence)) {
            return fail("video", line, format!("duplicate {kind} sequence in project"));
        }
        let high_water = self.high_water.entry((project.to_owned(), kind)).or_default();
        *high_water = (*high_water).max(sequence);
        Ok(())
    }
}

const VIDEO_STATUSES: &[&str] = &["pending", "started", "ready", "skipped", "error"];
const RENDITION_STATUSES: &[&str] = &["pending", "started", "ended", "ready", "error", "aborted"];
const CAPTION_STATUSES: &[&str] = &["pending", "started", "ready", "error", "aborted"];
const OUTPUTS: &[&str] = &["hls", "dash", "cmaf"];

fn enum_field(
    map: &Map<String, Value>,
    keys: &[&str],
    allowed: &[&str],
    default: Option<&str>,
    kind: &str,
    line: usize,
    label: &str,
) -> Result<String> {
    match text_field(map, keys, kind, line, label)? {
        Some(value) if allowed.contains(&value.as_str()) => Ok(value),
        Some(_) => fail(kind, line, format!("{label} must be one of: {}", allowed.join(", "))),
        None => default.map(str::to_owned).ok_or_else(|| format!("{kind} record {line}: {label} is required").into()),
    }
}

fn video_times(document: &Map<String, Value>, kind: &str, line: usize) -> Result<(String, String, i64, i64)> {
    let (created_at, created_at_ms) =
        timestamp_value(document, &["$createdAt", "createdAt"], kind, line, "creation", true)?
            .expect("required creation timestamp");
    let created_at_ms = integer_field(document, &["createdAtMs"], kind, line, "createdAtMs")?.unwrap_or(created_at_ms);
    let updated = timestamp_value(document, &["$updatedAt", "updatedAt"], kind, line, "update", false)?;
    let (updated_at, updated_at_ms) =
        updated.map_or_else(|| (created_at.clone(), created_at_ms), |(value, parsed)| (value, parsed));
    let updated_at_ms = integer_field(document, &["updatedAtMs"], kind, line, "updatedAtMs")?.unwrap_or(updated_at_ms);
    Ok((created_at, updated_at, created_at_ms, updated_at_ms))
}

pub fn write_videos_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    const KIND: &str = "video";
    let mut import = VideosImport::default();
    for (index, raw) in input.lines().enumerate() {
        let line = index + 1;
        let raw = raw?;
        if raw.trim().is_empty() {
            continue;
        }
        let mut wrapper = parse_object(&raw, KIND, line)?;
        let project = take_project(&mut wrapper, KIND, line)?;
        let mut resource = false;
        if let Some(profile) = take_object(&mut wrapper, "profile", KIND, line, false)? {
            resource = true;
            let id = identifier(&profile, &["$id", "id"], KIND, line, "profile ID")?;
            import.identity(&project, "profile", &id, line)?;
            let name = required_text(&profile, &["name"], KIND, line, "name")?;
            if name.chars().count() > 128 {
                return fail(KIND, line, "profile name must be at most 128 characters");
            }
            let width = required_integer(&profile, &["width"], KIND, line, "width")?;
            let height = required_integer(&profile, &["height"], KIND, line, "height")?;
            let video_bit_rate = required_integer(&profile, &["videoBitRate"], KIND, line, "videoBitRate")?;
            let audio_bit_rate = required_integer(&profile, &["audioBitRate"], KIND, line, "audioBitRate")?;
            if !(16..=4320).contains(&width) || !(16..=4320).contains(&height) {
                return fail(KIND, line, "profile dimensions must be between 16 and 4320 pixels");
            }
            if !(32..=20_000).contains(&video_bit_rate) {
                return fail(KIND, line, "profile video bitrate must be between 32 and 20000");
            }
            if !(32..=512).contains(&audio_bit_rate) {
                return fail(KIND, line, "profile audio bitrate must be between 32 and 512");
            }
            let (created_at, updated_at, _, _) = video_times(&profile, KIND, line)?;
            import.profiles.push(VideoProfileRow {
                project: project.clone(),
                id,
                name,
                codec: enum_field(&profile, &["codec"], &["h264", "hevc", "vp9"], Some("h264"), KIND, line, "codec")?,
                width,
                height,
                video_bit_rate,
                audio_bit_rate,
                created_at,
                updated_at,
            });
        }
        if let Some(video) = take_object(&mut wrapper, "video", KIND, line, false)? {
            resource = true;
            let id = identifier(&video, &["$id", "id"], KIND, line, "video ID")?;
            import.identity(&project, "video", &id, line)?;
            let sequence = required_sequence(&video, &["$sequence", "sequence"], KIND, line)?;
            import.sequence(&project, "video", sequence, line)?;
            let bucket_id = required_text(&video, &["bucketId"], KIND, line, "bucketId")?;
            let file_id = required_text(&video, &["fileId"], KIND, line, "fileId")?;
            let name = text_or_empty(&video, &["name"], KIND, line, "name")?;
            let size = integer_field(&video, &["size"], KIND, line, "size")?.unwrap_or(0);
            let format = text_or_empty(&video, &["format"], KIND, line, "format")?;
            let duration = integer_field(&video, &["duration"], KIND, line, "duration")?.unwrap_or(0);
            let width = integer_field(&video, &["width"], KIND, line, "width")?.unwrap_or(0);
            let height = integer_field(&video, &["height"], KIND, line, "height")?.unwrap_or(0);
            let video_codec = text_or_empty(&video, &["videoCodec"], KIND, line, "videoCodec")?;
            let video_bit_rate = integer_field(&video, &["videoBitRate"], KIND, line, "videoBitRate")?.unwrap_or(0);
            let audio_codec = text_or_empty(&video, &["audioCodec"], KIND, line, "audioCodec")?;
            let audio_bit_rate = integer_field(&video, &["audioBitRate"], KIND, line, "audioBitRate")?.unwrap_or(0);
            if size < 0 || duration < 0 || width < 0 || height < 0 || video_bit_rate < 0 || audio_bit_rate < 0 {
                return fail(KIND, line, "video measurements must not be negative");
            }
            let timeline_status =
                enum_field(&video, &["timelineStatus"], VIDEO_STATUSES, Some("pending"), KIND, line, "timelineStatus")?;
            let revision = integer_field(&video, &["revision", "$revision"], KIND, line, "revision")?.unwrap_or(0);
            if revision < 0 {
                return fail(KIND, line, "revision must not be negative");
            }
            let search =
                text_field(&video, &["search"], KIND, line, "search")?.unwrap_or_else(|| format!("{file_id} {name}"));
            let (created_at, updated_at, created_at_ms, updated_at_ms) = video_times(&video, KIND, line)?;
            import.videos.push(VideoRow {
                project: project.clone(),
                id,
                sequence,
                revision,
                bucket_id,
                file_id,
                name,
                size,
                format,
                duration,
                width,
                height,
                video_codec,
                video_bit_rate,
                audio_codec,
                audio_bit_rate,
                timeline_status,
                search,
                created_at,
                updated_at,
                created_at_ms,
                updated_at_ms,
                response: response_document(&video, &["$sequence", "$revision", "revision"])?,
            });
        }
        for rendition in take_objects(&mut wrapper, "renditions", KIND, line)? {
            resource = true;
            let id = identifier(&rendition, &["$id", "id"], KIND, line, "rendition ID")?;
            import.identity(&project, "rendition", &id, line)?;
            let sequence = required_sequence(&rendition, &["$sequence", "sequence"], KIND, line)?;
            import.sequence(&project, "rendition", sequence, line)?;
            let video_id = required_text(&rendition, &["videoId"], KIND, line, "videoId")?;
            let profile_id = required_text(&rendition, &["profileId"], KIND, line, "profileId")?;
            let output = enum_field(&rendition, &["output"], OUTPUTS, None, KIND, line, "output")?;
            let status =
                enum_field(&rendition, &["status"], RENDITION_STATUSES, Some("pending"), KIND, line, "status")?;
            let revision = integer_field(&rendition, &["revision", "$revision"], KIND, line, "revision")?.unwrap_or(0);
            let size = integer_field(&rendition, &["size"], KIND, line, "size")?.unwrap_or(0);
            if revision < 0 || size < 0 {
                return fail(KIND, line, "rendition revision and size must not be negative");
            }
            let metadata = object_field(&rendition, &["metadata"], KIND, line, "metadata")?;
            let (created_at, updated_at, created_at_ms, updated_at_ms) = video_times(&rendition, KIND, line)?;
            import.renditions.push(VideoRenditionRow {
                project: project.clone(),
                id,
                sequence,
                revision,
                video_id,
                profile_id,
                output,
                codec: text_field(&rendition, &["codec"], KIND, line, "codec")?.unwrap_or_else(|| "h264".to_owned()),
                status,
                name: text_or_empty(&rendition, &["name"], KIND, line, "name")?,
                width: integer_field(&rendition, &["width"], KIND, line, "width")?.unwrap_or(0),
                height: integer_field(&rendition, &["height"], KIND, line, "height")?.unwrap_or(0),
                video_bit_rate: integer_field(&rendition, &["videoBitRate"], KIND, line, "videoBitRate")?.unwrap_or(0),
                audio_bit_rate: integer_field(&rendition, &["audioBitRate"], KIND, line, "audioBitRate")?.unwrap_or(0),
                progress: text_or_empty(&rendition, &["progress"], KIND, line, "progress")?,
                target_duration: text_or_empty(&rendition, &["targetDuration"], KIND, line, "targetDuration")?,
                size,
                metadata: serde_json::to_string(&metadata)?,
                started_at: text_or_empty(&rendition, &["startedAt"], KIND, line, "startedAt")?,
                ended_at: text_or_empty(&rendition, &["endedAt"], KIND, line, "endedAt")?,
                created_at,
                updated_at,
                created_at_ms,
                updated_at_ms,
                response: response_document(&rendition, &["$sequence", "$revision", "revision"])?,
            });
        }
        for segment in take_objects(&mut wrapper, "renditionSegments", KIND, line)? {
            resource = true;
            let id = identifier(&segment, &["$id", "id"], KIND, line, "rendition segment ID")?;
            import.identity(&project, "rendition segment", &id, line)?;
            let sequence = required_sequence(&segment, &["$sequence", "sequence"], KIND, line)?;
            import.sequence(&project, "rendition segment", sequence, line)?;
            let owner_id = required_text(&segment, &["renditionId"], KIND, line, "renditionId")?;
            let stream_id = integer_field(&segment, &["streamId"], KIND, line, "streamId")?.unwrap_or(0);
            if stream_id < 0 {
                return fail(KIND, line, "streamId must not be negative");
            }
            import.rendition_segments.push(VideoSegmentRow {
                project: project.clone(),
                id,
                sequence,
                owner_id,
                stream_id,
                is_init: boolean_field(&segment, &["isInit"], KIND, line, "isInit", false)?,
                file_name: required_text(&segment, &["fileName"], KIND, line, "fileName")?,
                path: required_text(&segment, &["path"], KIND, line, "path")?,
                duration: text_or_empty(&segment, &["duration"], KIND, line, "duration")?,
                response: response_document(&segment, &["$sequence"])?,
            });
        }
        for caption in take_objects(&mut wrapper, "captions", KIND, line)? {
            resource = true;
            let id = identifier(&caption, &["$id", "id"], KIND, line, "caption ID")?;
            import.identity(&project, "caption", &id, line)?;
            let sequence = required_sequence(&caption, &["$sequence", "sequence"], KIND, line)?;
            import.sequence(&project, "caption", sequence, line)?;
            let video_id = required_text(&caption, &["videoId"], KIND, line, "videoId")?;
            let status = enum_field(&caption, &["status"], CAPTION_STATUSES, Some("pending"), KIND, line, "status")?;
            let revision = integer_field(&caption, &["revision", "$revision"], KIND, line, "revision")?.unwrap_or(0);
            let size = integer_field(&caption, &["size"], KIND, line, "size")?.unwrap_or(0);
            if revision < 0 || size < 0 {
                return fail(KIND, line, "caption revision and size must not be negative");
            }
            let (created_at, updated_at, created_at_ms, updated_at_ms) = video_times(&caption, KIND, line)?;
            import.captions.push(VideoCaptionRow {
                project: project.clone(),
                id,
                sequence,
                revision,
                video_id,
                bucket_id: text_or_empty(&caption, &["bucketId"], KIND, line, "bucketId")?,
                file_id: text_or_empty(&caption, &["fileId"], KIND, line, "fileId")?,
                file_object_key: text_or_empty(&caption, &["fileObjectKey"], KIND, line, "fileObjectKey")?,
                name: text_or_empty(&caption, &["name"], KIND, line, "name")?,
                code: text_or_empty(&caption, &["code"], KIND, line, "code")?,
                default_flag: boolean_field(&caption, &["default", "defaultFlag"], KIND, line, "default", false)?,
                status,
                target_duration: text_or_empty(&caption, &["targetDuration"], KIND, line, "targetDuration")?,
                size,
                path: text_or_empty(&caption, &["path"], KIND, line, "path")?,
                error: text_or_empty(&caption, &["error"], KIND, line, "error")?,
                created_at,
                updated_at,
                created_at_ms,
                updated_at_ms,
                response: response_document(&caption, &["$sequence", "$revision", "revision"])?,
            });
        }
        for segment in take_objects(&mut wrapper, "captionSegments", KIND, line)? {
            resource = true;
            let id = identifier(&segment, &["$id", "id"], KIND, line, "caption segment ID")?;
            import.identity(&project, "caption segment", &id, line)?;
            let sequence = required_sequence(&segment, &["$sequence", "sequence"], KIND, line)?;
            import.sequence(&project, "caption segment", sequence, line)?;
            let owner_id = required_text(&segment, &["captionId"], KIND, line, "captionId")?;
            import.caption_segments.push(VideoSegmentRow {
                project: project.clone(),
                id,
                sequence,
                owner_id,
                stream_id: 0,
                is_init: false,
                file_name: required_text(&segment, &["fileName"], KIND, line, "fileName")?,
                path: required_text(&segment, &["path"], KIND, line, "path")?,
                duration: text_or_empty(&segment, &["duration"], KIND, line, "duration")?,
                response: response_document(&segment, &["$sequence"])?,
            });
        }
        for timeline in take_objects(&mut wrapper, "timelines", KIND, line)? {
            resource = true;
            let id = identifier(&timeline, &["$id", "id"], KIND, line, "timeline ID")?;
            import.identity(&project, "timeline", &id, line)?;
            let sequence = required_sequence(&timeline, &["$sequence", "sequence"], KIND, line)?;
            import.sequence(&project, "timeline", sequence, line)?;
            let size = integer_field(&timeline, &["size"], KIND, line, "size")?.unwrap_or(0);
            if size < 0 {
                return fail(KIND, line, "timeline size must not be negative");
            }
            import.timelines.push(VideoTimelineRow {
                project: project.clone(),
                id,
                sequence,
                video_id: required_text(&timeline, &["videoId"], KIND, line, "videoId")?,
                name: text_or_empty(&timeline, &["name"], KIND, line, "name")?,
                path: text_or_empty(&timeline, &["path"], KIND, line, "path")?,
                size,
                response: response_document(&timeline, &["$sequence"])?,
            });
        }
        if !resource {
            return fail(
                KIND,
                line,
                "expected profile, video, renditions, renditionSegments, captions, captionSegments or timelines",
            );
        }
    }
    import.profiles.sort_by(|left, right| (&left.project, &left.id).cmp(&(&right.project, &right.id)));
    import.videos.sort_by(|left, right| {
        (&left.project, left.sequence, &left.id).cmp(&(&right.project, right.sequence, &right.id))
    });
    import.renditions.sort_by(|left, right| {
        (&left.project, left.sequence, &left.id).cmp(&(&right.project, right.sequence, &right.id))
    });
    import.rendition_segments.sort_by(|left, right| {
        (&left.project, &left.owner_id, left.sequence, &left.id).cmp(&(
            &right.project,
            &right.owner_id,
            right.sequence,
            &right.id,
        ))
    });
    import.captions.sort_by(|left, right| {
        (&left.project, left.sequence, &left.id).cmp(&(&right.project, right.sequence, &right.id))
    });
    import.caption_segments.sort_by(|left, right| {
        (&left.project, &left.owner_id, left.sequence, &left.id).cmp(&(
            &right.project,
            &right.owner_id,
            right.sequence,
            &right.id,
        ))
    });
    import.timelines.sort_by(|left, right| {
        (&left.project, left.sequence, &left.id).cmp(&(&right.project, right.sequence, &right.id))
    });

    for row in import.profiles {
        let project = text_sql(&row.project);
        let id = text_sql(&row.id);
        let name = text_sql(&row.name);
        let codec = text_sql(&row.codec);
        let width = row.width;
        let height = row.height;
        let video_bit_rate = row.video_bit_rate;
        let audio_bit_rate = row.audio_bit_rate;
        let created_at = text_sql(&row.created_at);
        let updated_at = text_sql(&row.updated_at);
        writeln!(
            output,
            "INSERT INTO platform_video_profiles
               (project_id,id,name,codec,video_bit_rate,audio_bit_rate,width,height,created_at,updated_at)
             VALUES ({project},{id},{name},{codec},{video_bit_rate},{audio_bit_rate},{width},{height},
                     {created_at},{updated_at})
             ON CONFLICT(project_id,id) DO UPDATE SET
               name=excluded.name,codec=excluded.codec,video_bit_rate=excluded.video_bit_rate,
               audio_bit_rate=excluded.audio_bit_rate,width=excluded.width,height=excluded.height,
               created_at=excluded.created_at,updated_at=excluded.updated_at;"
        )?;
    }
    for row in import.videos {
        let project = text_sql(&row.project);
        let id = text_sql(&row.id);
        let sequence = row.sequence;
        let revision = row.revision;
        let bucket_id = text_sql(&row.bucket_id);
        let file_id = text_sql(&row.file_id);
        let name = text_sql(&row.name);
        let size = row.size;
        let format = text_sql(&row.format);
        let duration = row.duration;
        let width = row.width;
        let height = row.height;
        let video_codec = text_sql(&row.video_codec);
        let video_bit_rate = row.video_bit_rate;
        let audio_codec = text_sql(&row.audio_codec);
        let audio_bit_rate = row.audio_bit_rate;
        let timeline_status = text_sql(&row.timeline_status);
        let search = text_sql(&row.search);
        let created_at = text_sql(&row.created_at);
        let updated_at = text_sql(&row.updated_at);
        let created_at_ms = row.created_at_ms;
        let updated_at_ms = row.updated_at_ms;
        let response = text_sql(&row.response);
        writeln!(
            output,
            "INSERT INTO platform_videos
               (project_id,id,sequence,revision,bucket_id,file_id,name,size,format,duration,width,height,
                video_codec,video_bit_rate,audio_codec,audio_bit_rate,timeline_status,search,created_at,
                updated_at,created_at_ms,updated_at_ms,response)
             VALUES ({project},{id},{sequence},{revision},{bucket_id},{file_id},{name},{size},{format},
                     {duration},{width},{height},{video_codec},{video_bit_rate},{audio_codec},{audio_bit_rate},
                     {timeline_status},{search},{created_at},{updated_at},{created_at_ms},{updated_at_ms},{response})
             ON CONFLICT(project_id,id) DO UPDATE SET sequence=excluded.sequence,revision=excluded.revision,
               bucket_id=excluded.bucket_id,file_id=excluded.file_id,name=excluded.name,size=excluded.size,
               format=excluded.format,duration=excluded.duration,width=excluded.width,height=excluded.height,
               video_codec=excluded.video_codec,video_bit_rate=excluded.video_bit_rate,
               audio_codec=excluded.audio_codec,audio_bit_rate=excluded.audio_bit_rate,
               timeline_status=excluded.timeline_status,search=excluded.search,created_at=excluded.created_at,
               updated_at=excluded.updated_at,created_at_ms=excluded.created_at_ms,
               updated_at_ms=excluded.updated_at_ms,response=excluded.response;"
        )?;
        suppress_video_outbox(
            &mut output,
            &row.project,
            &format!("video/{}", row.id),
            &[format!("videos.{}.create", row.id), format!("videos.{}.update", row.id)],
            &[&row.created_at, &row.updated_at],
        )?;
    }
    for row in import.renditions {
        let project = text_sql(&row.project);
        let id = text_sql(&row.id);
        let sequence = row.sequence;
        let revision = row.revision;
        let video_id = text_sql(&row.video_id);
        let profile_id = text_sql(&row.profile_id);
        let output_format = text_sql(&row.output);
        let codec = text_sql(&row.codec);
        let status = text_sql(&row.status);
        let name = text_sql(&row.name);
        let width = row.width;
        let height = row.height;
        let video_bit_rate = row.video_bit_rate;
        let audio_bit_rate = row.audio_bit_rate;
        let progress = text_sql(&row.progress);
        let target_duration = text_sql(&row.target_duration);
        let size = row.size;
        let metadata = text_sql(&row.metadata);
        let started_at = text_sql(&row.started_at);
        let ended_at = text_sql(&row.ended_at);
        let created_at = text_sql(&row.created_at);
        let updated_at = text_sql(&row.updated_at);
        let created_at_ms = row.created_at_ms;
        let updated_at_ms = row.updated_at_ms;
        let response = text_sql(&row.response);
        writeln!(
            output,
            "INSERT INTO platform_video_renditions
               (project_id,id,sequence,revision,video_id,profile_id,output,codec,status,name,width,height,
                video_bit_rate,audio_bit_rate,progress,target_duration,size,metadata,started_at,ended_at,
                created_at,updated_at,created_at_ms,updated_at_ms,response)
             VALUES ({project},{id},{sequence},{revision},{video_id},{profile_id},{output_format},{codec},{status},
                     {name},{width},{height},{video_bit_rate},{audio_bit_rate},{progress},{target_duration},
                     {size},{metadata},{started_at},{ended_at},{created_at},{updated_at},{created_at_ms},
                     {updated_at_ms},{response})
             ON CONFLICT(project_id,id) DO UPDATE SET sequence=excluded.sequence,revision=excluded.revision,
               video_id=excluded.video_id,profile_id=excluded.profile_id,output=excluded.output,
               codec=excluded.codec,status=excluded.status,name=excluded.name,width=excluded.width,
               height=excluded.height,video_bit_rate=excluded.video_bit_rate,
               audio_bit_rate=excluded.audio_bit_rate,progress=excluded.progress,
               target_duration=excluded.target_duration,size=excluded.size,metadata=excluded.metadata,
               started_at=excluded.started_at,ended_at=excluded.ended_at,created_at=excluded.created_at,
               updated_at=excluded.updated_at,created_at_ms=excluded.created_at_ms,
               updated_at_ms=excluded.updated_at_ms,response=excluded.response;"
        )?;
        suppress_video_outbox(
            &mut output,
            &row.project,
            &format!("video/{}/rendition/{}", row.video_id, row.id),
            &[format!("videos.{}.renditions.{}.create", row.video_id, row.id)],
            &[&row.created_at, &row.updated_at],
        )?;
    }
    for row in import.rendition_segments {
        emit_video_segment(&row, "platform_video_rendition_segments", "rendition_id", true, &mut output)?;
    }
    for row in import.captions {
        let project = text_sql(&row.project);
        let id = text_sql(&row.id);
        let sequence = row.sequence;
        let revision = row.revision;
        let video_id = text_sql(&row.video_id);
        let bucket_id = text_sql(&row.bucket_id);
        let file_id = text_sql(&row.file_id);
        let file_object_key = text_sql(&row.file_object_key);
        let name = text_sql(&row.name);
        let code = text_sql(&row.code);
        let default_flag = bool_sql(row.default_flag);
        let status = text_sql(&row.status);
        let target_duration = text_sql(&row.target_duration);
        let size = row.size;
        let path = text_sql(&row.path);
        let error = text_sql(&row.error);
        let created_at = text_sql(&row.created_at);
        let updated_at = text_sql(&row.updated_at);
        let created_at_ms = row.created_at_ms;
        let updated_at_ms = row.updated_at_ms;
        let response = text_sql(&row.response);
        writeln!(
            output,
            "INSERT INTO platform_video_captions
               (project_id,id,sequence,revision,video_id,bucket_id,file_id,file_object_key,name,code,
                default_flag,status,target_duration,size,path,error,created_at,updated_at,created_at_ms,
                updated_at_ms,response)
             VALUES ({project},{id},{sequence},{revision},{video_id},{bucket_id},{file_id},{file_object_key},
                     {name},{code},{default_flag},{status},{target_duration},{size},{path},{error},
                     {created_at},{updated_at},{created_at_ms},{updated_at_ms},{response})
             ON CONFLICT(project_id,id) DO UPDATE SET sequence=excluded.sequence,revision=excluded.revision,
               video_id=excluded.video_id,bucket_id=excluded.bucket_id,file_id=excluded.file_id,
               file_object_key=excluded.file_object_key,name=excluded.name,code=excluded.code,
               default_flag=excluded.default_flag,status=excluded.status,
               target_duration=excluded.target_duration,size=excluded.size,path=excluded.path,
               error=excluded.error,created_at=excluded.created_at,updated_at=excluded.updated_at,
               created_at_ms=excluded.created_at_ms,updated_at_ms=excluded.updated_at_ms,
               response=excluded.response;"
        )?;
        suppress_video_outbox(
            &mut output,
            &row.project,
            &format!("video/{}/caption/{}", row.video_id, row.id),
            &[
                format!("videos.{}.captions.{}.create", row.video_id, row.id),
                format!("videos.{}.captions.{}.update", row.video_id, row.id),
            ],
            &[&row.created_at, &row.updated_at],
        )?;
    }
    for row in import.caption_segments {
        emit_video_segment(&row, "platform_video_caption_segments", "caption_id", false, &mut output)?;
    }
    for row in import.timelines {
        let project = text_sql(&row.project);
        let id = text_sql(&row.id);
        let sequence = row.sequence;
        let video_id = text_sql(&row.video_id);
        let name = text_sql(&row.name);
        let path = text_sql(&row.path);
        let size = row.size;
        let response = text_sql(&row.response);
        writeln!(
            output,
            "INSERT INTO platform_video_timelines (project_id,id,sequence,video_id,name,path,size,response)
             VALUES ({project},{id},{sequence},{video_id},{name},{path},{size},{response})
             ON CONFLICT(project_id,id) DO UPDATE SET sequence=excluded.sequence,video_id=excluded.video_id,
               name=excluded.name,path=excluded.path,size=excluded.size,response=excluded.response;"
        )?;
    }
    for ((project, kind), high_water) in import.high_water {
        if !matches!(kind, "video" | "rendition" | "caption" | "timeline") {
            continue;
        }
        let project = text_sql(&project);
        let kind = text_sql(kind);
        writeln!(
            output,
            "INSERT INTO platform_video_sequences (project_id,kind,last_sequence) VALUES ({project},{kind},{high_water})
             ON CONFLICT(project_id,kind) DO UPDATE SET last_sequence=max(last_sequence,excluded.last_sequence);"
        )?;
    }
    output.flush()?;
    Ok(())
}

/// Removes the outbox rows the 0107 `AFTER INSERT` triggers generate for an
/// imported video, rendition or caption. Deleting the outbox row cascades to
/// `platform_webhook_deliveries`; no historical event is delivered to webhooks
/// or function dispatch. The match is exact (audit resource, event name and
/// timestamp), so re-imports and unrelated events are left untouched.
fn suppress_video_outbox(
    output: &mut impl Write,
    project: &str,
    resource: &str,
    events: &[String],
    stamps: &[&str],
) -> Result<()> {
    if events.is_empty() {
        return Ok(());
    }
    let project = text_sql(project);
    let resource = text_sql(resource);
    let events = events.iter().map(|event| text_sql(event)).collect::<Vec<_>>().join(",");
    let stamps = stamps.iter().map(|stamp| text_sql(stamp)).collect::<Vec<_>>().join(",");
    // The delivery ledger no longer references the outbox, so remove the
    // candidates it queued for these exact outbox rows before deleting them.
    writeln!(
        output,
        "DELETE FROM platform_webhook_deliveries WHERE project_id={project} AND outbox_id IN (\
         SELECT id FROM platform_outbox WHERE project_id={project} AND audit_resource={resource} \
         AND event IN ({events}) AND created_at IN ({stamps}));"
    )?;
    writeln!(
        output,
        "DELETE FROM platform_outbox WHERE project_id={project} AND audit_resource={resource} \
         AND event IN ({events}) AND created_at IN ({stamps});"
    )?;
    Ok(())
}

fn emit_video_segment(
    row: &VideoSegmentRow,
    table: &str,
    owner_column: &str,
    stream_columns: bool,
    output: &mut impl Write,
) -> Result<()> {
    let project = text_sql(&row.project);
    let id = text_sql(&row.id);
    let sequence = row.sequence;
    let owner = text_sql(&row.owner_id);
    let file_name = text_sql(&row.file_name);
    let path = text_sql(&row.path);
    let duration = text_sql(&row.duration);
    let response = text_sql(&row.response);
    if stream_columns {
        let stream_id = row.stream_id;
        let is_init = bool_sql(row.is_init);
        writeln!(
            output,
            "INSERT INTO {table} (project_id,id,sequence,{owner_column},stream_id,is_init,file_name,path,duration,response)
             VALUES ({project},{id},{sequence},{owner},{stream_id},{is_init},{file_name},{path},{duration},{response})
             ON CONFLICT(project_id,id) DO UPDATE SET sequence=excluded.sequence,{owner_column}=excluded.{owner_column},
               stream_id=excluded.stream_id,is_init=excluded.is_init,file_name=excluded.file_name,
               path=excluded.path,duration=excluded.duration,response=excluded.response;"
        )?;
    } else {
        writeln!(
            output,
            "INSERT INTO {table} (project_id,id,sequence,{owner_column},file_name,path,duration,response)
             VALUES ({project},{id},{sequence},{owner},{file_name},{path},{duration},{response})
             ON CONFLICT(project_id,id) DO UPDATE SET sequence=excluded.sequence,{owner_column}=excluded.{owner_column},
               file_name=excluded.file_name,path=excluded.path,duration=excluded.duration,
               response=excluded.response;"
        )?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Migrations jobs
// ---------------------------------------------------------------------------

struct MigrationRow {
    project: String,
    id: String,
    sequence: i64,
    status: String,
    stage: String,
    source: String,
    destination: String,
    resource_id: String,
    parent_resource_id: String,
    idempotency_key: String,
    created_at: String,
    updated_at: String,
    response: String,
}

pub fn write_migrations_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    const KIND: &str = "migration";
    let mut rows = Vec::new();
    let mut identities = BTreeSet::new();
    let mut sequences = BTreeSet::new();
    let mut idempotency_keys = BTreeSet::new();
    for (index, raw) in input.lines().enumerate() {
        let line = index + 1;
        let raw = raw?;
        if raw.trim().is_empty() {
            continue;
        }
        let mut wrapper = parse_object(&raw, KIND, line)?;
        let project = take_project(&mut wrapper, KIND, line)?;
        let document = take_object(&mut wrapper, "migration", KIND, line, true)?.expect("required migration");
        if document.contains_key("credentials") {
            return fail(
                KIND,
                line,
                "credentials must never be exported or imported; only the migration job's response is kept",
            );
        }
        let id = identifier(&document, &["$id", "id"], KIND, line, "migration ID")?;
        if !identities.insert((project.clone(), id.clone())) {
            return fail(KIND, line, "duplicate migration ID in project");
        }
        let sequence = required_sequence(&document, &["$sequence", "sequence"], KIND, line)?;
        if !sequences.insert((project.clone(), sequence)) {
            return fail(KIND, line, "duplicate migration sequence in project");
        }
        let idempotency_key = text_field(&document, &["idempotencyKey"], KIND, line, "idempotencyKey")?
            .filter(|key| !key.is_empty())
            .unwrap_or_else(|| format!("import:{id}"));
        if !idempotency_keys.insert((project.clone(), idempotency_key.clone())) {
            return fail(KIND, line, "duplicate migration idempotencyKey in project");
        }
        let status = enum_field(
            &document,
            &["status"],
            &["pending", "processing", "failed", "completed"],
            None,
            KIND,
            line,
            "status",
        )?;
        let stage = required_text(&document, &["stage"], KIND, line, "stage")?;
        let source = required_text(&document, &["source"], KIND, line, "source")?;
        let destination = text_or_empty(&document, &["destination"], KIND, line, "destination")?;
        let resource_id = text_or_empty(&document, &["resourceId"], KIND, line, "resourceId")?;
        let parent_resource_id = text_or_empty(&document, &["parentResourceId"], KIND, line, "parentResourceId")?;
        let (created_at, _) = timestamp_value(&document, &["$createdAt", "createdAt"], KIND, line, "creation", true)?
            .expect("required creation timestamp");
        let updated_at = timestamp_value(&document, &["$updatedAt", "updatedAt"], KIND, line, "update", false)?
            .map_or_else(|| created_at.clone(), |(value, _)| value);
        let response = response_document(&document, &["$sequence", "$permissions"])?;
        rows.push(MigrationRow {
            project,
            id,
            sequence,
            status,
            stage,
            source,
            destination,
            resource_id,
            parent_resource_id,
            idempotency_key,
            created_at,
            updated_at,
            response,
        });
    }
    rows.sort_by(|left, right| {
        (&left.project, left.sequence, &left.id).cmp(&(&right.project, right.sequence, &right.id))
    });
    for row in rows {
        let project = text_sql(&row.project);
        let id = text_sql(&row.id);
        let sequence = row.sequence;
        let status = text_sql(&row.status);
        let stage = text_sql(&row.stage);
        let source = text_sql(&row.source);
        let destination = text_sql(&row.destination);
        let resource_id = text_sql(&row.resource_id);
        let parent_resource_id = text_sql(&row.parent_resource_id);
        let idempotency_key = text_sql(&row.idempotency_key);
        let created_at = text_sql(&row.created_at);
        let updated_at = text_sql(&row.updated_at);
        let response = text_sql(&row.response);
        writeln!(
            output,
            "INSERT INTO platform_migrations
               (project_id,id,sequence,status,stage,source,destination,resource_id,parent_resource_id,
                idempotency_key,created_at,updated_at,response)
             VALUES ({project},{id},{sequence},{status},{stage},{source},{destination},{resource_id},
                     {parent_resource_id},{idempotency_key},{created_at},{updated_at},{response})
             ON CONFLICT(project_id,id) DO UPDATE SET sequence=excluded.sequence,status=excluded.status,
               stage=excluded.stage,source=excluded.source,destination=excluded.destination,
               resource_id=excluded.resource_id,parent_resource_id=excluded.parent_resource_id,
               idempotency_key=excluded.idempotency_key,created_at=excluded.created_at,
               updated_at=excluded.updated_at,response=excluded.response;"
        )?;
    }
    output.flush()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Reviews, reports and insights
// ---------------------------------------------------------------------------

struct ReviewInstallationRow {
    project: String,
    id: String,
    provider: String,
    provider_installation_id: String,
    organization: String,
    personal: bool,
    review_new_repositories: bool,
    created_at: String,
    updated_at: String,
}

struct ReviewRepositoryRow {
    project: String,
    id: String,
    sequence: Option<i64>,
    installation_id: String,
    provider_repository_id: String,
    strength: String,
    created_at: String,
    updated_at: String,
}

struct ReviewRow {
    project: String,
    id: String,
    sequence: Option<i64>,
    line: usize,
    repository_id: String,
    repository_sequence: Option<i64>,
    provider_repository_id: String,
    provider_repository_owner: String,
    provider_repository_name: String,
    provider_pull_request_id: String,
    provider_pull_request_author: String,
    provider_commit_hash: String,
    provider_base_commit_hash: String,
    trigger: String,
    provider_comment_id: String,
    status: String,
    verdict: String,
    tier: String,
    tier_reason: String,
    summary: String,
    walkthrough: String,
    reason: String,
    provider_review_id: String,
    strength: String,
    started_at: String,
    completed_at: String,
    created_at: String,
    updated_at: String,
}

struct ReviewFindingRow {
    project: String,
    id: String,
    sequence: Option<i64>,
    line: usize,
    review_id: String,
    review_sequence: Option<i64>,
    path: String,
    start_line: i64,
    end_line: i64,
    severity: String,
    category: String,
    title: String,
    body: String,
    suggestion: String,
    status: String,
    drop_reason: String,
    provider_comment_id: String,
    created_at: String,
}

struct ReviewLearningRow {
    project: String,
    id: String,
    sequence: Option<i64>,
    line: usize,
    repository_id: String,
    repository_sequence: Option<i64>,
    body: String,
    author: String,
    source_url: String,
    created_at: String,
}

struct ReviewEventRow {
    project: String,
    id: String,
    sequence: Option<i64>,
    line: usize,
    review_id: String,
    review_sequence: Option<i64>,
    kind: String,
    time: String,
    data: String,
    created_at: String,
}

struct ReviewUsageRow {
    project: String,
    id: String,
    sequence: Option<i64>,
    resource_type: String,
    resource_id: String,
    resource_sequence: i64,
    role: String,
    provider: String,
    model: String,
    input_tokens: i64,
    output_tokens: i64,
    cached_input_tokens: i64,
    reasoning_tokens: i64,
    duration: i64,
    created_at: String,
}

struct ReportRow {
    project: String,
    id: String,
    sequence: Option<i64>,
    app_id: String,
    kind: String,
    title: String,
    summary: String,
    target_type: String,
    target: String,
    categories: Vec<String>,
    analyzed_at: Option<String>,
    created_at: String,
    updated_at: String,
}

struct InsightRow {
    project: String,
    id: String,
    sequence: Option<i64>,
    line: usize,
    report_id: String,
    report_sequence: Option<i64>,
    kind: String,
    severity: String,
    status: String,
    resource_type: String,
    resource_id: String,
    resource_sequence: i64,
    parent_resource_type: String,
    parent_resource_id: String,
    parent_resource_sequence: i64,
    title: String,
    summary: String,
    ctas: String,
    analyzed_at: Option<String>,
    dismissed_at: Option<String>,
    dismissed_by: String,
    created_at: String,
    updated_at: String,
}

#[derive(Default)]
struct ReviewsImport {
    installations: Vec<ReviewInstallationRow>,
    repositories: Vec<ReviewRepositoryRow>,
    reviews: Vec<ReviewRow>,
    findings: Vec<ReviewFindingRow>,
    learnings: Vec<ReviewLearningRow>,
    events: Vec<ReviewEventRow>,
    usage: Vec<ReviewUsageRow>,
    reports: Vec<ReportRow>,
    insights: Vec<InsightRow>,
    identities: BTreeSet<(String, &'static str, String)>,
    sequences: BTreeSet<(String, &'static str, i64)>,
}

impl ReviewsImport {
    fn identity(&mut self, project: &str, kind: &'static str, id: &str, line: usize) -> Result<()> {
        if !self.identities.insert((project.to_owned(), kind, id.to_owned())) {
            return fail("review", line, format!("duplicate {kind} ID in project"));
        }
        Ok(())
    }

    fn sequence(&mut self, project: &str, kind: &'static str, sequence: Option<i64>, line: usize) -> Result<()> {
        if let Some(sequence) = sequence
            && !self.sequences.insert((project.to_owned(), kind, sequence))
        {
            return fail("review", line, format!("duplicate {kind} sequence in project"));
        }
        Ok(())
    }
}

const STRENGTHS: &[&str] = &["basic", "normal", "expert"];

fn review_installation(project: &str, document: &Map<String, Value>, line: usize) -> Result<ReviewInstallationRow> {
    const KIND: &str = "review installation";
    let (created_at, _) = timestamp_value(document, &["$createdAt", "createdAt"], KIND, line, "creation", true)?
        .expect("required creation timestamp");
    let updated_at = timestamp_value(document, &["$updatedAt", "updatedAt"], KIND, line, "update", false)?
        .map_or_else(|| created_at.clone(), |(value, _)| value);
    Ok(ReviewInstallationRow {
        project: project.to_owned(),
        id: identifier(document, &["$id", "id"], KIND, line, "installation ID")?,
        provider: required_text(document, &["provider"], KIND, line, "provider")?,
        provider_installation_id: required_text(
            document,
            &["providerInstallationId"],
            KIND,
            line,
            "providerInstallationId",
        )?,
        organization: text_or_empty(document, &["organization"], KIND, line, "organization")?,
        personal: boolean_field(document, &["personal"], KIND, line, "personal", false)?,
        review_new_repositories: boolean_field(
            document,
            &["reviewNewRepositories"],
            KIND,
            line,
            "reviewNewRepositories",
            false,
        )?,
        created_at,
        updated_at,
    })
}

fn review_repository(project: &str, document: &Map<String, Value>, line: usize) -> Result<ReviewRepositoryRow> {
    const KIND: &str = "review repository";
    let (created_at, _) = timestamp_value(document, &["$createdAt", "createdAt"], KIND, line, "creation", true)?
        .expect("required creation timestamp");
    let updated_at = timestamp_value(document, &["$updatedAt", "updatedAt"], KIND, line, "update", false)?
        .map_or_else(|| created_at.clone(), |(value, _)| value);
    Ok(ReviewRepositoryRow {
        project: project.to_owned(),
        id: identifier(document, &["$id", "id"], KIND, line, "repository ID")?,
        sequence: sequence_field(document, &["$sequence", "sequence"], KIND, line)?,
        installation_id: required_text(document, &["installationId"], KIND, line, "installationId")?,
        provider_repository_id: required_text(document, &["providerRepositoryId"], KIND, line, "providerRepositoryId")?,
        strength: enum_field(document, &["strength"], STRENGTHS, Some("normal"), KIND, line, "strength")?,
        created_at,
        updated_at,
    })
}

#[allow(clippy::too_many_lines)]
fn review(project: &str, document: &Map<String, Value>, line: usize) -> Result<ReviewRow> {
    const KIND: &str = "review";
    let (created_at, _) = timestamp_value(document, &["$createdAt", "createdAt"], KIND, line, "creation", true)?
        .expect("required creation timestamp");
    let updated_at = timestamp_value(document, &["$updatedAt", "updatedAt"], KIND, line, "update", false)?
        .map_or_else(|| created_at.clone(), |(value, _)| value);
    let walkthrough = array_field(document, &["walkthrough"], KIND, line, "walkthrough")?;
    Ok(ReviewRow {
        project: project.to_owned(),
        id: identifier(document, &["$id", "id"], KIND, line, "review ID")?,
        sequence: sequence_field(document, &["$sequence", "sequence"], KIND, line)?,
        line,
        repository_id: required_text(document, &["repositoryId"], KIND, line, "repositoryId")?,
        repository_sequence: integer_field(
            document,
            &["repositorySequence", "repositoryInternalId"],
            KIND,
            line,
            "repositorySequence",
        )?,
        provider_repository_id: required_text(document, &["providerRepositoryId"], KIND, line, "providerRepositoryId")?,
        provider_repository_owner: text_or_empty(
            document,
            &["providerRepositoryOwner"],
            KIND,
            line,
            "providerRepositoryOwner",
        )?,
        provider_repository_name: text_or_empty(
            document,
            &["providerRepositoryName"],
            KIND,
            line,
            "providerRepositoryName",
        )?,
        provider_pull_request_id: required_text(
            document,
            &["providerPullRequestId"],
            KIND,
            line,
            "providerPullRequestId",
        )?,
        provider_pull_request_author: text_or_empty(
            document,
            &["providerPullRequestAuthor"],
            KIND,
            line,
            "providerPullRequestAuthor",
        )?,
        provider_commit_hash: text_or_empty(document, &["providerCommitHash"], KIND, line, "providerCommitHash")?,
        provider_base_commit_hash: text_or_empty(
            document,
            &["providerBaseCommitHash"],
            KIND,
            line,
            "providerBaseCommitHash",
        )?,
        trigger: required_text(document, &["trigger"], KIND, line, "trigger")?,
        provider_comment_id: text_or_empty(document, &["providerCommentId"], KIND, line, "providerCommentId")?,
        status: enum_field(
            document,
            &["status"],
            &["queued", "processing", "completed", "skipped", "failed", "superseded"],
            None,
            KIND,
            line,
            "status",
        )?,
        verdict: text_or_empty(document, &["verdict"], KIND, line, "verdict")?,
        tier: text_or_empty(document, &["tier"], KIND, line, "tier")?,
        tier_reason: text_or_empty(document, &["tierReason"], KIND, line, "tierReason")?,
        summary: text_or_empty(document, &["summary"], KIND, line, "summary")?,
        walkthrough: serde_json::to_string(&walkthrough)?,
        reason: text_or_empty(document, &["reason"], KIND, line, "reason")?,
        provider_review_id: text_or_empty(document, &["providerReviewId"], KIND, line, "providerReviewId")?,
        strength: enum_field(document, &["strength"], STRENGTHS, Some("normal"), KIND, line, "strength")?,
        started_at: text_or_empty(document, &["startedAt"], KIND, line, "startedAt")?,
        completed_at: text_or_empty(document, &["completedAt"], KIND, line, "completedAt")?,
        created_at,
        updated_at,
    })
}

fn review_finding(
    project: &str,
    document: &Map<String, Value>,
    review_id: Option<&str>,
    review_sequence: Option<i64>,
    line: usize,
) -> Result<ReviewFindingRow> {
    const KIND: &str = "review finding";
    let start_line = required_integer(document, &["startLine"], KIND, line, "startLine")?;
    let end_line = required_integer(document, &["endLine"], KIND, line, "endLine")?;
    if start_line <= 0 || end_line < start_line {
        return fail(KIND, line, "finding line range is invalid");
    }
    let (created_at, _) = timestamp_value(document, &["$createdAt", "createdAt"], KIND, line, "creation", true)?
        .expect("required creation timestamp");
    Ok(ReviewFindingRow {
        project: project.to_owned(),
        id: identifier(document, &["$id", "id"], KIND, line, "finding ID")?,
        sequence: sequence_field(document, &["$sequence", "sequence"], KIND, line)?,
        line,
        review_id: match review_id {
            Some(id) => id.to_owned(),
            None => required_text(document, &["reviewId"], KIND, line, "reviewId")?,
        },
        review_sequence: integer_field(
            document,
            &["reviewSequence", "reviewInternalId"],
            KIND,
            line,
            "reviewSequence",
        )?
        .or(review_sequence),
        path: required_text(document, &["path"], KIND, line, "path")?,
        start_line,
        end_line,
        severity: enum_field(
            document,
            &["severity"],
            &["info", "minor", "major", "critical"],
            None,
            KIND,
            line,
            "severity",
        )?,
        category: required_text(document, &["category"], KIND, line, "category")?,
        title: required_text(document, &["title"], KIND, line, "title")?,
        body: required_text(document, &["body"], KIND, line, "body")?,
        suggestion: text_or_empty(document, &["suggestion"], KIND, line, "suggestion")?,
        status: enum_field(
            document,
            &["status"],
            &["posted", "dropped", "resolved", "dismissed"],
            Some("posted"),
            KIND,
            line,
            "status",
        )?,
        drop_reason: text_or_empty(document, &["dropReason"], KIND, line, "dropReason")?,
        provider_comment_id: text_or_empty(document, &["providerCommentId"], KIND, line, "providerCommentId")?,
        created_at,
    })
}

fn review_learning(project: &str, document: &Map<String, Value>, line: usize) -> Result<ReviewLearningRow> {
    const KIND: &str = "review learning";
    let (created_at, _) = timestamp_value(document, &["$createdAt", "createdAt"], KIND, line, "creation", true)?
        .expect("required creation timestamp");
    Ok(ReviewLearningRow {
        project: project.to_owned(),
        id: identifier(document, &["$id", "id"], KIND, line, "learning ID")?,
        sequence: sequence_field(document, &["$sequence", "sequence"], KIND, line)?,
        line,
        repository_id: required_text(document, &["repositoryId"], KIND, line, "repositoryId")?,
        repository_sequence: integer_field(
            document,
            &["repositorySequence", "repositoryInternalId"],
            KIND,
            line,
            "repositorySequence",
        )?,
        body: required_text(document, &["body"], KIND, line, "body")?,
        author: required_text(document, &["author"], KIND, line, "author")?,
        source_url: text_or_empty(document, &["sourceUrl"], KIND, line, "sourceUrl")?,
        created_at,
    })
}

fn review_event(
    project: &str,
    document: &Map<String, Value>,
    review_id: Option<&str>,
    review_sequence: Option<i64>,
    line: usize,
) -> Result<ReviewEventRow> {
    const KIND: &str = "review event";
    let data = match document.get("data") {
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(value @ Value::Object(_)) | Some(value @ Value::Array(_)) => value.clone(),
        Some(_) => return fail(KIND, line, "data must be an object or an array"),
    };
    let (time, _) = timestamp_value(document, &["time"], KIND, line, "event", true)?.expect("required event time");
    let (created_at, _) = timestamp_value(document, &["$createdAt", "createdAt"], KIND, line, "creation", true)?
        .expect("required creation timestamp");
    Ok(ReviewEventRow {
        project: project.to_owned(),
        id: identifier(document, &["$id", "id"], KIND, line, "event ID")?,
        sequence: sequence_field(document, &["$sequence", "sequence"], KIND, line)?,
        line,
        review_id: match review_id {
            Some(id) => id.to_owned(),
            None => required_text(document, &["reviewId"], KIND, line, "reviewId")?,
        },
        review_sequence: integer_field(
            document,
            &["reviewSequence", "reviewInternalId"],
            KIND,
            line,
            "reviewSequence",
        )?
        .or(review_sequence),
        kind: required_text(document, &["type"], KIND, line, "type")?,
        time,
        data: serde_json::to_string(&data)?,
        created_at,
    })
}

fn review_usage(
    project: &str,
    document: &Map<String, Value>,
    parent: Option<(&str, i64)>,
    line: usize,
) -> Result<ReviewUsageRow> {
    const KIND: &str = "review usage";
    let count = |field: &str| -> Result<i64> {
        let value = integer_field(document, &[field], KIND, line, field)?.unwrap_or(0);
        if value < 0 {
            return fail(KIND, line, format!("{field} must not be negative"));
        }
        Ok(value)
    };
    let resource_type = match text_or_empty(document, &["resourceType"], KIND, line, "resourceType")? {
        value if value.is_empty() => parent.map(|(kind, _)| kind.to_owned()),
        value => Some(value),
    }
    .ok_or_else(|| format!("{KIND} record {line}: resourceType is required"))?;
    let resource_id = match text_or_empty(document, &["resourceId"], KIND, line, "resourceId")? {
        value if value.is_empty() => parent.map(|(_, id)| id.to_string()),
        value => Some(value),
    }
    .ok_or_else(|| format!("{KIND} record {line}: resourceId is required"))?;
    let resource_sequence =
        match integer_field(document, &["resourceSequence", "resourceInternalId"], KIND, line, "resourceSequence")? {
            Some(value) => value,
            None => parent
                .map(|(_, sequence)| sequence)
                .ok_or_else(|| format!("{KIND} record {line}: resourceSequence is required"))?,
        };
    let (created_at, _) = timestamp_value(document, &["$createdAt", "createdAt"], KIND, line, "creation", true)?
        .expect("required creation timestamp");
    Ok(ReviewUsageRow {
        project: project.to_owned(),
        id: identifier(document, &["$id", "id"], KIND, line, "usage ID")?,
        sequence: sequence_field(document, &["$sequence", "sequence"], KIND, line)?,
        resource_type,
        resource_id,
        resource_sequence,
        role: required_text(document, &["role"], KIND, line, "role")?,
        provider: required_text(document, &["provider"], KIND, line, "provider")?,
        model: required_text(document, &["model"], KIND, line, "model")?,
        input_tokens: count("inputTokens")?,
        output_tokens: count("outputTokens")?,
        cached_input_tokens: count("cachedInputTokens")?,
        reasoning_tokens: count("reasoningTokens")?,
        duration: count("durationMs")?,
        created_at,
    })
}

fn report(project: &str, document: &Map<String, Value>, line: usize) -> Result<ReportRow> {
    const KIND: &str = "report";
    let (created_at, _) = timestamp_value(document, &["$createdAt", "createdAt"], KIND, line, "creation", true)?
        .expect("required creation timestamp");
    let updated_at = timestamp_value(document, &["$updatedAt", "updatedAt"], KIND, line, "update", false)?
        .map_or_else(|| created_at.clone(), |(value, _)| value);
    let analyzed_at =
        timestamp_value(document, &["analyzedAt"], KIND, line, "analyzedAt", false)?.map(|(value, _)| value);
    Ok(ReportRow {
        project: project.to_owned(),
        id: identifier(document, &["$id", "id"], KIND, line, "report ID")?,
        sequence: sequence_field(document, &["$sequence", "sequence"], KIND, line)?,
        app_id: text_or_empty(document, &["appId"], KIND, line, "appId")?,
        kind: required_text(document, &["type"], KIND, line, "type")?,
        title: required_text(document, &["title"], KIND, line, "title")?,
        summary: text_or_empty(document, &["summary"], KIND, line, "summary")?,
        target_type: required_text(document, &["targetType"], KIND, line, "targetType")?,
        target: required_text(document, &["target"], KIND, line, "target")?,
        categories: string_array_field(document, &["categories"], KIND, line, "categories")?,
        analyzed_at,
        created_at,
        updated_at,
    })
}

fn insight(
    project: &str,
    document: &Map<String, Value>,
    report_id: Option<&str>,
    report_sequence: Option<i64>,
    line: usize,
) -> Result<InsightRow> {
    const KIND: &str = "insight";
    let (created_at, _) = timestamp_value(document, &["$createdAt", "createdAt"], KIND, line, "creation", true)?
        .expect("required creation timestamp");
    let updated_at = timestamp_value(document, &["$updatedAt", "updatedAt"], KIND, line, "update", false)?
        .map_or_else(|| created_at.clone(), |(value, _)| value);
    let analyzed_at =
        timestamp_value(document, &["analyzedAt"], KIND, line, "analyzedAt", false)?.map(|(value, _)| value);
    let dismissed_at =
        timestamp_value(document, &["dismissedAt"], KIND, line, "dismissedAt", false)?.map(|(value, _)| value);
    Ok(InsightRow {
        project: project.to_owned(),
        id: identifier(document, &["$id", "id"], KIND, line, "insight ID")?,
        sequence: sequence_field(document, &["$sequence", "sequence"], KIND, line)?,
        line,
        report_id: match report_id {
            Some(id) => id.to_owned(),
            None => required_text(document, &["reportId"], KIND, line, "reportId")?,
        },
        report_sequence: integer_field(
            document,
            &["reportSequence", "reportInternalId"],
            KIND,
            line,
            "reportSequence",
        )?
        .or(report_sequence),
        kind: required_text(document, &["type"], KIND, line, "type")?,
        severity: enum_field(document, &["severity"], &["info", "warning", "critical"], None, KIND, line, "severity")?,
        status: enum_field(document, &["status"], &["active", "dismissed"], Some("active"), KIND, line, "status")?,
        resource_type: required_text(document, &["resourceType"], KIND, line, "resourceType")?,
        resource_id: required_text(document, &["resourceId"], KIND, line, "resourceId")?,
        resource_sequence: integer_field(document, &["resourceSequence"], KIND, line, "resourceSequence")?.unwrap_or(0),
        parent_resource_type: text_or_empty(document, &["parentResourceType"], KIND, line, "parentResourceType")?,
        parent_resource_id: text_or_empty(document, &["parentResourceId"], KIND, line, "parentResourceId")?,
        parent_resource_sequence: integer_field(
            document,
            &["parentResourceSequence"],
            KIND,
            line,
            "parentResourceSequence",
        )?
        .unwrap_or(0),
        title: required_text(document, &["title"], KIND, line, "title")?,
        summary: text_or_empty(document, &["summary"], KIND, line, "summary")?,
        ctas: serde_json::to_string(&insight_ctas(array_field(document, &["ctas"], KIND, line, "ctas")?))?,
        analyzed_at,
        dismissed_at,
        dismissed_by: text_or_empty(document, &["dismissedBy"], KIND, line, "dismissedBy")?,
        created_at,
        updated_at,
    })
}

pub fn write_reviews_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    const KIND: &str = "review";
    let mut import = ReviewsImport::default();
    for (index, raw) in input.lines().enumerate() {
        let line = index + 1;
        let raw = raw?;
        if raw.trim().is_empty() {
            continue;
        }
        let mut wrapper = parse_object(&raw, KIND, line)?;
        let project = take_project(&mut wrapper, KIND, line)?;
        let mut resource = false;
        let mut line_review: Option<(String, Option<i64>)> = None;
        let mut line_report: Option<(String, Option<i64>)> = None;
        if let Some(document) = take_object(&mut wrapper, "installation", KIND, line, false)? {
            resource = true;
            let row = review_installation(&project, &document, line)?;
            import.identity(&project, "installation", &row.id, line)?;
            import.installations.push(row);
        }
        if let Some(document) = take_object(&mut wrapper, "repository", KIND, line, false)? {
            resource = true;
            let row = review_repository(&project, &document, line)?;
            import.identity(&project, "repository", &row.id, line)?;
            import.sequence(&project, "repository", row.sequence, line)?;
            import.repositories.push(row);
        }
        if let Some(document) = take_object(&mut wrapper, "review", KIND, line, false)? {
            resource = true;
            let row = review(&project, &document, line)?;
            import.identity(&project, "review", &row.id, line)?;
            import.sequence(&project, "review", row.sequence, line)?;
            let review_id = row.id.clone();
            let review_sequence = row.sequence;
            line_review = Some((review_id.clone(), review_sequence));
            import.reviews.push(row);
            let mut children = document;
            for finding in take_objects(&mut children, "findings", KIND, line)? {
                let row = review_finding(&project, &finding, Some(&review_id), review_sequence, line)?;
                import.identity(&project, "finding", &row.id, line)?;
                import.sequence(&project, "finding", row.sequence, line)?;
                import.findings.push(row);
            }
            for event in take_objects(&mut children, "events", KIND, line)? {
                let row = review_event(&project, &event, Some(&review_id), review_sequence, line)?;
                import.identity(&project, "event", &row.id, line)?;
                import.sequence(&project, "event", row.sequence, line)?;
                import.events.push(row);
            }
            if let Some(usage) = children.get("usage").and_then(Value::as_array) {
                for (position, entry) in usage.iter().enumerate() {
                    let Value::Object(entry) = entry else {
                        return fail(KIND, line, format!("usage[{position}] must be an object"));
                    };
                    let row = review_usage(&project, entry, Some(("reviews", review_sequence.unwrap_or(0))), line)?;
                    import.identity(&project, "usage", &row.id, line)?;
                    import.sequence(&project, "usage", row.sequence, line)?;
                    import.usage.push(row);
                }
            }
        }
        for finding in take_objects(&mut wrapper, "findings", KIND, line)? {
            resource = true;
            let row = review_finding(
                &project,
                &finding,
                line_review.as_ref().map(|(id, _)| id.as_str()),
                line_review.as_ref().and_then(|(_, sequence)| *sequence),
                line,
            )?;
            import.identity(&project, "finding", &row.id, line)?;
            import.sequence(&project, "finding", row.sequence, line)?;
            import.findings.push(row);
        }
        for event in take_objects(&mut wrapper, "events", KIND, line)? {
            resource = true;
            let row = review_event(
                &project,
                &event,
                line_review.as_ref().map(|(id, _)| id.as_str()),
                line_review.as_ref().and_then(|(_, sequence)| *sequence),
                line,
            )?;
            import.identity(&project, "event", &row.id, line)?;
            import.sequence(&project, "event", row.sequence, line)?;
            import.events.push(row);
        }
        if let Some(usage) = wrapper.get("usage").and_then(Value::as_array) {
            for (position, entry) in usage.iter().enumerate() {
                resource = true;
                let Value::Object(entry) = entry else {
                    return fail(KIND, line, format!("usage[{position}] must be an object"));
                };
                let parent = line_review.as_ref().map(|(_, sequence)| ("reviews", sequence.unwrap_or(0)));
                let row = review_usage(&project, entry, parent, line)?;
                import.identity(&project, "usage", &row.id, line)?;
                import.sequence(&project, "usage", row.sequence, line)?;
                import.usage.push(row);
            }
        }
        if let Some(document) = take_object(&mut wrapper, "learning", KIND, line, false)? {
            resource = true;
            let row = review_learning(&project, &document, line)?;
            import.identity(&project, "learning", &row.id, line)?;
            import.sequence(&project, "learning", row.sequence, line)?;
            import.learnings.push(row);
        }
        if let Some(document) = take_object(&mut wrapper, "report", KIND, line, false)? {
            resource = true;
            let row = report(&project, &document, line)?;
            import.identity(&project, "report", &row.id, line)?;
            import.sequence(&project, "report", row.sequence, line)?;
            let report_id = row.id.clone();
            let report_sequence = row.sequence;
            line_report = Some((report_id.clone(), report_sequence));
            import.reports.push(row);
            let mut children = document;
            for insight_document in take_objects(&mut children, "insights", KIND, line)? {
                let row = insight(&project, &insight_document, Some(&report_id), report_sequence, line)?;
                import.identity(&project, "insight", &row.id, line)?;
                import.sequence(&project, "insight", row.sequence, line)?;
                import.insights.push(row);
            }
        }
        for insight_document in take_objects(&mut wrapper, "insights", KIND, line)? {
            resource = true;
            let row = insight(
                &project,
                &insight_document,
                line_report.as_ref().map(|(id, _)| id.as_str()),
                line_report.as_ref().and_then(|(_, sequence)| *sequence),
                line,
            )?;
            import.identity(&project, "insight", &row.id, line)?;
            import.sequence(&project, "insight", row.sequence, line)?;
            import.insights.push(row);
        }
        if !resource {
            return fail(KIND, line, "expected installation, repository, review, learning or report");
        }
    }

    let repositories: BTreeMap<(String, String), Option<i64>> =
        import.repositories.iter().map(|row| ((row.project.clone(), row.id.clone()), row.sequence)).collect();
    let reviews: BTreeMap<(String, String), Option<i64>> =
        import.reviews.iter().map(|row| ((row.project.clone(), row.id.clone()), row.sequence)).collect();
    let reports: BTreeMap<(String, String), Option<i64>> =
        import.reports.iter().map(|row| ((row.project.clone(), row.id.clone()), row.sequence)).collect();
    for row in &mut import.reviews {
        if row.repository_sequence.is_none() {
            row.repository_sequence =
                repositories.get(&(row.project.clone(), row.repository_id.clone())).copied().flatten();
            if row.repository_sequence.is_none() {
                return fail(
                    "review",
                    row.line,
                    "repositorySequence is required when the repository is not in this import",
                );
            }
        }
    }
    for row in &mut import.findings {
        if row.review_sequence.is_none() {
            row.review_sequence = reviews.get(&(row.project.clone(), row.review_id.clone())).copied().flatten();
            if row.review_sequence.is_none() {
                return fail(
                    "review finding",
                    row.line,
                    "reviewSequence is required when the review is not in this import",
                );
            }
        }
    }
    for row in &mut import.events {
        if row.review_sequence.is_none() {
            row.review_sequence = reviews.get(&(row.project.clone(), row.review_id.clone())).copied().flatten();
            if row.review_sequence.is_none() {
                return fail(
                    "review event",
                    row.line,
                    "reviewSequence is required when the review is not in this import",
                );
            }
        }
    }
    for row in &mut import.learnings {
        if row.repository_sequence.is_none() {
            row.repository_sequence =
                repositories.get(&(row.project.clone(), row.repository_id.clone())).copied().flatten();
            if row.repository_sequence.is_none() {
                return fail(
                    "review learning",
                    row.line,
                    "repositorySequence is required when the repository is not in this import",
                );
            }
        }
    }
    for row in &mut import.insights {
        if row.report_sequence.is_none() {
            row.report_sequence = reports.get(&(row.project.clone(), row.report_id.clone())).copied().flatten();
            if row.report_sequence.is_none() {
                return fail("insight", row.line, "reportSequence is required when the report is not in this import");
            }
        }
    }

    import.installations.sort_by(|left, right| (&left.project, &left.id).cmp(&(&right.project, &right.id)));
    import.repositories.sort_by(|left, right| {
        (&left.project, left.sequence.is_none(), left.sequence, &left.id).cmp(&(
            &right.project,
            right.sequence.is_none(),
            right.sequence,
            &right.id,
        ))
    });
    import.reviews.sort_by(|left, right| {
        (&left.project, left.sequence.is_none(), left.sequence, &left.id).cmp(&(
            &right.project,
            right.sequence.is_none(),
            right.sequence,
            &right.id,
        ))
    });
    import.findings.sort_by(|left, right| {
        (&left.project, left.review_sequence, left.sequence, &left.id).cmp(&(
            &right.project,
            right.review_sequence,
            right.sequence,
            &right.id,
        ))
    });
    import.learnings.sort_by(|left, right| {
        (&left.project, left.repository_sequence, left.sequence, &left.id).cmp(&(
            &right.project,
            right.repository_sequence,
            right.sequence,
            &right.id,
        ))
    });
    import.events.sort_by(|left, right| {
        (&left.project, left.review_sequence, left.sequence, &left.id).cmp(&(
            &right.project,
            right.review_sequence,
            right.sequence,
            &right.id,
        ))
    });
    import.usage.sort_by(|left, right| {
        (&left.project, left.sequence, &left.id).cmp(&(&right.project, right.sequence, &right.id))
    });
    import.reports.sort_by(|left, right| {
        (&left.project, left.sequence.is_none(), left.sequence, &left.id).cmp(&(
            &right.project,
            right.sequence.is_none(),
            right.sequence,
            &right.id,
        ))
    });
    import.insights.sort_by(|left, right| {
        (&left.project, left.sequence.is_none(), left.sequence, &left.id).cmp(&(
            &right.project,
            right.sequence.is_none(),
            right.sequence,
            &right.id,
        ))
    });

    for row in import.installations {
        let project = text_sql(&row.project);
        let id = text_sql(&row.id);
        let provider = text_sql(&row.provider);
        let provider_installation_id = text_sql(&row.provider_installation_id);
        let organization = text_sql(&row.organization);
        let personal = bool_sql(row.personal);
        let review_new_repositories = bool_sql(row.review_new_repositories);
        let created_at = text_sql(&row.created_at);
        let updated_at = text_sql(&row.updated_at);
        writeln!(
            output,
            "INSERT INTO platform_review_installations
               (project_id,id,provider,provider_installation_id,organization,personal,
                review_new_repositories,created_at,updated_at)
             VALUES ({project},{id},{provider},{provider_installation_id},{organization},{personal},
                     {review_new_repositories},{created_at},{updated_at})
             ON CONFLICT(project_id,id) DO UPDATE SET provider=excluded.provider,
               provider_installation_id=excluded.provider_installation_id,
               organization=excluded.organization,personal=excluded.personal,
               review_new_repositories=excluded.review_new_repositories,
               created_at=excluded.created_at,updated_at=excluded.updated_at;"
        )?;
    }
    for row in import.repositories {
        let project = text_sql(&row.project);
        let id = text_sql(&row.id);
        let sequence = int_sql(row.sequence);
        let installation_id = text_sql(&row.installation_id);
        let provider_repository_id = text_sql(&row.provider_repository_id);
        let strength = text_sql(&row.strength);
        let created_at = text_sql(&row.created_at);
        let updated_at = text_sql(&row.updated_at);
        writeln!(
            output,
            "INSERT INTO platform_review_repositories
               (project_id,id,sequence,installation_id,provider_repository_id,strength,created_at,updated_at)
             VALUES ({project},{id},{sequence},{installation_id},{provider_repository_id},{strength},
                     {created_at},{updated_at})
             ON CONFLICT(project_id,id) DO UPDATE SET sequence=coalesce(excluded.sequence,platform_review_repositories.sequence),
               installation_id=excluded.installation_id,provider_repository_id=excluded.provider_repository_id,
               strength=excluded.strength,created_at=excluded.created_at,updated_at=excluded.updated_at;"
        )?;
    }
    for row in import.reviews {
        let project = text_sql(&row.project);
        let id = text_sql(&row.id);
        let sequence = int_sql(row.sequence);
        let repository_id = text_sql(&row.repository_id);
        let repository_sequence = row.repository_sequence.unwrap_or(0);
        let provider_repository_id = text_sql(&row.provider_repository_id);
        let provider_repository_owner = text_sql(&row.provider_repository_owner);
        let provider_repository_name = text_sql(&row.provider_repository_name);
        let provider_pull_request_id = text_sql(&row.provider_pull_request_id);
        let provider_pull_request_author = text_sql(&row.provider_pull_request_author);
        let provider_commit_hash = text_sql(&row.provider_commit_hash);
        let provider_base_commit_hash = text_sql(&row.provider_base_commit_hash);
        let trigger = text_sql(&row.trigger);
        let provider_comment_id = text_sql(&row.provider_comment_id);
        let status = text_sql(&row.status);
        let verdict = text_sql(&row.verdict);
        let tier = text_sql(&row.tier);
        let tier_reason = text_sql(&row.tier_reason);
        let summary = text_sql(&row.summary);
        let walkthrough = text_sql(&row.walkthrough);
        let reason = text_sql(&row.reason);
        let provider_review_id = text_sql(&row.provider_review_id);
        let strength = text_sql(&row.strength);
        let started_at = text_sql(&row.started_at);
        let completed_at = text_sql(&row.completed_at);
        let created_at = text_sql(&row.created_at);
        let updated_at = text_sql(&row.updated_at);
        writeln!(
            output,
            "INSERT INTO platform_review_reviews
               (project_id,id,sequence,repository_id,repository_sequence,provider_repository_id,
                provider_repository_owner,provider_repository_name,provider_pull_request_id,
                provider_pull_request_author,provider_commit_hash,provider_base_commit_hash,trigger,
                provider_comment_id,status,verdict,tier,tier_reason,summary,walkthrough,reason,
                provider_review_id,strength,started_at,completed_at,created_at,updated_at)
             VALUES ({project},{id},{sequence},{repository_id},{repository_sequence},{provider_repository_id},
                     {provider_repository_owner},{provider_repository_name},{provider_pull_request_id},
                     {provider_pull_request_author},{provider_commit_hash},{provider_base_commit_hash},{trigger},
                     {provider_comment_id},{status},{verdict},{tier},{tier_reason},{summary},{walkthrough},
                     {reason},{provider_review_id},{strength},{started_at},{completed_at},{created_at},{updated_at})
             ON CONFLICT(project_id,id) DO UPDATE SET
               sequence=coalesce(excluded.sequence,platform_review_reviews.sequence),
               repository_id=excluded.repository_id,repository_sequence=excluded.repository_sequence,
               provider_repository_id=excluded.provider_repository_id,
               provider_repository_owner=excluded.provider_repository_owner,
               provider_repository_name=excluded.provider_repository_name,
               provider_pull_request_id=excluded.provider_pull_request_id,
               provider_pull_request_author=excluded.provider_pull_request_author,
               provider_commit_hash=excluded.provider_commit_hash,
               provider_base_commit_hash=excluded.provider_base_commit_hash,trigger=excluded.trigger,
               provider_comment_id=excluded.provider_comment_id,status=excluded.status,
               verdict=excluded.verdict,tier=excluded.tier,tier_reason=excluded.tier_reason,
               summary=excluded.summary,walkthrough=excluded.walkthrough,reason=excluded.reason,
               provider_review_id=excluded.provider_review_id,strength=excluded.strength,
               started_at=excluded.started_at,completed_at=excluded.completed_at,
               created_at=excluded.created_at,updated_at=excluded.updated_at;"
        )?;
    }
    for row in import.findings {
        let project = text_sql(&row.project);
        let id = text_sql(&row.id);
        let sequence = int_sql(row.sequence);
        let review_id = text_sql(&row.review_id);
        let review_sequence = row.review_sequence.unwrap_or(0);
        let path = text_sql(&row.path);
        let start_line = row.start_line;
        let end_line = row.end_line;
        let severity = text_sql(&row.severity);
        let category = text_sql(&row.category);
        let title = text_sql(&row.title);
        let body = text_sql(&row.body);
        let suggestion = text_sql(&row.suggestion);
        let status = text_sql(&row.status);
        let drop_reason = text_sql(&row.drop_reason);
        let provider_comment_id = text_sql(&row.provider_comment_id);
        let created_at = text_sql(&row.created_at);
        writeln!(
            output,
            "INSERT INTO platform_review_findings
               (project_id,id,sequence,review_id,review_sequence,path,start_line,end_line,severity,
                category,title,body,suggestion,status,drop_reason,provider_comment_id,created_at)
             VALUES ({project},{id},{sequence},{review_id},{review_sequence},{path},{start_line},{end_line},
                     {severity},{category},{title},{body},{suggestion},{status},{drop_reason},
                     {provider_comment_id},{created_at})
             ON CONFLICT(project_id,id) DO UPDATE SET
               sequence=coalesce(excluded.sequence,platform_review_findings.sequence),
               review_id=excluded.review_id,review_sequence=excluded.review_sequence,path=excluded.path,
               start_line=excluded.start_line,end_line=excluded.end_line,severity=excluded.severity,
               category=excluded.category,title=excluded.title,body=excluded.body,
               suggestion=excluded.suggestion,status=excluded.status,drop_reason=excluded.drop_reason,
               provider_comment_id=excluded.provider_comment_id,created_at=excluded.created_at;"
        )?;
    }
    for row in import.learnings {
        let project = text_sql(&row.project);
        let id = text_sql(&row.id);
        let sequence = int_sql(row.sequence);
        let repository_id = text_sql(&row.repository_id);
        let repository_sequence = row.repository_sequence.unwrap_or(0);
        let body = text_sql(&row.body);
        let author = text_sql(&row.author);
        let source_url = text_sql(&row.source_url);
        let created_at = text_sql(&row.created_at);
        writeln!(
            output,
            "INSERT INTO platform_review_learnings
               (project_id,id,sequence,repository_id,repository_sequence,body,author,source_url,created_at)
             VALUES ({project},{id},{sequence},{repository_id},{repository_sequence},{body},{author},
                     {source_url},{created_at})
             ON CONFLICT(project_id,id) DO UPDATE SET
               sequence=coalesce(excluded.sequence,platform_review_learnings.sequence),
               repository_id=excluded.repository_id,repository_sequence=excluded.repository_sequence,
               body=excluded.body,author=excluded.author,source_url=excluded.source_url,
               created_at=excluded.created_at;"
        )?;
    }
    for row in import.events {
        let project = text_sql(&row.project);
        let id = text_sql(&row.id);
        let sequence = int_sql(row.sequence);
        let review_id = text_sql(&row.review_id);
        let review_sequence = row.review_sequence.unwrap_or(0);
        let kind = text_sql(&row.kind);
        let time = text_sql(&row.time);
        let data = text_sql(&row.data);
        let created_at = text_sql(&row.created_at);
        writeln!(
            output,
            "INSERT INTO platform_review_events
               (project_id,id,sequence,review_id,review_sequence,type,time,data,created_at)
             VALUES ({project},{id},{sequence},{review_id},{review_sequence},{kind},{time},{data},{created_at})
             ON CONFLICT(project_id,id) DO UPDATE SET
               sequence=coalesce(excluded.sequence,platform_review_events.sequence),
               review_id=excluded.review_id,review_sequence=excluded.review_sequence,type=excluded.type,
               time=excluded.time,data=excluded.data,created_at=excluded.created_at;"
        )?;
    }
    for row in import.usage {
        let project = text_sql(&row.project);
        let id = text_sql(&row.id);
        let sequence = int_sql(row.sequence);
        let resource_type = text_sql(&row.resource_type);
        let resource_id = text_sql(&row.resource_id);
        let resource_sequence = row.resource_sequence;
        let role = text_sql(&row.role);
        let provider = text_sql(&row.provider);
        let model = text_sql(&row.model);
        let input_tokens = row.input_tokens;
        let output_tokens = row.output_tokens;
        let cached_input_tokens = row.cached_input_tokens;
        let reasoning_tokens = row.reasoning_tokens;
        let duration = row.duration;
        let created_at = text_sql(&row.created_at);
        writeln!(
            output,
            "INSERT INTO platform_review_usage
               (project_id,id,sequence,resource_type,resource_id,resource_sequence,role,provider,model,
                input_tokens,output_tokens,cached_input_tokens,reasoning_tokens,duration,created_at)
             VALUES ({project},{id},{sequence},{resource_type},{resource_id},{resource_sequence},{role},
                     {provider},{model},{input_tokens},{output_tokens},{cached_input_tokens},
                     {reasoning_tokens},{duration},{created_at})
             ON CONFLICT(project_id,id) DO UPDATE SET
               sequence=coalesce(excluded.sequence,platform_review_usage.sequence),
               resource_type=excluded.resource_type,resource_id=excluded.resource_id,
               resource_sequence=excluded.resource_sequence,role=excluded.role,provider=excluded.provider,
               model=excluded.model,input_tokens=excluded.input_tokens,
               output_tokens=excluded.output_tokens,cached_input_tokens=excluded.cached_input_tokens,
               reasoning_tokens=excluded.reasoning_tokens,duration=excluded.duration,
               created_at=excluded.created_at;"
        )?;
    }
    for row in import.reports {
        let project = text_sql(&row.project);
        let id = text_sql(&row.id);
        let sequence = int_sql(row.sequence);
        let app_id = text_sql(&row.app_id);
        let kind = text_sql(&row.kind);
        let title = text_sql(&row.title);
        let summary = text_sql(&row.summary);
        let target_type = text_sql(&row.target_type);
        let target = text_sql(&row.target);
        let categories = json_array_sql(&row.categories);
        let analyzed_at = option_sql(row.analyzed_at.as_deref());
        let created_at = text_sql(&row.created_at);
        let updated_at = text_sql(&row.updated_at);
        writeln!(
            output,
            "INSERT INTO platform_reports
               (project_id,id,sequence,app_id,type,title,summary,target_type,target,categories,
                analyzed_at,created_at,updated_at)
             VALUES ({project},{id},{sequence},{app_id},{kind},{title},{summary},{target_type},{target},
                     {categories},{analyzed_at},{created_at},{updated_at})
             ON CONFLICT(project_id,id) DO UPDATE SET
               sequence=coalesce(excluded.sequence,platform_reports.sequence),app_id=excluded.app_id,
               type=excluded.type,title=excluded.title,summary=excluded.summary,
               target_type=excluded.target_type,target=excluded.target,categories=excluded.categories,
               analyzed_at=excluded.analyzed_at,created_at=excluded.created_at,
               updated_at=excluded.updated_at;"
        )?;
    }
    for row in import.insights {
        let project = text_sql(&row.project);
        let id = text_sql(&row.id);
        let sequence = int_sql(row.sequence);
        let report_id = text_sql(&row.report_id);
        let report_sequence = row.report_sequence.unwrap_or(0);
        let kind = text_sql(&row.kind);
        let severity = text_sql(&row.severity);
        let status = text_sql(&row.status);
        let resource_type = text_sql(&row.resource_type);
        let resource_id = text_sql(&row.resource_id);
        let resource_sequence = row.resource_sequence;
        let parent_resource_type = text_sql(&row.parent_resource_type);
        let parent_resource_id = text_sql(&row.parent_resource_id);
        let parent_resource_sequence = row.parent_resource_sequence;
        let title = text_sql(&row.title);
        let summary = text_sql(&row.summary);
        let ctas = text_sql(&row.ctas);
        let analyzed_at = option_sql(row.analyzed_at.as_deref());
        let dismissed_at = option_sql(row.dismissed_at.as_deref());
        let dismissed_by = text_sql(&row.dismissed_by);
        let created_at = text_sql(&row.created_at);
        let updated_at = text_sql(&row.updated_at);
        writeln!(
            output,
            "INSERT INTO platform_insights
               (project_id,id,sequence,report_id,report_sequence,type,severity,status,resource_type,
                resource_id,resource_sequence,parent_resource_type,parent_resource_id,
                parent_resource_sequence,title,summary,ctas,analyzed_at,dismissed_at,dismissed_by,
                created_at,updated_at)
             VALUES ({project},{id},{sequence},{report_id},{report_sequence},{kind},{severity},{status},
                     {resource_type},{resource_id},{resource_sequence},{parent_resource_type},
                     {parent_resource_id},{parent_resource_sequence},{title},{summary},{ctas},
                     {analyzed_at},{dismissed_at},{dismissed_by},{created_at},{updated_at})
             ON CONFLICT(project_id,id) DO UPDATE SET
               sequence=coalesce(excluded.sequence,platform_insights.sequence),
               report_id=excluded.report_id,report_sequence=excluded.report_sequence,type=excluded.type,
               severity=excluded.severity,status=excluded.status,resource_type=excluded.resource_type,
               resource_id=excluded.resource_id,resource_sequence=excluded.resource_sequence,
               parent_resource_type=excluded.parent_resource_type,
               parent_resource_id=excluded.parent_resource_id,
               parent_resource_sequence=excluded.parent_resource_sequence,title=excluded.title,
               summary=excluded.summary,ctas=excluded.ctas,analyzed_at=excluded.analyzed_at,
               dismissed_at=excluded.dismissed_at,dismissed_by=excluded.dismissed_by,
               created_at=excluded.created_at,updated_at=excluded.updated_at;"
        )?;
    }
    output.flush()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Notifications
// ---------------------------------------------------------------------------

struct NotificationRow {
    project: String,
    id: String,
    sequence: Option<i64>,
    target_project_id: String,
    target_project_sequence: String,
    message_id: String,
    recipient_hash: String,
    kind: String,
    channel: String,
    resource_type: String,
    resource_id: String,
    resource_internal_id: String,
    parent_resource_type: String,
    parent_resource_id: String,
    parent_resource_internal_id: String,
    team_id: String,
    team_internal_id: String,
    title: String,
    body: String,
    read: bool,
    first_seen: Option<String>,
    last_seen: Option<String>,
    permissions: Vec<String>,
    created_at: String,
    updated_at: String,
}

pub fn write_notifications_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    const KIND: &str = "notification";
    let mut rows = Vec::new();
    let mut identities = BTreeSet::new();
    let mut sequences = BTreeSet::new();
    let mut messages = BTreeSet::new();
    for (index, raw) in input.lines().enumerate() {
        let line = index + 1;
        let raw = raw?;
        if raw.trim().is_empty() {
            continue;
        }
        let mut wrapper = parse_object(&raw, KIND, line)?;
        let project = take_project(&mut wrapper, KIND, line)?;
        let document = take_object(&mut wrapper, "notification", KIND, line, true)?.expect("required notification");
        let id = identifier(&document, &["$id", "id"], KIND, line, "notification ID")?;
        if !identities.insert((project.clone(), id.clone())) {
            return fail(KIND, line, "duplicate notification ID in project");
        }
        let sequence = sequence_field(&document, &["$sequence", "sequence"], KIND, line)?;
        if let Some(sequence) = sequence
            && !sequences.insert(sequence)
        {
            return fail(KIND, line, "duplicate notification sequence");
        }
        let message_id = text_or_empty(&document, &["messageId"], KIND, line, "messageId")?;
        let channel =
            text_field(&document, &["channel"], KIND, line, "channel")?.unwrap_or_else(|| "console".to_owned());
        let recipient_hash = text_or_empty(&document, &["recipientHash"], KIND, line, "recipientHash")?;
        if !message_id.is_empty() {
            if recipient_hash.is_empty() {
                return fail(KIND, line, "recipientHash is required when messageId is set");
            }
            if !messages.insert((project.clone(), message_id.clone(), channel.clone(), recipient_hash.clone())) {
                return fail(KIND, line, "duplicate notification message for recipient");
            }
        }
        let (created_at, _) = timestamp_value(&document, &["$createdAt", "createdAt"], KIND, line, "creation", true)?
            .expect("required creation timestamp");
        let updated_at = timestamp_value(&document, &["$updatedAt", "updatedAt"], KIND, line, "update", false)?
            .map_or_else(|| created_at.clone(), |(value, _)| value);
        let first_seen =
            timestamp_value(&document, &["firstSeen"], KIND, line, "firstSeen", false)?.map(|(value, _)| value);
        let last_seen =
            timestamp_value(&document, &["lastSeen"], KIND, line, "lastSeen", false)?.map(|(value, _)| value);
        rows.push(NotificationRow {
            project,
            id,
            sequence,
            target_project_id: text_or_empty(&document, &["projectId", "targetProjectId"], KIND, line, "projectId")?,
            target_project_sequence: text_or_empty(
                &document,
                &["targetProjectSequence", "projectInternalId"],
                KIND,
                line,
                "targetProjectSequence",
            )?,
            message_id,
            recipient_hash,
            kind: text_field(&document, &["type"], KIND, line, "type")?.unwrap_or_else(|| "info".to_owned()),
            channel,
            resource_type: required_text(&document, &["resourceType"], KIND, line, "resourceType")?,
            resource_id: required_text(&document, &["resourceId"], KIND, line, "resourceId")?,
            resource_internal_id: text_or_empty(&document, &["resourceInternalId"], KIND, line, "resourceInternalId")?,
            parent_resource_type: text_or_empty(&document, &["parentResourceType"], KIND, line, "parentResourceType")?,
            parent_resource_id: text_or_empty(&document, &["parentResourceId"], KIND, line, "parentResourceId")?,
            parent_resource_internal_id: text_or_empty(
                &document,
                &["parentResourceInternalId"],
                KIND,
                line,
                "parentResourceInternalId",
            )?,
            team_id: text_or_empty(&document, &["teamId"], KIND, line, "teamId")?,
            team_internal_id: text_or_empty(
                &document,
                &["teamInternalId", "teamInternalSequence"],
                KIND,
                line,
                "teamInternalId",
            )?,
            title: text_or_empty(&document, &["title"], KIND, line, "title")?,
            body: text_or_empty(&document, &["body"], KIND, line, "body")?,
            read: boolean_field(&document, &["read"], KIND, line, "read", false)?,
            first_seen,
            last_seen,
            permissions: string_array_field(&document, &["$permissions", "permissions"], KIND, line, "permissions")?,
            created_at,
            updated_at,
        });
    }
    // A notification `sequence` is the global INTEGER PRIMARY KEY. Older exports do
    // not carry it, so rows without one take the next number in export order after
    // every explicit sequence in the same file.
    let high_water = rows.iter().filter_map(|row| row.sequence).max().unwrap_or(0);
    let mut next = high_water;
    for row in &mut rows {
        if row.sequence.is_none() {
            next += 1;
            row.sequence = Some(next);
        }
    }
    rows.sort_by(|left, right| {
        (&left.project, left.sequence, &left.id).cmp(&(&right.project, right.sequence, &right.id))
    });
    for row in rows {
        let project = text_sql(&row.project);
        let id = text_sql(&row.id);
        let sequence = row.sequence.expect("assigned notification sequence");
        let target_project_id = text_sql(&row.target_project_id);
        let target_project_sequence = text_sql(&row.target_project_sequence);
        let message_id = text_sql(&row.message_id);
        let recipient_hash = text_sql(&row.recipient_hash);
        let kind = text_sql(&row.kind);
        let channel = text_sql(&row.channel);
        let resource_type = text_sql(&row.resource_type);
        let resource_id = text_sql(&row.resource_id);
        let resource_internal_id = text_sql(&row.resource_internal_id);
        let parent_resource_type = text_sql(&row.parent_resource_type);
        let parent_resource_id = text_sql(&row.parent_resource_id);
        let parent_resource_internal_id = text_sql(&row.parent_resource_internal_id);
        let team_id = text_sql(&row.team_id);
        let team_internal_id = text_sql(&row.team_internal_id);
        let title = text_sql(&row.title);
        let body = text_sql(&row.body);
        let read = bool_sql(row.read);
        let first_seen = option_sql(row.first_seen.as_deref());
        let last_seen = option_sql(row.last_seen.as_deref());
        let permissions = json_array_sql(&row.permissions);
        let created_at = text_sql(&row.created_at);
        let updated_at = text_sql(&row.updated_at);
        writeln!(
            output,
            "INSERT INTO platform_notifications
               (sequence,project_id,target_project_id,target_project_sequence,id,message_id,
                recipient_hash,type,channel,resource_type,resource_id,resource_internal_id,
                parent_resource_type,parent_resource_id,parent_resource_internal_id,team_id,
                team_internal_id,title,body,read,first_seen,last_seen,permissions,created_at,updated_at)
             VALUES ({sequence},{project},{target_project_id},{target_project_sequence},{id},{message_id},
                     {recipient_hash},{kind},{channel},{resource_type},{resource_id},{resource_internal_id},
                     {parent_resource_type},{parent_resource_id},{parent_resource_internal_id},{team_id},
                     {team_internal_id},{title},{body},{read},{first_seen},{last_seen},{permissions},
                     {created_at},{updated_at})
             ON CONFLICT(project_id,id) DO UPDATE SET
               sequence=coalesce(excluded.sequence,platform_notifications.sequence),
               target_project_id=excluded.target_project_id,
               target_project_sequence=excluded.target_project_sequence,message_id=excluded.message_id,
               recipient_hash=excluded.recipient_hash,type=excluded.type,channel=excluded.channel,
               resource_type=excluded.resource_type,resource_id=excluded.resource_id,
               resource_internal_id=excluded.resource_internal_id,
               parent_resource_type=excluded.parent_resource_type,
               parent_resource_id=excluded.parent_resource_id,
               parent_resource_internal_id=excluded.parent_resource_internal_id,team_id=excluded.team_id,
               team_internal_id=excluded.team_internal_id,title=excluded.title,body=excluded.body,
               read=excluded.read,first_seen=excluded.first_seen,last_seen=excluded.last_seen,
               permissions=excluded.permissions,created_at=excluded.created_at,
               updated_at=excluded.updated_at;"
        )?;
    }
    output.flush()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Usage events and gauges
// ---------------------------------------------------------------------------

struct UsageRow {
    table: &'static str,
    project: String,
    sequence: i64,
    metric: String,
    time_ms: i64,
    value: f64,
    dimensions: String,
}

pub fn write_usage_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    const KIND: &str = "usage";
    let mut rows = Vec::new();
    let mut sequences = BTreeSet::new();
    for (index, raw) in input.lines().enumerate() {
        let line = index + 1;
        let raw = raw?;
        if raw.trim().is_empty() {
            continue;
        }
        let mut wrapper = parse_object(&raw, KIND, line)?;
        let project = take_project(&mut wrapper, KIND, line)?;
        let mut records = Vec::new();
        if let Some(document) = take_object(&mut wrapper, "event", KIND, line, false)? {
            records.push(("platform_usage_events", document));
        }
        if let Some(document) = take_object(&mut wrapper, "gauge", KIND, line, false)? {
            records.push(("platform_usage_gauges", document));
        }
        if let Some(document) = take_object(&mut wrapper, "usage", KIND, line, false)? {
            let table = match document.get("kind").and_then(Value::as_str) {
                Some("event") => "platform_usage_events",
                Some("gauge") => "platform_usage_gauges",
                _ => return fail(KIND, line, "usage.kind must be event or gauge"),
            };
            records.push((table, document));
        }
        if records.is_empty() {
            return fail(KIND, line, "expected event, gauge or usage");
        }
        for (table, document) in records {
            let sequence = required_sequence(&document, &["sequence", "$sequence"], KIND, line)?;
            if !sequences.insert(sequence) {
                return fail(KIND, line, "duplicate usage sequence");
            }
            let metric = required_text(&document, &["metric"], KIND, line, "metric")?;
            let time_ms = match integer_field(&document, &["timeMs"], KIND, line, "timeMs")? {
                Some(value) => value,
                None => {
                    let (_, parsed) =
                        timestamp_value(&document, &["time"], KIND, line, "time", true)?.expect("required time");
                    parsed
                }
            };
            let value = required_real(&document, &["value"], KIND, line, "value")?;
            let dimensions = object_field(&document, &["dimensions"], KIND, line, "dimensions")?;
            rows.push(UsageRow {
                table,
                project: project.clone(),
                sequence,
                metric,
                time_ms,
                value,
                dimensions: serde_json::to_string(&dimensions)?,
            });
        }
    }
    rows.sort_by(|left, right| {
        (left.table, &left.project, left.sequence).cmp(&(right.table, &right.project, right.sequence))
    });
    for row in rows {
        let table = row.table;
        let project = text_sql(&row.project);
        let sequence = row.sequence;
        let metric = text_sql(&row.metric);
        let time_ms = row.time_ms;
        let value = row.value;
        let dimensions = text_sql(&row.dimensions);
        writeln!(
            output,
            "INSERT INTO {table} (sequence,project_id,metric,time_ms,value,dimensions)
             VALUES ({sequence},{project},{metric},{time_ms},{value},{dimensions})
             ON CONFLICT(sequence) DO UPDATE SET project_id=excluded.project_id,metric=excluded.metric,
               time_ms=excluded.time_ms,value=excluded.value,dimensions=excluded.dimensions
             WHERE {table}.project_id=excluded.project_id;"
        )?;
    }
    output.flush()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Monitors and alerts
// ---------------------------------------------------------------------------

struct MonitorRow {
    project: String,
    id: String,
    sequence: Option<i64>,
    name: String,
    team_id: String,
    kind: String,
    resource_type: String,
    resource_id: String,
    metric: String,
    comparator: String,
    threshold: f64,
    window_seconds: i64,
    interval_seconds: i64,
    timeout_seconds: i64,
    cooldown_seconds: i64,
    notify: Vec<String>,
    severity: String,
    enabled: bool,
    status: String,
    value: Option<f64>,
    alert_id: String,
    evaluated_at: Option<String>,
    triggered_at: Option<String>,
    rules: Vec<String>,
    url: String,
    http_method: String,
    headers: String,
    body: String,
    status_codes: Vec<i64>,
    certificate_days: i64,
    domain: String,
    record: String,
    resolver: String,
    answer: String,
    host: String,
    port: i64,
    tls_mode: String,
    result: Option<String>,
    latency: Option<i64>,
    code: Option<i64>,
    certificate_expires_at: Option<String>,
    created_at: String,
    updated_at: String,
}

struct MonitorAlertRow {
    project: String,
    id: String,
    sequence: Option<i64>,
    monitor_id: String,
    name: String,
    team_id: String,
    status: String,
    kind: String,
    resource_type: String,
    resource_id: String,
    metric: String,
    comparator: String,
    threshold: f64,
    value: f64,
    peak: f64,
    result: Option<String>,
    notifications: i64,
    rules: Vec<String>,
    severity: String,
    resolved_at: Option<String>,
    acknowledged_at: Option<String>,
    acknowledged_by: String,
    acknowledged_by_name: String,
    created_at: String,
    updated_at: String,
}

const MONITOR_TYPES: &[&str] = &["usage", "http", "dns", "tcp", "smtp"];
const SEVERITIES: &[&str] = &["info", "warning", "error", "critical"];
const COMPARATORS: &[&str] = &["", "greaterThan", "greaterThanEqual", "lessThan", "lessThanEqual"];
const ALERT_COMPARATORS: &[&str] = &["greaterThan", "greaterThanEqual", "lessThan", "lessThanEqual"];

/// Reference monitors and alerts predate `severity`: a `critical` boolean is
/// the older spelling of the same fact.
fn severity_field(map: &Map<String, Value>, kind: &str, line: usize) -> Result<String> {
    match text_field(map, &["severity"], kind, line, "severity")? {
        Some(value) if SEVERITIES.contains(&value.as_str()) => Ok(value),
        Some(_) => fail(kind, line, format!("severity must be one of: {}", SEVERITIES.join(", "))),
        None if boolean_field(map, &["critical"], kind, line, "critical", false)? => Ok("critical".to_owned()),
        None => Ok("warning".to_owned()),
    }
}

pub fn write_alerts_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    const KIND: &str = "alert";
    let mut monitors = Vec::new();
    let mut alerts = Vec::new();
    let mut identities = BTreeSet::new();
    let mut sequences = BTreeSet::new();
    let mut high_water: BTreeMap<(String, &'static str), i64> = BTreeMap::new();
    for (index, raw) in input.lines().enumerate() {
        let line = index + 1;
        let raw = raw?;
        if raw.trim().is_empty() {
            continue;
        }
        let mut wrapper = parse_object(&raw, KIND, line)?;
        let project = take_project(&mut wrapper, KIND, line)?;
        let mut resource = false;
        if let Some(document) = take_object(&mut wrapper, "monitor", KIND, line, false)? {
            resource = true;
            let id = identifier(&document, &["$id", "id"], KIND, line, "monitor ID")?;
            if !identities.insert((project.clone(), "monitor", id.clone())) {
                return fail(KIND, line, "duplicate monitor ID in project");
            }
            let sequence = sequence_field(&document, &["$sequence", "sequence"], KIND, line)?;
            if let Some(sequence) = sequence {
                if !sequences.insert((project.clone(), "monitor", sequence)) {
                    return fail(KIND, line, "duplicate monitor sequence in project");
                }
                let entry = high_water.entry((project.clone(), "monitor")).or_default();
                *entry = (*entry).max(sequence);
            }
            let kind = enum_field(&document, &["type"], MONITOR_TYPES, None, KIND, line, "type")?;
            let comparator = enum_field(&document, &["comparator"], COMPARATORS, Some(""), KIND, line, "comparator")?;
            let cooldown = integer_field(&document, &["cooldown"], KIND, line, "cooldown")?.unwrap_or(3600);
            if !(300..=2_592_000).contains(&cooldown) {
                return fail(KIND, line, "cooldown must be between 300 and 2592000 seconds");
            }
            let port = integer_field(&document, &["port"], KIND, line, "port")?.unwrap_or(0);
            if !(0..=65_535).contains(&port) {
                return fail(KIND, line, "port must be between 0 and 65535");
            }
            let window_seconds =
                integer_field(&document, &["window", "windowSeconds"], KIND, line, "window")?.unwrap_or(3600);
            let interval_seconds =
                integer_field(&document, &["interval", "intervalSeconds"], KIND, line, "interval")?.unwrap_or(0);
            let timeout_seconds =
                integer_field(&document, &["timeout", "timeoutSeconds"], KIND, line, "timeout")?.unwrap_or(0);
            if window_seconds < 0 || interval_seconds < 0 || timeout_seconds < 0 {
                return fail(KIND, line, "monitor windows must not be negative");
            }
            let certificate_days =
                integer_field(&document, &["certificateDays"], KIND, line, "certificateDays")?.unwrap_or(0);
            if certificate_days < 0 {
                return fail(KIND, line, "certificateDays must not be negative");
            }
            let status_codes = integer_array_field(&document, &["statusCodes"], KIND, line, "statusCodes")?;
            if status_codes.iter().any(|code| !(100..=599).contains(code)) {
                return fail(KIND, line, "statusCodes must be HTTP status codes between 100 and 599");
            }
            let (created_at, _) =
                timestamp_value(&document, &["$createdAt", "createdAt"], KIND, line, "creation", true)?
                    .expect("required creation timestamp");
            let updated_at = timestamp_value(&document, &["$updatedAt", "updatedAt"], KIND, line, "update", false)?
                .map_or_else(|| created_at.clone(), |(value, _)| value);
            let evaluated_at =
                timestamp_value(&document, &["evaluatedAt"], KIND, line, "evaluatedAt", false)?.map(|(value, _)| value);
            let triggered_at =
                timestamp_value(&document, &["triggeredAt"], KIND, line, "triggeredAt", false)?.map(|(value, _)| value);
            let certificate_expires_at =
                timestamp_value(&document, &["certificateExpiresAt"], KIND, line, "certificateExpiresAt", false)?
                    .map(|(value, _)| value);
            let headers = object_field(&document, &["headers"], KIND, line, "headers")?;
            let result = text_field(&document, &["result"], KIND, line, "result")?;
            monitors.push(MonitorRow {
                project: project.clone(),
                id,
                sequence,
                name: required_text(&document, &["name"], KIND, line, "name")?,
                team_id: text_or_empty(&document, &["teamId"], KIND, line, "teamId")?,
                kind,
                resource_type: required_text(&document, &["resourceType"], KIND, line, "resourceType")?,
                resource_id: required_text(&document, &["resourceId"], KIND, line, "resourceId")?,
                metric: text_or_empty(&document, &["metric"], KIND, line, "metric")?,
                comparator,
                threshold: real_field(&document, &["threshold"], KIND, line, "threshold")?.unwrap_or(0.0),
                window_seconds,
                interval_seconds,
                timeout_seconds,
                cooldown_seconds: cooldown,
                notify: {
                    let notify = string_array_field(&document, &["notify"], KIND, line, "notify")?;
                    if notify.is_empty() { vec!["owner".to_owned()] } else { notify }
                },
                severity: severity_field(&document, KIND, line)?,
                enabled: boolean_field(&document, &["enabled"], KIND, line, "enabled", true)?,
                status: enum_field(&document, &["status"], &["ok", "firing"], Some("ok"), KIND, line, "status")?,
                value: real_field(&document, &["value"], KIND, line, "value")?,
                alert_id: text_or_empty(&document, &["alertId"], KIND, line, "alertId")?,
                evaluated_at,
                triggered_at,
                rules: string_array_field(&document, &["rules"], KIND, line, "rules")?,
                url: text_or_empty(&document, &["url"], KIND, line, "url")?,
                http_method: text_or_empty(&document, &["method", "httpMethod"], KIND, line, "method")?,
                headers: serde_json::to_string(&headers)?,
                body: text_or_empty(&document, &["body"], KIND, line, "body")?,
                status_codes,
                certificate_days,
                domain: text_or_empty(&document, &["domain"], KIND, line, "domain")?,
                record: text_or_empty(&document, &["record"], KIND, line, "record")?,
                resolver: text_or_empty(&document, &["resolver"], KIND, line, "resolver")?,
                answer: text_or_empty(&document, &["answer"], KIND, line, "answer")?,
                host: text_or_empty(&document, &["host"], KIND, line, "host")?,
                port,
                tls_mode: text_or_empty(&document, &["tlsMode"], KIND, line, "tlsMode")?,
                result,
                latency: integer_field(&document, &["latency"], KIND, line, "latency")?,
                code: integer_field(&document, &["code"], KIND, line, "code")?,
                certificate_expires_at,
                created_at,
                updated_at,
            });
        }
        if let Some(document) = take_object(&mut wrapper, "alert", KIND, line, false)? {
            resource = true;
            let id = identifier(&document, &["$id", "id"], KIND, line, "alert ID")?;
            if !identities.insert((project.clone(), "alert", id.clone())) {
                return fail(KIND, line, "duplicate alert ID in project");
            }
            let sequence = sequence_field(&document, &["$sequence", "sequence"], KIND, line)?;
            if let Some(sequence) = sequence {
                if !sequences.insert((project.clone(), "alert", sequence)) {
                    return fail(KIND, line, "duplicate alert sequence in project");
                }
                let entry = high_water.entry((project.clone(), "alert")).or_default();
                *entry = (*entry).max(sequence);
            }
            let (created_at, _) =
                timestamp_value(&document, &["$createdAt", "createdAt"], KIND, line, "creation", true)?
                    .expect("required creation timestamp");
            let updated_at = timestamp_value(&document, &["$updatedAt", "updatedAt"], KIND, line, "update", false)?
                .map_or_else(|| created_at.clone(), |(value, _)| value);
            let resolved_at =
                timestamp_value(&document, &["resolvedAt"], KIND, line, "resolvedAt", false)?.map(|(value, _)| value);
            let acknowledged_at = timestamp_value(&document, &["acknowledgedAt"], KIND, line, "acknowledgedAt", false)?
                .map(|(value, _)| value);
            alerts.push(MonitorAlertRow {
                project: project.clone(),
                id,
                sequence,
                monitor_id: required_text(&document, &["monitorId", "monitorInternalId"], KIND, line, "monitorId")?,
                name: text_or_empty(&document, &["name"], KIND, line, "name")?,
                team_id: text_or_empty(&document, &["teamId"], KIND, line, "teamId")?,
                status: enum_field(
                    &document,
                    &["status"],
                    &["firing", "resolved"],
                    Some("firing"),
                    KIND,
                    line,
                    "status",
                )?,
                kind: enum_field(&document, &["type"], MONITOR_TYPES, None, KIND, line, "type")?,
                resource_type: required_text(&document, &["resourceType"], KIND, line, "resourceType")?,
                resource_id: required_text(&document, &["resourceId"], KIND, line, "resourceId")?,
                metric: required_text(&document, &["metric"], KIND, line, "metric")?,
                comparator: enum_field(
                    &document,
                    &["comparator"],
                    ALERT_COMPARATORS,
                    Some(""),
                    KIND,
                    line,
                    "comparator",
                )?,
                threshold: real_field(&document, &["threshold"], KIND, line, "threshold")?.unwrap_or(0.0),
                value: real_field(&document, &["value"], KIND, line, "value")?.unwrap_or(0.0),
                peak: real_field(&document, &["peak"], KIND, line, "peak")?.unwrap_or(0.0),
                result: text_field(&document, &["result"], KIND, line, "result")?,
                notifications: {
                    let notifications =
                        integer_field(&document, &["notifications"], KIND, line, "notifications")?.unwrap_or(0);
                    if notifications < 0 {
                        return fail(KIND, line, "notifications must not be negative");
                    }
                    notifications
                },
                rules: string_array_field(&document, &["rules"], KIND, line, "rules")?,
                severity: severity_field(&document, KIND, line)?,
                resolved_at,
                acknowledged_at,
                acknowledged_by: text_or_empty(&document, &["acknowledgedBy"], KIND, line, "acknowledgedBy")?,
                acknowledged_by_name: text_or_empty(
                    &document,
                    &["acknowledgedByName"],
                    KIND,
                    line,
                    "acknowledgedByName",
                )?,
                created_at,
                updated_at,
            });
        }
        if !resource {
            return fail(KIND, line, "expected monitor or alert");
        }
    }
    monitors.sort_by(|left, right| {
        (&left.project, left.sequence.is_none(), left.sequence, &left.id).cmp(&(
            &right.project,
            right.sequence.is_none(),
            right.sequence,
            &right.id,
        ))
    });
    alerts.sort_by(|left, right| {
        (&left.project, left.sequence.is_none(), left.sequence, &left.id).cmp(&(
            &right.project,
            right.sequence.is_none(),
            right.sequence,
            &right.id,
        ))
    });
    for row in monitors {
        let project = text_sql(&row.project);
        let id = text_sql(&row.id);
        let sequence = int_sql(row.sequence);
        let name = text_sql(&row.name);
        let team_id = text_sql(&row.team_id);
        let kind = text_sql(&row.kind);
        let resource_type = text_sql(&row.resource_type);
        let resource_id = text_sql(&row.resource_id);
        let metric = text_sql(&row.metric);
        let comparator = text_sql(&row.comparator);
        let threshold = row.threshold;
        let window_seconds = row.window_seconds;
        let interval_seconds = row.interval_seconds;
        let timeout_seconds = row.timeout_seconds;
        let cooldown = row.cooldown_seconds;
        let notify = json_array_sql(&row.notify);
        let severity = text_sql(&row.severity);
        let enabled = bool_sql(row.enabled);
        let status = text_sql(&row.status);
        let value = real_sql(row.value);
        let alert_id = text_sql(&row.alert_id);
        let evaluated_at = option_sql(row.evaluated_at.as_deref());
        let triggered_at = option_sql(row.triggered_at.as_deref());
        let rules = json_array_sql(&row.rules);
        let url = text_sql(&row.url);
        let http_method = text_sql(&row.http_method);
        let headers = text_sql(&row.headers);
        let body = text_sql(&row.body);
        let status_codes = serde_json::to_string(&row.status_codes)?;
        let status_codes = text_sql(&status_codes);
        let certificate_days = row.certificate_days;
        let domain = text_sql(&row.domain);
        let record = text_sql(&row.record);
        let resolver = text_sql(&row.resolver);
        let answer = text_sql(&row.answer);
        let host = text_sql(&row.host);
        let port = row.port;
        let tls_mode = text_sql(&row.tls_mode);
        let result = option_sql(row.result.as_deref());
        let latency = int_sql(row.latency);
        let code = int_sql(row.code);
        let certificate_expires_at = option_sql(row.certificate_expires_at.as_deref());
        let created_at = text_sql(&row.created_at);
        let updated_at = text_sql(&row.updated_at);
        writeln!(
            output,
            "INSERT INTO platform_monitors
               (project_id,id,sequence,name,team_id,type,resource_type,resource_id,metric,comparator,
                threshold,window_seconds,interval_seconds,timeout_seconds,cooldown_seconds,notify,
                severity,enabled,status,value,alert_id,evaluated_at,triggered_at,rules,url,http_method,
                headers,body,status_codes,certificate_days,domain,record,resolver,answer,host,port,
                tls_mode,result,latency,code,certificate_expires_at,created_at,updated_at)
             VALUES ({project},{id},{sequence},{name},{team_id},{kind},{resource_type},{resource_id},
                     {metric},{comparator},{threshold},{window_seconds},{interval_seconds},{timeout_seconds},
                     {cooldown},{notify},{severity},{enabled},{status},{value},{alert_id},{evaluated_at},
                     {triggered_at},{rules},{url},{http_method},{headers},{body},{status_codes},
                     {certificate_days},{domain},{record},{resolver},{answer},{host},{port},{tls_mode},
                     {result},{latency},{code},{certificate_expires_at},{created_at},{updated_at})
             ON CONFLICT(project_id,id) DO UPDATE SET
               sequence=coalesce(excluded.sequence,platform_monitors.sequence),name=excluded.name,
               team_id=excluded.team_id,type=excluded.type,resource_type=excluded.resource_type,
               resource_id=excluded.resource_id,metric=excluded.metric,comparator=excluded.comparator,
               threshold=excluded.threshold,window_seconds=excluded.window_seconds,
               interval_seconds=excluded.interval_seconds,timeout_seconds=excluded.timeout_seconds,
               cooldown_seconds=excluded.cooldown_seconds,notify=excluded.notify,severity=excluded.severity,
               enabled=excluded.enabled,status=excluded.status,value=excluded.value,
               alert_id=excluded.alert_id,evaluated_at=excluded.evaluated_at,
               triggered_at=excluded.triggered_at,rules=excluded.rules,url=excluded.url,
               http_method=excluded.http_method,headers=excluded.headers,body=excluded.body,
               status_codes=excluded.status_codes,certificate_days=excluded.certificate_days,
               domain=excluded.domain,record=excluded.record,resolver=excluded.resolver,
               answer=excluded.answer,host=excluded.host,port=excluded.port,tls_mode=excluded.tls_mode,
               result=excluded.result,latency=excluded.latency,code=excluded.code,
               certificate_expires_at=excluded.certificate_expires_at,created_at=excluded.created_at,
               updated_at=excluded.updated_at;"
        )?;
    }
    for row in alerts {
        let project = text_sql(&row.project);
        let id = text_sql(&row.id);
        let sequence = int_sql(row.sequence);
        let monitor_id = text_sql(&row.monitor_id);
        let name = text_sql(&row.name);
        let team_id = text_sql(&row.team_id);
        let status = text_sql(&row.status);
        let kind = text_sql(&row.kind);
        let resource_type = text_sql(&row.resource_type);
        let resource_id = text_sql(&row.resource_id);
        let metric = text_sql(&row.metric);
        let comparator = text_sql(&row.comparator);
        let threshold = row.threshold;
        let value = row.value;
        let peak = row.peak;
        let result = option_sql(row.result.as_deref());
        let notifications = row.notifications;
        let rules = json_array_sql(&row.rules);
        let severity = text_sql(&row.severity);
        let resolved_at = option_sql(row.resolved_at.as_deref());
        let acknowledged_at = option_sql(row.acknowledged_at.as_deref());
        let acknowledged_by = text_sql(&row.acknowledged_by);
        let acknowledged_by_name = text_sql(&row.acknowledged_by_name);
        let created_at = text_sql(&row.created_at);
        let updated_at = text_sql(&row.updated_at);
        writeln!(
            output,
            "INSERT INTO platform_monitor_alerts
               (project_id,id,sequence,monitor_id,name,team_id,status,type,resource_type,resource_id,
                metric,comparator,threshold,value,peak,result,notifications,rules,severity,resolved_at,
                acknowledged_at,acknowledged_by,acknowledged_by_name,created_at,updated_at)
             VALUES ({project},{id},{sequence},{monitor_id},{name},{team_id},{status},{kind},
                     {resource_type},{resource_id},{metric},{comparator},{threshold},{value},{peak},
                     {result},{notifications},{rules},{severity},{resolved_at},{acknowledged_at},
                     {acknowledged_by},{acknowledged_by_name},{created_at},{updated_at})
             ON CONFLICT(project_id,id) DO UPDATE SET
               sequence=coalesce(excluded.sequence,platform_monitor_alerts.sequence),
               monitor_id=excluded.monitor_id,name=excluded.name,team_id=excluded.team_id,
               status=excluded.status,type=excluded.type,resource_type=excluded.resource_type,
               resource_id=excluded.resource_id,metric=excluded.metric,comparator=excluded.comparator,
               threshold=excluded.threshold,value=excluded.value,peak=excluded.peak,
               result=excluded.result,notifications=excluded.notifications,rules=excluded.rules,
               severity=excluded.severity,
               resolved_at=excluded.resolved_at,acknowledged_at=excluded.acknowledged_at,
               acknowledged_by=excluded.acknowledged_by,
               acknowledged_by_name=excluded.acknowledged_by_name,created_at=excluded.created_at,
               updated_at=excluded.updated_at;"
        )?;
    }
    for ((project, kind), high_water) in high_water {
        let project = text_sql(&project);
        let kind = text_sql(kind);
        writeln!(
            output,
            "INSERT INTO platform_monitor_sequences (project_id,kind,high_water) VALUES ({project},{kind},{high_water})
             ON CONFLICT(project_id,kind) DO UPDATE SET high_water=max(high_water,excluded.high_water);"
        )?;
    }
    output.flush()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// VCS installations, repository links and detections
// ---------------------------------------------------------------------------

struct VcsInstallationRow {
    project: String,
    id: String,
    provider: String,
    provider_installation_id: String,
    organization: String,
    personal: bool,
    access_token: Option<String>,
    refresh_token: Option<String>,
    access_token_expiry_ms: Option<i64>,
    review_new_repositories: bool,
    created_at: String,
    updated_at: String,
}

struct VcsRepositoryRow {
    project: String,
    id: String,
    installation_id: String,
    provider_repository_id: String,
    resource_type: String,
    resource_id: String,
    provider_pull_request_ids: Vec<String>,
    strength: String,
    created_at: String,
    updated_at: String,
}

struct VcsDetectionRow {
    project: String,
    installation_id: String,
    provider_repository_id: String,
    kind: String,
    root_directory: String,
    response: String,
    created_at: String,
    updated_at: String,
}

pub fn write_vcs_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    const KIND: &str = "vcs";
    let mut installations = Vec::new();
    let mut repositories = Vec::new();
    let mut detections = Vec::new();
    let mut installation_identities = BTreeSet::new();
    let mut repository_identities = BTreeSet::new();
    let mut detection_identities = BTreeSet::new();
    for (index, raw) in input.lines().enumerate() {
        let line = index + 1;
        let raw = raw?;
        if raw.trim().is_empty() {
            continue;
        }
        let mut wrapper = parse_object(&raw, KIND, line)?;
        let project = take_project(&mut wrapper, KIND, line)?;
        let mut resource = false;
        if let Some(document) = take_object(&mut wrapper, "installation", KIND, line, false)? {
            resource = true;
            let id = identifier(&document, &["$id", "id"], KIND, line, "installation ID")?;
            if !installation_identities.insert((project.clone(), id.clone())) {
                return fail(KIND, line, "duplicate installation ID in project");
            }
            let (created_at, _) =
                timestamp_value(&document, &["$createdAt", "createdAt"], KIND, line, "creation", true)?
                    .expect("required creation timestamp");
            let updated_at = timestamp_value(&document, &["$updatedAt", "updatedAt"], KIND, line, "update", false)?
                .map_or_else(|| created_at.clone(), |(value, _)| value);
            let access_token = sealed_secret(
                &project,
                &id,
                "vcs-installation",
                secret_input(&document, &["accessToken", "personalAccessToken"]),
                false,
                KIND,
                line,
                "accessToken",
            )?;
            let refresh_token = sealed_secret(
                &project,
                &id,
                "vcs-installation",
                secret_input(&document, &["refreshToken", "personalRefreshToken"]),
                false,
                KIND,
                line,
                "refreshToken",
            )?;
            let access_token_expiry_ms =
                match integer_field(&document, &["accessTokenExpiryMs"], KIND, line, "accessTokenExpiryMs")? {
                    Some(value) => Some(value),
                    None => timestamp_value(
                        &document,
                        &["accessTokenExpiresAt", "personalAccessTokenExpiry"],
                        KIND,
                        line,
                        "accessTokenExpiresAt",
                        false,
                    )?
                    .map(|(_, value)| value),
                };
            installations.push(VcsInstallationRow {
                project: project.clone(),
                id,
                provider: required_text(&document, &["provider"], KIND, line, "provider")?,
                provider_installation_id: required_text(
                    &document,
                    &["providerInstallationId"],
                    KIND,
                    line,
                    "providerInstallationId",
                )?,
                organization: text_or_empty(&document, &["organization"], KIND, line, "organization")?,
                personal: boolean_field(&document, &["personal"], KIND, line, "personal", false)?,
                access_token: (!access_token.is_empty()).then_some(access_token),
                refresh_token: (!refresh_token.is_empty()).then_some(refresh_token),
                access_token_expiry_ms,
                review_new_repositories: boolean_field(
                    &document,
                    &["reviewNewRepositories"],
                    KIND,
                    line,
                    "reviewNewRepositories",
                    false,
                )?,
                created_at,
                updated_at,
            });
        }
        if let Some(document) = take_object(&mut wrapper, "repository", KIND, line, false)? {
            resource = true;
            let id = identifier(&document, &["$id", "id"], KIND, line, "repository ID")?;
            if !repository_identities.insert((project.clone(), id.clone())) {
                return fail(KIND, line, "duplicate repository ID in project");
            }
            let (created_at, _) =
                timestamp_value(&document, &["$createdAt", "createdAt"], KIND, line, "creation", true)?
                    .expect("required creation timestamp");
            let updated_at = timestamp_value(&document, &["$updatedAt", "updatedAt"], KIND, line, "update", false)?
                .map_or_else(|| created_at.clone(), |(value, _)| value);
            repositories.push(VcsRepositoryRow {
                project: project.clone(),
                id,
                installation_id: required_text(
                    &document,
                    &["installationId", "installationInternalId"],
                    KIND,
                    line,
                    "installationId",
                )?,
                provider_repository_id: required_text(
                    &document,
                    &["providerRepositoryId"],
                    KIND,
                    line,
                    "providerRepositoryId",
                )?,
                resource_type: enum_field(
                    &document,
                    &["resourceType"],
                    &["function", "site", "reviews"],
                    None,
                    KIND,
                    line,
                    "resourceType",
                )?,
                resource_id: required_text(&document, &["resourceId", "resourceInternalId"], KIND, line, "resourceId")?,
                provider_pull_request_ids: string_array_field(
                    &document,
                    &["providerPullRequestIds"],
                    KIND,
                    line,
                    "providerPullRequestIds",
                )?,
                strength: enum_field(&document, &["strength"], STRENGTHS, Some("normal"), KIND, line, "strength")?,
                created_at,
                updated_at,
            });
        }
        if let Some(document) = take_object(&mut wrapper, "detection", KIND, line, false)? {
            resource = true;
            let installation_id = required_text(&document, &["installationId"], KIND, line, "installationId")?;
            let provider_repository_id =
                required_text(&document, &["providerRepositoryId"], KIND, line, "providerRepositoryId")?;
            let kind = enum_field(&document, &["type"], &["runtime", "framework"], None, KIND, line, "type")?;
            let root_directory = text_or_empty(&document, &["rootDirectory"], KIND, line, "rootDirectory")?;
            if !detection_identities.insert((
                project.clone(),
                installation_id.clone(),
                provider_repository_id.clone(),
                kind.clone(),
                root_directory.clone(),
            )) {
                return fail(KIND, line, "duplicate detection identity");
            }
            let (created_at, _) =
                timestamp_value(&document, &["$createdAt", "createdAt"], KIND, line, "creation", true)?
                    .expect("required creation timestamp");
            let updated_at = timestamp_value(&document, &["$updatedAt", "updatedAt"], KIND, line, "update", false)?
                .map_or_else(|| created_at.clone(), |(value, _)| value);
            let response = json_field(&document, &["response"], KIND, line, "response")?;
            detections.push(VcsDetectionRow {
                project: project.clone(),
                installation_id,
                provider_repository_id,
                kind,
                root_directory,
                response: serde_json::to_string(&response)?,
                created_at,
                updated_at,
            });
        }
        if !resource {
            return fail(KIND, line, "expected installation, repository or detection");
        }
    }
    installations.sort_by(|left, right| (&left.project, &left.id).cmp(&(&right.project, &right.id)));
    repositories.sort_by(|left, right| (&left.project, &left.id).cmp(&(&right.project, &right.id)));
    detections.sort_by(|left, right| {
        (&left.project, &left.installation_id, &left.provider_repository_id, &left.kind, &left.root_directory).cmp(&(
            &right.project,
            &right.installation_id,
            &right.provider_repository_id,
            &right.kind,
            &right.root_directory,
        ))
    });
    for row in installations {
        let project = text_sql(&row.project);
        let id = text_sql(&row.id);
        let provider = text_sql(&row.provider);
        let provider_installation_id = text_sql(&row.provider_installation_id);
        let organization = text_sql(&row.organization);
        let personal = bool_sql(row.personal);
        let access_token = option_sql(row.access_token.as_deref());
        let refresh_token = option_sql(row.refresh_token.as_deref());
        let expiry = int_sql(row.access_token_expiry_ms);
        let review_new_repositories = bool_sql(row.review_new_repositories);
        let created_at = text_sql(&row.created_at);
        let updated_at = text_sql(&row.updated_at);
        writeln!(
            output,
            "INSERT INTO platform_vcs_installations
               (project_id,id,provider,provider_installation_id,organization,personal,access_token,
                refresh_token,access_token_expiry_ms,review_new_repositories,created_at,updated_at)
             VALUES ({project},{id},{provider},{provider_installation_id},{organization},{personal},
                     coalesce({access_token},''),coalesce({refresh_token},''),{expiry},
                     {review_new_repositories},{created_at},{updated_at})
             ON CONFLICT(project_id,id) DO UPDATE SET provider=excluded.provider,
               provider_installation_id=excluded.provider_installation_id,
               organization=excluded.organization,personal=excluded.personal,
               access_token=coalesce(excluded.access_token,platform_vcs_installations.access_token),
               refresh_token=coalesce(excluded.refresh_token,platform_vcs_installations.refresh_token),
               access_token_expiry_ms=coalesce(excluded.access_token_expiry_ms,
                 platform_vcs_installations.access_token_expiry_ms),
               review_new_repositories=excluded.review_new_repositories,
               created_at=excluded.created_at,updated_at=excluded.updated_at;"
        )?;
        // The reference has one `installations` collection; the port keeps the
        // VCS row and the code-review row in two tables. Write both so the
        // reviews module sees the same installation.
        writeln!(
            output,
            "INSERT INTO platform_review_installations
               (project_id,id,provider,provider_installation_id,organization,personal,
                review_new_repositories,created_at,updated_at)
             VALUES ({project},{id},{provider},{provider_installation_id},{organization},{personal},
                     {review_new_repositories},{created_at},{updated_at})
             ON CONFLICT(project_id,id) DO UPDATE SET provider=excluded.provider,
               provider_installation_id=excluded.provider_installation_id,
               organization=excluded.organization,personal=excluded.personal,
               review_new_repositories=excluded.review_new_repositories,
               created_at=excluded.created_at,updated_at=excluded.updated_at;"
        )?;
    }
    for row in repositories {
        let project = text_sql(&row.project);
        let id = text_sql(&row.id);
        let installation_id = text_sql(&row.installation_id);
        let provider_repository_id = text_sql(&row.provider_repository_id);
        let resource_type = text_sql(&row.resource_type);
        let resource_id = text_sql(&row.resource_id);
        let pull_requests = json_array_sql(&row.provider_pull_request_ids);
        let strength = text_sql(&row.strength);
        let created_at = text_sql(&row.created_at);
        let updated_at = text_sql(&row.updated_at);
        writeln!(
            output,
            "INSERT INTO platform_vcs_repositories
               (project_id,id,installation_id,provider_repository_id,resource_type,resource_id,
                provider_pull_request_ids,strength,created_at,updated_at)
             VALUES ({project},{id},{installation_id},{provider_repository_id},{resource_type},{resource_id},
                     {pull_requests},{strength},{created_at},{updated_at})
             ON CONFLICT(project_id,id) DO UPDATE SET installation_id=excluded.installation_id,
               provider_repository_id=excluded.provider_repository_id,resource_type=excluded.resource_type,
               resource_id=excluded.resource_id,provider_pull_request_ids=excluded.provider_pull_request_ids,
               strength=excluded.strength,created_at=excluded.created_at,updated_at=excluded.updated_at;"
        )?;
    }
    for row in detections {
        let project = text_sql(&row.project);
        let installation_id = text_sql(&row.installation_id);
        let provider_repository_id = text_sql(&row.provider_repository_id);
        let kind = text_sql(&row.kind);
        let root_directory = text_sql(&row.root_directory);
        let response = text_sql(&row.response);
        let created_at = text_sql(&row.created_at);
        let updated_at = text_sql(&row.updated_at);
        writeln!(
            output,
            "INSERT INTO platform_vcs_detections
               (project_id,installation_id,provider_repository_id,type,root_directory,response,created_at,updated_at)
             VALUES ({project},{installation_id},{provider_repository_id},{kind},{root_directory},{response},
                     {created_at},{updated_at})
             ON CONFLICT(project_id,installation_id,provider_repository_id,type,root_directory)
             DO UPDATE SET response=excluded.response,created_at=excluded.created_at,
               updated_at=excluded.updated_at;"
        )?;
    }
    output.flush()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Reports (the reviews parser also accepts these records)
// ---------------------------------------------------------------------------

/// Advisor reports and insights share the reviews JSONL shape and the
/// `platform_reports` / `platform_insights` tables. This alias exists so the
/// audit's `reports-sql` command works on a file that contains only reports.
pub fn write_reports_sql(input: impl BufRead, output: impl Write) -> Result<()> {
    write_reviews_sql(input, output)
}

// ---------------------------------------------------------------------------
// Console schedules
// ---------------------------------------------------------------------------

struct ScheduleRow {
    project: String,
    id: String,
    project_sequence: String,
    resource_type: String,
    resource_id: String,
    resource_sequence: String,
    resource_updated_at: String,
    schedule: String,
    interval_minutes: i64,
    active: bool,
    data: Option<String>,
    region: String,
    created_at: String,
    updated_at: String,
}

pub fn write_schedules_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    const KIND: &str = "schedule";
    let mut rows = Vec::new();
    let mut identities = BTreeSet::new();
    for (index, raw) in input.lines().enumerate() {
        let line = index + 1;
        let raw = raw?;
        if raw.trim().is_empty() {
            continue;
        }
        let mut wrapper = parse_object(&raw, KIND, line)?;
        let project = take_project(&mut wrapper, KIND, line)?;
        let document = take_object(&mut wrapper, "schedule", KIND, line, true)?.expect("required schedule");
        let id = identifier(&document, &["$id", "id"], KIND, line, "schedule ID")?;
        if !identities.insert(id.clone()) {
            return fail(KIND, line, "duplicate schedule ID");
        }
        let (created_at, _) = timestamp_value(&document, &["$createdAt", "createdAt"], KIND, line, "creation", true)?
            .expect("required creation timestamp");
        let updated_at = timestamp_value(&document, &["$updatedAt", "updatedAt"], KIND, line, "update", false)?
            .map_or_else(|| created_at.clone(), |(value, _)| value);
        let resource_updated_at =
            timestamp_value(&document, &["resourceUpdatedAt"], KIND, line, "resourceUpdatedAt", false)?
                .map_or_else(|| created_at.clone(), |(value, _)| value);
        let interval = integer_field(&document, &["interval"], KIND, line, "interval")?.unwrap_or(0);
        if interval < 0 {
            return fail(KIND, line, "interval must not be negative");
        }
        let data = match document.get("data") {
            None | Some(Value::Null) => None,
            Some(Value::String(encoded)) => {
                let parsed = serde_json::from_str::<Value>(encoded)
                    .map_err(|_| format!("{KIND} record {line}: data must be valid JSON"))?;
                if legacy_envelope(&parsed) {
                    let opened = decoded_text(&Value::String(encoded.clone()))
                        .map_err(|_| format!("{KIND} record {line}: data could not be opened"))?;
                    serde_json::from_str::<Value>(&opened)
                        .map_err(|_| format!("{KIND} record {line}: data must be valid JSON"))?;
                    Some(opened)
                } else {
                    Some(encoded.clone())
                }
            }
            Some(value @ Value::Object(_)) if legacy_envelope(value) => {
                let opened =
                    decoded_text(value).map_err(|_| format!("{KIND} record {line}: data could not be opened"))?;
                serde_json::from_str::<Value>(&opened)
                    .map_err(|_| format!("{KIND} record {line}: data must be valid JSON"))?;
                Some(opened)
            }
            Some(value @ (Value::Object(_) | Value::Array(_))) => Some(serde_json::to_string(value)?),
            Some(_) => return fail(KIND, line, "data must be a JSON object, array or JSON string"),
        };
        rows.push(ScheduleRow {
            project,
            id,
            project_sequence: text_or_empty(
                &document,
                &["projectInternalId", "projectSequence"],
                KIND,
                line,
                "projectInternalId",
            )?,
            resource_type: enum_field(
                &document,
                &["resourceType"],
                &["function", "execution", "message"],
                None,
                KIND,
                line,
                "resourceType",
            )?,
            resource_id: required_text(&document, &["resourceId"], KIND, line, "resourceId")?,
            resource_sequence: text_or_empty(
                &document,
                &["resourceInternalId", "resourceSequence"],
                KIND,
                line,
                "resourceInternalId",
            )?,
            resource_updated_at,
            schedule: text_or_empty(&document, &["schedule"], KIND, line, "schedule")?,
            interval_minutes: interval,
            active: boolean_field(&document, &["active"], KIND, line, "active", false)?,
            data,
            region: text_field(&document, &["region"], KIND, line, "region")?
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "default".to_owned()),
            created_at,
            updated_at,
        });
    }
    rows.sort_by(|left, right| (&left.project, &left.id).cmp(&(&right.project, &right.id)));
    for row in rows {
        let project = text_sql(&row.project);
        let id = text_sql(&row.id);
        let project_sequence = text_sql(&row.project_sequence);
        let resource_type = text_sql(&row.resource_type);
        let resource_id = text_sql(&row.resource_id);
        let resource_sequence = text_sql(&row.resource_sequence);
        let resource_updated_at = text_sql(&row.resource_updated_at);
        let schedule = text_sql(&row.schedule);
        let interval = row.interval_minutes;
        let active = bool_sql(row.active);
        let data = option_sql(row.data.as_deref());
        let region = text_sql(&row.region);
        let created_at = text_sql(&row.created_at);
        let updated_at = text_sql(&row.updated_at);
        writeln!(
            output,
            "INSERT INTO platform_schedules
               (id,project_id,project_sequence,resource_type,resource_id,resource_sequence,
                resource_updated_at,schedule,interval_minutes,active,data,region,created_at,updated_at)
             VALUES ({id},{project},{project_sequence},{resource_type},{resource_id},{resource_sequence},
                     {resource_updated_at},{schedule},{interval},{active},{data},{region},{created_at},{updated_at})
             ON CONFLICT(id) DO UPDATE SET project_id=excluded.project_id,
               project_sequence=excluded.project_sequence,resource_type=excluded.resource_type,
               resource_id=excluded.resource_id,resource_sequence=excluded.resource_sequence,
               resource_updated_at=excluded.resource_updated_at,schedule=excluded.schedule,
               interval_minutes=excluded.interval_minutes,active=excluded.active,data=excluded.data,
               region=excluded.region,created_at=excluded.created_at,updated_at=excluded.updated_at;"
        )?;
    }
    output.flush()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Project transfers
// ---------------------------------------------------------------------------

struct TransferRow {
    project: String,
    id: String,
    sender_team_id: String,
    sender_team_sequence: String,
    recipient_team_id: String,
    recipient_team_sequence: String,
    secret: String,
    expires_at: String,
    expires_at_ms: i64,
    created_at: String,
    updated_at: String,
}

fn transfer_sequence(value: String, kind: &str, line: usize, label: &str) -> Result<String> {
    let parsed =
        value.parse::<u64>().map_err(|_| format!("{kind} record {line}: {label} must be a positive sequence"))?;
    if parsed == 0 || value != parsed.to_string() {
        return Err(format!("{kind} record {line}: {label} must be a positive sequence").into());
    }
    Ok(value)
}

/// Project transfers created by the console (`platform_project_transfers`).
///
/// The reference `transfers` collection stores `secret` with the `encrypt`
/// filter, so an export carries a reference `aes-128-gcm` envelope rather than
/// the clear value. This importer opens it with its historical instance key and
/// reseals it with the current one; a plaintext secret is refused, and
/// `sealed:unavailable` records that the secret was not exported.
///
/// # Rotation requirement
///
/// `platform_project_transfers.secret` is a bearer credential. After import it
/// is a Sealed envelope, but `project/directory/transfers.rs` still compares
/// the stored column with the supplied secret without opening that envelope.
/// **An imported transfer cannot be claimed.** Delete it and issue a fresh
/// transfer after the cutover (or after rotating the secret), which returns a
/// new clear secret from the create response. The imported row keeps the
/// console history, sender, recipient and expiry visible in the meantime.
///
/// The table has no `status` column and the reference document has no status
/// attribute: a transfer is open while `recipientId` is empty, directed when it
/// names a recipient, and a claimed transfer is deleted. An optional exported
/// `status` is checked against that derived state instead of being dropped.
pub fn write_transfers_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    const KIND: &str = "project transfer";
    let mut rows = Vec::new();
    let mut identities = BTreeSet::new();
    for (index, raw) in input.lines().enumerate() {
        let line = index + 1;
        let raw = raw?;
        if raw.trim().is_empty() {
            continue;
        }
        let mut wrapper = parse_object(&raw, KIND, line)?;
        let project = take_project(&mut wrapper, KIND, line)?;
        let document = take_object(&mut wrapper, "transfer", KIND, line, true)?.expect("required transfer");
        let id = identifier(&document, &["$id", "id"], KIND, line, "transfer ID")?;
        if !identities.insert(id.clone()) {
            return fail(KIND, line, "duplicate transfer ID");
        }
        if let Some(resource_type) = text_field(&document, &["resourceType"], KIND, line, "resourceType")? {
            if resource_type != "projects" {
                return fail(KIND, line, "resourceType must be projects");
            }
        }
        if let Some(resource_id) = text_field(&document, &["resourceId"], KIND, line, "resourceId")? {
            if !resource_id.is_empty() && resource_id != project {
                return fail(KIND, line, "resourceId does not match projectId");
            }
        }
        if let Some(sender_type) = text_field(&document, &["senderType"], KIND, line, "senderType")? {
            if sender_type != "teams" {
                return fail(KIND, line, "senderType must be teams");
            }
        }
        let sender_team_id = identifier(&document, &["senderId", "senderTeamId"], KIND, line, "senderId")?;
        let sender_team_sequence = transfer_sequence(
            identifier(&document, &["senderInternalId", "senderTeamSequence"], KIND, line, "senderInternalId")?,
            KIND,
            line,
            "senderInternalId",
        )?;
        if let Some(recipient_type) = text_field(&document, &["recipientType"], KIND, line, "recipientType")? {
            if recipient_type != "teams" {
                return fail(KIND, line, "recipientType must be teams");
            }
        }
        let recipient_team_id =
            text_or_empty(&document, &["recipientId", "recipientTeamId"], KIND, line, "recipientId")?;
        let recipient_team_sequence = text_or_empty(
            &document,
            &["recipientInternalId", "recipientTeamSequence"],
            KIND,
            line,
            "recipientInternalId",
        )?;
        if recipient_team_id.contains('\0') || recipient_team_sequence.contains('\0') {
            return fail(KIND, line, "recipient fields must not contain NUL");
        }
        if recipient_team_id.is_empty() != recipient_team_sequence.is_empty() {
            return fail(KIND, line, "recipientId and recipientInternalId must both be empty or both be set");
        }
        let recipient_team_sequence = if recipient_team_sequence.is_empty() {
            recipient_team_sequence
        } else {
            transfer_sequence(recipient_team_sequence, KIND, line, "recipientInternalId")?
        };
        if let Some(status) = text_field(&document, &["status"], KIND, line, "status")? {
            let consistent = match status.as_str() {
                "open" => recipient_team_id.is_empty(),
                "directed" => !recipient_team_id.is_empty(),
                "pending" | "expired" => true,
                _ => return fail(KIND, line, "status must be pending, open, directed or expired"),
            };
            if !consistent {
                return fail(KIND, line, "status does not match the recipient fields");
            }
        }
        let secret = sealed_secret(
            &project,
            &id,
            "project-transfer",
            secret_input(&document, &["secret"]),
            true,
            KIND,
            line,
            "secret",
        )?;
        if secret.len() > 4096 {
            return fail(KIND, line, "secret must be at most 4096 bytes");
        }
        let (created_at, _) = timestamp_value(&document, &["$createdAt", "createdAt"], KIND, line, "creation", true)?
            .expect("required creation timestamp");
        let updated_at = timestamp_value(&document, &["$updatedAt", "updatedAt"], KIND, line, "update", false)?
            .map_or_else(|| created_at.clone(), |(value, _)| value);
        let (expires_at, expires_at_ms) =
            timestamp_value(&document, &["expire", "expiresAt"], KIND, line, "expiration", true)?
                .expect("required expiration timestamp");
        rows.push(TransferRow {
            project,
            id,
            sender_team_id,
            sender_team_sequence,
            recipient_team_id,
            recipient_team_sequence,
            secret,
            expires_at,
            expires_at_ms,
            created_at,
            updated_at,
        });
    }
    rows.sort_by(|left, right| (&left.created_at, &left.id).cmp(&(&right.created_at, &right.id)));
    for row in rows {
        let id = text_sql(&row.id);
        let project = text_sql(&row.project);
        let sender_team_id = text_sql(&row.sender_team_id);
        let sender_team_sequence = text_sql(&row.sender_team_sequence);
        let recipient_team_id = text_sql(&row.recipient_team_id);
        let recipient_team_sequence = text_sql(&row.recipient_team_sequence);
        let secret = text_sql(&row.secret);
        let expires_at = text_sql(&row.expires_at);
        let expires_at_ms = row.expires_at_ms;
        let created_at = text_sql(&row.created_at);
        let updated_at = text_sql(&row.updated_at);
        writeln!(
            output,
            "INSERT INTO platform_project_transfers
               (id,resource_type,project_id,sender_team_id,sender_team_sequence,recipient_team_id,
                recipient_team_sequence,secret,expires_at,expires_at_ms,created_at,updated_at)
             VALUES ({id},'projects',{project},{sender_team_id},{sender_team_sequence},{recipient_team_id},
                     {recipient_team_sequence},{secret},{expires_at},{expires_at_ms},{created_at},{updated_at})
             ON CONFLICT(id) DO UPDATE SET resource_type=excluded.resource_type,
               project_id=excluded.project_id,sender_team_id=excluded.sender_team_id,
               sender_team_sequence=excluded.sender_team_sequence,
               recipient_team_id=excluded.recipient_team_id,
               recipient_team_sequence=excluded.recipient_team_sequence,secret=excluded.secret,
               expires_at=excluded.expires_at,expires_at_ms=excluded.expires_at_ms,
               created_at=excluded.created_at,updated_at=excluded.updated_at;"
        )?;
    }
    output.flush()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Profile photos
// ---------------------------------------------------------------------------

struct AvatarRow {
    kind: &'static str,
    project: String,
    owner_id: String,
    photo_id: String,
    mime_type: String,
    size: i64,
    updated_at: String,
}

pub fn write_avatars_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    const KIND: &str = "avatar";
    let mut rows = Vec::new();
    let mut identities = BTreeSet::new();
    for (index, raw) in input.lines().enumerate() {
        let line = index + 1;
        let raw = raw?;
        if raw.trim().is_empty() {
            continue;
        }
        let mut wrapper = parse_object(&raw, KIND, line)?;
        let project = take_project(&mut wrapper, KIND, line)?;
        let mut kind = text_field(&wrapper, &["kind", "ownerKind"], KIND, line, "kind")?;
        let document = if let Some(document) = take_object(&mut wrapper, "photo", KIND, line, false)? {
            document
        } else if let Some(document) = take_object(&mut wrapper, "user", KIND, line, false)? {
            kind = Some("user".to_owned());
            document
        } else if let Some(document) = take_object(&mut wrapper, "team", KIND, line, false)? {
            kind = Some("team".to_owned());
            document
        } else {
            return fail(KIND, line, "expected photo, user or team");
        };
        let kind = match kind.as_deref() {
            Some("user") => "user",
            Some("team") => "team",
            Some(_) => return fail(KIND, line, "kind must be user or team"),
            None => return fail(KIND, line, "kind is required"),
        };
        let owner_id =
            match text_field(&document, &["ownerId", "userId", "teamId", "$id", "id"], KIND, line, "ownerId")? {
                Some(value) if !value.is_empty() && !value.contains('\0') => value,
                Some(_) => return fail(KIND, line, "ownerId must be a non-empty identifier"),
                None => return fail(KIND, line, "ownerId is required"),
            };
        let photo_id = required_text(&document, &["photoId"], KIND, line, "photoId")?;
        let mime_type =
            required_text(&document, &["mimeType", "mime", "contentType", "photoMimeType"], KIND, line, "mimeType")?;
        if !mime_type.contains('/') || mime_type.chars().any(char::is_control) {
            return fail(KIND, line, "mimeType must be a media type");
        }
        let size = integer_field(&document, &["size", "photoSize"], KIND, line, "size")?.unwrap_or(0);
        if !(0..=5 * 1024 * 1024).contains(&size) {
            return fail(KIND, line, "avatar size must be between 0 and 5 MiB");
        }
        let updated_at = match text_field(&document, &["updatedAt", "$updatedAt"], KIND, line, "updatedAt")? {
            Some(value) if !value.is_empty() => {
                millis(&value, KIND, line, "updatedAt")?;
                value
            }
            _ => return fail(KIND, line, "updatedAt is required"),
        };
        if !identities.insert((kind, project.clone(), owner_id.clone())) {
            return fail(KIND, line, "duplicate avatar owner");
        }
        rows.push(AvatarRow { kind, project, owner_id, photo_id, mime_type, size, updated_at });
    }
    rows.sort_by(|left, right| {
        (left.kind, &left.project, &left.owner_id).cmp(&(right.kind, &right.project, &right.owner_id))
    });
    for row in rows {
        let project = text_sql(&row.project);
        let owner = text_sql(&row.owner_id);
        let photo = text_sql(&row.photo_id);
        let mime = text_sql(&row.mime_type);
        let size = row.size;
        let updated = text_sql(&row.updated_at);
        match row.kind {
            "user" => writeln!(
                output,
                "INSERT INTO platform_user_photos(project_id,user_id,photo_id,mime_type,size,updated_at)
                 VALUES ({project},{owner},{photo},{mime},{size},{updated})
                 ON CONFLICT(project_id,user_id) DO UPDATE SET photo_id=excluded.photo_id,
                   mime_type=excluded.mime_type,size=excluded.size,updated_at=excluded.updated_at;"
            )?,
            _ => writeln!(
                output,
                "INSERT INTO platform_team_photos(project_id,team_id,photo_id,mime_type,size,updated_at)
                 VALUES ({project},{owner},{photo},{mime},{size},{updated})
                 ON CONFLICT(project_id,team_id) DO UPDATE SET photo_id=excluded.photo_id,
                   mime_type=excluded.mime_type,size=excluded.size,updated_at=excluded.updated_at;"
            )?,
        }
    }
    output.flush()?;
    Ok(())
}

// The S3 gateway authenticates project API keys with SigV4 and has no
// credential table of its own, so there is intentionally no `s3-sql` mode.

// ---------------------------------------------------------------------------
// Import manifests
// ---------------------------------------------------------------------------
//
// `import-manifest` and `verify-import` operate on a completed local D1 through
// the same Wrangler triple as the `ops.rs` commands. An operator runs
// `import-manifest` against a trusted staging import (or a freshly restored
// backup), keeps the produced JSONL next to the release, and later runs
// `verify-import` against the production state with the same manifest.
//
// An entry names one table and, optionally, one project:
//
//   {"table":"platform_webhooks","projectId":"acme"}
//
// `import-manifest` reads those skeletons on stdin and writes the same lines
// with `count` and `checksum`. `verify-import` recomputes both and exits
// non-zero on any difference. The checksum covers the declared column names in
// `PRAGMA table_info` order followed by every row ordered by the primary key, so
// a column added, removed, renamed or reordered by a migration changes the
// checksum even when the values do not.
//
// Limits: the whole table (or the selected project) is read through one D1
// query per entry, and the rows are sorted by primary key. A table large enough
// to exhaust the command's memory should be split into several `projectId`
// entries; `platform_data_records` in particular should be verified per project.
// The command never prints cell values, only counts and SHA-256 digests.

const MANIFEST_PREFIX: &str = "platform_";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestFilter {
    table: String,
    #[serde(rename = "projectId")]
    project_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestEntry {
    table: String,
    #[serde(rename = "projectId")]
    project_id: Option<String>,
    count: i64,
    checksum: String,
}

#[derive(Serialize)]
struct ManifestRecord<'a> {
    table: &'a str,
    #[serde(rename = "projectId", skip_serializing_if = "Option::is_none")]
    project_id: Option<&'a str>,
    count: i64,
    checksum: String,
}

#[derive(Serialize)]
struct VerifyRecord<'a> {
    table: &'a str,
    #[serde(rename = "projectId", skip_serializing_if = "Option::is_none")]
    project_id: Option<&'a str>,
    status: &'static str,
    expected_count: i64,
    observed_count: i64,
    expected_checksum: &'a str,
    observed_checksum: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

#[derive(Serialize)]
struct VerifySummary {
    command: &'static str,
    tables: usize,
    mismatches: usize,
    status: &'static str,
}

struct Observation {
    count: i64,
    checksum: Option<String>,
}

struct D1 {
    binary: String,
    config: PathBuf,
    state: PathBuf,
}

impl D1 {
    fn connect(args: &[String], command: &str) -> Result<Self> {
        let [binary, config, state] = args else {
            return Err(format!(
                "usage: fullboard-migration {command} <wrangler-binary> <wrangler-config> <local-state-dir>"
            )
            .into());
        };
        let config = fs::canonicalize(config)
            .map_err(|_| "the Wrangler config is not readable; pass the path to wrangler.toml")?;
        fs::create_dir_all(state)?;
        let state = fs::canonicalize(state)?;
        Ok(Self { binary: binary.clone(), config, state })
    }

    fn query(&self, sql: &str) -> Result<Vec<Map<String, Value>>> {
        let mut file = tempfile::Builder::new().prefix("fullboard-verify-").suffix(".sql").tempfile()?;
        file.write_all(sql.as_bytes())?;
        file.write_all(b"\n")?;
        file.flush()?;
        let output = Command::new(&self.binary)
            .args(["d1", "execute", "fullboard-platform-local", "--config"])
            .arg(&self.config)
            .args(["--local", "--persist-to"])
            .arg(&self.state)
            .args(["--json", "--file"])
            .arg(file.path())
            .env("CI", "1")
            .env("WRANGLER_SEND_METRICS", "false")
            .env("NO_COLOR", "1")
            .output()
            .map_err(|_| "cannot execute the local Wrangler binary")?;
        if !output.status.success() {
            if let Ok(value) = serde_json::from_slice::<Value>(&output.stdout)
                && let Some(text) = value.pointer("/error/text").and_then(Value::as_str)
            {
                return Err(format!("local D1 command failed: {}", text.chars().take(400).collect::<String>()).into());
            }
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stderr = stderr.trim();
            return Err(if stderr.is_empty() {
                format!("local D1 command failed with {}", output.status).into()
            } else {
                format!("local D1 command failed: {}", stderr.chars().take(400).collect::<String>()).into()
            });
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let entries = if let Ok(entries) = serde_json::from_str::<Vec<Value>>(&stdout) {
            entries
        } else if let (Some(start), Some(end)) = (stdout.find('['), stdout.rfind(']')) {
            serde_json::from_str::<Vec<Value>>(&stdout[start..=end])
                .map_err(|_| "local Wrangler did not return JSON results")?
        } else {
            return Err("local Wrangler did not return JSON results".into());
        };
        let mut rows = Vec::new();
        for entry in entries {
            if let Some(results) = entry.get("results").and_then(Value::as_array) {
                rows.extend(results.iter().filter_map(Value::as_object).cloned());
            }
        }
        Ok(rows)
    }
}

fn manifest_table(table: &str) -> Result<()> {
    if !table.starts_with(MANIFEST_PREFIX)
        || table.len() > 128
        || !table.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err(format!("manifest table must be a {MANIFEST_PREFIX}* identifier: {table}").into());
    }
    Ok(())
}

fn manifest_project(project: Option<&str>) -> Result<()> {
    if let Some(project) = project
        && (project.is_empty() || project.contains('\0'))
    {
        return Err("manifest projectId must be a non-empty identifier without NUL".into());
    }
    Ok(())
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn table_columns(d1: &D1, table: &str) -> Result<Vec<(String, i64)>> {
    let rows = d1.query(&format!("PRAGMA table_info({})", quote(table)))?;
    Ok(rows
        .iter()
        .map(|row| {
            (
                row.get("name").and_then(Value::as_str).unwrap_or_default().to_owned(),
                row.get("pk").and_then(Value::as_i64).unwrap_or(0),
            )
        })
        .filter(|(name, _)| !name.is_empty())
        .collect())
}

fn observe(d1: &D1, table: &str, project: Option<&str>, expected_count: Option<i64>) -> Result<Observation> {
    manifest_table(table)?;
    manifest_project(project)?;
    let columns = table_columns(d1, table)?;
    if columns.is_empty() {
        return Err(format!("table is absent from D1: {table}").into());
    }
    if project.is_some() && !columns.iter().any(|(name, _)| name == "project_id") {
        return Err(format!("table has no project_id column: {table}").into());
    }
    let filter = project.map_or_else(String::new, |project| format!(" WHERE project_id={}", literal(project)));
    let count = d1
        .query(&format!("SELECT count(*) AS count FROM {}{filter}", quote(table)))?
        .first()
        .and_then(|row| row.get("count"))
        .and_then(Value::as_i64)
        .ok_or_else(|| format!("D1 did not return a row count for {table}"))?;
    if expected_count.is_some_and(|expected| expected != count) {
        return Ok(Observation { count, checksum: None });
    }
    let mut primary = columns.iter().filter(|(_, position)| *position > 0).collect::<Vec<_>>();
    primary.sort_by_key(|(_, position)| *position);
    let order = if primary.is_empty() {
        "rowid".to_owned()
    } else {
        primary.iter().map(|(name, _)| quote(name)).collect::<Vec<_>>().join(",")
    };
    let projection = columns.iter().map(|(name, _)| quote(name)).collect::<Vec<_>>().join(",");
    let rows = d1.query(&format!("SELECT {projection} FROM {}{filter} ORDER BY {order}", quote(table)))?;
    if i64::try_from(rows.len()).unwrap_or(i64::MAX) != count {
        return Err(format!("{table} changed while it was read; close the database to writes").into());
    }
    let mut hasher = Sha256::new();
    hasher.update(b"fullboard-import-v1\n");
    hasher.update(table.as_bytes());
    hasher.update(b"\n");
    hasher.update(columns.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>().join(",").as_bytes());
    hasher.update(b"\n");
    for row in rows {
        let values = columns.iter().map(|(name, _)| row.get(name).cloned().unwrap_or(Value::Null)).collect::<Vec<_>>();
        hasher.update(serde_json::to_string(&values)?.as_bytes());
        hasher.update(b"\n");
    }
    Ok(Observation { count, checksum: Some(format!("{:x}", hasher.finalize())) })
}

pub fn run_manifest(mode: &str, args: &[String], mut output: impl Write) -> Result<()> {
    match mode {
        "import-manifest" => freeze_manifest(args, &mut output),
        "verify-import" => verify_manifest(args, &mut output),
        other => Err(format!("unknown manifest command: {other}").into()),
    }
}

fn freeze_manifest(args: &[String], output: &mut impl Write) -> Result<()> {
    let d1 = D1::connect(args, "import-manifest")?;
    let input = std::io::stdin();
    let mut entries = Vec::new();
    let mut identities = BTreeSet::new();
    for (index, raw) in input.lock().lines().enumerate() {
        let line = index + 1;
        let raw = raw?;
        if raw.trim().is_empty() {
            continue;
        }
        let filter: ManifestFilter = serde_json::from_str(&raw)
            .map_err(|error| format!("manifest line {line}: invalid JSON at column {}", error.column()))?;
        manifest_table(&filter.table)?;
        manifest_project(filter.project_id.as_deref())?;
        if !identities.insert((filter.table.clone(), filter.project_id.clone())) {
            return Err(format!("manifest line {line}: duplicate table/project entry").into());
        }
        entries.push(filter);
    }
    if entries.is_empty() {
        return Err("import-manifest expects at least one {table, projectId?} skeleton on stdin".into());
    }
    for filter in entries {
        let observation = observe(&d1, &filter.table, filter.project_id.as_deref(), None)?;
        let checksum = observation.checksum.ok_or("import-manifest did not compute a checksum")?;
        write_record(
            output,
            &ManifestRecord {
                table: &filter.table,
                project_id: filter.project_id.as_deref(),
                count: observation.count,
                checksum,
            },
        )?;
    }
    output.flush()?;
    Ok(())
}

fn verify_manifest(args: &[String], output: &mut impl Write) -> Result<()> {
    let (d1_args, manifest) = args.split_at(args.len().saturating_sub(1));
    let [manifest] = manifest else {
        return Err("usage: fullboard-migration verify-import <wrangler-binary> <wrangler-config> <local-state-dir> <manifest.jsonl>".into());
    };
    let d1 = D1::connect(d1_args, "verify-import")?;
    let file = fs::File::open(manifest).map_err(|_| "the import manifest is not readable")?;
    let mut entries = Vec::new();
    let mut identities = BTreeSet::new();
    for (index, raw) in BufReader::new(file).lines().enumerate() {
        let line = index + 1;
        let raw = raw?;
        if raw.trim().is_empty() {
            continue;
        }
        let entry: ManifestEntry = serde_json::from_str(&raw)
            .map_err(|error| format!("manifest line {line}: invalid JSON at column {}", error.column()))?;
        manifest_table(&entry.table)?;
        manifest_project(entry.project_id.as_deref())?;
        if entry.count < 0 {
            return Err(format!("manifest line {line}: count must not be negative").into());
        }
        if entry.checksum.len() != 64 || !entry.checksum.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(format!("manifest line {line}: checksum must be 64 hexadecimal characters").into());
        }
        if !identities.insert((entry.table.clone(), entry.project_id.clone())) {
            return Err(format!("manifest line {line}: duplicate table/project entry").into());
        }
        entries.push(entry);
    }
    if entries.is_empty() {
        return Err("the import manifest contains no entries".into());
    }
    let mut mismatches = 0;
    for entry in &entries {
        let filter = entry.project_id.as_deref();
        let expected = entry.checksum.to_ascii_lowercase();
        let observation = match observe(&d1, &entry.table, filter, Some(entry.count)) {
            Ok(observation) => observation,
            Err(error) => {
                mismatches += 1;
                write_record(
                    output,
                    &VerifyRecord {
                        table: &entry.table,
                        project_id: filter,
                        status: "error",
                        expected_count: entry.count,
                        observed_count: 0,
                        expected_checksum: &expected,
                        observed_checksum: None,
                        detail: Some(error.to_string()),
                    },
                )?;
                continue;
            }
        };
        let status = if observation.count != entry.count {
            "count_mismatch"
        } else if observation.checksum.as_deref() != Some(expected.as_str()) {
            "checksum_mismatch"
        } else {
            "ok"
        };
        if status != "ok" {
            mismatches += 1;
        }
        write_record(
            output,
            &VerifyRecord {
                table: &entry.table,
                project_id: filter,
                status,
                expected_count: entry.count,
                observed_count: observation.count,
                expected_checksum: &expected,
                observed_checksum: observation.checksum,
                detail: None,
            },
        )?;
    }
    write_record(
        output,
        &VerifySummary {
            command: "verify-import",
            tables: entries.len(),
            mismatches,
            status: if mismatches == 0 { "ok" } else { "mismatch" },
        },
    )?;
    output.flush()?;
    if mismatches == 0 {
        Ok(())
    } else {
        Err(format!("{mismatches} of {} import manifest entries differ from D1", entries.len()).into())
    }
}
