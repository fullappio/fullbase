use std::collections::BTreeSet;
use std::io::{BufRead, Write};

use serde::Deserialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::{Result, projects::literal};

const SQL_STATEMENT_BYTES: usize = 100_000;
const D1_VALUE_BYTES: usize = 2_000_000;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    project_id: String,
    #[serde(alias = "row")]
    document: Map<String, Value>,
}

struct Prepared {
    project_id: String,
    database_id: String,
    collection_id: String,
    id: String,
    sequence: Option<i64>,
    response: String,
}

pub fn write_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    let mut scopes = BTreeSet::new();
    for (index, line) in input.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let number = index + 1;
        let record: Record = serde_json::from_str(&line)
            .map_err(|error| format!("record {number}: invalid JSON at column {}", error.column()))?;
        let prepared = prepare(record, number)?;
        scopes.insert((prepared.project_id.clone(), prepared.database_id.clone()));
        emit(&prepared, &mut output)?;
    }
    // The junction rows are derived from the rows this file just wrote, so they
    // must follow every record insert. Applying them at the end also keeps one
    // set-based statement per imported database instead of one per record.
    emit_relations(&scopes, &mut output)?;
    output.flush()?;
    Ok(())
}

/// Emits only the `platform_record_relations` rows derived from the same JSONL
/// fed to [`write_sql`]. Re-running it is safe: the rows are keyed by
/// `(project, database, parent, child)` and `ON CONFLICT DO NOTHING` keeps the
/// first row, including its `created_at`.
pub fn write_relations_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    let mut scopes = BTreeSet::new();
    for (index, line) in input.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let number = index + 1;
        let record: Record = serde_json::from_str(&line)
            .map_err(|error| format!("record {number}: invalid JSON at column {}", error.column()))?;
        let prepared = prepare(record, number)?;
        scopes.insert((prepared.project_id, prepared.database_id));
    }
    emit_relations(&scopes, &mut output)?;
    output.flush()?;
    Ok(())
}

fn prepare(mut record: Record, number: usize) -> Result<Prepared> {
    let invalid = |why| format!("record {number}: {why}");
    let app_id = |document: &Map<String, Value>, field| {
        document.get(field).and_then(Value::as_str).filter(|id| valid_id(id)).map(str::to_owned)
    };
    if !valid_id(&record.project_id) {
        return Err(invalid("invalid project ID").into());
    }
    let id = app_id(&record.document, "$id").ok_or_else(|| invalid("invalid document ID"))?;
    let database_id = app_id(&record.document, "$databaseId").ok_or_else(|| invalid("invalid database ID"))?;
    let table_id = record.document.remove("$tableId");
    let collection_id = match app_id(&record.document, "$collectionId") {
        Some(id) if table_id.as_ref().is_none_or(|table| table.as_str() == Some(id.as_str())) => id,
        None if !record.document.contains_key("$collectionId") => table_id
            .as_ref()
            .and_then(Value::as_str)
            .filter(|id| valid_id(id))
            .ok_or_else(|| invalid("invalid table ID"))?
            .to_owned(),
        _ => return Err(invalid("invalid collection ID or conflicting table ID").into()),
    };
    record.document.insert("$collectionId".to_owned(), Value::String(collection_id.clone()));
    record.document.remove("$collection");
    record.document.remove("$tenant");
    for field in ["$createdAt", "$updatedAt"] {
        if !record.document.get(field).is_some_and(Value::is_string) {
            return Err(invalid("missing source timestamps").into());
        }
    }
    if !record
        .document
        .get("$permissions")
        .and_then(Value::as_array)
        .is_some_and(|permissions| permissions.iter().all(Value::is_string))
    {
        return Err(invalid("invalid record permissions").into());
    }

    let sequence = match record.document.get("$sequence") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) if value.is_empty() => None,
        Some(Value::String(value)) => Some(value.parse::<i64>().map_err(|_| invalid("invalid sequence"))?),
        Some(Value::Number(value)) => Some(value.as_i64().ok_or_else(|| invalid("invalid sequence"))?),
        _ => return Err(invalid("invalid sequence").into()),
    };
    record
        .document
        .insert("$sequence".to_owned(), Value::String(sequence.map_or_else(String::new, |value| value.to_string())));

    let response = serde_json::to_string(&record.document)?;
    // Leave room for the row's other columns and SQLite record header.
    let row_bytes = response.len() + record.project_id.len() + database_id.len() + collection_id.len() + id.len() + 64;
    if row_bytes > D1_VALUE_BYTES {
        return Err(invalid("record exceeds D1's 2 MB row limit").into());
    }
    Ok(Prepared { project_id: record.project_id, database_id, collection_id, id, sequence, response })
}

