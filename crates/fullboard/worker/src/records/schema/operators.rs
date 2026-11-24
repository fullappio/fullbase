use std::{borrow::Cow, cmp::Ordering, collections::HashSet};

use chrono::{SecondsFormat, TimeDelta};
use serde::Deserialize;
use serde_json::{Map, Value};

use super::{Attribute, Problem, parse_timestamp, validate_fields};
use crate::{databases::Family, records::numbers::Domain};

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Method {
    Increment,
    Decrement,
    Multiply,
    Divide,
    Modulo,
    Power,
    ArrayAppend,
    ArrayPrepend,
    ArrayInsert,
    ArrayRemove,
    ArrayUnique,
    ArrayIntersect,
    ArrayDiff,
    ArrayFilter,
    StringConcat,
    StringReplace,
    Toggle,
    DateAddDays,
    DateSubDays,
    DateSetNow,
}

fn encoded(value: &Value) -> Option<(Method, Cow<'_, Value>)> {
    let value = match value {
        Value::Object(_) => Cow::Borrowed(value),
        Value::String(text) if text.trim_start().starts_with('{') => Cow::Owned(serde_json::from_str(text).ok()?),
        _ => return None,
    };
    let name = value.get("method")?.as_str()?;
    let method = Method::deserialize(serde::de::value::StrDeserializer::<serde::de::value::Error>::new(name)).ok()?;
    Some((method, value))
}

pub(in crate::records) fn has_mutation(value: &Value) -> bool {
    encoded(value).is_some() || nested_mutation(value)
}

fn nested_mutation(value: &Value) -> bool {
    match value {
        Value::Object(fields) => fields.iter().any(|(key, value)| !key.starts_with('$') && has_mutation(value)),
        // Appwrite only parses an operator at a named key. Array elements can themselves contain named fields.
        Value::Array(items) => items.iter().any(nested_mutation),
        _ => false,
    }
}

// Appwrite parses an operator at every named field of a nested object or array. Utopia then extracts
// operators only at the document level, so a nested Operator reaches the adapter as a PHP object and
// json_encode() writes `{}`. Reproduce that observable result instead of evaluating the operator.
pub(in crate::records) fn parse_nested_fields(
    attributes: &[Attribute],
    changes: &mut Map<String, Value>,
) -> Result<(), Problem> {
    for (field, value) in changes.iter_mut().filter(|(field, _)| !field.starts_with('$')) {
        if attributes.iter().any(|attribute| attribute.kind == "relationship" && attribute.key == *field) {
            continue;
        }
        parse_nested_operators(value, attributes)?;
    }
    Ok(())
}

fn parse_nested_operators(value: &mut Value, attributes: &[Attribute]) -> Result<(), Problem> {
    match value {
        Value::Array(items) => {
            // A list element is not a named field, so it is never an operator itself.
            for item in items {
                parse_nested_operators(item, attributes)?;
            }
        }
        Value::Object(fields) => {
            for (field, value) in fields.iter_mut() {
                if field.starts_with('$')
                    || attributes.iter().any(|attribute| attribute.kind == "relationship" && attribute.key == *field)
                {
                    continue;
                }
                let Some((method, raw)) = encoded(value) else {
                    parse_nested_operators(value, attributes)?;
                    continue;
                };
                let operation = Operator { method, name: raw["method"].as_str().expect("recognized method"), field };
                if let Some(attribute_name) =
                    raw.get("attribute").filter(|value| !value.is_null() && !value.is_string())
                {
                    return Err(operation.syntax("attribute", "a string", attribute_name));
                }
                if let Some(values) = raw.get("values").filter(|value| !value.is_null() && !value.is_array()) {
                    return Err(operation.syntax("values", "an array", values));
                }
                *value = Value::Object(Map::new());
            }
        }
        _ => {}
    }
    Ok(())
}

pub(in crate::records) fn apply_operators(
    family: Family,
    attributes: &[Attribute],
    changes: &mut Map<String, Value>,
    previous: Option<&Map<String, Value>>,
    now: &str,
) -> Result<bool, Problem> {
    let usage = if previous.is_some() { Use::Unit } else { Use::Bulk };
    evaluate_patch(family, attributes, changes, previous, now, usage)
}

pub(in crate::records) fn prepare_bulk_operators(
    family: Family,
    attributes: &[Attribute],
    changes: &mut Map<String, Value>,
    now: &str,
) -> Result<bool, Problem> {
    evaluate_patch(family, attributes, changes, None, now, Use::ValidateBulk)
}

