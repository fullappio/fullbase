use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, Write};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{
    Result,
    databases::{Sequence, parse_sequence},
    projects::literal,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    project_id: String,
    collection: Collection,
    #[serde(default)]
    attribute_details: BTreeMap<String, Map<String, Value>>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Collection {
    #[serde(rename = "$id")]
    id: String,
    #[serde(rename = "$createdAt")]
    created_at: String,
    #[serde(rename = "$sequence", skip_serializing)]
    sequence: Option<Sequence>,
    #[serde(rename = "$updatedAt")]
    updated_at: String,
    #[serde(rename = "$permissions")]
    permissions: Vec<String>,
    database_id: String,
    name: String,
    description: String,
    enabled: bool,
    document_security: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    dimension: Option<u32>,
    bytes_max: u64,
    bytes_used: u64,
    #[serde(skip_serializing)]
    attributes: Vec<Map<String, Value>>,
    #[serde(skip_serializing)]
    indexes: Vec<Map<String, Value>>,
}

struct CollectionRows {
    response: String,
    sequence: Option<i64>,
    attributes: Vec<Entry>,
    indexes: Vec<Entry>,
}

struct Entry {
    key: String,
    definition: String,
    detail: Option<String>,
    validation: Option<String>,
}

const ATTRIBUTE_FIELDS: &[&str] = &[
    "$createdAt",
    "$updatedAt",
    "array",
    "default",
    "description",
    "elements",
    "encrypt",
    "error",
    "format",
    "key",
    "max",
    "min",
    "onDelete",
    "relatedCollection",
    "relationType",
    "required",
    "side",
    "size",
    "status",
    "twoWay",
    "twoWayKey",
    "type",
];

const INDEX_FIELDS: &[&str] = &[
    "$id",
    "$createdAt",
    "$updatedAt",
    "attributes",
    "description",
    "error",
    "key",
    "lengths",
    "orders",
    "status",
    "type",
];

/// Emits the catalog row and the schema rows of every collection in the file.
///
/// Schema rows are merged, not reconciled: a key absent from this file is kept. The reference
/// applies a later definition of an existing collection the same way (the API only adds
/// attributes and indexes through separate calls, and `seed-reference.php` adds the missing
/// ones), and a real export carries one definition per collection, so a single import is
/// unchanged. A key already stored keeps its position and takes this file's definition; a new
/// key is appended after the stored ones.
pub fn write_sql(input: impl BufRead, mut output: impl Write) -> Result<()> {
    let mut rows = BTreeMap::new();
    for (index, line) in input.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let number = index + 1;
        let record: Record = serde_json::from_str(&line)
            .map_err(|error| format!("collection record {number}: invalid JSON at column {}", error.column()))?;
        if !valid_id(&record.project_id)
            || !valid_id(&record.collection.database_id)
            || !valid_id(&record.collection.id)
        {
            return Err(format!("collection record {number}: invalid project, database or collection ID").into());
        }

        let entries = |values, details, fields| {
            prepare_entries(values, details, fields).map_err(|error| format!("collection record {number}: {error}"))
        };
        let key = (record.project_id, record.collection.database_id.clone(), record.collection.id.clone());
        let sequence = parse_sequence(&record.collection.sequence)
            .map_err(|_| format!("collection record {number}: invalid sequence"))?;
        let response = serde_json::to_string(&record.collection)?;
        let attributes = entries(record.collection.attributes, record.attribute_details, ATTRIBUTE_FIELDS)?;
        let indexes = entries(record.collection.indexes, BTreeMap::new(), INDEX_FIELDS)?;
        if rows.insert(key, CollectionRows { response, sequence, attributes, indexes }).is_some() {
            return Err(format!("collection record {number}: duplicate collection in database").into());
        }
    }

    for ((project, database, id), row) in rows {
        let project = literal(&project);
        let database = literal(&database);
        let id = literal(&id);
        let response = literal(&row.response);
        let sequence = row.sequence.map_or_else(|| "NULL".to_owned(), |value| value.to_string());
        writeln!(
            output,
            "INSERT INTO platform_collection_catalog (project_id, database_id, id, response, source_sequence) VALUES ({project}, {database}, {id}, {response}, {sequence}) ON CONFLICT(project_id, database_id, id) DO UPDATE SET response = excluded.response, source_sequence = excluded.source_sequence, mutation_token = NULL;"
        )?;
        for (kind, entries) in [("attribute", row.attributes), ("index", row.indexes)] {
            for entry in &entries {
                let key = literal(&entry.key);
                let definition = literal(&entry.definition);
                let detail = entry.detail.as_deref().map_or_else(|| "NULL".to_owned(), literal);
                let validation = entry.validation.as_deref().map_or_else(|| "NULL".to_owned(), literal);
                // A new key goes after the keys already stored, in this file's order; an
                // existing key keeps its position. On a fresh collection that is 0, 1, 2…
                writeln!(
                    output,
                    "INSERT INTO platform_collection_schema (project_id, database_id, collection_id, kind, key, position, definition, detail, validation) VALUES ({project}, {database}, {id}, '{kind}', {key}, (SELECT coalesce(max(position) + 1, 0) FROM platform_collection_schema WHERE project_id = {project} AND database_id = {database} AND collection_id = {id} AND kind = '{kind}'), {definition}, {detail}, {validation}) ON CONFLICT(project_id, database_id, collection_id, kind, key) DO UPDATE SET definition = excluded.definition, detail = excluded.detail, validation = excluded.validation, mutation_token = NULL;"
                )?;
            }
        }
    }
    output.flush()?;
    Ok(())
}

