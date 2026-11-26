use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::{Map, Value, json};
use utopia_emails::Email;

use super::{Input, flag, text};
use crate::{
    databases::{Family, valid_key},
    records::schema::normalize_default,
};

/// Reference `APP_DATABASE_ENCRYPT_SIZE_MIN`: the smallest string attribute that may be encrypted.
const ENCRYPT_MIN_SIZE: u64 = 150;
/// Reference `Database::LENGTH_KEY`, the longest enum element.
const KEY_MAX: usize = 36;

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
        let definition = index_inline(entry, &attributes, position, now, family)?;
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

/// Reference `Appwrite\Utopia\Database\Validator\Attributes::INTERNAL_FILTERS`:
/// filters the server registers for its own metadata, never for a user attribute.
const INTERNAL_FILTERS: [&str; 26] = [
    "casting",
    "enum",
    "range",
    "messageSearch",
    "providerSearch",
    "subQueryAccountKeys",
    "subQueryAttributes",
    "subQueryAuthenticators",
    "subQueryChallenges",
    "subQueryDevKeys",
    "subQueryDeviceSessions",
    "subQueryIndexes",
    "subQueryKeys",
    "subQueryMemberships",
    "subQueryOrganizationKeys",
    "subQueryPlatforms",
    "subQueryProjectVariables",
    "subQueryReportInsights",
    "subQueryRuleRecords",
    "subQuerySessions",
    "subQueryTargets",
    "subQueryTokens",
    "subQueryTopicTargets",
    "subQueryVariables",
    "subQueryWebhooks",
    "userSearch",
];

/// Reference reserved attribute keys, refused by the inline validator.
const RESERVED_KEYS: [&str; 5] = ["$id", "$createdAt", "$updatedAt", "$permissions", "$collection"];