fn emit(prepared: &Prepared, output: &mut impl Write) -> Result<()> {
    let project = literal(&prepared.project_id);
    let database = literal(&prepared.database_id);
    let collection = literal(&prepared.collection_id);
    let id = literal(&prepared.id);
    let sequence = prepared.sequence.map_or_else(|| "NULL".to_owned(), |value| value.to_string());
    let identity = format!("{project}, {database}, {collection}, {id}");
    let upsert = "ON CONFLICT(project_id, database_id, collection_id, id) DO UPDATE
                  SET source_sequence = excluded.source_sequence, response = excluded.response, mutation_token = NULL";
    let head =
        "INSERT INTO platform_data_records (project_id, database_id, collection_id, id, source_sequence, response)";
    let direct = format!("{head} VALUES ({identity}, {sequence}, {}) {upsert};", literal(&prepared.response));
    if direct.len() <= SQL_STATEMENT_BYTES {
        writeln!(output, "{direct}")?;
        return Ok(());
    }

    let digest = format!("{:x}", Sha256::digest(prepared.response.as_bytes()));
    let filter = format!(
        "project_id = {project} AND database_id = {database} AND collection_id = {collection} AND id = {id} AND digest = '{digest}'",
    );
    let mut count = 0;
    let mut remaining = prepared.response.as_str();
    while !remaining.is_empty() {
        // An apostrophe can double in the SQL literal. This fragment size leaves
        // room for keys, quotes, and the insert under the 100 KB statement cap.
        let end = remaining.floor_char_boundary(40_000);
        let (fragment, tail) = remaining.split_at(end);
        writeln!(
            output,
            "INSERT INTO platform_record_import_parts (project_id, database_id, collection_id, id, digest, position, fragment) VALUES ({identity}, '{digest}', {count}, {}) ON CONFLICT DO NOTHING;",
            literal(fragment),
        )?;
        count += 1;
        remaining = tail;
    }
    writeln!(
        output,
        "{head} SELECT {identity}, {sequence}, group_concat(fragment, '') FROM
         (SELECT fragment FROM platform_record_import_parts WHERE {filter} ORDER BY position)
         WHERE true HAVING count(*) = {count} {upsert};"
    )?;
    writeln!(output, "DELETE FROM platform_record_import_parts WHERE {filter};")?;
    Ok(())
}

