use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::{Map, Value, json};

use super::{Input, flag, text};
use crate::{
    databases::{Family, valid_id},
    records::schema::normalize_default,
};

/// Reference `APP_DATABASE_ENCRYPT_SIZE_MIN`: the smallest string attribute that may be encrypted.
const ENCRYPT_MIN_SIZE: u64 = 150;

#[derive(Serialize)]
pub(crate) struct Definition {
    kind: &'static str,
    pub(crate) key: String,
    position: usize,
    pub(crate) definition: Map<String, Value>,
    pub(crate) validation: Option<Map<String, Value>>,
}

/// The parts of an existing attribute an index definition is checked against.
pub(crate) struct KnownAttribute {
    pub(crate) array: bool,
    pub(crate) kind: String,
}

pub(super) fn parse(
    body: &Map<String, Value>,
    family: Family,
    data: &Map<String, Value>,
    now: &str,
) -> Result<Vec<Definition>, Input> {
    if family == Family::Vectors {
        let dimension =
            data.get("dimension").and_then(Value::as_u64).ok_or_else(|| Input::invalid("Invalid `dimension` param"))?;
        return Ok(vector_defaults(dimension, now));
    }
    let field = if family == Family::Tables { "columns" } else { "attributes" };
    let columns = list(body, field)?;
    if family == Family::Documents && !columns.is_empty() {
        return Err(Input::invalid("Attributes are not supported by the current database"));
    }
    let indexes = list(body, "indexes")?;
    let mut attributes = BTreeMap::new();
    let mut entries = Vec::with_capacity(columns.len() + indexes.len());
    for (position, entry) in columns.iter().enumerate() {
        let entry = entry
            .as_object()
            .ok_or_else(|| Input::invalid(format!("Attribute at position {position} must be an object")))?;
        let definition = attribute(entry, position, now)?;
        let array = definition.definition.get("array").and_then(Value::as_bool) == Some(true);
        let kind = definition.definition.get("type").and_then(Value::as_str).unwrap_or("").to_owned();
        if attributes.insert(definition.key.clone(), KnownAttribute { array, kind }).is_some() {
            return Err(Input::invalid(format!("Duplicate attribute key: {}", definition.key)));
        }
        entries.push(definition);
    }
    let mut keys = BTreeSet::new();
    for (position, entry) in indexes.iter().enumerate() {
        let entry = entry
            .as_object()
            .ok_or_else(|| Input::invalid(format!("Index at position {position} must be an object")))?;
        let definition = index(entry, &attributes, position, now, family)?;
        if !keys.insert(definition.key.clone()) {
            return Err(Input::invalid(format!("Duplicate index key: {}", definition.key)));
        }
        entries.push(definition);
    }
    Ok(entries)
}

fn vector_defaults(dimension: u64, now: &str) -> Vec<Definition> {
    let mut output = Vec::with_capacity(3);
    for (position, (key, kind, required)) in
        [("embeddings", "vector", true), ("metadata", "object", false)].into_iter().enumerate()
    {
        let mut definition = map(json!({
            "key": key, "type": kind, "description": "", "status": "available", "error": "",
            "required": required, "array": false, "$createdAt": now, "$updatedAt": now
        }));
        if kind == "vector" {
            definition.insert("size".into(), Value::from(dimension));
        }
        let mut validation = definition.clone();
        validation.insert("default".into(), if required { Value::Null } else { json!({}) });
        output.push(Definition {
            kind: "attribute",
            key: key.into(),
            position,
            definition,
            validation: Some(validation),
        });
    }
    output.push(Definition {
        kind: "index",
        key: "_key_metadata".into(),
        position: 0,
        definition: map(json!({
            "key": "_key_metadata", "type": "object", "description": "", "status": "available", "error": "",
            "attributes": ["metadata"], "orders": [], "lengths": [], "$createdAt": now, "$updatedAt": now
        })),
        validation: None,
    });
    output
}

pub(crate) fn relationship(
    key: &str,
    related: &str,
    relation_type: &str,
    two_way: bool,
    two_way_key: &str,
    on_delete: &str,
    side: &str,
    description: &str,
    now: &str,
) -> Definition {
    let definition = map(json!({
        "key": key, "type": "relationship", "description": description,
        "status": "available", "error": "", "required": false, "array": false, "default": null,
        "relatedCollection": related, "relationType": relation_type,
        "twoWay": two_way, "twoWayKey": two_way_key, "onDelete": on_delete, "side": side,
        "$createdAt": now, "$updatedAt": now
    }));
    Definition { kind: "attribute", key: key.into(), position: 0, definition, validation: None }
}

