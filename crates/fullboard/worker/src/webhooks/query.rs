//! List query evaluation for `/v1/webhooks`.
//!
//! The reference validates queries against the `Webhooks` collection and runs
//! them in the database. Webhooks are few per project, so this port loads the
//! project's rows, evaluates the same filter and order vocabulary in memory, and
//! pages them. Unsupported syntax is rejected with the same 400 the query
//! validator produces.

use std::cmp::Ordering;

use serde::Deserialize;
use serde_json::{Map, Value};
use worker::{Request, Response, Result};

use crate::http;

const MAX_QUERIES: usize = 100;
const MAX_QUERY_LENGTH: usize = 4096;
const MAX_VALUES: usize = 100;
const MAX_LIMIT: usize = 5000;
const DEFAULT_LIMIT: usize = 25;

const FIELDS: &[&str] = &[
    "name",
    "url",
    "authUsername",
    "tls",
    "events",
    "enabled",
    "logs",
    "attempts",
    "$id",
    "$createdAt",
    "$updatedAt",
    "$sequence",
];

pub(super) struct Row {
    pub sequence: i64,
    pub model: Map<String, Value>,
}

struct Wire {
    method: String,
    attribute: String,
    values: Vec<Value>,
}

#[derive(Deserialize)]
struct RawWire {
    method: String,
    #[serde(default)]
    attribute: String,
    #[serde(default)]
    values: Vec<Value>,
}

struct Filter {
    method: String,
    attribute: String,
    values: Vec<Value>,
}

struct Order {
    attribute: String,
    descending: bool,
}

struct Cursor {
    id: String,
    before: bool,
}

pub(super) struct List {
    limit: usize,
    offset: usize,
    include_total: bool,
    order: Vec<Order>,
    filters: Vec<Filter>,
    cursor: Option<Cursor>,
}

fn invalid() -> Result<Response> {
    http::error(400, "general_query_invalid", "Invalid query")
}

fn integer(values: &[Value]) -> Option<i64> {
    let [value] = values else { return None };
    value
        .as_i64()
        .or_else(|| value.as_u64().and_then(|value| i64::try_from(value).ok()))
        .or_else(|| value.as_f64().filter(|value| value.fract() == 0.0).map(|value| value as i64))
}

fn boolean(value: &str) -> Option<bool> {
    match value {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}

fn field(name: &str) -> Option<&'static str> {
    FIELDS.iter().copied().find(|field| *field == name)
}

fn array_field(name: &str) -> bool {
    name == "events"
}

pub(super) fn parse(request: &Request) -> Result<std::result::Result<List, Response>> {
    let url = request.url()?;
    let mut list = List {
        limit: DEFAULT_LIMIT,
        offset: 0,
        include_total: true,
        order: Vec::new(),
        filters: Vec::new(),
        cursor: None,
    };
    let mut count = 0;
    let mut limit_set = false;
    let mut offset_set = false;
    for (key, value) in url.query_pairs() {
        let value = value.as_ref();
        match key.as_ref() {
            "total" => match boolean(value) {
                Some(total) => list.include_total = total,
                None => return Ok(Err(invalid()?)),
            },
            "limit" | "offset" => {
                let Some(parsed) = value.parse::<usize>().ok() else { return Ok(Err(invalid()?)) };
                if key == "limit" && !limit_set {
                    list.limit = parsed.clamp(1, MAX_LIMIT);
                    limit_set = true;
                } else if key == "offset" && !offset_set {
                    list.offset = parsed;
                    offset_set = true;
                }
            }
            name if name == "queries" || (name.starts_with("queries[") && name.ends_with(']')) => {
                count += 1;
                if count > MAX_QUERIES || value.len() > MAX_QUERY_LENGTH {
                    return Ok(Err(invalid()?));
                }
                let Ok(wire) = serde_json::from_str::<RawWire>(value) else { return Ok(Err(invalid()?)) };
                let wire = Wire { method: wire.method, attribute: wire.attribute, values: wire.values };
                match apply(&mut list, wire, &mut limit_set, &mut offset_set) {
                    Ok(()) => (),
                    Err(()) => return Ok(Err(invalid()?)),
                }
            }
            _ => (),
        }
    }
    if list.order.is_empty() {
        list.order.push(Order { attribute: "$sequence".to_owned(), descending: false });
    }
    if list.order.len() > 16 {
        return Ok(Err(invalid()?));
    }
    if list.cursor.is_some() && list.offset != 0 {
        return Ok(Err(invalid()?));
    }
    Ok(Ok(list))
}

