use std::net::IpAddr;

use chrono::{DateTime, NaiveDate, NaiveDateTime, SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{Map, Value};
use worker::{Env, Response, Result};

use super::{numbers, store_relation_ids};
use crate::{
    access::Denial,
    databases::{Family, valid_id},
    http,
};

mod operators;
pub(super) use operators::{
    apply_bulk_operators, apply_operators, has_mutation, parse_nested_fields, prepare_bulk_operators,
};

#[derive(Deserialize)]
pub(super) struct Attribute {
    pub key: String,
    #[serde(rename = "type")]
    pub(super) kind: String,
    #[serde(default)]
    array: bool,
    #[serde(default)]
    required: bool,
    #[serde(default)]
    default: Value,
    #[serde(default)]
    encrypt: bool,
    #[serde(default)]
    filters: Vec<String>,
    status: Option<String>,
    size: Option<usize>,
    signed: Option<bool>,
    format: Option<String>,
    #[serde(default)]
    elements: Vec<String>,
    min: Option<Value>,
    max: Option<Value>,
    #[serde(default, rename = "relatedCollection")]
    pub(super) related_collection: Option<String>,
    #[serde(default, rename = "relationType")]
    pub(super) relation_type: Option<String>,
    #[serde(default, rename = "twoWay")]
    pub(super) two_way: bool,
    #[serde(default, rename = "twoWayKey")]
    pub(super) two_way_key: Option<String>,
    #[serde(default)]
    pub(super) side: Option<String>,
    #[serde(default, rename = "onDelete")]
    #[allow(dead_code)]
    pub(super) on_delete: Option<String>,
}

pub(super) enum Problem {
    Invalid(String),
    Relationship(String),
    OperatorSyntax(String),
    OperatorResultTooLarge,
    Unauthorized,
    Unsupported(&'static str),
}

impl Problem {
    pub fn response(self, item: &str) -> Result<Response> {
        match self {
            Self::Invalid(message) => http::error(
                400,
                &format!("{item}_invalid_structure"),
                &format!("Invalid document structure: {message}"),
            ),
            Self::Relationship(message) => http::error(400, "relationship_value_invalid", &message),
            Self::OperatorSyntax(message) => http::error(400, "general_bad_request", &message),
            Self::OperatorResultTooLarge => {
                http::error(413, "general_payload_too_large", "Record exceeds D1's row size limit.")
            }
            Self::Unauthorized => Denial::Unauthorized.response(),
            Self::Unsupported(message) => http::error(501, "general_query_unsupported", message),
        }
    }
}

pub(super) fn validate(
    family: Family,
    attributes: &[Attribute],
    data: &mut Map<String, Value>,
    previous: Option<&Map<String, Value>>,
    allow_timestamps: bool,
) -> std::result::Result<(), Problem> {
    validate_with(family, attributes, data, previous, allow_timestamps, false)
}

/// Validates a write whose caller replaces each encrypted value with its envelope before the
/// value is persisted: immediate writes and the deferred/bulk planners. Nested relationship
/// documents and the update paths that cannot seal (bulk update, query mutations, operators) keep
/// the historical refusal through [`validate`] and [`validate_fields`].
pub(super) fn validate_immediate(
    family: Family,
    attributes: &[Attribute],
    data: &mut Map<String, Value>,
    previous: Option<&Map<String, Value>>,
    allow_timestamps: bool,
) -> std::result::Result<(), Problem> {
    validate_with(family, attributes, data, previous, allow_timestamps, true)
}

fn validate_with(
    family: Family,
    attributes: &[Attribute],
    data: &mut Map<String, Value>,
    previous: Option<&Map<String, Value>>,
    allow_timestamps: bool,
    encrypted: bool,
) -> std::result::Result<(), Problem> {
    validate_fields_with(family, attributes, data, previous, allow_timestamps, encrypted)?;
    if previous.is_none() {
        for attribute in attributes {
            if !data.contains_key(&attribute.key) {
                let mut value = attribute.default.clone();
                attribute.validate(&mut value, false, encrypted)?;
                data.insert(attribute.key.clone(), value);
            }
        }
    }
    Ok(())
}

pub(super) fn validate_fields(
    family: Family,
    attributes: &[Attribute],
    data: &mut Map<String, Value>,
    previous: Option<&Map<String, Value>>,
    allow_timestamps: bool,
) -> std::result::Result<(), Problem> {
    validate_fields_with(family, attributes, data, previous, allow_timestamps, false)
}

/// [`validate_fields`] for a caller that seals encrypted values after the check.
pub(super) fn validate_fields_immediate(
    family: Family,
    attributes: &[Attribute],
    data: &mut Map<String, Value>,
    previous: Option<&Map<String, Value>>,
    allow_timestamps: bool,
) -> std::result::Result<(), Problem> {
    validate_fields_with(family, attributes, data, previous, allow_timestamps, true)
}

fn validate_fields_with(
    family: Family,
    attributes: &[Attribute],
    data: &mut Map<String, Value>,
    previous: Option<&Map<String, Value>>,
    allow_timestamps: bool,
    encrypted: bool,
) -> std::result::Result<(), Problem> {
    strip_generated_fields(data);
    for field in ["$createdAt", "$updatedAt"] {
        if let Some(value) = data.remove(field)
            && allow_timestamps
            && !value.is_null()
            && value.as_str() != Some("")
        {
            let value = value.as_str().and_then(timestamp).ok_or_else(|| {
                Problem::Invalid(format!("Attribute \"{field}\" has invalid type. Value must be valid date."))
            })?;
            data.insert(field.to_owned(), Value::String(value));
        }
    }

    for (key, value) in data.iter_mut().filter(|(key, _)| !matches!(key.as_str(), "$createdAt" | "$updatedAt")) {
        let Some(attribute) = attributes.iter().find(|attribute| attribute.key == *key) else {
            if family == Family::Documents {
                continue;
            }
            return Err(Problem::Invalid(format!("Unknown attribute: \"{key}\"")));
        };
        let stored_as_null = previous.is_some_and(|document| document.get(key).is_none_or(Value::is_null));
        if attribute.kind == "relationship" {
            attribute.validate_relationship(value, stored_as_null)?;
            continue;
        }
        attribute.validate(value, stored_as_null, encrypted)?;
    }

    Ok(())
}

pub(super) fn strip_generated_fields(data: &mut Map<String, Value>) {
    for field in
        ["$id", "$sequence", "$databaseId", "$collectionId", "$tableId", "$permissions", "$tenant", "$collection"]
    {
        data.remove(field);
    }
}

pub(super) fn virtual_relationship_write(attributes: &[Attribute], data: &Map<String, Value>) -> bool {
    attributes.iter().any(|attribute| {
        attribute.kind == "relationship" && !attribute.stores_relationship_key() && data.contains_key(&attribute.key)
    })
}

pub(super) fn strip_relationship_fields(attributes: &[Attribute], data: &mut Map<String, Value>) {
    for attribute in attributes.iter().filter(|attribute| attribute.kind == "relationship") {
        if !attribute.stores_relationship_key() {
            data.remove(&attribute.key);
        }
    }
}

pub(super) fn normalize_relationships(attributes: &[Attribute], data: &mut Map<String, Value>) {
    for attribute in attributes.iter().filter(|attribute| attribute.kind == "relationship") {
        if let Some(value) = data.get_mut(&attribute.key) {
            store_relation_ids(value);
        }
    }
}

pub(super) fn complete_upsert(
    attributes: &[Attribute],
    next: &mut Map<String, Value>,
    current: &Map<String, Value>,
) -> std::result::Result<(), Problem> {
    for attribute in attributes {
        if next.contains_key(&attribute.key) {
            continue;
        }
        if attribute.required {
            // Utopia's upsert keeps only optional attributes from the stored document. A required
            // one must be supplied again, unless the stored value is null (the attribute became
            // required after the document was written), which Structure lets the document keep.
            if current.get(&attribute.key).is_some_and(|value| !value.is_null()) {
                return Err(Problem::Invalid(format!("Missing required attribute \"{}\"", attribute.key)));
            }
            next.insert(attribute.key.clone(), Value::Null);
            continue;
        }
        let value = current.get(&attribute.key).unwrap_or(&attribute.default);
        next.insert(attribute.key.clone(), value.clone());
    }
    Ok(())
}

pub(super) fn upsert_fields(attributes: &[Attribute]) -> (Vec<String>, Map<String, Value>) {
    let mut required = Vec::new();
    let mut defaults = Map::new();
    for attribute in attributes {
        if attribute.required {
            required.push(attribute.key.clone());
        } else {
            defaults.insert(attribute.key.clone(), attribute.default.clone());
        }
    }
    (required, defaults)
}

/// True when `data` supplies a non-null value for an attribute encrypted by the reference filter.
pub(super) fn encrypted_write(attributes: &[Attribute], data: &Map<String, Value>) -> bool {
    attributes
        .iter()
        .filter(|attribute| attribute.encrypts())
        .any(|attribute| data.get(&attribute.key).is_some_and(|value| !value.is_null()))
}

/// Replaces every encrypted value of a **plaintext** write with the reference envelope and
/// returns the submitted plaintext keyed by attribute. Used for the fields the caller supplied and
/// for defaults a create filled in; a merged document that still carries a retained envelope goes
/// through [`seal_document`] instead.
///
/// A value validation already rejected (a number on a string attribute) is left untouched: the
/// write fails before any record row is written, and sealing it is impossible.
pub(super) fn seal_plain(
    env: &Env,
    attributes: &[Attribute],
    data: &mut Map<String, Value>,
) -> Result<Map<String, Value>> {
    let mut plaintext = Map::new();
    for attribute in attributes.iter().filter(|attribute| attribute.encrypts()) {
        let Some(value) = data.get(&attribute.key).cloned() else { continue };
        if value.is_null() || !sealable(&value) {
            continue;
        }
        plaintext.insert(attribute.key.clone(), value.clone());
        data.insert(attribute.key.clone(), super::encrypt_value(env, &value)?);
    }
    Ok(plaintext)
}

/// Seals a document that may still carry envelopes retained from `current`. A value equal to the
/// stored one is kept as-is (and decrypted for the returned plaintext map); a supplied value,
/// including the same plaintext again, gets a fresh nonce. Mirrors the immediate write.
pub(super) fn seal_document(
    env: &Env,
    attributes: &[Attribute],
    current: Option<&Map<String, Value>>,
    document: &mut Map<String, Value>,
) -> Result<Map<String, Value>> {
    let mut plaintext = Map::new();
    for attribute in attributes.iter().filter(|attribute| attribute.encrypts()) {
        let Some(value) = document.get(&attribute.key).cloned() else { continue };
        if value.is_null() {
            continue;
        }
        let retained = current.is_some_and(|current| current.get(&attribute.key) == Some(&value));
        let plaintext_value = if retained { super::decrypt_value(env, &value)? } else { value.clone() };
        if !retained {
            if !sealable(&value) {
                continue;
            }
            document.insert(attribute.key.clone(), super::encrypt_value(env, &value)?);
        }
        plaintext.insert(attribute.key.clone(), plaintext_value);
    }
    Ok(plaintext)
}

/// Replaces encrypted envelopes of a read/response map with their plaintext. A missing or invalid
/// envelope becomes `null`, exactly like [`super::decrypt_value`].
/// `Database::decode()` reads a `null` array attribute as `[]`
/// (`$value = is_null($value) ? [] : $value` before the array branch). The stored
/// value stays `null`, so `isNull()` still matches it; only the answer changes.
pub(super) fn decode_arrays(attributes: &[Attribute], data: &mut Map<String, Value>) {
    for attribute in attributes.iter().filter(|attribute| attribute.array && attribute.kind != "relationship") {
        if let Some(value) = data.get_mut(&attribute.key)
            && value.is_null()
        {
            *value = Value::Array(Vec::new());
        }
    }
}

/// A pending view whose staged increments left an integer attribute at a whole float
/// (`5 + 1.5 - 0.5`) answers it as the integer the reference casts it to.
pub(super) fn integral_integers(attributes: &[Attribute], data: &mut Map<String, Value>) {
    let integers = attributes
        .iter()
        .filter(|attribute| !attribute.array && matches!(attribute.kind.as_str(), "int" | "integer" | "bigint"));
    for attribute in integers {
        if let Some(value) = data.get_mut(&attribute.key)
            && let Some(number) = value.as_f64().filter(|_| value.is_f64())
            && number.fract() == 0.0
            && number.abs() < 9_007_199_254_740_992.0
        {
            *value = Value::from(number as i64);
        }
    }
}

pub(super) fn reveal(env: &Env, attributes: &[Attribute], data: &mut Map<String, Value>) -> Result<()> {
    for attribute in attributes.iter().filter(|attribute| attribute.encrypts()) {
        if let Some(value) = data.get_mut(&attribute.key) {
            *value = super::decrypt_value(env, value)?;
        }
    }
    Ok(())
}

/// PHP's string form of a JSON number: an integer as written, a float without a trailing `.0`.
fn php_number(number: &serde_json::Number) -> String {
    match number.as_f64() {
        Some(float) if number.is_f64() && float.is_finite() && float.fract() == 0.0 && float.abs() < 1e15 => {
            format!("{}", float as i64)
        }
        _ => number.to_string(),
    }
}

fn sealable(value: &Value) -> bool {
    match value {
        Value::String(_) => true,
        Value::Array(items) => items.iter().all(|item| item.is_string() || item.is_null()),
        _ => false,
    }
}

impl Attribute {
    pub(super) fn number_domain(&self) -> Option<numbers::Domain> {
        if self.array || self.encrypts() {
            return None;
        }
        let signed = self.signed != Some(false);
        match self.kind.as_str() {
            "int" | "integer" | "bigint" => {
                let min = self.min.as_ref().and_then(integer_bound);
                let max = self.max.as_ref().and_then(integer_bound);
                let wide = self.kind == "bigint" || self.wide_integer();
                let lower = if !signed {
                    0
                } else if wide {
                    i64::MIN
                } else {
                    i64::from(i32::MIN)
                };
                let upper = if wide { i64::MAX } else { i64::from(i32::MAX) };
                Some(numbers::Domain::Integer {
                    min: min.map_or(lower, |min| min.max(lower)),
                    max: max.map_or(upper, |max| max.min(upper)),
                })
            }
            "float" | "double" => {
                let lower = if signed { -f64::MAX } else { 0.0 };
                let min = self.min.as_ref().and_then(Value::as_f64).map_or(lower, |min| min.max(lower));
                let max = self.max.as_ref().and_then(Value::as_f64).unwrap_or(f64::MAX);
                Some(numbers::Domain::Float { min, max })
            }
            _ => None,
        }
    }

    fn wide_integer(&self) -> bool {
        self.size.map_or_else(
            || {
                let fits = |value: Option<&Value>| {
                    value.and_then(integer_bound).is_some_and(|value| i32::try_from(value).is_ok())
                };
                !(fits(self.min.as_ref()) && fits(self.max.as_ref()))
            },
            |size| size >= 8,
        )
    }

    pub(super) fn encrypts(&self) -> bool {
        self.encrypt || self.filters.iter().any(|filter| filter == "encrypt")
    }

    fn validate(&self, value: &mut Value, stored_as_null: bool, encrypted: bool) -> std::result::Result<(), Problem> {
        if value.is_null() && self.required && !stored_as_null {
            return Err(Problem::Invalid(format!("Missing required attribute \"{}\"", self.key)));
        }
        if value.is_null() {
            return Ok(());
        }
        if self.status.as_deref().is_some_and(|status| status != "available") {
            return Err(Problem::Unsupported("Writes during attribute provisioning have not been ported."));
        }
        if self.encrypts() && !encrypted {
            return Err(Problem::Unsupported("Encrypted attributes are not supported on this write path."));
        }
        if self.encrypts() && !self.array {
            // The `encrypt` filter runs before `Structure` validates the row and hands the value
            // to `openssl_encrypt()`, which takes a string: PHP turns a number or a boolean into
            // its string form, so `123` is stored and read back as `"123"`.
            match value {
                Value::Number(number) => *value = Value::String(php_number(number)),
                Value::Bool(flag) => *value = Value::String(if *flag { "1" } else { "" }.to_owned()),
                _ => {}
            }
        }
        if self.array {
            let values = value
                .as_array_mut()
                .ok_or_else(|| Problem::Invalid(format!("Attribute \"{}\" must be an array", self.key)))?;
            for (index, value) in values.iter_mut().enumerate() {
                if self.required || !value.is_null() {
                    self.scalar(value, &format!("{}['{index}']", self.key))?;
                }
            }
            Ok(())
        } else {
            self.scalar(value, &self.key)
        }
    }

    #[allow(dead_code)]
    pub(super) fn on_delete(&self) -> &str {
        self.on_delete.as_deref().unwrap_or("restrict")
    }

    pub(super) fn stores_relationship_key(&self) -> bool {
        relationship_stores_key(
            self.relation_type.as_deref().unwrap_or("oneToOne"),
            self.side.as_deref().unwrap_or("parent"),
            self.two_way,
        )
    }

    fn validate_relationship(&self, value: &mut Value, stored_as_null: bool) -> std::result::Result<(), Problem> {
        if !matches!(self.relation_type.as_deref(), Some("oneToOne" | "oneToMany" | "manyToOne" | "manyToMany")) {
            return Err(Problem::Unsupported("Writes of this relationship type have not been ported."));
        }
        if value.is_null() {
            if self.required && !stored_as_null {
                return Err(Problem::Invalid(format!("Missing required attribute \"{}\"", self.key)));
            }
            return Ok(());
        }
        if self.stores_relationship_key() {
            if let Value::Array(items) = value {
                // Appwrite's `prepareRelationships()` checks every item of a list first; the
                // database then refuses a list for a key that holds one related document.
                for item in items.iter() {
                    relationship_id(item)?;
                }
                return Err(Problem::Relationship(
                    "Invalid relationship value. Must be either a document ID or a document, array given.".to_owned(),
                ));
            }
            let id = relationship_id(value)?;
            *value = Value::String(id);
            return Ok(());
        }
        let Some(items) = value.as_array_mut() else {
            // `Database::updateDocument()` names the PHP type of the value it refused.
            let given = match value {
                Value::String(_) => "string",
                Value::Bool(_) => "boolean",
                Value::Number(number) if number.is_f64() => "double",
                Value::Number(_) => "integer",
                _ => "array",
            };
            return Err(Problem::Relationship(format!(
                "Invalid relationship value. Must be either an array of documents or document IDs, {given} given."
            )));
        };
        let mut ids = Vec::with_capacity(items.len());
        for item in items.iter_mut() {
            ids.push(Value::String(relationship_id(item)?));
        }
        *value = Value::Array(ids);
        Ok(())
    }

    fn scalar(&self, value: &mut Value, label: &str) -> std::result::Result<(), Problem> {
        // BigInt uses the string wire representation when the client cannot
        // express the whole signed 64-bit range as a JSON number.
        if self.kind == "bigint"
            && let Some(number) = value.as_str().and_then(|value| value.parse::<i64>().ok())
        {
            *value = Value::from(number);
        }
        let valid = match self.kind.as_str() {
            "string" | "varchar" => {
                value.as_str().is_some_and(|text| self.size.is_none_or(|size| text.chars().count() <= size))
            }
            "text" | "mediumtext" | "longtext" => {
                value.as_str().is_some_and(|text| self.size.is_none_or(|size| text.len() <= size))
            }
            "int" | "integer" => value.as_i64().is_some_and(|number| {
                let limit = if self.wide_integer() { i64::MAX } else { i64::from(i32::MAX) };
                (if self.signed == Some(false) { 0 } else { -limit }..=limit).contains(&number)
                    && self.in_integer_range(number)
            }),
            "bigint" => value
                .as_i64()
                .is_some_and(|number| (self.signed != Some(false) || number >= 0) && self.in_integer_range(number)),
            "double" | "float" => value.as_f64().is_some_and(|number| {
                (self.signed != Some(false) || number >= 0.0)
                    && self.min.as_ref().and_then(Value::as_f64).is_none_or(|min| number >= min)
                    && self.max.as_ref().and_then(Value::as_f64).is_none_or(|max| number <= max)
            }),
            "bool" | "boolean" => value.is_boolean(),
            "object" => value.is_object(),
            "vector" => value.as_array().is_some_and(|values| {
                self.size == Some(values.len())
                    && values.iter().all(|value| value.as_f64().is_some_and(|value| (value as f32).is_finite()))
            }),
            "datetime" => {
                if let Some(normalized) = value.as_str().and_then(timestamp) {
                    *value = Value::String(normalized);
                    true
                } else {
                    false
                }
            }
            "point" | "linestring" | "polygon" => {
                if let Err(detail) = spatial(self.kind.as_str(), value) {
                    return Err(Problem::Invalid(format!(
                        "Attribute \"{label}\" has invalid type. Value must be a valid {}: {detail}",
                        self.kind
                    )));
                }
                true
            }
            _ => return Err(Problem::Unsupported("Writes for this attribute type have not been ported.")),
        };
        if !valid && self.kind == "vector" {
            // Utopia\Database\Validator\Vector::getDescription(), behind Structure's prefix.
            return Err(Problem::Invalid(format!(
                "Attribute \"{label}\" has invalid type. Value must be an array of {} numeric values",
                self.size.unwrap_or(0)
            )));
        }
        if !valid {
            // `Structure` prefixes the description of the validator that refused the value:
            // `Text` for a string or varchar, `ByteLength` for the text types.
            let description = match (self.kind.as_str(), self.size) {
                ("string" | "varchar", Some(size)) => {
                    format!("Value must be a valid string and no longer than {size} chars")
                }
                ("text" | "mediumtext" | "longtext", Some(size)) => {
                    format!("Value must be a valid string no longer than {size} bytes")
                }
                (kind, _) => format!("Expected {kind}."),
            };
            return Err(Problem::Invalid(format!("Attribute \"{label}\" has invalid type. {description}")));
        }

        // `app/init/database/formats.php`: each format validator, and the description
        // `Structure` appends after `has invalid format.`.
        let (valid_format, description) = match self.format.as_deref() {
            None | Some("" | "datetime" | "intRange" | "bigintRange" | "floatRange") => return Ok(()),
            Some("enum") => (
                value.as_str().is_some_and(|text| self.elements.iter().any(|item| item == text)),
                format!("Value must be one of ({})", self.elements.join(", ")),
            ),
            Some("ip") => (
                value.as_str().is_some_and(|text| text.parse::<IpAddr>().is_ok()),
                "Value must be a valid IP address".to_owned(),
            ),
            // `Utopia\Emails\Validator\Email`: untrimmed or non-printable text is refused
            // before the address is parsed.
            Some("email") => (
                value.as_str().is_some_and(|text| {
                    text == text.trim()
                        && !text.is_empty()
                        && text.bytes().all(|byte| (0x20..0x7f).contains(&byte))
                        && utopia_emails::Email::new(text).is_ok_and(|email| email.is_valid())
                }),
                "Value must be a valid email address".to_owned(),
            ),
            Some("url") => (
                value.as_str().is_some_and(crate::catalog_writes::schema::valid_url),
                "Value must be a valid URL".to_owned(),
            ),
            _ => return Err(Problem::Unsupported("Writes for this attribute format have not been ported.")),
        };
        if !valid_format {
            return Err(Problem::Invalid(format!("Attribute \"{label}\" has invalid format. {description}")));
        }
        Ok(())
    }

    fn in_integer_range(&self, number: i64) -> bool {
        self.min.as_ref().and_then(integer_bound).is_none_or(|min| number >= min)
            && self.max.as_ref().and_then(integer_bound).is_none_or(|max| number <= max)
    }
}

pub(super) fn relationship_stores_key(relation_type: &str, side: &str, two_way: bool) -> bool {
    let parent = side == "parent";
    match relation_type {
        "oneToOne" => parent || two_way,
        "oneToMany" => !parent,
        "manyToOne" => parent,
        "manyToMany" => false,
        _ => true,
    }
}

fn relationship_id(value: &Value) -> std::result::Result<String, Problem> {
    match value {
        Value::String(id) if valid_id(id) => Ok(id.clone()),
        Value::Object(fields) => {
            // Immediate writes plan nested relationship objects into their own documents before
            // validation. The deferred planner stays at one level, so a deeper object reaches
            // this guard and is refused.
            let nested = fields.keys().any(|key| {
                !matches!(
                    key.as_str(),
                    "$id"
                        | "$permissions"
                        | "$createdAt"
                        | "$updatedAt"
                        | "$databaseId"
                        | "$collectionId"
                        | "$tableId"
                        | "$sequence"
                )
            });
            if nested {
                return Err(Problem::Unsupported("Nested relationship documents have not been ported."));
            }
            fields.get("$id").and_then(Value::as_str).filter(|id| valid_id(id)).map(str::to_owned).ok_or_else(|| {
                Problem::Relationship("Invalid relationship value. Document must have a valid $id.".to_owned())
            })
        }
        // Appwrite's `validateRelationship()` checks a string with `CustomId`.
        Value::String(_) => Err(Problem::Relationship(CUSTOM_ID_DESCRIPTION.to_owned())),
        _ => Err(Problem::Relationship(
            "Relationship value must be an object, document ID string, or associative array".to_owned(),
        )),
    }
}

/// `Appwrite\Utopia\Database\Validator\CustomId::getDescription()`.
const CUSTOM_ID_DESCRIPTION: &str = "Parameter must contain at most 36 chars. Valid chars are a-z, A-Z, 0-9, period, \
     hyphen, and underscore. Can't start with a special char";

fn integer_bound(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_str()?.parse::<i64>().ok())
}

/// The reference `Spatial` validator: a point is `[longitude, latitude]`, a
/// linestring a list of points and a polygon a list of closed rings. WKT of the
/// matching type is accepted as well and stored in its coordinate form, which is
/// what the reference reads back.
fn spatial(kind: &str, value: &mut Value) -> std::result::Result<(), String> {
    if let Some(text) = value.as_str() {
        let (parsed, mut coordinates) = parse_wkt(text)?;
        if parsed != kind {
            return Err(format!("WKT must be a {}, got a {}", kind.to_ascii_uppercase(), parsed.to_ascii_uppercase()));
        }
        geometry(kind, &mut coordinates)?;
        *value = coordinates;
        return Ok(());
    }
    if !value.is_array() {
        return Err("Spatial value must be array or WKT string".to_owned());
    }
    geometry(kind, value)
}

fn geometry(kind: &str, value: &mut Value) -> std::result::Result<(), String> {
    match kind {
        "point" => point(value),
        "linestring" => linestring(value),
        _ => polygon(value),
    }
}

fn point(value: &mut Value) -> std::result::Result<(), String> {
    match point_parts(value) {
        Ok((x, y)) => {
            *value = coordinate_pair(x, y);
            Ok(())
        }
        Err(PointProblem::Shape) => Err("Point must be an array of two numeric values [x, y]".to_owned()),
        Err(PointProblem::Numeric) => Err("Point coordinates must be numeric values".to_owned()),
        Err(PointProblem::Coordinate(detail)) => Err(detail),
    }
}

fn linestring(value: &mut Value) -> std::result::Result<(), String> {
    let Some(points) = value.as_array().filter(|points| points.len() >= 2) else {
        return Err("LineString must contain at least two points".to_owned());
    };
    let mut output = Vec::with_capacity(points.len());
    for (index, point) in points.iter().enumerate() {
        match point_parts(point) {
            Ok((x, y)) => output.push(coordinate_pair(x, y)),
            Err(PointProblem::Shape) => {
                return Err("Each point in LineString must be an array of two values [x, y]".to_owned());
            }
            Err(PointProblem::Numeric) => {
                return Err("Each point in LineString must have numeric coordinates".to_owned());
            }
            Err(PointProblem::Coordinate(detail)) => {
                return Err(format!("Invalid coordinates at point #{index}: {detail}"));
            }
        }
    }
    *value = Value::Array(output);
    Ok(())
}

fn polygon(value: &mut Value) -> std::result::Result<(), String> {
    let Some(points) = value.as_array().filter(|points| !points.is_empty()) else {
        return Err("Polygon must contain at least one ring".to_owned());
    };
    let single_ring = points
        .first()
        .and_then(Value::as_array)
        .is_some_and(|point| point.len() == 2 && numeric(&point[0]).is_some() && numeric(&point[1]).is_some());
    let rings: Vec<&Value> = if single_ring { vec![value] } else { points.iter().collect() };
    let mut output = Vec::with_capacity(rings.len());
    for (ring_index, ring) in rings.iter().enumerate() {
        let Some(points) = ring.as_array().filter(|points| !points.is_empty()) else {
            return Err(format!("Ring #{ring_index} must be an array of points"));
        };
        if points.len() < 4 {
            return Err(format!("Ring #{ring_index} must contain at least 4 points to form a closed polygon"));
        }
        let mut normalized = Vec::with_capacity(points.len());
        for (point_index, point) in points.iter().enumerate() {
            match point_parts(point) {
                Ok((x, y)) => normalized.push(coordinate_pair(x, y)),
                Err(PointProblem::Shape) => {
                    return Err(format!(
                        "Point #{point_index} in ring #{ring_index} must be an array of two values [x, y]"
                    ));
                }
                Err(PointProblem::Numeric) => {
                    return Err(format!("Coordinates of point #{point_index} in ring #{ring_index} must be numeric"));
                }
                Err(PointProblem::Coordinate(detail)) => {
                    return Err(format!("Invalid coordinates at point #{point_index} in ring #{ring_index}: {detail}"));
                }
            }
        }
        if points.first() != points.last() {
            return Err(format!("Ring #{ring_index} must be closed (first point must equal last point)"));
        }
        output.push(Value::Array(normalized));
    }
    *value = Value::Array(output);
    Ok(())
}

enum PointProblem {
    Shape,
    Numeric,
    Coordinate(String),
}

fn point_parts(value: &Value) -> std::result::Result<(f64, f64), PointProblem> {
    let Some(point) = value.as_array().filter(|point| point.len() == 2) else {
        return Err(PointProblem::Shape);
    };
    let x = numeric(&point[0]).ok_or(PointProblem::Numeric)?;
    let y = numeric(&point[1]).ok_or(PointProblem::Numeric)?;
    coordinate(x, y).map_err(PointProblem::Coordinate)?;
    Ok((x, y))
}

fn numeric(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        // PHP's `is_numeric` accepts numeric strings but not "NAN".
        Value::String(text) => text.trim().parse::<f64>().ok().filter(|value| !value.is_nan()),
        _ => None,
    }
}