pub(crate) fn attribute(entry: &Map<String, Value>, position: usize, now: &str) -> Result<Definition, Input> {
    let key = key(entry, "attribute")?;
    let source =
        text(entry, "type", 64)?.ok_or_else(|| Input::invalid(format!("Attribute '{key}' must have a type")))?;
    let mut format = text(entry, "format", 64)?.unwrap_or("");
    let kind = match source {
        "string" | "varchar" | "text" | "mediumtext" | "longtext" | "integer" | "double" | "boolean" | "datetime" => {
            source
        }
        "bigint" | "biginteger" => "bigint",
        "email" | "enum" | "ip" | "url" => {
            format = source;
            "string"
        }
        "relationship" => {
            return Err(Input::invalid(
                "Relationship attributes cannot be created inline. Use the create relationship endpoint instead.",
            ));
        }
        "point" | "linestring" | "polygon" => source,
        _ => return Err(Input::invalid(format!("Invalid type for attribute '{key}': {source}"))),
    };
    let filters = list(entry, "filters")?;
    if filters.iter().any(|value| value.as_str() != Some("encrypt")) {
        return Err(Input::invalid(format!("Invalid filters for attribute '{key}'")));
    }
    let encrypt = flag(entry, "encrypt", false)? || !filters.is_empty();
    // Self-hosted parity: the reference plan gate only restricts non-development
    // instances; this runtime has no plan and mirrors its development default.
    if encrypt && !(matches!(kind, "string" | "varchar" | "text" | "mediumtext" | "longtext") && format.is_empty()) {
        return Err(Input::invalid(format!("Encryption is only supported for string attributes ('{key}').")));
    }
    if !format.is_empty()
        && !(kind == "string" && matches!(format, "email" | "enum" | "ip" | "url")
            || kind == "datetime" && format == "datetime")
    {
        return Err(Input::invalid(format!("Invalid format for attribute '{key}': {format}")));
    }

    let required = flag(entry, "required", false)?;
    let array = flag(entry, "array", false)?;
    let signed = flag(entry, "signed", true)?;
    if spatial_attribute(kind) && array {
        return Err(Input::invalid(format!("Attribute '{key}': spatial attributes cannot be arrays")));
    }
    let mut default = entry.get("default").cloned().unwrap_or(Value::Null);
    if !default.is_null() && (required || array) {
        let option = if required { "required" } else { "array" };
        return Err(Input::invalid(format!("Attribute '{key}' cannot have a default value when {option} is true")));
    }
    let description = text(entry, "description", 1024)?.unwrap_or("");
    let mut definition = map(json!({
        "key": key, "type": kind, "description": description, "status": "available", "error": "",
        "required": required, "array": array, "$createdAt": now, "$updatedAt": now
    }));
    let size = if matches!(kind, "string" | "varchar") {
        let format_size = match format {
            "email" => 254,
            "enum" => 36,
            "ip" => 39,
            "url" => 2000,
            _ => 0,
        };
        let requested = entry
            .get("size")
            .filter(|value| !value.is_null())
            .map(|value| {
                value
                    .as_u64()
                    .filter(|value| *value > 0 && *value <= 1_073_741_824)
                    .ok_or_else(|| Input::invalid(format!("Invalid size for attribute '{key}'")))
            })
            .transpose()?;
        let size = requested.unwrap_or(format_size);
        if size == 0 {
            return Err(Input::invalid(format!("Attribute '{key}' requires a positive size")));
        }
        if format.is_empty() {
            definition.insert("size".to_owned(), Value::from(size));
        }
        size
    } else {
        match kind {
            "text" => 65_535,
            "mediumtext" => 16_777_215,
            "longtext" => 2_147_483_647,
            "bigint" => 8,
            _ => 0,
        }
    };
    if !format.is_empty() || kind == "datetime" {
        definition.insert("format".to_owned(), Value::from(if kind == "datetime" { "datetime" } else { format }));
    }
    if encrypt && size < ENCRYPT_MIN_SIZE {
        return Err(Input::invalid(format!(
            "Size too small. Encrypted strings require a minimum size of {ENCRYPT_MIN_SIZE} characters."
        )));
    }
    if format == "enum" {
        let elements = list(entry, "elements")?;
        if elements.is_empty() || elements.iter().any(|value| value.as_str().is_none_or(str::is_empty)) {
            return Err(Input::invalid(format!("Attribute '{key}' requires a non-empty list of enum elements")));
        }
        definition.insert("elements".to_owned(), Value::from(elements.to_vec()));
    }
    if matches!(kind, "string" | "varchar" | "text" | "mediumtext" | "longtext") && format.is_empty() {
        if encrypt {
            definition.insert("encrypt".to_owned(), Value::from(true));
            definition.insert("filters".to_owned(), json!(["encrypt"]));
        } else {
            definition.insert("encrypt".to_owned(), Value::from(false));
        }
    }
    let mut validation = definition.clone();
    validation.insert("size".to_owned(), Value::from(size));
    validation.insert("signed".to_owned(), Value::from(signed));
    if matches!(kind, "integer" | "bigint" | "double") {
        if kind == "double" {
            let min = entry.get("min").filter(|value| !value.is_null()).map(Value::as_f64).unwrap_or(Some(-f64::MAX));
            let max = entry.get("max").filter(|value| !value.is_null()).map(Value::as_f64).unwrap_or(Some(f64::MAX));
            let (Some(min), Some(max)) = (min, max) else {
                return Err(range_error(key));
            };
            if min > max {
                return Err(range_error(key));
            }
            definition.insert("min".to_owned(), Value::from(min));
            definition.insert("max".to_owned(), Value::from(max));
        } else {
            let min = entry.get("min").filter(|value| !value.is_null()).map(Value::as_i64).unwrap_or(Some(i64::MIN));
            let max = entry.get("max").filter(|value| !value.is_null()).map(Value::as_i64).unwrap_or(Some(i64::MAX));
            let (Some(min), Some(max)) = (min, max) else {
                return Err(range_error(key));
            };
            if min > max {
                return Err(range_error(key));
            }
            definition.insert("min".to_owned(), Value::from(min));
            definition.insert("max".to_owned(), Value::from(max));
            if kind == "integer" {
                let width = if i32::try_from(min).is_ok() && i32::try_from(max).is_ok() { 4 } else { 8 };
                validation.insert("size".to_owned(), Value::from(width));
            }
        }
        validation.insert("min".to_owned(), definition["min"].clone());
        validation.insert("max".to_owned(), definition["max"].clone());
    }
    normalize_default(&validation, &mut default).map_err(Input::invalid)?;
    definition.insert("default".to_owned(), default.clone());
    validation.insert("default".to_owned(), default);
    Ok(Definition { kind: "attribute", key: key.to_owned(), position, definition, validation: Some(validation) })
}