pub(in crate::records) fn apply_bulk_operators(
    family: Family,
    attributes: &[Attribute],
    changes: &mut Map<String, Value>,
    previous: &Map<String, Value>,
    now: &str,
) -> Result<(), Problem> {
    evaluate_patch(family, attributes, changes, Some(previous), now, Use::Bulk)?;
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum Use {
    Unit,
    Bulk,
    ValidateBulk,
}

fn evaluate_patch(
    family: Family,
    attributes: &[Attribute],
    changes: &mut Map<String, Value>,
    previous: Option<&Map<String, Value>>,
    now: &str,
    usage: Use,
) -> Result<bool, Problem> {
    let mut write = false;
    let mut operators = Map::new();
    let mut operator_fields = Vec::new();
    for (field, value) in changes.iter_mut().filter(|(field, _)| !field.starts_with('$')) {
        let attribute = attributes.iter().find(|attribute| attribute.key == *field);
        if attribute.is_some_and(|attribute| attribute.kind == "relationship") {
            continue;
        }
        let Some((method, raw)) = encoded(value) else {
            parse_nested_operators(value, attributes)?;
            continue;
        };
        let operation = Operator { method, name: raw["method"].as_str().expect("recognized method"), field };
        if let Some(attribute_name) = raw.get("attribute").filter(|value| !value.is_null() && !value.is_string()) {
            return Err(operation.syntax("attribute", "a string", attribute_name));
        }
        let values = match raw.get("values").filter(|value| !value.is_null()) {
            None => &[][..],
            Some(Value::Array(values)) => values,
            Some(value) => return Err(operation.syntax("values", "an array", value)),
        };
        let Some(attribute) = attribute else {
            return Err(Problem::Invalid(if family == Family::Documents {
                format!("Attribute '{field}' does not exist in collection")
            } else {
                format!("Unknown attribute: \"{field}\"")
            }));
        };
        if attribute.encrypt {
            return Err(Problem::Invalid(format!(
                "Cannot apply {} operator to encrypted attribute '{field}'",
                operation.name
            )));
        }
        let current = if usage == Use::ValidateBulk {
            &Value::Null
        } else {
            match previous {
                Some(document) => document.get(field),
                None => Some(&attribute.default),
            }
            .unwrap_or(&Value::Null)
        };
        let result = operation.evaluate(values, attribute, current, now, usage)?;
        write |= result.is_some();
        if usage == Use::ValidateBulk {
            operator_fields.push(field.clone());
            if result.is_some() {
                operators.insert(field.clone(), std::mem::take(value));
            }
        } else {
            *value = result.unwrap_or_else(|| current.clone());
        }
    }
    if usage == Use::ValidateBulk {
        for field in operator_fields {
            changes.remove(&field);
        }
        validate_fields(family, attributes, changes, None, true)?;
        changes.extend(operators);
    }
    Ok(write)
}

struct Operator<'a> {
    method: Method,
    name: &'a str,
    field: &'a str,
}

