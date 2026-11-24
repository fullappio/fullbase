//! The inline `attributes` and `indexes` arrays of a collection or table create, as
//! `Appwrite\Utopia\Database\Validator\Attributes` and `Indexes` read them.
//!
//! The input is the decoded request body ([`Json`]), so an item is a map of the fields the
//! API documents. The two validators share the same rules as the dedicated per-attribute
//! endpoints, including the shorthands (`type: 'email'`) and sizes `Attribute::resolve()`
//! fills in, so what an inline create accepts is what a follow-up endpoint would accept.

use php_std::filter::{self, FILTER_VALIDATE_EMAIL, Options};

use crate::text::{chars, text_description};
use crate::{IpType, Json, Message, decimal, ip_str, trim, url_str};

/// `APP_LIMIT_ARRAY_PARAMS_SIZE`: the default cap on attributes and indexes, and on the
/// attributes an index names.
pub const ARRAY_PARAMS_SIZE: i64 = 100;

/// `APP_DATABASE_ATTRIBUTE_STRING_MAX_LENGTH`.
pub const STRING_MAX_LENGTH: i64 = 1_073_741_824;

/// `Database::LENGTH_KEY`: the longest enum element.
pub const LENGTH_KEY: i64 = 255;

/// `Attributes::INTERNAL_FILTERS`: the filters only the server may declare, which an inline
/// attribute must never carry.
pub const INTERNAL_FILTERS: [&str; 27] = [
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
    "topicSearch",
    "userSearch",
];

/// `Attribute::SIZES`: the fixed size of a type.
fn fixed_size(kind: &[u8]) -> Option<i64> {
    match kind {
        b"text" => Some(65535),
        b"mediumtext" => Some(16_777_215),
        b"longtext" => Some(2_147_483_647),
        b"biginteger" | b"bigint" => Some(8),
        b"double" => Some(0),
        _ => None,
    }
}

/// `Attribute::FORMAT_SIZES`: a string format, and the size its dedicated endpoint uses.
fn format_size(format: &[u8]) -> Option<i64> {
    match format {
        b"email" => Some(254),
        b"enum" => Some(LENGTH_KEY),
        b"ip" => Some(39),
        b"url" => Some(2000),
        _ => None,
    }
}

/// `Appwrite\Utopia\Database\Attribute::types()`: the types an inline definition may name,
/// format shorthands included.
pub const ATTRIBUTE_TYPES: [&[u8]; 18] = [
    b"string",
    b"varchar",
    b"text",
    b"mediumtext",
    b"longtext",
    b"integer",
    b"biginteger",
    b"bigint",
    b"double",
    b"boolean",
    b"datetime",
    b"point",
    b"linestring",
    b"polygon",
    b"email",
    b"enum",
    b"ip",
    b"url",
];

/// `Attribute::resolve()`: the stored type, format and size of an inline definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    /// The stored type (`email` becomes `string`).
    pub kind: Vec<u8>,
    /// The stored format (`''` when none).
    pub format: Vec<u8>,
    /// The stored size.
    pub size: i64,
}

impl Resolved {
    /// Whether the resolved type is one of `kinds`.
    pub fn is(&self, kinds: &[&[u8]]) -> bool {
        kinds.iter().any(|kind| self.kind.as_slice() == *kind)
    }
}

/// `Attribute::resolve()`.
pub fn resolve(attribute: Json<'_>) -> Resolved {
    // `storedType()`: `biginteger` is stored as `bigint`.
    let mut kind = attribute.get(b"type").and_then(Json::as_str).unwrap_or(b"").to_vec();
    if kind == b"biginteger" {
        kind = b"bigint".to_vec();
    }
    let given_format = attribute.get(b"format").and_then(Json::as_str).unwrap_or(b"");
    let mut format = given_format.to_vec();

    if format_size(&kind).is_some() {
        format = kind.clone();
        kind = b"string".to_vec();
    }

    let mut size = attribute.get(b"size").and_then(Json::as_int).unwrap_or(0);
    if let Some(fixed) = fixed_size(&kind) {
        size = fixed;
    } else if size < 1 {
        size = format_size(&format).unwrap_or(size);
    }

    if kind == b"integer" {
        let min = attribute.get(b"min").and_then(Json::as_int).unwrap_or(i64::MIN);
        let max = attribute.get(b"max").and_then(Json::as_int).unwrap_or(i64::MAX);
        let fits_int32 = min >= -2_147_483_648 && max <= 2_147_483_647;
        size = if fits_int32 { 4 } else { 8 };
    }

    Resolved { kind, format, size }
}