pub(crate) fn index(
    entry: &Map<String, Value>,
    known: &BTreeMap<String, KnownAttribute>,
    position: usize,
    now: &str,
    family: Family,
) -> Result<Definition, Input> {
    let key = key(entry, "index")?;
    let field = text(entry, "type", 64)?.ok_or_else(|| Input::invalid(format!("Index '{key}' must have a type")))?;
    match field {
        "key" | "unique" => {}
        "spatial" if family == Family::Documents => {
            return Err(Input::invalid("Spatial indexes are not supported"));
        }
        "trigram" if family == Family::Documents => {
            return Err(Input::invalid("Trigram indexes are not supported"));
        }
        "fulltext" | "spatial" | "trigram" => {}
        _ => return Err(Input::invalid(format!("Invalid type for index '{key}': {field}"))),
    }
    let names = if family == Family::Tables && entry.contains_key("columns") { "columns" } else { "attributes" };
    let attributes = list(entry, names)?;
    if attributes.is_empty() {
        return Err(Input::invalid(format!("Index '{key}' must have at least one attribute")));
    }
    let mut fields = BTreeSet::new();
    for attribute in attributes {
        let attribute =
            attribute.as_str().ok_or_else(|| Input::invalid(format!("Invalid attribute in index '{key}'")))?;
        if !fields.insert(attribute) {
            return Err(Input::invalid(format!("Duplicate attribute '{attribute}' in index '{key}'")));
        }
        if !matches!(attribute, "$id" | "$createdAt" | "$updatedAt") {
            match known.get(attribute) {
                Some(KnownAttribute { array: false, .. }) => {}
                Some(KnownAttribute { array: true, .. }) => {
                    return Err(Input::invalid("Creating indexes on array attributes is not currently supported."));
                }
                None if family == Family::Documents && valid_id(attribute) => {}
                None => return Err(Input::invalid(format!("Unknown attribute '{attribute}' in index '{key}'"))),
            }
        }
    }
    let lengths = list(entry, "lengths")?;
    let orders = list(entry, "orders")?;
    if entry.get("lengths").is_some_and(|value| !value.is_null()) && lengths.len() != attributes.len()
        || entry.get("orders").is_some_and(|value| !value.is_null()) && orders.len() != attributes.len()
    {
        return Err(Input::invalid(format!("Orders and lengths for index '{key}' must match its attribute count")));
    }
    if orders.iter().any(|value| !value.is_null() && !matches!(value.as_str(), Some("" | "ASC" | "DESC")))
        || lengths.iter().any(|value| !value.is_null() && value.as_u64().is_none())
    {
        return Err(Input::invalid(format!("Invalid order or length in index '{key}'")));
    }
    // The reference validates the index against the adapter profile; this runtime
    // mirrors the PostgreSQL profile the reference instance uses.
    let named = |attribute: &str| -> Option<&str> {
        match attribute {
            "$id" => Some("string"),
            "$createdAt" | "$updatedAt" => Some("datetime"),
            _ => known.get(attribute).map(|known| known.kind.as_str()),
        }
    };
    let defined = family != Family::Documents;
    let non_null = |values: &[Value]| values.iter().any(|value| !value.is_null() && value.as_u64() != Some(0));
    if defined {
        match field {
            "fulltext" => {
                for attribute in attributes {
                    let Some(attribute) = attribute.as_str() else { continue };
                    if !named(attribute).is_some_and(string_attribute) {
                        return Err(Input::invalid(format!(
                            "Attribute \"{attribute}\" cannot be part of a fulltext index, must be of type string"
                        )));
                    }
                }
            }
            "trigram" => {
                for attribute in attributes {
                    let Some(attribute) = attribute.as_str() else { continue };
                    if !named(attribute).is_some_and(string_attribute) {
                        return Err(Input::invalid("Trigram index can only be created on string type attributes"));
                    }
                }
                if orders.iter().any(|value| !value.is_null()) || non_null(lengths) {
                    return Err(Input::invalid("Trigram indexes do not support orders or lengths"));
                }
            }
            "spatial" => {
                if attributes.len() != 1 {
                    return Err(Input::invalid("Spatial index must have exactly one attribute"));
                }
                let attribute = attributes[0].as_str().unwrap_or_default();
                let kind = named(attribute).unwrap_or_default();
                if !spatial_attribute(kind) {
                    return Err(Input::invalid(format!(
                        "Spatial index can only be created on spatial attributes (point, linestring, polygon). Attribute \"{attribute}\" is of type \"{kind}\""
                    )));
                }
                if orders.iter().any(|value| !value.is_null()) {
                    return Err(Input::invalid(
                        "Spatial indexes with explicit orders are not supported. Remove the orders to create this index.",
                    ));
                }
                if non_null(lengths) {
                    return Err(Input::invalid(format!("Cannot set a length on \"{kind}\" attributes")));
                }
            }
            _ => {
                for attribute in attributes {
                    let Some(attribute) = attribute.as_str() else { continue };
                    let kind = named(attribute).unwrap_or_default();
                    if spatial_attribute(kind) {
                        return Err(Input::invalid(format!(
                            "Cannot create {field} index on spatial attribute \"{attribute}\". Spatial attributes require spatial indexes."
                        )));
                    }
                }
            }
        }
    }
    let lengths = (0..attributes.len())
        .map(|position| {
            lengths.get(position).and_then(Value::as_u64).filter(|length| *length != 0).map_or(Value::Null, Value::from)
        })
        .collect::<Vec<_>>();
    let description = text(entry, "description", 1024)?.unwrap_or("");
    let definition = map(json!({
        "key": key, "type": field, "description": description, "status": "available", "error": "",
        "attributes": attributes, "orders": orders, "lengths": lengths, "$createdAt": now, "$updatedAt": now
    }));
    Ok(Definition { kind: "index", key: key.to_owned(), position, definition, validation: None })
}

fn map(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(value) => value,
        _ => unreachable!("schema definitions are JSON objects"),
    }
}

fn string_attribute(kind: &str) -> bool {
    matches!(kind, "string" | "varchar" | "text" | "mediumtext" | "longtext")
}

fn spatial_attribute(kind: &str) -> bool {
    matches!(kind, "point" | "linestring" | "polygon")
}

fn key<'a>(entry: &'a Map<String, Value>, entity: &str) -> Result<&'a str, Input> {
    text(entry, "key", 36)?.filter(|key| valid_id(key)).ok_or_else(|| Input::invalid(format!("Invalid {entity} key")))
}

fn list<'a>(body: &'a Map<String, Value>, field: &str) -> Result<&'a [Value], Input> {
    match body.get(field) {
        None | Some(Value::Null) => Ok(&[]),
        Some(value) => value.as_array().filter(|items| items.len() <= 100).map(Vec::as_slice).ok_or_else(|| {
            Input::invalid(format!("Invalid `{field}` param: Expected an array of at most 100 entries"))
        }),
    }
}

fn range_error(key: &str) -> Input {
    Input::invalid(format!("Invalid range for attribute '{key}'"))
}