fn coordinate(x: f64, y: f64) -> std::result::Result<(), String> {
    if !x.is_finite() || !y.is_finite() {
        return Err("Coordinates must be finite numbers".to_owned());
    }
    if !(-180.0..=180.0).contains(&x) {
        return Err(format!("Longitude (x) must be between -180 and 180, got {x}"));
    }
    if !(-90.0..=90.0).contains(&y) {
        return Err(format!("Latitude (y) must be between -90 and 90, got {y}"));
    }
    Ok(())
}

fn coordinate_pair(x: f64, y: f64) -> Value {
    Value::Array(vec![Value::from(x), Value::from(y)])
}

fn parse_wkt(text: &str) -> std::result::Result<(&'static str, Value), String> {
    let malformed = || "WKT must be a well-formed POINT, LINESTRING or POLYGON".to_owned();
    let text = text.trim();
    let open = text.find('(').ok_or_else(malformed)?;
    if !text.ends_with(')') {
        return Err(malformed());
    }
    let kind = match text[..open].trim().to_ascii_uppercase().as_str() {
        "POINT" => "point",
        "LINESTRING" => "linestring",
        "POLYGON" => "polygon",
        _ => return Err(malformed()),
    };
    let body = &text[open + 1..text.len() - 1];
    let coordinates = match kind {
        "point" => parse_wkt_point(body).map(|(x, y)| coordinate_pair(x, y)),
        "linestring" => parse_wkt_points(body).map(Value::Array),
        _ => parse_wkt_rings(body).map(Value::Array),
    }
    .ok_or_else(malformed)?;
    Ok((kind, coordinates))
}