impl Operator<'_> {
    fn syntax(&self, parameter: &str, expected: &str, received: &Value) -> Problem {
        Problem::OperatorSyntax(format!(
            "Invalid operator for attribute \"{}\": Invalid operator {parameter}. Must be {expected}, got {}",
            self.field,
            value_kind(received)
        ))
    }

    fn invalid(&self, description: impl std::fmt::Display) -> Problem {
        Problem::Invalid(format!("Cannot apply {} operator: {description}", self.name))
    }

    fn wrong_target(&self, expected: &str) -> Problem {
        Problem::Invalid(format!("Cannot apply {} operator to non-{expected} field '{}'", self.name, self.field))
    }

    fn evaluate(
        &self,
        values: &[Value],
        attribute: &Attribute,
        current: &Value,
        now: &str,
        usage: Use,
    ) -> Result<Option<Value>, Problem> {
        use Method::*;
        let result = match self.method {
            Increment | Decrement | Multiply | Divide | Modulo | Power => {
                return self.numeric(values, attribute, current, usage);
            }
            ArrayAppend | ArrayPrepend | ArrayInsert | ArrayRemove | ArrayUnique | ArrayIntersect | ArrayDiff
            | ArrayFilter => {
                if !attribute.array || !(current.is_array() || current.is_null()) {
                    return Err(self.wrong_target("array"));
                }
                Value::Array(self.array(values, current.as_array().map(Vec::as_slice).unwrap_or_default(), usage)?)
            }
            StringConcat | StringReplace => {
                if attribute.array
                    || !matches!(attribute.kind.as_str(), "string" | "varchar" | "text" | "mediumtext" | "longtext")
                    || !(current.is_string() || current.is_null())
                {
                    return Err(self.wrong_target("string"));
                }
                let text = current.as_str().unwrap_or_default();
                let result = if matches!(self.method, StringConcat) {
                    let suffix = values
                        .first()
                        .and_then(Value::as_str)
                        .ok_or_else(|| self.invalid("requires a string value"))?;
                    if usage == Use::Unit
                        && let Some(maximum) = attribute.size.filter(|size| *size > 0)
                        && text.len() + suffix.len() > maximum
                    {
                        return Err(self.invalid(format!("result would exceed maximum length of {maximum} characters")));
                    }
                    format!("{text}{suffix}")
                } else {
                    let [search, replacement] = values else {
                        return Err(self.invalid("requires exactly 2 string values (search and replace)"));
                    };
                    let (Some(search), Some(replacement)) = (search.as_str(), replacement.as_str()) else {
                        return Err(self.invalid("requires exactly 2 string values (search and replace)"));
                    };
                    if !search.is_empty() && replacement.len() > search.len() {
                        let extra = replacement.len() - search.len();
                        if text.len().saturating_add(text.matches(search).count().saturating_mul(extra)) > 2_000_000 {
                            return Err(Problem::OperatorResultTooLarge);
                        }
                    }
                    if search.is_empty() { text.to_owned() } else { text.replace(search, replacement) }
                };
                Value::String(result)
            }
            Toggle => {
                if attribute.array
                    || !matches!(attribute.kind.as_str(), "bool" | "boolean")
                    || !(current.is_boolean() || current.is_null())
                {
                    return Err(self.wrong_target("boolean"));
                }
                Value::Bool(!current.as_bool().unwrap_or(false))
            }
            DateAddDays | DateSubDays | DateSetNow => {
                if attribute.array || attribute.kind != "datetime" {
                    return Err(self.wrong_target("datetime"));
                }
                if matches!(self.method, DateSetNow) {
                    Value::from(now)
                } else {
                    let days = values
                        .first()
                        .and_then(Value::as_i64)
                        .ok_or_else(|| self.invalid("requires an integer number of days"))?;
                    if current.is_null() {
                        return Ok(Some(Value::Null));
                    }
                    let date = current
                        .as_str()
                        .and_then(parse_timestamp)
                        .ok_or_else(|| self.invalid("current value is not a datetime"))?;
                    let shifted = TimeDelta::try_days(days)
                        .and_then(|span| match self.method {
                            DateAddDays => date.checked_add_signed(span),
                            _ => date.checked_sub_signed(span),
                        })
                        .ok_or_else(|| self.invalid("result is outside the datetime range"))?;
                    Value::from(shifted.to_rfc3339_opts(SecondsFormat::Millis, true))
                }
            }
        };
        Ok(Some(result))
    }

    fn numeric(
        &self,
        values: &[Value],
        attribute: &Attribute,
        current: &Value,
        usage: Use,
    ) -> Result<Option<Value>, Problem> {
        use Method::*;
        let domain = attribute.number_domain().ok_or_else(|| self.wrong_target("numeric"))?;
        let amount = values
            .first()
            .filter(|value| !value.is_null())
            .ok_or_else(|| self.invalid("value must be numeric, got NULL"))?;
        let bound = values.get(1).filter(|value| !value.is_null());
        let zero = Value::from(0);
        let current = if current.is_null() { &zero } else { current };
        let valid_result = || self.invalid("result is outside the attribute range");
        let adjust = matches!(self.method, Increment | Decrement);
        let upper = matches!(self.method, Increment | Multiply | Power);
        let lower = matches!(self.method, Decrement | Divide);
        if let Domain::Integer { min, max } = domain {
            let round = |value: &Value, rounding: fn(f64) -> f64| {
                exact_integer(value).or_else(|| finite_number(value).map(|number| rounding(number) as i128))
            };
            let delta = if adjust { round(amount, f64::round) } else { exact_integer(amount) };
            let (minimum, maximum) = (i128::from(min), i128::from(max));
            let delta = delta
                .filter(|delta| (minimum..=maximum).contains(delta))
                .ok_or_else(|| self.invalid(format!("value must be numeric, got {}", value_kind(amount))))?;
            if adjust && delta == 0 && finite_number(amount).is_some_and(|amount| amount != 0.0) {
                return Ok(None);
            }
            let threshold = bound
                .map(|bound| {
                    let parsed = match self.method {
                        Increment => round(bound, f64::floor),
                        Decrement => round(bound, f64::ceil),
                        _ => exact_integer(bound),
                    };
                    parsed.filter(|bound| (minimum..=maximum).contains(bound)).ok_or_else(|| {
                        self.invalid(format!("max/min limit must be a whole number between {min} and {max}"))
                    })
                })
                .transpose()?;
            if delta == 0 && matches!(self.method, Divide | Modulo) {
                return Err(self.invalid(if matches!(self.method, Divide) {
                    "division by zero"
                } else {
                    "modulo by zero"
                }));
            }
            if usage == Use::ValidateBulk {
                return Ok(Some(Value::Null));
            }
            let stored = exact_integer(current)
                .filter(|value| i64::try_from(*value).is_ok())
                .ok_or_else(|| self.invalid("current value is outside the attribute range"))?;
            if matches!(self.method, Divide)
                && threshold.is_some_and(|bound| {
                    let scaled = delta * bound;
                    if delta < 0 { stored > scaled } else { stored < scaled }
                })
            {
                return Ok(Some(Value::from(stored as i64)));
            }
            let result = match self.method {
                Increment => stored.checked_add(delta),
                Decrement => stored.checked_sub(delta),
                Multiply => stored.checked_mul(delta),
                Divide => stored.checked_div(delta).and_then(|quotient| {
                    if threshold.is_some() && (stored % delta).abs() * 2 >= delta.abs() {
                        quotient.checked_add(if (stored >= 0) == (delta >= 0) { 1 } else { -1 })
                    } else {
                        Some(quotient)
                    }
                }),
                Modulo => stored.checked_rem(delta),
                Power => integer_power(stored, delta),
                _ => unreachable!(),
            };
            let value = match result {
                Some(result)
                    if threshold.is_some_and(|bound| {
                        (upper && result > bound) || (matches!(self.method, Decrement) && result < bound)
                    }) =>
                {
                    stored
                }
                Some(result) => result,
                None if upper && threshold.is_some() && (stored >= 0 || delta % 2 == 0) => stored,
                None => return Err(valid_result()),
            };
            return Ok(Some(Value::from(i64::try_from(value).map_err(|_| valid_result())?)));
        }
        let non_numeric = || self.invalid("value must be numeric");
        let current_number = finite_number(current).ok_or_else(|| self.invalid("current value is not numeric"))?;
        let amount_number = finite_number(amount).ok_or_else(non_numeric)?;
        let threshold = bound.map(|bound| finite_number(bound).ok_or_else(non_numeric)).transpose()?;
        if let Domain::Float { min, max } = domain
            && (!(min..=max).contains(&amount_number) || threshold.is_some_and(|bound| !(min..=max).contains(&bound)))
        {
            return Err(self.invalid("value must be numeric and within the attribute range"));
        }
        if amount_number == 0.0 && matches!(self.method, Divide | Modulo) {
            return Err(self.invalid(if matches!(self.method, Divide) {
                "division by zero"
            } else {
                "modulo by zero"
            }));
        }
        if usage == Use::ValidateBulk {
            return Ok(Some(Value::Null));
        }
        let result = match self.method {
            Increment => current_number + amount_number,
            Decrement => current_number - amount_number,
            Multiply => current_number * amount_number,
            Divide => current_number / amount_number,
            Modulo => current_number % amount_number,
            Power => current_number.powf(amount_number),
            _ => unreachable!(),
        };
        if threshold.is_some_and(|bound| (upper && (result > bound || result.is_nan())) || (lower && result < bound)) {
            return Ok(Some(current.clone()));
        }
        Ok(Some(Value::Number(serde_json::Number::from_f64(result).ok_or_else(valid_result)?)))
    }

    fn array(&self, values: &[Value], current: &[Value], usage: Use) -> Result<Vec<Value>, Problem> {
        use Method::*;
        const LIMIT: usize = 10_000;
        if matches!(self.method, ArrayAppend | ArrayPrepend | ArrayRemove | ArrayIntersect | ArrayDiff) {
            let count =
                values.first().and_then(Value::as_array).map_or(values.len(), |items| values.len().max(items.len()));
            if count > LIMIT {
                return Err(Problem::Invalid(format!(
                    "Array size {count} exceeds maximum allowed size of {LIMIT} for array operations"
                )));
            }
        }
        Ok(match self.method {
            ArrayAppend => current.iter().chain(values).cloned().collect(),
            ArrayPrepend => values.iter().chain(current).cloned().collect(),
            ArrayInsert => {
                let [index, value] = values else {
                    return Err(self.invalid("requires exactly 2 values (index and value)"));
                };
                let index = index.as_u64().ok_or_else(|| self.invalid("index must be a non-negative integer"))?;
                if usage == Use::Unit && index > current.len() as u64 {
                    return Err(
                        self.invalid(format!("index {index} is out of bounds for array of length {}", current.len()))
                    );
                }
                let mut array = current.to_vec();
                array.insert(index.min(current.len() as u64) as usize, value.clone());
                array
            }
            ArrayRemove => {
                let remove = values.first().ok_or_else(|| self.invalid("requires a value to remove"))?;
                current.iter().filter(|value| !equal(value, remove)).cloned().collect()
            }
            ArrayUnique => {
                let mut seen = HashSet::new();
                current.iter().filter(|value| seen.insert(array_key(value))).cloned().collect()
            }
            ArrayIntersect | ArrayDiff => {
                if values.is_empty() && matches!(self.method, ArrayIntersect) {
                    return Err(self.invalid("requires a non-empty array value"));
                }
                let expected = matches!(self.method, ArrayIntersect);
                let keys: HashSet<_> = values.iter().map(array_key).collect();
                current.iter().filter(|value| keys.contains(&array_key(value)) == expected).cloned().collect()
            }
            ArrayFilter => {
                const CONDITIONS: &str =
                    "equal, notEqual, greaterThan, greaterThanEqual, lessThan, lessThanEqual, isNull, isNotNull";
                if !(1..=2).contains(&values.len()) {
                    return Err(self.invalid("requires 1 or 2 values (condition and optional comparison value)"));
                }
                let condition = values[0].as_str().ok_or_else(|| self.invalid("condition must be a string"))?;
                let comparison = values.get(1).unwrap_or(&Value::Null);
                if !CONDITIONS.split(", ").any(|valid| condition == valid) {
                    return Err(Problem::Invalid(format!(
                        "Invalid array filter condition '{condition}'. Must be one of: {CONDITIONS}"
                    )));
                }
                current
                    .iter()
                    .filter(|value| match condition {
                        "equal" => equal(value, comparison),
                        "notEqual" => !equal(value, comparison),
                        "isNull" => value.is_null(),
                        "isNotNull" => !value.is_null(),
                        _ => {
                            let order =
                                if let (Some(left), Some(right)) = (exact_integer(value), exact_integer(comparison)) {
                                    Some(left.cmp(&right))
                                } else {
                                    finite_number(value)
                                        .zip(finite_number(comparison))
                                        .and_then(|(left, right)| left.partial_cmp(&right))
                                };
                            order.is_some_and(|order| match condition {
                                "greaterThan" => order == Ordering::Greater,
                                "greaterThanEqual" => order != Ordering::Less,
                                "lessThan" => order == Ordering::Less,
                                _ => order != Ordering::Greater,
                            })
                        }
                    })
                    .cloned()
                    .collect()
            }
            _ => unreachable!(),
        })
    }
}

