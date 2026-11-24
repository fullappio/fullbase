//! A decoded JSON value as the validators that read request bodies see it.
//!
//! PHP decodes a request body with `json_decode($body, true)`, so an object becomes an array
//! with string keys, an empty object becomes an empty array, and a list an array with keys
//! `0..n-1`. [`Json`] keeps the two array shapes apart, because the validators distinguish a
//! list (`array_is_list()`) from a map without inventing an object type the API does not have.

use crate::{Input, Number};

/// A decoded JSON value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Json<'a> {
    /// `null`.
    Null,
    /// A `bool`.
    Bool(bool),
    /// An `int`.
    Int(i64),
    /// A `float`.
    Float(f64),
    /// A `string`, as bytes.
    Str(&'a [u8]),
    /// A JSON array, as the PHP list `json_decode()` makes of it.
    List(&'a [Json<'a>]),
    /// A JSON object, as the PHP array of its keys `json_decode()` makes of it.
    Map(&'a [(&'a [u8], Json<'a>)]),
}

impl<'a> Json<'a> {
    /// `$value === null`.
    pub fn is_null(self) -> bool {
        matches!(self, Json::Null)
    }

    /// `is_array($value)`.
    pub fn is_array(self) -> bool {
        matches!(self, Json::List(_) | Json::Map(_))
    }

    /// `array_is_list($value)`: only a [`Json::List`] is one.
    pub fn is_list(self) -> bool {
        matches!(self, Json::List(_))
    }

    /// `count($value)` for an array, `0` for anything else.
    pub fn len(self) -> usize {
        match self {
            Json::List(values) => values.len(),
            Json::Map(entries) => entries.len(),
            _ => 0,
        }
    }

    /// PHP `empty($value)`: `null`, `false`, `0`, `0.0`, `''`, `'0'` and an empty array.
    pub fn is_empty(self) -> bool {
        match self {
            Json::Null | Json::Bool(false) => true,
            Json::Int(value) => value == 0,
            Json::Float(value) => value == 0.0,
            Json::Str(value) => value.is_empty() || value == b"0",
            Json::List(values) => values.is_empty(),
            Json::Map(entries) => entries.is_empty(),
            Json::Bool(true) => false,
        }
    }

    /// Whether the value is an array with no elements, which `json_decode()` gives for `[]`
    /// and `{}`.
    pub fn is_empty_array(self) -> bool {
        match self {
            Json::List(values) => values.is_empty(),
            Json::Map(entries) => entries.is_empty(),
            _ => false,
        }
    }