/// One statement per imported `(project, database)` scope. It reads the schema
/// rows `collections-sql` wrote and the record values this file wrote, so it
/// must run last.
///
/// `platform_record_relations` only indexes `manyToMany` relations, the way the
/// live write path does: a scalar relation's inverse key lives in the peer's
/// record JSON, and `cascade.rs` reads `onDelete`/`relationType` from
/// `platform_collection_schema` rather than from the junction row. For a
/// two-way relation both sides derive the same row and the primary key collapses
/// it; a one-way relation is derived from its declaring (parent) side only.
/// The side decides the orientation, exactly like `relations::plan`:
/// `side='parent'` stores `key -> twoWayKey`, any other side stores
/// `twoWayKey -> key`. A pair whose parent or child record was not imported is
/// skipped: the table's foreign keys reject it, and keeping a dangling edge is
/// not useful.
fn emit_relations(scopes: &BTreeSet<(String, String)>, output: &mut impl Write) -> Result<()> {
    for (project, database) in scopes {
        let project = literal(project);
        let database = literal(database);
        writeln!(
            output,
            r#"WITH derived(parent_collection_id, parent_key, parent_id, child_collection_id, child_key, child_id, source_at) AS (
  SELECT CASE WHEN json_extract(a.definition,'$.side')='parent' THEN d.collection_id ELSE json_extract(a.definition,'$.relatedCollection') END,
         CASE WHEN json_extract(a.definition,'$.side')='parent' THEN a.key ELSE json_extract(a.definition,'$.twoWayKey') END,
         CASE WHEN json_extract(a.definition,'$.side')='parent' THEN d.id ELSE CASE WHEN item.type='object' THEN json_extract(item.value,'$."$id"') ELSE item.value END END,
         CASE WHEN json_extract(a.definition,'$.side')='parent' THEN json_extract(a.definition,'$.relatedCollection') ELSE d.collection_id END,
         CASE WHEN json_extract(a.definition,'$.side')='parent' THEN json_extract(a.definition,'$.twoWayKey') ELSE a.key END,
         CASE WHEN json_extract(a.definition,'$.side')='parent' THEN CASE WHEN item.type='object' THEN json_extract(item.value,'$."$id"') ELSE item.value END ELSE d.id END,
         json_extract(d.response,'$."$updatedAt"')
  FROM platform_data_records d
  JOIN platform_collection_schema a
    ON a.project_id=d.project_id AND a.database_id=d.database_id
   AND a.collection_id=d.collection_id AND a.kind='attribute'
   AND json_extract(a.definition,'$.type')='relationship'
   AND json_extract(a.definition,'$.relationType')='manyToMany'
   AND coalesce(json_extract(a.definition,'$.status'),'available')='available'
   AND json_extract(a.definition,'$.relatedCollection') IS NOT NULL
   AND json_extract(a.definition,'$.twoWayKey') IS NOT NULL
  JOIN json_each(d.response) AS member ON member.key=a.key
  JOIN json_each(member.value) AS item ON member.type='array'
   AND (item.type='text' OR (item.type='object' AND json_type(item.value,'$."$id"')='text'))
  WHERE d.project_id={project} AND d.database_id={database}
)
INSERT INTO platform_record_relations
  (project_id, database_id, parent_collection_id, parent_key, parent_id,
   child_collection_id, child_key, child_id, created_at)
SELECT {project}, {database}, m.parent_collection_id, m.parent_key, m.parent_id,
       m.child_collection_id, m.child_key, CAST(m.child_id AS TEXT),
       coalesce(
         (SELECT coalesce(strftime('%Y-%m-%dT%H:%M:%fZ',json_extract(p.response,'$."$updatedAt"')),json_extract(p.response,'$."$updatedAt"'))
          FROM platform_data_records p
          WHERE p.project_id={project} AND p.database_id={database}
            AND p.collection_id=m.parent_collection_id AND p.id=m.parent_id),
         coalesce(strftime('%Y-%m-%dT%H:%M:%fZ',m.source_at),m.source_at),
         strftime('%Y-%m-%dT%H:%M:%fZ','now'))
FROM (SELECT DISTINCT * FROM derived) AS m
WHERE m.parent_id IS NOT NULL AND m.child_id IS NOT NULL
  AND m.parent_collection_id IS NOT NULL AND m.child_collection_id IS NOT NULL
  AND m.parent_key IS NOT NULL AND m.child_key IS NOT NULL
  AND length(m.parent_id) BETWEEN 1 AND 36 AND length(m.child_id) BETWEEN 1 AND 36
  AND m.parent_id NOT GLOB '*[^A-Za-z0-9._-]*' AND m.child_id NOT GLOB '*[^A-Za-z0-9._-]*'
  AND substr(m.parent_id,1,1) GLOB '[A-Za-z0-9]' AND substr(m.child_id,1,1) GLOB '[A-Za-z0-9]'
  AND EXISTS (
        SELECT 1 FROM platform_data_records parent_record
        WHERE parent_record.project_id={project} AND parent_record.database_id={database}
          AND parent_record.collection_id=m.parent_collection_id AND parent_record.id=m.parent_id)
  AND EXISTS (
        SELECT 1 FROM platform_data_records child_record
        WHERE child_record.project_id={project} AND child_record.database_id={database}
          AND child_record.collection_id=m.child_collection_id AND child_record.id=m.child_id)
ORDER BY m.parent_collection_id, m.parent_key, m.parent_id,
         m.child_collection_id, m.child_key, m.child_id
ON CONFLICT DO NOTHING;"#
        )?;
    }
    Ok(())
}

fn valid_id(id: &str) -> bool {
    id.len() <= 36
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}