/// What `new Attributes($maxAttributes, $supportForSpatialAttributes, $supportForAttributes)`
/// is constructed with.
#[derive(Debug, Clone, Copy)]
pub struct AttributeRules {
    /// `$maxAttributes`.
    pub max: i64,
    /// `$supportForSpatialAttributes`.
    pub spatial: bool,
    /// `$supportForAttributes`.
    pub attributes: bool,
}

impl Default for AttributeRules {
    fn default() -> Self {
        Self { max: ARRAY_PARAMS_SIZE, spatial: true, attributes: true }
    }
}

/// `Attributes::isValid()`: every attribute definition is well formed.
pub fn attributes(value: Json<'_>, rules: AttributeRules) -> Result<(), Message> {
    let items = match value {
        Json::List(items) => items.to_vec(),
        Json::Map(entries) => entries.iter().map(|(_, value)| *value).collect(),
        _ => return Err(b"Attributes must be an array".to_vec()),
    };

    if !items.is_empty() && !rules.attributes {
        return Err(b"Attributes are not supported by the current database".to_vec());
    }
    if items.len() as i64 > rules.max {
        return Err(prefixed(b"Maximum of ", &[number(rules.max)], b" attributes allowed"));
    }

    let mut keys: Vec<Vec<u8>> = Vec::with_capacity(items.len());

    for (index, item) in items.iter().enumerate() {
        let at = format!("Attribute at index {index}");
        let Json::Map(_) = item else {
            return Err(format!("{at} must be an object").into_bytes());
        };
        let attribute = *item;

        let Some(key) = attribute.get(b"key").filter(|value| !value.is_null()) else {
            return Err(format!("{at} is missing required field 'key'").into_bytes());
        };
        let Some(kind_value) = attribute.get(b"type").filter(|value| !value.is_null()) else {
            return Err(format!("{at} is missing required field 'type'").into_bytes());
        };

        let key = key.as_str().unwrap_or(b"");
        if !crate::key(false, crate::MAX_UID_LENGTH, key) {
            let mut message = format!("Invalid key for attribute at index {index}: ").into_bytes();
            crate::key_description(crate::MAX_UID_LENGTH, &mut message);
            return Err(message);
        }
        if keys.iter().any(|existing| existing == key) {
            return Err(prefixed(b"Duplicate attribute key: ", &[key.to_vec()], b""));
        }
        keys.push(key.to_vec());

        if [b"$id".as_slice(), b"$createdAt", b"$updatedAt", b"$permissions", b"$collection"].contains(&key) {
            return Err(prefixed(b"Attribute key '", &[key.to_vec()], b"' is reserved and cannot be used"));
        }

        let kind = kind_value.as_str();
        if !kind.is_some_and(|kind| ATTRIBUTE_TYPES.iter().any(|known| *known == kind)) {
            let mut message = b"Invalid type for attribute '".to_vec();
            message.extend_from_slice(key);
            message.extend_from_slice(b"': ");
            message.extend_from_slice(&json_text(kind_value));
            return Err(message);
        }

        let resolved = resolve(attribute);
        if resolved.is(&[b"point", b"linestring", b"polygon"]) && !rules.spatial {
            return Err(b"Spatial attributes are not supported by the current database".to_vec());
        }

        if attribute.has(b"size")
            && attribute.get(b"size").is_some_and(|size| size.as_int().is_none())
        {
            return Err(format!("Invalid size for attribute '{}': must be an integer", text(key)).into_bytes());
        }

        if resolved.is(&[b"string", b"varchar"]) && !(1..=STRING_MAX_LENGTH).contains(&resolved.size) {
            let mut message = b"Invalid or missing size for string attribute '".to_vec();
            message.extend_from_slice(key);
            message.extend_from_slice(b"'. Size must be between 1 and ");
            decimal(STRING_MAX_LENGTH, &mut message);
            return Err(message);
        }

        if !resolved.format.is_empty() {
            if !resolved.is(&[b"string", b"varchar"]) {
                return Err(
                    format!("Format is only allowed for string type for attribute '{}'", text(key)).into_bytes()
                );
            }
            if !matches!(resolved.format.as_slice(), b"email" | b"enum" | b"ip" | b"url") {
                let mut message = b"Invalid format for attribute '".to_vec();
                message.extend_from_slice(key);
                message.extend_from_slice(b"': ");
                message.extend_from_slice(&resolved.format);
                return Err(message);
            }
        }

        if let Some(filters) = attribute.get(b"filters").and_then(Json::items) {
            for filter in filters {
                if let Json::Str(filter) = filter
                    && INTERNAL_FILTERS.iter().any(|internal| internal.as_bytes() == *filter)
                {
                    let mut message = b"Invalid filter for attribute '".to_vec();
                    message.extend_from_slice(key);
                    message.extend_from_slice(b"': ");
                    message.extend_from_slice(filter);
                    return Err(message);
                }
            }
        }

        for (field, name) in [(b"required".as_slice(), "required"), (b"array", "array"), (b"signed", "signed")] {
            if attribute.has(field)
                && attribute.get(field).is_some_and(|value| value.as_bool().is_none())
            {
                return Err(
                    format!("Invalid '{name}' value for attribute '{}': must be a boolean", text(key)).into_bytes()
                );
            }
        }

        if attribute.has(b"signed")
            && !resolved.is(&[b"integer", b"bigint", b"float", b"double"])
        {
            return Err(format!(
                "Attribute '{}': 'signed' can only be used with integer, bigint or float types",
                text(key)
            )
            .into_bytes());
        }

        if attribute.has(b"description")
            && !text_length_allows(attribute.get(b"description").unwrap_or(Json::Null), 1024)
        {
            let mut message = b"Invalid 'description' value for attribute '".to_vec();
            message.extend_from_slice(key);
            message.extend_from_slice(b"': ");
            text_description(1024, 0, None, false, &mut message);
            return Err(message);
        }

        let required = attribute.get(b"required").and_then(Json::as_bool) == Some(true);
        let array = attribute.get(b"array").and_then(Json::as_bool) == Some(true);
        if required && attribute.has(b"default") {
            return Err(format!("Attribute '{}' cannot have a default value when required is true", text(key))
                .into_bytes());
        }
        if array && attribute.has(b"default") {
            return Err(
                format!("Attribute '{}' cannot have a default value when array is true", text(key)).into_bytes()
            );
        }

        if attribute.has(b"min") || attribute.has(b"max") {
            if !resolved.is(&[b"integer", b"bigint", b"float", b"double"]) {
                return Err(format!(
                    "Attribute '{}': min/max can only be used with integer, bigint or float types",
                    text(key)
                )
                .into_bytes());
            }

            let is_float = resolved.is(&[b"float", b"double"]);
            for bound in [b"min".as_slice(), b"max"] {
                let Some(value) = attribute.get(bound) else { continue };
                let valid = if is_float {
                    matches!(value.as_f64(), Some(value) if value.is_finite())
                } else {
                    matches!(value.as_int(), Some(_))
                };
                if !valid {
                    let mut message = b"Attribute '".to_vec();
                    message.extend_from_slice(key);
                    message.extend_from_slice(b"': ");
                    message.extend_from_slice(bound);
                    message.extend_from_slice(
                        if is_float {
                            b" is invalid. Value must be a valid float"
                        } else {
                            b" is invalid. Value must be a valid signed 64-bit integer between -9,223,372,036,854,775,808 and 9,223,372,036,854,775,807"
                        },
                    );
                    return Err(message);
                }
            }

            if let (Some(min), Some(max)) =
                (attribute.get(b"min").and_then(Json::as_f64), attribute.get(b"max").and_then(Json::as_f64))
                && min > max
            {
                return Err(format!(
                    "Attribute '{}': minimum value must be less than or equal to maximum value",
                    text(key)
                )
                .into_bytes());
            }
        }

        if attribute.has(b"default") {
            validate_default(attribute, key, &resolved)?;
        }

        if resolved.format == b"enum" {
            let elements = attribute.get(b"elements").and_then(Json::items);
            let Some(elements) = elements.filter(|elements| !elements.is_empty()) else {
                return Err(
                    format!("Attribute '{}' with enum format must have 'elements' array", text(key)).into_bytes()
                );
            };

            for (element_index, element) in elements.iter().enumerate() {
                let valid = match element {
                    Json::Str(element) => !element.is_empty() && element != b"0" && element.len() as i64 <= LENGTH_KEY,
                    _ => false,
                };
                if !valid {
                    if matches!(element, Json::Str(_)) && chars(element.as_str().unwrap_or(b"")) > LENGTH_KEY {
                        return Err(format!(
                            "Enum element at index {element_index} for attribute '{}' exceeds maximum length of {LENGTH_KEY} characters",
                            text(key)
                        )
                        .into_bytes());
                    }
                    return Err(format!(
                        "Enum element at index {element_index} for attribute '{}' must be a non-empty string",
                        text(key)
                    )
                    .into_bytes());
                }
            }

            if let Some(default) = attribute.get(b"default")
                && !elements.iter().any(|element| element.as_str() == default.as_str())
            {
                return Err(format!(
                    "Default value for enum attribute '{}' must be one of the provided elements",
                    text(key)
                )
                .into_bytes());
            }
        }
    }

    Ok(())
}