fn value_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "NULL",
        Value::Bool(_) => "boolean",
        Value::Number(number) if number.is_f64() => "double",
        Value::Number(_) => "integer",
        Value::String(_) => "string",
        Value::Array(_) | Value::Object(_) => "array",
    }
}

fn finite_number(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| value.as_str()?.trim().parse().ok()).filter(|number| number.is_finite())
}

fn exact_integer(value: &Value) -> Option<i128> {
    value
        .as_i64()
        .map(i128::from)
        .or_else(|| value.as_u64().map(i128::from))
        .or_else(|| value.as_str()?.trim().parse::<i128>().ok())
        .or_else(|| {
            let number = finite_number(value)?;
            (number.fract() == 0.0 && number > i128::MIN as f64 && number < i128::MAX as f64).then_some(number as i128)
        })
}

fn integer_power(base: i128, exponent: i128) -> Option<i128> {
    if exponent < 0 {
        return None;
    }
    match base {
        0 if exponent > 0 => Some(0),
        1 => Some(1),
        -1 => Some(if exponent % 2 == 0 { 1 } else { -1 }),
        _ => u32::try_from(exponent).ok().and_then(|exponent| base.checked_pow(exponent)),
    }
}

fn equal(left: &Value, right: &Value) -> bool {
    array_key(left) == array_key(right)
}

fn array_key(value: &Value) -> String {
    if value.is_number()
        && let Some(integer) = exact_integer(value)
    {
        integer.to_string()
    } else {
        value.to_string()
    }
}
