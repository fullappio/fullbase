//! `transactions-sql`: database transactions that are still open at export time.
//!
//! One JSONL line per transaction, in the shape of the reference's `transactions` document plus
//! its `transactionLogs`:
//!
//! ```json
//! {"projectId":"p","transaction":{"$id":"t","$createdAt":"…","$updatedAt":"…","$permissions":[],
//!   "status":"pending","operations":1,"expiresAt":"2099-01-01T00:00:00.000+00:00","type":null},
//!  "logs":[{"databaseId":"d","collectionId":"c","documentId":"r","action":"create","data":{…}}]}
//! ```
//!
//! The transaction becomes a `platform_transactions` row; each log becomes one journal row in
//! `platform_transaction_operations`, at its 1-based position. A journal row records the schema
//! revision of its collection when it was staged, so the import reads it from
//! `platform_collection_catalog`: import the collection first. A log whose collection is missing
//! makes the statement fail (`schema_revision` is `NOT NULL`) instead of dropping the operation.
//!
//! Only `create` logs are accepted: that is the only staged action whose journal payload is the
//! reference's `data` document as is. Other actions are refused rather than imported in a shape
//! the commit path has not been proven to read.

use std::io::{BufRead, Write};

use chrono::DateTime;
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::{
    Result,
    projects::literal,
    records::{Scope, complete},
};

const STATUSES: &[&str] = &["pending", "committing", "committed", "failed"];
const TYPES: &[&str] = &["legacy", "tablesdb", "documentsdb", "vectorsdb"];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Record {
    project_id: String,
    transaction: Transaction,
    #[serde(default)]
    logs: Vec<Log>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Transaction {
    #[serde(rename = "$id")]
    id: String,
    #[serde(rename = "$sequence", default)]
    _sequence: Option<Value>,
    #[serde(rename = "$createdAt")]
    created_at: String,
    #[serde(rename = "$updatedAt")]
    updated_at: String,
    #[serde(rename = "$permissions", default)]
    permissions: Vec<String>,
    status: String,
    operations: u32,
    #[serde(rename = "expiresAt")]
    expires_at: String,
    #[serde(rename = "type", default)]
    kind: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Log {
    #[serde(rename = "$id", default)]
    _id: Option<String>,
    database_id: String,
    collection_id: String,
    document_id: String,
    action: String,
    data: Map<String, Value>,
}

pub fn write_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    for (index, line) in input.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let number = index + 1;
        let record: Record = serde_json::from_str(&line)
            .map_err(|error| format!("transaction record {number}: invalid JSON at column {}", error.column()))?;
        emit(record, &mut output).map_err(|error| format!("transaction record {number}: {error}"))?;
    }
    output.flush()?;
    Ok(())
}