/// The `default` branch of `Attributes::isValid()`.
fn validate_default(attribute: Json<'_>, key: &[u8], resolved: &Resolved) -> Result<(), Message> {
    let Some(default) = attribute.get(b"default") else {
        return Ok(());
    };
    let size = resolved.size;

    if resolved.is(&[b"string", b"varchar", b"text", b"mediumtext", b"longtext"]) {
        let Some(default) = default.as_str() else {
            return Err(format!("Default value for string attribute '{}' must be a string", text(key)).into_bytes());
        };
        if size > 0 && chars(default) > size {
            return Err(format!(
                "Default value for attribute '{}' exceeds maximum size of {size} characters",
                text(key)
            )
            .into_bytes());
        }
        match resolved.format.as_slice() {
            b"email" if !valid_email(default) => {
                return Err(format!(
                    "Default value for email attribute '{}' must be a valid email address",
                    text(key)
                )
                .into_bytes());
            }
            b"ip" if !ip_str(default, IpType::All) => {
                return Err(format!("Default value for IP attribute '{}' must be a valid IP address", text(key))
                    .into_bytes());
            }
            b"url" if !url_str(default) => {
                return Err(
                    format!("Default value for URL attribute '{}' must be a valid URL", text(key)).into_bytes()
                );
            }
            _ => {}
        }
        return Ok(());
    }

    if resolved.is(&[b"integer", b"bigint"]) {
        let Some(default) = default.as_int() else {
            return Err(format!(
                "Default value for {} attribute '{}' must be an integer",
                if resolved.kind == b"bigint" { "bigint" } else { "integer" },
                text(key)
            )
            .into_bytes());
        };
        if attribute.has(b"min") || attribute.has(b"max") {
            let min = attribute.get(b"min").and_then(Json::as_int).unwrap_or(i64::MIN);
            let max = attribute.get(b"max").and_then(Json::as_int).unwrap_or(i64::MAX);
            if default < min || default > max {
                return Err(format!(
                    "Default value for {} attribute '{}' must be between {} and {}",
                    if resolved.kind == b"bigint" { "bigint" } else { "integer" },
                    text(key)
                )
                .into_bytes());
            }
        }
        return Ok(());
    }

    if resolved.is(&[b"float", b"double"]) {
        let default_value = default.as_f64().filter(|value| {
            matches!(default, Json::Int(_) | Json::Float(_)) && value.is_finite()
        });
        let Some(default_value) = default_value else {
            return Err(
                format!("Default value for float attribute '{}' must be a number", text(key)).into_bytes()
            );
        };
        if attribute.has(b"min") || attribute.has(b"max") {
            let min = attribute.get(b"min");
            let max = attribute.get(b"max");
            let lower = min.and_then(Json::as_f64).unwrap_or(f64::MIN);
            let upper = max.and_then(Json::as_f64).unwrap_or(f64::MAX);
            if default_value < lower || default_value > upper {
                let mut message = b"Default value for float attribute '".to_vec();
                message.extend_from_slice(key);
                message.extend_from_slice(b"' must be between ");
                message.extend_from_slice(&json_text(min.unwrap_or(Json::Null)));
                message.extend_from_slice(b" and ");
                message.extend_from_slice(&json_text(max.unwrap_or(Json::Null)));
                return Err(message);
            }
        }
        return Ok(());
    }

    if resolved.kind == b"boolean" {
        if default.as_bool().is_none() {
            return Err(
                format!("Default value for boolean attribute '{}' must be a boolean", text(key)).into_bytes()
            );
        }
        return Ok(());
    }

    if resolved.kind == b"datetime" {
        let Some(default) = default.as_str() else {
            return Err(format!(
                "Default value for datetime attribute '{}' must be a string in ISO 8601 format",
                text(key)
            )
            .into_bytes());
        };
        if !crate::query::datetime_value(default) {
            return Err(format!(
                "Default value for datetime attribute '{}' must be in valid ISO 8601 format",
                text(key)
            )
            .into_bytes());
        }
    }

    Ok(())
}