fn apply(list: &mut List, wire: Wire, limit_set: &mut bool, offset_set: &mut bool) -> std::result::Result<(), ()> {
    match wire.method.as_str() {
        "limit" => {
            let limit = integer(&wire.values).ok_or(())?;
            if !(1..=MAX_LIMIT as i64).contains(&limit) {
                return Err(());
            }
            if !*limit_set {
                list.limit = limit as usize;
                *limit_set = true;
            }
        }
        "offset" => {
            let offset = integer(&wire.values).ok_or(())?;
            if offset < 0 {
                return Err(());
            }
            if !*offset_set {
                list.offset = offset as usize;
                *offset_set = true;
            }
        }
        "orderAsc" | "orderDesc" => {
            let attribute = if wire.attribute.is_empty() { "$sequence" } else { wire.attribute.as_str() };
            field(attribute).ok_or(())?;
            if array_field(attribute) {
                return Err(());
            }
            list.order.push(Order { attribute: attribute.to_owned(), descending: wire.method == "orderDesc" });
        }
        "cursorAfter" | "cursorBefore" => {
            let [Value::String(id)] = wire.values.as_slice() else { return Err(()) };
            if !crate::databases::valid_id(id) {
                return Err(());
            }
            if list.cursor.is_none() {
                list.cursor = Some(Cursor { id: id.clone(), before: wire.method == "cursorBefore" });
            }
        }
        "select" => return Err(()),
        "equal" | "notEqual" | "lessThan" | "lessThanEqual" | "greaterThan" | "greaterThanEqual" | "contains"
        | "notContains" | "startsWith" | "endsWith" | "isNull" | "isNotNull" | "containsAny" | "containsAll" => {
            field(&wire.attribute).ok_or(())?;
            if wire.values.len() > MAX_VALUES {
                return Err(());
            }
            if matches!(wire.method.as_str(), "isNull" | "isNotNull") {
                if !wire.values.is_empty() {
                    return Err(());
                }
            } else if wire.values.is_empty() {
                return Err(());
            }
            list.filters.push(Filter { method: wire.method, attribute: wire.attribute, values: wire.values });
        }
        _ => return Err(()),
    }
    Ok(())
}

fn value_of(row: &Row, attribute: &str) -> Option<Value> {
    if attribute == "$sequence" {
        return Some(Value::from(row.sequence));
    }
    row.model.get(attribute).cloned()
}

fn compare(left: &Value, right: &Value) -> Option<Ordering> {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => left.as_f64()?.partial_cmp(&right.as_f64()?),
        (Value::String(left), Value::String(right)) => Some(left.cmp(right)),
        (Value::Bool(left), Value::Bool(right)) => Some(left.cmp(right)),
        (Value::Array(left), Value::Array(right)) => {
            Some(serde_json::to_string(left).ok()?.cmp(&serde_json::to_string(right).ok()?))
        }
        _ => None,
    }
}

fn same(left: &Value, right: &Value) -> bool {
    if left == right {
        return true;
    }
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => match (left.as_f64(), right.as_f64()) {
            (Some(left), Some(right)) => left == right,
            _ => false,
        },
        (Value::Bool(left), Value::String(right)) | (Value::String(right), Value::Bool(left)) => {
            boolean(right).is_some_and(|right| right == *left)
        }
        _ => false,
    }
}

fn text(value: &Value) -> Option<&str> {
    value.as_str()
}

fn elements(value: &Value) -> Vec<&Value> {
    value.as_array().map_or_else(|| vec![value], |values| values.iter().collect())
}

fn required_text(filter: &Filter) -> std::result::Result<&str, ()> {
    text(filter.values.first().ok_or(())?).ok_or(())
}

