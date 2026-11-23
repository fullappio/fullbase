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
            for (position, entry) in entries.iter().enumerate() {
                let key = literal(&entry.key);
                let definition = literal(&entry.definition);
                let detail = entry.detail.as_deref().map_or_else(|| "NULL".to_owned(), literal);
                let validation = entry.validation.as_deref().map_or_else(|| "NULL".to_owned(), literal);
                writeln!(
                    output,
                    "INSERT INTO platform_collection_schema (project_id, database_id, collection_id, kind, key, position, definition, detail, validation) VALUES ({project}, {database}, {id}, '{kind}', {key}, {position}, {definition}, {detail}, {validation}) ON CONFLICT(project_id, database_id, collection_id, kind, key) DO UPDATE SET position = excluded.position, definition = excluded.definition, detail = excluded.detail, validation = excluded.validation, mutation_token = NULL;"
                )?;
            }
            let keys = entries.iter().map(|entry| &entry.key).collect::<Vec<_>>();
            let keys = literal(&serde_json::to_string(&keys)?);
            writeln!(
                output,
                "DELETE FROM platform_collection_schema WHERE project_id = {project} AND database_id = {database} AND collection_id = {id} AND kind = '{kind}' AND key NOT IN (SELECT value FROM json_each({keys}));"
            )?;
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

fn schema_key(item: &Map<String, Value>) -> Result<&str> {
    item.get("key").and_then(Value::as_str).filter(|value| valid_id(value)).ok_or_else(|| "invalid schema key".into())
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && !id.contains('\0')
}