fn parse_wkt_point(text: &str) -> Option<(f64, f64)> {
    let mut tokens = text.split_whitespace();
    let x = tokens.next()?.parse::<f64>().ok()?;
    let y = tokens.next()?.parse::<f64>().ok()?;
    tokens.next().is_none().then_some((x, y))
}

fn parse_wkt_points(text: &str) -> Option<Vec<Value>> {
    text.split(',').map(|point| parse_wkt_point(point).map(|(x, y)| coordinate_pair(x, y))).collect()
}

fn parse_wkt_rings(text: &str) -> Option<Vec<Value>> {
    let mut rings = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() {
        let inner = rest.strip_prefix('(')?;
        let close = inner.find(')')?;
        rings.push(Value::Array(parse_wkt_points(&inner[..close])?));
        rest = inner[close + 1..].trim();
        if rest.is_empty() {
            break;
        }
        rest = rest.strip_prefix(',')?.trim();
        if rest.is_empty() {
            return None;
        }
    }
    (!rings.is_empty()).then_some(rings)
}

/// A stored `datetime` value (or each element of a `datetime` array) as
/// `Database::decode()` answers it: the `datetime` filter decodes through
/// `DateTime::formatTz()`, so the wire reads `+00:00` while the row keeps `Z`.
pub(crate) fn wire_datetime_value(value: &mut Value) {
    match value {
        Value::String(text) => {
            if let Some(wire) = crate::http::wire_datetime(text) {
                *text = wire;
            }
        }
        Value::Array(items) => items.iter_mut().for_each(wire_datetime_value),
        _ => {}
    }
}