pub(crate) fn attribute(entry: &Map<String, Value>, position: usize, now: &str) -> Result<Definition, Input> {
    if let Some(key) = entry.get("key").and_then(Value::as_str)
        && RESERVED_KEYS.contains(&key)
    {
        return Err(Input::invalid(format!("Attribute key '{key}' is reserved and cannot be used")));
    }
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
    for filter in filters {
        let filter = filter.as_str().ok_or_else(|| Input::invalid(format!("Invalid filters for attribute '{key}'")))?;
        if INTERNAL_FILTERS.contains(&filter) {
            return Err(Input::invalid(format!("Invalid filter for attribute '{key}': {filter}")));
        }
    }
    let encrypt = flag(entry, "encrypt", false)? || filters.iter().any(|value| value.as_str() == Some("encrypt"));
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

    // `signed` and `min`/`max` only describe the numeric types. The reference
    // rejects them on every other type instead of silently dropping them.
    let numeric = matches!(kind, "integer" | "bigint" | "double");
    if entry.get("signed").is_some_and(|value| !value.is_null()) && !numeric {
        return Err(Input::invalid(format!(
            "Attribute '{key}': 'signed' can only be used with integer, bigint or float types"
        )));
    }
    if (entry.get("min").is_some_and(|value| !value.is_null())
        || entry.get("max").is_some_and(|value| !value.is_null()))
        && !numeric
    {
        return Err(Input::invalid(format!(
            "Attribute '{key}': min/max can only be used with integer, bigint or float types"
        )));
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
            "enum" => 255,
            "ip" => 39,
            "url" => 2000,
            _ => 0,
        };
        let requested = entry
            .get("size")
            .filter(|value| !value.is_null())
            .map(|value| {
                value
                    .as_i64()
                    .filter(|value| *value <= 1_073_741_824)
                    .map(|value| value.max(0) as u64)
                    .ok_or_else(|| Input::invalid(format!("Invalid size for attribute '{key}'")))
            })
            .transpose()?;
        // The reference resolves a zero (or negative) size like an omitted one:
        // formatted strings fall back to the format width, and an unformatted
        // string then fails the positive-size check.
        let size = requested.filter(|size| *size > 0).unwrap_or(format_size);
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
        return Err(Input::bad_request(format!(
            "Size too small. Encrypted strings require a minimum size of {ENCRYPT_MIN_SIZE} characters."
        )));
    }
    if format == "enum" {
        let elements = list(entry, "elements")?;
        if elements.is_empty()
            || elements
                .iter()
                .any(|value| value.as_str().is_none_or(|value| value.is_empty() || value.chars().count() > KEY_MAX))
        {
            return Err(Input::invalid(format!(
                "Attribute '{key}' requires a non-empty list of enum elements of at most {KEY_MAX} characters"
            )));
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
    normalize_default_for(format, kind, &validation, &mut default, key)?;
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
    index_with(entry, known, position, now, family, false)
}

/// Inline indexes run from the collection/table create body. The reference
/// validates them with the adapter's index definition after the body's own
/// `IndexesValidator`, and reports every reference error as `index_invalid` /
/// `column_index_invalid` rather than the dedicated endpoint's dependency
/// codes.
fn index_inline(
    entry: &Map<String, Value>,
    known: &BTreeMap<String, KnownAttribute>,
    position: usize,
    now: &str,
    family: Family,
) -> Result<Definition, Input> {
    index_with(entry, known, position, now, family, true)
}

fn index_with(
    entry: &Map<String, Value>,
    known: &BTreeMap<String, KnownAttribute>,
    position: usize,
    now: &str,
    family: Family,
    inline: bool,
) -> Result<Definition, Input> {
    let key = key(entry, "index")?;
    let tables = family == Family::Tables;
    let field = text(entry, "type", 64)?.ok_or_else(|| Input::invalid(format!("Index '{key}' must have a type")))?;
    match field {
        "key" | "unique" => {}
        "fulltext" if family != Family::Vectors => {}
        "spatial" | "trigram" if matches!(family, Family::Legacy | Family::Tables) => {}
        "object" if family == Family::Vectors => {}
        "hnsw_euclidean" | "hnsw_dot" | "hnsw_cosine" if family == Family::Vectors => {}
        _ => return Err(Input::invalid(format!("Invalid type for index '{key}': {field}"))),
    }
    let names = if family == Family::Tables && entry.contains_key("columns") { "columns" } else { "attributes" };
    let attributes = list(entry, names)?;
    if attributes.is_empty() {
        return Err(Input::invalid("No attributes provided for index"));
    }
    let invalid_index =
        |message: String| Input::coded(400, if tables { "column_index_invalid" } else { "index_invalid" }, message);
    let mut fields = BTreeSet::new();
    for attribute in attributes {
        let attribute =
            attribute.as_str().ok_or_else(|| Input::invalid(format!("Invalid attribute in index '{key}'")))?;
        if !fields.insert(attribute) {
            return Err(invalid_index("Duplicate attributes provided".to_owned()));
        }
        if !matches!(attribute, "$id" | "$createdAt" | "$updatedAt") {
            match known.get(attribute) {
                Some(KnownAttribute { array: false, kind }) if kind == "relationship" => {
                    if inline {
                        return Err(invalid_index(format!(
                            "Cannot create an index for a relationship {}: {attribute}",
                            if tables { "table" } else { "collection" }
                        )));
                    }
                    return Err(Input::coded(
                        400,
                        if tables { "column_type_invalid" } else { "attribute_type_invalid" },
                        format!("The {} '{attribute}' type is invalid.", if tables { "column" } else { "attribute" }),
                    ));
                }
                Some(KnownAttribute { array: false, .. }) => {}
                Some(KnownAttribute { array: true, .. }) => {
                    return Err(invalid_index(
                        "Creating indexes on array attributes is not currently supported.".to_owned(),
                    ));
                }
                None if family == Family::Documents && valid_key(attribute) => {}
                None if inline => {
                    return Err(invalid_index(format!("Unknown attribute '{attribute}' in index '{key}'")));
                }
                None => {
                    let (code, entity) =
                        if tables { ("column_unknown", "column") } else { ("attribute_unknown", "attribute") };
                    return Err(Input::coded(
                        400,
                        code,
                        format!(
                            "The {entity} '{attribute}' required for the index could not be found. Please confirm all your {entity}s are in the available state."
                        ),
                    ));
                }
            }
        }
    }
    let lengths = list(entry, "lengths")?;
    let orders = list(entry, "orders")?;
    if lengths.len() > attributes.len() || orders.len() > attributes.len() {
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
            "object" => {
                if attributes.len() != 1 {
                    return Err(invalid_index("Object index must have exactly one attribute".to_owned()));
                }
                let attribute = attributes[0].as_str().unwrap_or_default();
                let kind = named(attribute).unwrap_or_default();
                if kind != "object" {
                    return Err(invalid_index(format!(
                        "Object index can only be created on object attributes. Attribute \"{attribute}\" is of type \"{kind}\""
                    )));
                }
                if orders.iter().any(|value| !value.is_null()) || non_null(lengths) {
                    return Err(invalid_index("Object indexes do not support orders or lengths".to_owned()));
                }
            }
            "hnsw_euclidean" | "hnsw_dot" | "hnsw_cosine" => {
                if attributes.len() != 1 {
                    return Err(invalid_index("Vector indexes must have exactly one attribute".to_owned()));
                }
                let attribute = attributes[0].as_str().unwrap_or_default();
                let kind = named(attribute).unwrap_or_default();
                if kind != "vector" {
                    return Err(invalid_index(format!(
                        "Vector indexes can only be created on vector attributes. Attribute \"{attribute}\" is of type \"{kind}\""
                    )));
                }
                if orders.iter().any(|value| !value.is_null()) || non_null(lengths) {
                    return Err(invalid_index("Vector indexes do not support orders or lengths".to_owned()));
                }
            }
            "fulltext" => {
                for attribute in attributes {
                    let Some(attribute) = attribute.as_str() else { continue };
                    if !named(attribute).is_some_and(string_attribute) {
                        return Err(invalid_index(format!(
                            "Attribute \"{attribute}\" cannot be part of a fulltext index, must be of type string"
                        )));
                    }
                }
            }
            "trigram" => {
                for attribute in attributes {
                    let Some(attribute) = attribute.as_str() else { continue };
                    if !named(attribute).is_some_and(string_attribute) {
                        return Err(invalid_index(
                            "Trigram index can only be created on string type attributes".to_owned(),
                        ));
                    }
                }
                if orders.iter().any(|value| !value.is_null()) || non_null(lengths) {
                    return Err(invalid_index("Trigram indexes do not support orders or lengths".to_owned()));
                }
            }
            "spatial" => {
                if attributes.len() != 1 {
                    return Err(invalid_index("Spatial index must have exactly one attribute".to_owned()));
                }
                let attribute = attributes[0].as_str().unwrap_or_default();
                let kind = named(attribute).unwrap_or_default();
                if !spatial_attribute(kind) {
                    return Err(invalid_index(format!(
                        "Spatial index can only be created on spatial attributes (point, linestring, polygon). Attribute \"{attribute}\" is of type \"{kind}\""
                    )));
                }
                if orders.iter().any(|value| !value.is_null()) {
                    return Err(invalid_index(
                        "Spatial indexes with explicit orders are not supported. Remove the orders to create this index."
                            .to_owned(),
                    ));
                }
                if non_null(lengths) {
                    return Err(invalid_index(format!("Cannot set a length on \"{kind}\" attributes")));
                }
            }
            _ => {
                for attribute in attributes {
                    let Some(attribute) = attribute.as_str() else { continue };
                    let kind = named(attribute).unwrap_or_default();
                    if spatial_attribute(kind) {
                        return Err(invalid_index(format!(
                            "Cannot create {field} index on spatial attribute \"{attribute}\". Spatial attributes require spatial indexes."
                        )));
                    }
                    if matches!(kind, "vector" | "object") {
                        return Err(invalid_index(format!(
                            "Cannot create {field} index on {kind} attribute \"{attribute}\"."
                        )));
                    }
                }
            }
        }
    }
    // The collection create body (`buildIndexDocument()`) stores `null` for every
    // empty length, and the project database (PostgreSQL, without the casting
    // feature) then runs `Database::casting()` on the integer array when it
    // reloads the collection: `(int) null` is 0. The A/B campaign shows the
    // reference answering a non-null length there. The dedicated index route
    // keeps its null until a reference run settles it (see
    // `scenarios/database-spatial.json`).
    let lengths = (0..attributes.len())
        .map(|position| {
            let length = lengths.get(position).and_then(Value::as_u64).filter(|length| *length != 0);
            match length {
                Some(length) => Value::from(length),
                None if inline => Value::from(0),
                None => Value::Null,
            }
        })
        .collect::<Vec<_>>();
    let description = text(entry, "description", 1024)?.unwrap_or("");
    let definition = map(json!({
        "key": key, "type": field, "description": description, "status": "available", "error": "",
        "attributes": attributes, "orders": orders, "lengths": lengths, "$createdAt": now, "$updatedAt": now
    }));
    Ok(Definition { kind: "index", key: key.to_owned(), position, definition, validation: None })
}