/// `Utopia\Emails\Validator\Email::isValid()`.
fn valid_email(value: &[u8]) -> bool {
    if value != trim(value) || value.iter().any(|byte| !(0x20..0x7f).contains(byte)) {
        return false;
    }
    let parts: Vec<&[u8]> = value.split(|byte| *byte == b'@').collect();
    if parts.len() != 2 || parts[0].is_empty() || parts[0] == b"0" || parts[1].is_empty() || parts[1] == b"0" {
        return false;
    }
    matches!(
        filter::filter_var(&filter::Value::Str(value.to_vec()), FILTER_VALIDATE_EMAIL, &Options::Flags(0)),
        Ok(filter::Filtered { value: filter::Value::Str(_), .. })
    )
}

/// `Text::isValid()` for a description: a string of at most `length` characters.
fn text_length_allows(value: Json<'_>, length: i64) -> bool {
    value.as_str().is_some_and(|value| chars(value) <= length)
}

/// What `new Indexes($maxIndexes)` is constructed with.
#[derive(Debug, Clone, Copy)]
pub struct IndexRules {
    /// `$maxIndexes`.
    pub max: i64,
}

impl Default for IndexRules {
    fn default() -> Self {
        Self { max: ARRAY_PARAMS_SIZE }
    }
}

/// `Indexes::isValid()`: every index definition is well formed.
pub fn indexes(value: Json<'_>, rules: IndexRules) -> Result<(), Message> {
    let items = match value {
        Json::List(items) => items.to_vec(),
        Json::Map(entries) => entries.iter().map(|(_, value)| *value).collect(),
        _ => return Err(b"Indexes must be an array".to_vec()),
    };

    if items.len() as i64 > rules.max {
        return Err(prefixed(b"Maximum of ", &[number(rules.max)], b" indexes allowed"));
    }

    let mut keys: Vec<Vec<u8>> = Vec::with_capacity(items.len());

    for (position, item) in items.iter().enumerate() {
        let Json::Map(_) = item else {
            return Err(format!("Index at position {position} must be an object").into_bytes());
        };
        let index = *item;

        let key = match index.get(b"key") {
            Some(Json::Str(key)) => key,
            _ => return Err(format!("Index at position {position} is missing required field 'key'").into_bytes()),
        };
        if index.get(b"type").and_then(Json::as_str).is_none() {
            return Err(format!("Index at position {position} is missing required field 'type'").into_bytes());
        }
        let attributes = match index.get(b"attributes").and_then(Json::items) {
            Some(attributes) => attributes,
            None => {
                return Err(format!(
                    "Index at position {position} is missing required field 'attributes' (must be an array)"
                )
                .into_bytes());
            }
        };

        if !crate::key(false, crate::MAX_UID_LENGTH, key) {
            let mut message = format!("Invalid key for index at position {position}: ").into_bytes();
            crate::key_description(crate::MAX_UID_LENGTH, &mut message);
            return Err(message);
        }
        if keys.iter().any(|existing| existing == key) {
            return Err(prefixed(b"Duplicate index key: ", &[key.to_vec()], b""));
        }
        keys.push(key.to_vec());

        let kind = index.get(b"type").and_then(Json::as_str).unwrap_or(b"");
        if !matches!(kind, b"key" | b"fulltext" | b"unique" | b"spatial" | b"trigram") {
            let mut message = b"Invalid type for index '".to_vec();
            message.extend_from_slice(key);
            message.extend_from_slice(b"': ");
            message.extend_from_slice(kind);
            return Err(message);
        }

        if index.has(b"description")
            && !text_length_allows(index.get(b"description").unwrap_or(Json::Null), 1024)
        {
            let mut message = b"Invalid 'description' value for index '".to_vec();
            message.extend_from_slice(key);
            message.extend_from_slice(b"': ");
            text_description(1024, 0, None, false, &mut message);
            return Err(message);
        }

        if attributes.is_empty() {
            let mut message = b"Index '".to_vec();
            message.extend_from_slice(key);
            message.extend_from_slice(b"' must have at least one attribute");
            return Err(message);
        }
        if attributes.len() as i64 > ARRAY_PARAMS_SIZE {
            let mut message = b"Index '".to_vec();
            message.extend_from_slice(key);
            message.extend_from_slice(b"' cannot have more than ");
            decimal(ARRAY_PARAMS_SIZE, &mut message);
            message.extend_from_slice(b" attributes");
            return Err(message);
        }

        let system = [b"$id".as_slice(), b"$createdAt", b"$updatedAt"];
        for (attribute_index, attribute) in attributes.iter().enumerate() {
            let Some(attribute) = attribute.as_str() else {
                let mut message = format!("Invalid attribute at position {attribute_index} in index '").into_bytes();
                message.extend_from_slice(key);
                message.extend_from_slice(b"': must be a string");
                return Err(message);
            };
            if !crate::key(false, crate::MAX_UID_LENGTH, attribute) && !system.contains(&attribute) {
                let mut message = b"Invalid attribute name '".to_vec();
                message.extend_from_slice(attribute);
                message.extend_from_slice(b"' in index '");
                message.extend_from_slice(key);
                message.push(b'\'');
                return Err(message);
            }
        }

        let count = attributes.len();

        if index.has(b"orders") {
            let orders = index.get(b"orders").unwrap_or(Json::Null);
            let Some(orders) = orders.items() else {
                let mut message = b"Index '".to_vec();
                message.extend_from_slice(key);
                message.extend_from_slice(b"' orders must be an array");
                return Err(message);
            };
            if orders.len() != count {
                let mut message = b"Index '".to_vec();
                message.extend_from_slice(key);
                message.extend_from_slice(b"': orders array length (");
                decimal(orders.len() as i64, &mut message);
                message.extend_from_slice(b") must match attributes array length (");
                decimal(count as i64, &mut message);
                message.push(b')');
                return Err(message);
            }
            for order in orders {
                let valid = match order {
                    Json::Null => true,
                    Json::Str(order) => order.is_empty() || order == b"ASC" || order == b"DESC",
                    _ => false,
                };
                if !valid {
                    let mut message = b"Invalid order '".to_vec();
                    message.extend_from_slice(&json_text(*order));
                    message.extend_from_slice(b"' in index '");
                    message.extend_from_slice(key);
                    message.extend_from_slice(b"'. Must be 'ASC' or 'DESC'");
                    return Err(message);
                }
            }
        }

        if index.has(b"lengths") {
            let lengths = index.get(b"lengths").unwrap_or(Json::Null);
            let Some(lengths) = lengths.items() else {
                let mut message = b"Index '".to_vec();
                message.extend_from_slice(key);
                message.extend_from_slice(b"' lengths must be an array");
                return Err(message);
            };
            if lengths.len() != count {
                let mut message = b"Index '".to_vec();
                message.extend_from_slice(key);
                message.extend_from_slice(b"': lengths array length (");
                decimal(lengths.len() as i64, &mut message);
                message.extend_from_slice(b") must match attributes array length (");
                decimal(count as i64, &mut message);
                message.push(b')');
                return Err(message);
            }
            for length in lengths {
                let valid = match length {
                    Json::Null => true,
                    Json::Int(length) => *length >= 0,
                    _ => false,
                };
                if !valid {
                    let mut message = b"Invalid length in index '".to_vec();
                    message.extend_from_slice(key);
                    message.extend_from_slice(b"': must be a non-negative integer or null");
                    return Err(message);
                }
            }
        }
    }

    Ok(())
}