fn timestamp(value: &str) -> Option<String> {
    Some(parse_timestamp(value)?.to_rfc3339_opts(SecondsFormat::Millis, true))
}

pub(crate) fn normalize_default(definition: &Map<String, Value>, value: &mut Value) -> std::result::Result<(), String> {
    if value.is_null() {
        return Ok(());
    }
    let attribute: Attribute =
        serde_json::from_value(Value::Object(definition.clone())).map_err(|error| error.to_string())?;
    // A spatial default is stored as submitted, like the reference attribute
    // document; record writes normalize coordinates when the value is applied.
    let submitted = spatial_attribute(attribute.kind.as_str()).then(|| value.clone());
    match attribute.validate(value, false, true) {
        Ok(()) => {
            if let Some(submitted) = submitted {
                *value = submitted;
            }
            Ok(())
        }
        Err(Problem::Invalid(message) | Problem::Relationship(message) | Problem::OperatorSyntax(message)) => {
            Err(message)
        }
        Err(Problem::OperatorResultTooLarge) => Err("Record exceeds D1's row size limit.".to_owned()),
        Err(Problem::Unauthorized) => Err("Unauthorized".to_owned()),
        Err(Problem::Unsupported(message)) => Err(message.to_owned()),
    }
}

fn spatial_attribute(kind: &str) -> bool {
    matches!(kind, "point" | "linestring" | "polygon")
}