/// Validate and normalize an attribute default.
///
/// The shared record validator understands the plain types and the `enum` and
/// `ip` formats, but not the email and url formats that the schema endpoints
/// accept. Validate those two here, then let it check the type, size and range
/// with the format removed.
fn normalize_default_for(
    format: &str,
    kind: &str,
    validation: &Map<String, Value>,
    default: &mut Value,
    key: &str,
) -> Result<(), Input> {
    if default.is_null() {
        return Ok(());
    }
    if matches!(format, "email" | "url") {
        let Some(value) = default.as_str() else {
            return Err(Input::invalid(format!("Default value for {kind} attribute '{key}' must be a string")));
        };
        let valid = match format {
            "email" => Email::new(value).is_ok_and(|email| email.is_valid()),
            _ => valid_url(value),
        };
        if !valid {
            return Err(Input::invalid(format!("Default value for {format} attribute '{key}' is invalid")));
        }
        let mut neutral = validation.clone();
        neutral.remove("format");
        return normalize_default(&neutral, default).map_err(Input::invalid);
    }
    normalize_default(validation, default).map_err(Input::invalid)
}

/// PHP `FILTER_VALIDATE_URL` accepts a scheme followed by a non-empty rest and
/// no whitespace; this mirrors the defaults the schema endpoints can store.
fn valid_url(value: &str) -> bool {
    let Some((scheme, rest)) = value.split_once("://") else { return false };
    !scheme.is_empty()
        && !rest.is_empty()
        && !value.chars().any(char::is_whitespace)
        && scheme.chars().all(|character| character.is_ascii_alphanumeric() || matches!(character, '+' | '-' | '.'))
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
    text(entry, "key", 36)?.filter(|key| valid_key(key)).ok_or_else(|| Input::invalid(format!("Invalid {entity} key")))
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