fn emit(record: Record, output: &mut impl Write) -> Result<()> {
    let transaction = record.transaction;
    if !valid_id(&record.project_id) || !valid_id(&transaction.id) {
        return Err("invalid project or transaction ID".into());
    }
    if !STATUSES.contains(&transaction.status.as_str()) {
        return Err("unknown transaction status".into());
    }
    // The reference stores a transaction without a type as `legacy` (the attribute default) and
    // `isTransactionTypeMismatch` reads an empty one as `legacy`; the Worker keeps it NULL with the
    // same meaning, so the historical shape is preserved rather than rewritten.
    let kind = match transaction.kind.as_deref() {
        None | Some("") => None,
        Some(kind) if TYPES.contains(&kind) => Some(kind),
        Some(_) => return Err("unknown transaction type".into()),
    };
    let created_at = timestamp(&transaction.created_at)?;
    let updated_at = timestamp(&transaction.updated_at)?;
    let expires_at = DateTime::parse_from_rfc3339(&transaction.expires_at)
        .map_err(|_| "invalid transaction expiry")?
        .timestamp_millis();
    if transaction.logs_exceed(record.logs.len()) {
        return Err("more logs than the transaction's operation count".into());
    }
    let owner = owner(&transaction.permissions)?;

    let project = literal(&record.project_id);
    let id = literal(&transaction.id);
    let kind_sql = kind.map_or_else(|| "NULL".to_owned(), literal);
    let owner = owner.map_or_else(|| "NULL".to_owned(), |owner| literal(&owner));
    writeln!(
        output,
        "INSERT INTO platform_transactions (project_id, id, database_type, owner_id, status, operations, created_at, updated_at, expires_at_ms) VALUES ({project}, {id}, {kind_sql}, {owner}, {}, {}, {}, {}, {expires_at}) ON CONFLICT(project_id, id) DO UPDATE SET database_type = excluded.database_type, owner_id = excluded.owner_id, status = excluded.status, operations = excluded.operations, created_at = excluded.created_at, updated_at = excluded.updated_at, expires_at_ms = excluded.expires_at_ms, finalization_token = NULL, failure = NULL, operation_batch_token = NULL;",
        literal(&transaction.status),
        transaction.operations,
        literal(&created_at),
        literal(&updated_at),
    )?;
    // Re-importing a transaction replaces its journal with the file's.
    writeln!(
        output,
        "DELETE FROM platform_transaction_operations WHERE project_id = {project} AND transaction_id = {id} AND position > {};",
        record.logs.len()
    )?;

    for (index, log) in record.logs.into_iter().enumerate() {
        let position = index + 1;
        if !valid_id(&log.database_id) || !valid_id(&log.collection_id) || !valid_id(&log.document_id) {
            return Err(format!("log {position}: invalid database, collection or document ID").into());
        }
        if log.action != "create" {
            return Err(format!("log {position}: unsupported action {:?}", log.action).into());
        }
        let mut payload = log.data;
        match payload.get("$id") {
            None => {}
            Some(Value::String(document)) if *document == log.document_id => {}
            Some(_) => return Err(format!("log {position}: data $id differs from documentId").into()),
        }
        if !payload
            .get("$permissions")
            .is_none_or(|value| value.as_array().is_some_and(|permissions| permissions.iter().all(Value::is_string)))
        {
            return Err(format!("log {position}: invalid permissions").into());
        }
        for field in ["$sequence", "$collection", "$tenant", "$tableId", "$createdAt", "$updatedAt"] {
            payload.remove(field);
        }
        // The journal payload is the document the Worker stages for a create, which carries every
        // attribute (`records/schema.rs` fills the defaults before staging). The reference reaches
        // the same document at commit: `createDocument` applies the defaults and `decode` answers
        // `null` for the rest.
        payload.insert("$id".to_owned(), Value::String(log.document_id.clone()));
        payload.insert("$databaseId".to_owned(), Value::String(log.database_id.clone()));
        payload.insert("$collectionId".to_owned(), Value::String(log.collection_id.clone()));
        let database = literal(&log.database_id);
        let collection = literal(&log.collection_id);
        let document = literal(&log.document_id);
        let scope = Scope { project: &project, database: &database, collection: &collection };
        let submitted = literal(&serde_json::to_string(&payload)?);
        let payload = complete(&scope, &submitted);
        // The family the operation was staged through: the transaction's own, or for a
        // historical transaction without a type, the type of the database it targets.
        let family = kind.map_or_else(
            || format!("(SELECT type FROM platform_database_catalog WHERE project_id = {project} AND id = {database})"),
            literal,
        );
        writeln!(
            output,
            "INSERT INTO platform_transaction_operations (project_id, transaction_id, position, token, database_id, collection_id, record_id, database_type, schema_revision, action, payload) VALUES ({project}, {id}, {position}, {}, {database}, {collection}, {document}, {family}, (SELECT coalesce(source_sequence, rowid) || ':' || schema_revision FROM platform_collection_catalog WHERE project_id = {project} AND database_id = {database} AND id = {collection}), 'create', {payload}) ON CONFLICT(project_id, transaction_id, position) DO UPDATE SET token = excluded.token, database_id = excluded.database_id, collection_id = excluded.collection_id, record_id = excluded.record_id, database_type = excluded.database_type, schema_revision = excluded.schema_revision, action = excluded.action, payload = excluded.payload;",
            literal(&format!("import-{position}")),
        )?;
        // The pending view of a staged create is the document as submitted, not the completed
        // payload: the reference replays the log's data (`TransactionState::replay`), and the
        // Worker stores the same view beside the payload when it stages a create.
        writeln!(
            output,
            "INSERT INTO platform_transaction_views (project_id, transaction_id, position, patch, merge_committed) VALUES ({project}, {id}, {position}, {submitted}, 0) ON CONFLICT(project_id, transaction_id, position) DO UPDATE SET patch = excluded.patch, merge_committed = excluded.merge_committed;",
        )?;
    }
    Ok(())
}

impl Transaction {
    fn logs_exceed(&self, logs: usize) -> bool {
        u32::try_from(logs).map_or(true, |logs| logs > self.operations)
    }
}

/// The Worker's `owner_id` is the user that created the transaction; the reference records the
/// same user as the `user:<id>` role of the document's permissions. A transaction created with
/// an API key has no permissions and no owner.
fn owner(permissions: &[String]) -> Result<Option<String>> {
    let mut owner = None;
    for permission in permissions {
        let Some(role) = permission.split_once("(\"").and_then(|(_, role)| role.strip_suffix("\")")) else {
            return Err("invalid transaction permission".into());
        };
        let Some(user) = role.strip_prefix("user:") else { continue };
        let user = user.split_once('/').map_or(user, |(user, _)| user);
        if !valid_id(user) || owner.as_deref().is_some_and(|owner| owner != user) {
            return Err("transaction permissions name more than one owner".into());
        }
        owner = Some(user.to_owned());
    }
    Ok(owner)
}