/// A message from parts, the ones in `mid` interpolated in order.
fn prefixed(prefix: &[u8], mid: &[Vec<u8>], suffix: &[u8]) -> Message {
    let mut out = prefix.to_vec();
    for part in mid {
        out.extend_from_slice(part);
    }
    out.extend_from_slice(suffix);
    out
}

/// PHP's interpolation of a number into a message.
fn number(value: i64) -> Vec<u8> {
    let mut out = Vec::new();
    decimal(value, &mut out);
    out
}

/// PHP's interpolation of a scalar JSON value into a message: `true` prints `1`, `false` and
/// `null` print nothing.
fn json_text(value: Json<'_>) -> Vec<u8> {
    match value {
        Json::Null => Vec::new(),
        Json::Bool(true) => b"1".to_vec(),
        Json::Bool(false) => Vec::new(),
        Json::Int(value) => value.to_string().into_bytes(),
        Json::Float(value) => php_std::number::to_string(value).into_bytes(),
        Json::Str(value) => value.to_vec(),
        Json::List(_) | Json::Map(_) => b"Array".to_vec(),
    }
}

/// `(string)` of the bytes of a key, for messages.
fn text(value: &[u8]) -> String {
    String::from_utf8_lossy(value).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attribute(entries: &[(&[u8], Json<'_>)]) -> Json<'_> {
        Json::Map(entries)
    }

    fn message(result: Result<(), Message>) -> String {
        String::from_utf8(result.unwrap_err()).unwrap()
    }

    #[test]
    fn resolves_types() {
        let definition = attribute(&[(b"key", Json::Str(b"email")), (b"type", Json::Str(b"email"))]);
        assert_eq!(
            resolve(definition),
            Resolved { kind: b"string".to_vec(), format: b"email".to_vec(), size: 254 }
        );
        let definition = attribute(&[(b"key", Json::Str(b"body")), (b"type", Json::Str(b"text"))]);
        assert_eq!(resolve(definition).size, 65535);
        let definition = attribute(&[
            (b"key", Json::Str(b"score")),
            (b"type", Json::Str(b"integer")),
            (b"min", Json::Int(0)),
            (b"max", Json::Int(10)),
        ]);
        assert_eq!(resolve(definition).size, 4);
        let definition = attribute(&[
            (b"key", Json::Str(b"score")),
            (b"type", Json::Str(b"integer")),
            (b"max", Json::Int(i64::MAX)),
        ]);
        assert_eq!(resolve(definition).size, 8);
        let definition = attribute(&[(b"key", Json::Str(b"x")), (b"type", Json::Str(b"biginteger"))]);
        assert_eq!(resolve(definition).kind, b"bigint");
    }

    #[test]
    fn accepts_attributes() {
        let items = [
            attribute(&[(b"key", Json::Str(b"title")), (b"type", Json::Str(b"varchar")), (b"size", Json::Int(128))]),
            attribute(&[(b"key", Json::Str(b"body")), (b"type", Json::Str(b"text"))]),
            attribute(&[(b"key", Json::Str(b"email")), (b"type", Json::Str(b"email"))]),
        ];
        assert!(attributes(Json::List(&items), AttributeRules::default()).is_ok());
    }

    #[test]
    fn refuses_attributes() {
        let missing = [attribute(&[(b"type", Json::Str(b"string"))])];
        assert_eq!(
            message(attributes(Json::List(&missing), AttributeRules::default())),
            "Attribute at index 0 is missing required field 'key'"
        );

        let reserved = [attribute(&[(b"key", Json::Str(b"$id")), (b"type", Json::Str(b"string"))])];
        assert_eq!(
            message(attributes(Json::List(&reserved), AttributeRules::default())),
            "Attribute key '$id' is reserved and cannot be used"
        );

        let unknown = [attribute(&[(b"key", Json::Str(b"rel")), (b"type", Json::Str(b"relationship"))])];
        assert_eq!(
            message(attributes(Json::List(&unknown), AttributeRules::default())),
            "Invalid type for attribute 'rel': relationship"
        );

        let no_size = [attribute(&[(b"key", Json::Str(b"slug")), (b"type", Json::Str(b"varchar"))])];
        assert_eq!(
            message(attributes(Json::List(&no_size), AttributeRules::default())),
            "Invalid or missing size for string attribute 'slug'. Size must be between 1 and 1,073,741,824"
        );

        let bad_default = [attribute(&[
            (b"key", Json::Str(b"title")),
            (b"type", Json::Str(b"varchar")),
            (b"size", Json::Int(4)),
            (b"default", Json::Str(b"toolong")),
        ])];
        assert_eq!(
            message(attributes(Json::List(&bad_default), AttributeRules::default())),
            "Default value for attribute 'title' exceeds maximum size of 4 characters"
        );

        let bad_email = [attribute(&[
            (b"key", Json::Str(b"email")),
            (b"type", Json::Str(b"email")),
            (b"default", Json::Str(b"not-an-email")),
        ])];
        assert_eq!(
            message(attributes(Json::List(&bad_email), AttributeRules::default())),
            "Default value for email attribute 'email' must be a valid email address"
        );

        let enum_without_elements = [attribute(&[
            (b"key", Json::Str(b"status")),
            (b"type", Json::Str(b"enum")),
            (b"size", Json::Int(16)),
        ])];
        assert_eq!(
            message(attributes(Json::List(&enum_without_elements), AttributeRules::default())),
            "Attribute 'status' with enum format must have 'elements' array"
        );

        let default_not_element = [attribute(&[
            (b"key", Json::Str(b"status")),
            (b"type", Json::Str(b"enum")),
            (b"size", Json::Int(16)),
            (b"elements", Json::List(&[Json::Str(b"on"), Json::Str(b"off")])),
            (b"default", Json::Str(b"maybe")),
        ])];
        assert_eq!(
            message(attributes(Json::List(&default_not_element), AttributeRules::default())),
            "Default value for enum attribute 'status' must be one of the provided elements"
        );

        let required_default = [attribute(&[
            (b"key", Json::Str(b"title")),
            (b"type", Json::Str(b"varchar")),
            (b"size", Json::Int(8)),
            (b"required", Json::Bool(true)),
            (b"default", Json::Str(b"x")),
        ])];
        assert_eq!(
            message(attributes(Json::List(&required_default), AttributeRules::default())),
            "Attribute 'title' cannot have a default value when required is true"
        );

        assert_eq!(
            message(attributes(Json::Int(1), AttributeRules::default())),
            "Attributes must be an array"
        );
        assert!(
            attributes(Json::List(&[]), AttributeRules { attributes: false, ..AttributeRules::default() }).is_ok()
        );
        assert_eq!(
            message(attributes(
                Json::List(&[attribute(&[(b"key", Json::Str(b"a")), (b"type", Json::Str(b"string"))])]),
                AttributeRules { attributes: false, ..AttributeRules::default() }
            )),
            "Attributes are not supported by the current database"
        );
    }

    #[test]
    fn accepts_indexes() {
        let items = [attribute(&[
            (b"key", Json::Str(b"title")),
            (b"type", Json::Str(b"key")),
            (b"attributes", Json::List(&[Json::Str(b"title")])),
        ])];
        assert!(indexes(Json::List(&items), IndexRules::default()).is_ok());

        let with_orders = [attribute(&[
            (b"key", Json::Str(b"title_orders")),
            (b"type", Json::Str(b"key")),
            (b"attributes", Json::List(&[Json::Str(b"title"), Json::Str(b"$id")])),
            (b"orders", Json::List(&[Json::Str(b"ASC"), Json::Null])),
        ])];
        assert!(indexes(Json::List(&with_orders), IndexRules::default()).is_ok());
    }

    #[test]
    fn refuses_indexes() {
        let no_attributes = [attribute(&[(b"key", Json::Str(b"title")), (b"type", Json::Str(b"key"))])];
        assert_eq!(
            message(indexes(Json::List(&no_attributes), IndexRules::default())),
            "Index at position 0 is missing required field 'attributes' (must be an array)"
        );

        let bad_type = [attribute(&[
            (b"key", Json::Str(b"title")),
            (b"type", Json::Str(b"hash")),
            (b"attributes", Json::List(&[Json::Str(b"title")])),
        ])];
        assert_eq!(
            message(indexes(Json::List(&bad_type), IndexRules::default())),
            "Invalid type for index 'title': hash"
        );

        let empty = [attribute(&[
            (b"key", Json::Str(b"title")),
            (b"type", Json::Str(b"key")),
            (b"attributes", Json::List(&[])),
        ])];
        assert_eq!(
            message(indexes(Json::List(&empty), IndexRules::default())),
            "Index 'title' must have at least one attribute"
        );

        let bad_order = [attribute(&[
            (b"key", Json::Str(b"title")),
            (b"type", Json::Str(b"key")),
            (b"attributes", Json::List(&[Json::Str(b"title")])),
            (b"orders", Json::List(&[Json::Str(b"UP")])),
        ])];
        assert_eq!(
            message(indexes(Json::List(&bad_order), IndexRules::default())),
            "Invalid order 'UP' in index 'title'. Must be 'ASC' or 'DESC'"
        );

        let bad_length = [attribute(&[
            (b"key", Json::Str(b"title")),
            (b"type", Json::Str(b"key")),
            (b"attributes", Json::List(&[Json::Str(b"title")])),
            (b"lengths", Json::List(&[Json::Int(-1)])),
        ])];
        assert_eq!(
            message(indexes(Json::List(&bad_length), IndexRules::default())),
            "Invalid length in index 'title': must be a non-negative integer or null"
        );
    }
}