    /// The elements of a [`Json::List`].
    pub fn items(self) -> Option<&'a [Json<'a>]> {
        match self {
            Json::List(values) => Some(values),
            _ => None,
        }
    }

    /// The entries of a [`Json::Map`].
    pub fn entries(self) -> Option<&'a [(&'a [u8], Json<'a>)]> {
        match self {
            Json::Map(entries) => Some(entries),
            _ => None,
        }
    }

    /// `$value[$key]` of a map, `None` when absent.
    pub fn get(self, key: &[u8]) -> Option<Json<'a>> {
        self.entries()?.iter().find(|(name, _)| *name == key).map(|(_, value)| *value)
    }

    /// `isset($value[$key])`: present and not `null`.
    pub fn has(self, key: &[u8]) -> bool {
        self.get(key).is_some_and(|value| !value.is_null())
    }

    /// The string, if it is one.
    pub fn as_str(self) -> Option<&'a [u8]> {
        match self {
            Json::Str(value) => Some(value),
            _ => None,
        }
    }

    /// The int, if it is one.
    pub fn as_int(self) -> Option<i64> {
        match self {
            Json::Int(value) => Some(value),
            _ => None,
        }
    }

    /// The number as a float, as PHP's `(float)` cast of an int or a float.
    pub fn as_f64(self) -> Option<f64> {
        match self {
            Json::Int(value) => Some(value as f64),
            Json::Float(value) => Some(value),
            _ => None,
        }
    }

    /// The bool, if it is one.
    pub fn as_bool(self) -> Option<bool> {
        match self {
            Json::Bool(value) => Some(value),
            _ => None,
        }
    }

    /// `is_numeric($value)`.
    pub fn is_numeric(self) -> bool {
        self.numeric().is_some()
    }

    /// `is_numeric($value) ? $value + 0 : null`.
    pub fn numeric(self) -> Option<Number> {
        match self {
            Json::Int(value) => Some(Number::Int(value)),
            Json::Float(value) => Some(Number::Float(value)),
            Json::Str(value) => php_std::value::numeric_bytes_ex(value).map(|(number, _)| number),
            _ => None,
        }
    }

    /// The value as the leaf validators take it.
    pub fn input(self) -> Input<'a> {
        match self {
            Json::Null => Input::Null,
            Json::Bool(value) => Input::Bool(value),
            Json::Int(value) => Input::Int(value),
            Json::Float(value) => Input::Float(value),
            Json::Str(value) => Input::Str(value),
            Json::List(_) | Json::Map(_) => Input::Other,
        }
    }

    /// PHP `gettype()`: `NULL`, `boolean`, `integer`, `double`, `string`, `array`.
    pub fn type_name(self) -> &'static str {
        match self {
            Json::Null => "NULL",
            Json::Bool(_) => "boolean",
            Json::Int(_) => "integer",
            Json::Float(_) => "double",
            Json::Str(_) => "string",
            Json::List(_) | Json::Map(_) => "array",
        }
    }

    /// PHP `get_debug_type()`: `null`, `bool`, `int`, `float`, `string`, `array`.
    pub fn debug_type(self) -> &'static str {
        match self {
            Json::Null => "null",
            Json::Bool(_) => "bool",
            Json::Int(_) => "int",
            Json::Float(_) => "float",
            Json::Str(_) => "string",
            Json::List(_) | Json::Map(_) => "array",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes() {
        let entries = [(b"key".as_slice(), Json::Str(b"value"))];
        let map = Json::Map(&entries);
        assert!(map.is_array() && !map.is_list());
        assert_eq!(map.len(), 1);
        assert_eq!(map.get(b"key"), Some(Json::Str(b"value")));
        assert_eq!(map.get(b"other"), None);
        assert!(map.has(b"key"));

        let items = [Json::Int(1), Json::Int(2)];
        let list = Json::List(&items);
        assert!(list.is_array() && list.is_list());
        assert_eq!(list.items().map(<[Json<'_>]>::len), Some(2));
        assert_eq!(list.entries(), None);
    }

    #[test]
    fn php_semantics() {
        assert!(Json::Null.is_empty() && Json::Bool(false).is_empty() && Json::Int(0).is_empty());
        assert!(Json::Float(0.0).is_empty() && Json::Str(b"").is_empty() && Json::Str(b"0").is_empty());
        assert!(!Json::Str(b"0.0").is_empty() && !Json::Bool(true).is_empty());
        assert!(!Json::Int(1).is_empty());

        assert_eq!(Json::Int(3).numeric(), Some(Number::Int(3)));
        assert_eq!(Json::Str(b" 3 ").numeric(), Some(Number::Int(3)));
        assert_eq!(Json::Str(b"3x").numeric(), None);
        assert_eq!(Json::Str(b"1e3").numeric(), Some(Number::Float(1000.0)));
        assert!(!Json::Bool(true).is_numeric());

        assert_eq!(Json::Null.type_name(), "NULL");
        assert_eq!(Json::Float(1.5).type_name(), "double");
        assert_eq!(Json::Float(1.5).debug_type(), "float");
        assert_eq!(Json::List(&[]).debug_type(), "array");
        assert_eq!(Json::Map(&entries()).debug_type(), "array");
    }

    fn entries() -> [(&'static [u8], Json<'static>); 0] {
        []
    }

    #[test]
    fn isset_skips_null() {
        let entries = [(b"a".as_slice(), Json::Null), (b"b".as_slice(), Json::Int(1))];
        let map = Json::Map(&entries);
        assert!(!map.has(b"a") && map.has(b"b"));
        assert_eq!(map.get(b"a"), Some(Json::Null));
    }
}