pub(super) fn parse_timestamp(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .map(|date| date.with_timezone(&Utc))
        .ok()
        .or_else(|| NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.f").map(|date| date.and_utc()).ok())
        .or_else(|| NaiveDate::parse_from_str(value, "%Y-%m-%d").ok()?.and_hms_opt(0, 0, 0).map(|date| date.and_utc()))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{Attribute, Problem};

    fn check(attribute: Value, value: Value) -> std::result::Result<(), String> {
        let attribute: Attribute = serde_json::from_value(attribute).unwrap();
        let mut value = value;
        attribute.scalar(&mut value, &attribute.key).map_err(|problem| match problem {
            Problem::Invalid(message) => message,
            Problem::Unsupported(message) => format!("unsupported: {message}"),
            _ => "other".to_owned(),
        })
    }

    #[test]
    fn string_formats_follow_the_reference_validators() {
        let email = json!({"key": "owner", "type": "string", "size": 254, "format": "email"});
        assert_eq!(check(email.clone(), json!("ada@example.com")), Ok(()));
        for bad in ["not-an-email", " ada@example.com", "ada@example.com\u{7}", ""] {
            assert_eq!(
                check(email.clone(), json!(bad)),
                Err("Attribute \"owner\" has invalid format. Value must be a valid email address".to_owned()),
                "{bad:?}"
            );
        }
        let url = json!({"key": "site", "type": "string", "size": 2000, "format": "url"});
        assert_eq!(check(url.clone(), json!("https://example.com/a?b=c")), Ok(()));
        assert_eq!(
            check(url, json!("example dot com")),
            Err("Attribute \"site\" has invalid format. Value must be a valid URL".to_owned())
        );
        let kind = json!({"key": "kind", "type": "string", "size": 1, "format": "enum", "elements": ["a", "b"]});
        assert_eq!(check(kind.clone(), json!("b")), Ok(()));
        assert_eq!(
            check(kind, json!("z")),
            Err("Attribute \"kind\" has invalid format. Value must be one of (a, b)".to_owned())
        );
        let ip = json!({"key": "addr", "type": "string", "size": 45, "format": "ip"});
        assert_eq!(check(ip.clone(), json!("2001:db8::1")), Ok(()));
        assert_eq!(
            check(ip, json!("999.1.1.1")),
            Err("Attribute \"addr\" has invalid format. Value must be a valid IP address".to_owned())
        );
    }
}