fn prepare_entries(
    entries: Vec<Map<String, Value>>,
    mut details: BTreeMap<String, Map<String, Value>>,
    fields: &[&str],
) -> Result<Vec<Entry>> {
    let mut keys = BTreeSet::new();
    let mut result = Vec::with_capacity(entries.len());
    for mut item in entries {
        let key = schema_key(&item)?.to_owned();
        if !keys.insert(key.clone()) {
            return Err("duplicate schema key".into());
        }
        let signed = item.remove("signed").filter(|value| !value.is_null());
        if fields == ATTRIBUTE_FIELDS {
            mark_encryption(&mut item);
        }
        item.retain(|field, _| fields.contains(&field.as_str()));
        let definition = serde_json::to_string(&item)?;
        let validation = if let Some(signed) = signed {
            if !signed.is_boolean() {
                return Err("attribute signed flag must be a boolean".into());
            }
            item.insert("signed".to_owned(), signed);
            Some(serde_json::to_string(&item)?)
        } else {
            None
        };
        let detail = match details.remove(&key) {
            None => None,
            Some(mut detail) => {
                if schema_key(&detail)? != key {
                    return Err("attribute detail key does not match its definition".into());
                }
                detail.retain(|field, _| fields.contains(&field.as_str()));
                Some(serde_json::to_string(&detail)?)
            }
        };
        result.push(Entry { key, definition, detail, validation });
    }
    if !details.is_empty() {
        return Err("attribute detail without a definition".into());
    }
    Ok(result)
}

/// The reference's string attribute model always prints `encrypt` (default `false`), and an
/// export may mark encryption only through the `encrypt` filter, which the stored definition
/// does not keep. A plain string attribute therefore stores `encrypt` explicitly, as the Worker
/// writes it when the attribute is created through the API (`catalog_writes::schema`).
fn mark_encryption(item: &mut Map<String, Value>) {
    let string = matches!(
        item.get("type").and_then(Value::as_str),
        Some("string" | "varchar" | "text" | "mediumtext" | "longtext")
    );
    let formatted = item.get("format").and_then(Value::as_str).is_some_and(|format| !format.is_empty());
    if !string || formatted {
        return;
    }
    let filtered = item
        .get("filters")
        .and_then(Value::as_array)
        .is_some_and(|filters| filters.iter().any(|filter| filter.as_str() == Some("encrypt")));
    let encrypt = filtered || item.get("encrypt").and_then(Value::as_bool).unwrap_or(false);
    item.insert("encrypt".to_owned(), Value::from(encrypt));
}

fn schema_key(item: &Map<String, Value>) -> Result<&str> {
    item.get("key").and_then(Value::as_str).filter(|value| valid_id(value)).ok_or_else(|| "invalid schema key".into())
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && !id.contains('\0')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sql(input: &str) -> String {
        let mut output = Vec::new();
        write_sql(input.as_bytes(), &mut output).unwrap();
        String::from_utf8(output).unwrap()
    }

    const COLLECTION: &str = r#"{"projectId":"p","collection":{"$id":"c","$createdAt":"2026-01-01T00:00:00.000+00:00","$updatedAt":"2026-01-01T00:00:00.000+00:00","$permissions":[],"databaseId":"d","name":"C","description":"","enabled":true,"documentSecurity":false,"bytesMax":0,"bytesUsed":0,"attributes":[{"key":"tag","type":"string","size":8},{"key":"count","type":"integer"}],"indexes":[{"$id":"i","key":"i","type":"key","attributes":["tag"]}]}}"#;

    #[test]
    fn a_redefinition_merges_into_the_stored_schema() {
        let sql = sql(COLLECTION);
        // Nothing the file omits is deleted, so a second fixture for the same collection only
        // adds or updates keys.
        assert!(!sql.contains("DELETE"), "{sql}");
        assert_eq!(sql.matches("INSERT INTO platform_collection_schema").count(), 3, "{sql}");
        // An existing key keeps its position; a new one is appended after the stored keys.
        assert!(sql.contains("(SELECT coalesce(max(position) + 1, 0) FROM platform_collection_schema WHERE project_id = 'p' AND database_id = 'd' AND collection_id = 'c' AND kind = 'attribute')"), "{sql}");
        assert!(sql.contains("kind = 'index'"), "{sql}");
        assert!(sql.contains("DO UPDATE SET definition = excluded.definition, detail = excluded.detail, validation = excluded.validation, mutation_token = NULL;"), "{sql}");
        assert!(!sql.contains("position = excluded.position"), "{sql}");
    }

    #[test]
    fn keys_are_emitted_in_file_order() {
        let sql = sql(COLLECTION);
        let tag = sql.find("'attribute', 'tag'").unwrap();
        let count = sql.find("'attribute', 'count'").unwrap();
        assert!(tag < count, "{sql}");
    }

    #[test]
    fn plain_string_attributes_store_their_encryption_flag() {
        let sql = sql(&COLLECTION.replace(
            r#"{"key":"count","type":"integer"}"#,
            r#"{"key":"count","type":"integer"},{"key":"secret","type":"string","size":200,"filters":["encrypt"]},{"key":"mail","type":"string","format":"email","size":254}"#,
        ));
        // The reference model prints `encrypt` on every plain string attribute; the `encrypt`
        // filter of an export becomes the flag, and neither numbers nor formats carry it.
        assert!(sql.contains(r#"{"key":"tag","type":"string","size":8,"encrypt":false}"#), "{sql}");
        assert!(sql.contains(r#"{"key":"secret","type":"string","size":200,"encrypt":true}"#), "{sql}");
        assert!(sql.contains(r#"{"key":"count","type":"integer"}"#), "{sql}");
        assert!(sql.contains(r#"{"key":"mail","type":"string","format":"email","size":254}"#), "{sql}");
    }
}