fn matches(filter: &Filter, value: Option<&Value>) -> std::result::Result<bool, ()> {
    if matches!(filter.method.as_str(), "isNull") {
        return Ok(value.is_none_or(Value::is_null));
    }
    if matches!(filter.method.as_str(), "isNotNull") {
        return Ok(value.is_some_and(|value| !value.is_null()));
    }
    let Some(value) = value else { return Ok(false) };
    match filter.method.as_str() {
        "equal" => Ok(elements(value).iter().any(|item| filter.values.iter().any(|value| same(item, value)))),
        "notEqual" => Ok(!elements(value).iter().any(|item| filter.values.iter().any(|value| same(item, value)))),
        "contains" => {
            let needle = required_text(filter)?;
            if value.is_array() {
                Ok(elements(value).iter().any(|item| text(item).is_some_and(|item| item.contains(needle))))
            } else {
                Ok(text(value).is_some_and(|value| value.contains(needle)))
            }
        }
        "notContains" => {
            let needle = required_text(filter)?;
            Ok(!elements(value).iter().any(|item| text(item).is_some_and(|item| item.contains(needle))))
        }
        "startsWith" => {
            let needle = required_text(filter)?;
            Ok(text(value).is_some_and(|value| value.starts_with(needle)))
        }
        "endsWith" => {
            let needle = required_text(filter)?;
            Ok(text(value).is_some_and(|value| value.ends_with(needle)))
        }
        "containsAny" => Ok(elements(value).iter().any(|item| filter.values.iter().any(|needle| same(item, needle)))),
        "containsAll" => Ok(filter.values.iter().all(|needle| elements(value).iter().any(|item| same(item, needle)))),
        "lessThan" | "lessThanEqual" | "greaterThan" | "greaterThanEqual" => {
            let Some(needle) = filter.values.first() else { return Ok(false) };
            let Some(ordering) = compare(value, needle) else { return Ok(false) };
            Ok(match filter.method.as_str() {
                "lessThan" => ordering == Ordering::Less,
                "lessThanEqual" => ordering != Ordering::Greater,
                "greaterThan" => ordering == Ordering::Greater,
                _ => ordering != Ordering::Less,
            })
        }
        _ => Err(()),
    }
}

fn sort_value(row: &Row, attribute: &str) -> Value {
    if attribute == "$sequence" {
        return Value::from(row.sequence);
    }
    row.model.get(attribute).cloned().unwrap_or(Value::Null)
}

fn compare_rows(left: &Row, right: &Row, order: &[Order]) -> Ordering {
    for item in order {
        let ordering = match (sort_value(left, &item.attribute), sort_value(right, &item.attribute)) {
            (Value::Null, Value::Null) => Ordering::Equal,
            (Value::Null, _) => Ordering::Less,
            (_, Value::Null) => Ordering::Greater,
            (left, right) => compare(&left, &right).unwrap_or(Ordering::Equal),
        };
        if ordering != Ordering::Equal {
            return if item.descending { ordering.reverse() } else { ordering };
        }
    }
    // Reference `addTieBreaks()`: append `$sequence`, descending only when the
    // leading order is `$createdAt`/`$updatedAt` and descending.
    let descending = order
        .first()
        .is_some_and(|item| item.descending && matches!(item.attribute.as_str(), "$createdAt" | "$updatedAt"));
    let ordering = left.sequence.cmp(&right.sequence);
    if ordering != Ordering::Equal {
        return if descending { ordering.reverse() } else { ordering };
    }
    let ordering = match (left.model.get("$id"), right.model.get("$id")) {
        (Some(Value::String(left)), Some(Value::String(right))) => left.cmp(right),
        _ => Ordering::Equal,
    };
    if descending { ordering.reverse() } else { ordering }
}

pub(super) fn evaluate(list: &List, mut rows: Vec<Row>) -> Result<std::result::Result<(u32, Vec<Row>), Response>> {
    if let Some(cursor) = &list.cursor
        && !rows.iter().any(|row| row.model.get("$id") == Some(&Value::String(cursor.id.clone())))
    {
        return Ok(Err(http::error(
            400,
            "general_cursor_not_found",
            &format!("Webhook '{}' for the 'cursor' value not found.", cursor.id),
        )?));
    }
    let mut filtered = Vec::with_capacity(rows.len());
    for row in rows.drain(..) {
        let mut accepted = true;
        for filter in &list.filters {
            match matches(filter, value_of(&row, &filter.attribute).as_ref()) {
                Ok(true) => (),
                Ok(false) => {
                    accepted = false;
                    break;
                }
                Err(()) => return Ok(Err(invalid()?)),
            }
        }
        if accepted {
            filtered.push(row);
        }
    }
    let total = if list.include_total { filtered.len().min(MAX_LIMIT) as u32 } else { 0 };
    filtered.sort_by(|left, right| compare_rows(left, right, &list.order));
    let mut page = if let Some(cursor) = &list.cursor {
        let Some(index) =
            filtered.iter().position(|row| row.model.get("$id") == Some(&Value::String(cursor.id.clone())))
        else {
            // The row exists in the project but does not match the filters.
            return Ok(Ok((total, Vec::new())));
        };
        if cursor.before {
            filtered.truncate(index);
            filtered
        } else {
            filtered.split_off(index + 1)
        }
    } else {
        filtered
    };
    if let Some(cursor) = &list.cursor
        && cursor.before
    {
        let start = page.len().saturating_sub(list.limit);
        page = page.split_off(start);
    } else {
        page = page.into_iter().skip(list.offset).take(list.limit).collect();
    }
    Ok(Ok((total, page)))
}
