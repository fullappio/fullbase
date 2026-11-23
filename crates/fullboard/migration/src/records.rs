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

pub fn write_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    for (index, line) in input.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let number = index + 1;
        let record: Record = serde_json::from_str(&line)
            .map_err(|error| format!("record {number}: invalid JSON at column {}", error.column()))?;
        write_record(record, number, &mut output)?;
    }
    output.flush()?;
    Ok(())
}

fn write_record(mut record: Record, number: usize, output: &mut impl Write) -> Result<()> {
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

    let project = literal(&record.project_id);
    let database = literal(&database_id);
    let collection = literal(&collection_id);
    let id = literal(&id);
    let sequence = sequence.map_or_else(|| "NULL".to_owned(), |value| value.to_string());
    let identity = format!("{project}, {database}, {collection}, {id}");
    let upsert = "ON CONFLICT(project_id, database_id, collection_id, id) DO UPDATE
                  SET source_sequence = excluded.source_sequence, response = excluded.response, mutation_token = NULL";
    let head =
        "INSERT INTO platform_data_records (project_id, database_id, collection_id, id, source_sequence, response)";
    let direct = format!("{head} VALUES ({identity}, {sequence}, {}) {upsert};", literal(&response));
    if direct.len() <= SQL_STATEMENT_BYTES {
        writeln!(output, "{direct}")?;
        return Ok(());
    }

    let digest = format!("{:x}", Sha256::digest(response.as_bytes()));
    let filter = format!(
        "project_id = {project} AND database_id = {database} AND collection_id = {collection} AND id = {id} AND digest = '{digest}'",
    );
    let mut count = 0;
    let mut remaining = response.as_str();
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

fn valid_id(id: &str) -> bool {
    id.len() <= 36
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}