/// The Worker stores `…T…:…:….mmmZ` in UTC.
fn timestamp(value: &str) -> Result<String> {
    let parsed = DateTime::parse_from_rfc3339(value).map_err(|_| "invalid transaction timestamp")?;
    Ok(parsed.with_timezone(&chrono::Utc).format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
}

fn valid_id(id: &str) -> bool {
    id.len() <= 36
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sql(input: &str) -> Result<String> {
        let mut output = Vec::new();
        write_sql(input.as_bytes(), &mut output)?;
        Ok(String::from_utf8(output).unwrap())
    }

    const LEGACY: &str = r#"{"projectId":"p","transaction":{"$id":"t-1","$createdAt":"2026-01-01T00:00:00.000+00:00","$updatedAt":"2026-01-01T01:00:00.000+01:00","$permissions":[],"status":"pending","operations":1,"expiresAt":"2099-01-01T00:00:00.000+00:00","type":null},"logs":[{"databaseId":"d","collectionId":"c","documentId":"r","action":"create","data":{"$id":"r","$permissions":["read(\"any\")"],"tag":"it's"}}]}"#;

    #[test]
    fn imports_a_legacy_transaction_and_its_create_journal() {
        let sql = sql(LEGACY).unwrap();
        assert!(sql.contains("VALUES ('p', 't-1', NULL, NULL, 'pending', 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z', 4070908800000)"), "{sql}");
        assert!(sql.contains("position > 1;"), "{sql}");
        assert!(sql.contains("('p', 't-1', 1, 'import-1', 'd', 'c', 'r', (SELECT type FROM platform_database_catalog WHERE project_id = 'p' AND id = 'd'), (SELECT coalesce(source_sequence, rowid) || ':' || schema_revision FROM platform_collection_catalog WHERE project_id = 'p' AND database_id = 'd' AND id = 'c'), 'create', "), "{sql}");
        assert!(sql.contains(r#""tag":"it''s","$databaseId":"d","$collectionId":"c"}'"#), "{sql}");
        // The payload is completed from the collection schema, like a create the Worker stages.
        assert!(sql.contains("WITH RECURSIVE missing(step, path, value)"), "{sql}");
        assert!(sql.contains("s.collection_id = 'c' AND s.kind = 'attribute'"), "{sql}");
        // The pending view keeps only what the log submitted.
        assert!(sql.contains(r#"INSERT INTO platform_transaction_views (project_id, transaction_id, position, patch, merge_committed) VALUES ('p', 't-1', 1, '{"$id":"r","$permissions":["read(\"any\")"],"tag":"it''s","$databaseId":"d","$collectionId":"c"}', 0)"#), "{sql}");
    }

    #[test]
    fn a_typed_transaction_keeps_its_family_and_owner() {
        let input = LEGACY
            .replace(r#""type":null"#, r#""type":"documentsdb""#)
            .replace(r#""$permissions":[],"#, r#""$permissions":["read(\"user:u1\")","delete(\"user:u1\")"],"#);
        let sql = sql(&input).unwrap();
        assert!(sql.contains("('p', 't-1', 'documentsdb', 'u1', 'pending'"), "{sql}");
        assert!(sql.contains("'r', 'documentsdb', (SELECT"), "{sql}");
    }

    #[test]
    fn a_transaction_without_logs_clears_its_journal() {
        let input = r#"{"projectId":"p","transaction":{"$id":"t","$createdAt":"2026-01-01T00:00:00.000+00:00","$updatedAt":"2026-01-01T00:00:00.000+00:00","status":"pending","operations":0,"expiresAt":"2026-01-01T00:01:00.000+00:00","type":"documentsdb"}}"#;
        let sql = sql(input).unwrap();
        assert!(sql.contains("1767225660000"), "{sql}");
        assert!(sql.contains("position > 0;"), "{sql}");
        assert!(!sql.contains("platform_transaction_operations (project_id"), "{sql}");
    }

    #[test]
    fn rejects_shapes_the_journal_cannot_carry() {
        for (from, to) in [
            (r#""action":"create""#, r#""action":"update""#),
            (r#""type":null"#, r#""type":"mongo""#),
            (r#""status":"pending""#, r#""status":"open""#),
            (r#""operations":1"#, r#""operations":0"#),
            (r#""documentId":"r""#, r#""documentId":"other""#),
            (r#""expiresAt":"2099-01-01T00:00:00.000+00:00""#, r#""expiresAt":"tomorrow""#),
            (r#""$permissions":[],"#, r#""$permissions":["read(\"user:a\")","read(\"user:b\")"],"#),
            (r#""databaseId":"d""#, r#""databaseId":"d'x""#),
            (r#""projectId":"p""#, r#""projectId":"p","extra":1"#),
        ] {
            let input = LEGACY.replace(from, to);
            assert_ne!(input, LEGACY, "{from}");
            assert!(sql(&input).is_err(), "accepted {to}");
        }
    }
}
