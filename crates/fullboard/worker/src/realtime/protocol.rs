use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
};
use worker::Url;

pub const ACTIONS: &[&str] = &["create", "update", "upsert", "delete"];
pub const MAX_CHANNELS: usize = 100;
const MAX_QUERIES: usize = 100;
const MAX_SUBSCRIPTIONS: usize = 100;
const MAX_QUERY_BYTES: usize = 4096;
const MAX_CHANNEL_BYTES: usize = 512;

#[derive(Deserialize)]
pub struct Frame {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub data: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Add {
    pub subscription_id: Option<String>,
    pub channels: Vec<String>,
    #[serde(default)]
    pub queries: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Remove {
    pub subscription_id: String,
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct Subscription {
    pub id: String,
    pub from: String,
    pub raw_channels: Vec<String>,
    pub channels: Vec<String>,
    pub queries: Vec<String>,
    filters: Vec<Query>,
    count: usize,
}

impl Subscription {
    pub fn new(id: String, raw: Vec<String>, queries: Vec<String>, user: &str, from: &str) -> Result<Self, Error> {
        let channels = channels(&raw, user)?;
        let mut count = 0;
        let filters = queries
            .iter()
            .map(|query| Query::parse(&Value::String(query.clone()), &mut count, 0))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { id, from: from.to_owned(), raw_channels: raw, channels, queries, filters, count })
    }

    pub fn matches(&self, id: u64, channels: &[String], payload: &Value) -> bool {
        id > cursor(&self.from)
            && self.channels.iter().any(|channel| channels.contains(channel))
            && self.filters_match(payload)
    }

    /// Whether the subscription's queries accept a payload. The console tail
    /// reuses them against the compact metadata, as the reference does.
    pub fn filters_match(&self, payload: &Value) -> bool {
        self.filters.iter().any(|query| query.method == Operator::Select)
            || self.filters.iter().all(|query| query.matches(payload))
    }

    /// Whether this subscription tails `project`. The reference keys tails
    /// outside the subscription tree; here the compact channel is normalized
    /// and stored with the subscription, so `unsubscribe` and re-subscribe
    /// additivity apply to it unchanged.
    pub fn tails(&self, project: &str) -> bool {
        self.channels.iter().any(|channel| super::tail::project(channel) == Some(project))
    }
}

pub fn cursor(value: &str) -> u64 {
    value.parse().unwrap_or(0)
}

pub fn limits(subscriptions: &[Subscription]) -> Result<(), Error> {
    if subscriptions.len() > MAX_SUBSCRIPTIONS
        || subscriptions.iter().map(|entry| entry.channels.len()).sum::<usize>() > MAX_CHANNELS
        || subscriptions.iter().map(|entry| entry.count).sum::<usize>() > MAX_QUERIES
    {
        return Err(Error::invalid("Connection subscription, channel or query limit exceeded."));
    }
    Ok(())
}

pub fn channels(channels: &[String], user: &str) -> Result<Vec<String>, Error> {
    let mut normalized = Vec::new();
    let mut account = Vec::new();
    let mut seen = BTreeSet::new();
    for channel in channels {
        if channel.is_empty()
            || channel.len() > MAX_CHANNEL_BYTES
            || !channel
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b'*' | b':'))
        {
            return Err(Error::invalid("Invalid channel name."));
        }
        let mut insert = |name: String| {
            if seen.insert(name.clone()) {
                normalized.push(name);
            }
        };
        if channel == "account" {
            insert(channel.clone());
            if !user.is_empty() {
                account.push(format!("account.{user}"));
            }
        } else if let Some(action) = channel.strip_prefix("account.") {
            if ACTIONS.contains(&action) {
                if user.is_empty() {
                    insert(channel.clone());
                } else {
                    account.push(format!("account.{user}.{action}"));
                }
            }
        } else {
            insert(channel.clone());
        }
    }
    normalized.extend(account.into_iter().filter(|channel| seen.insert(channel.clone())));
    Ok(normalized)
}

pub fn url_subscriptions(
    url: &Url,
    user: &str,
) -> Result<(Vec<String>, BTreeMap<usize, (Vec<String>, Vec<String>)>), Error> {
    let query = url.query_pairs().collect::<Vec<_>>();
    let mut entries = BTreeMap::new();
    let mut requested = Vec::new();
    for (name, value) in &query {
        if name == "channels" {
            return Err(Error::policy("channels is not a valid array."));
        }
        if indexed(name, "channels").is_some() {
            requested.push(value.to_string());
        }
    }
    if requested.len() > MAX_CHANNELS {
        return Err(Error::policy("channels must contain at most 100 channels."));
    }
    let normalized = channels(&requested, user)?;
    for raw in requested {
        if channels(std::slice::from_ref(&raw), user)?.is_empty() {
            continue;
        }
        let param = raw.replace('.', "_");
        let mut slots = query_slots(&query, &param)?;
        if slots.is_empty() {
            slots.insert(0, vec![r#"{"method":"select","values":["*"]}"#.to_owned()]);
        }
        for (index, queries) in slots {
            let slot: &mut (Vec<String>, Vec<String>) = entries.entry(index).or_default();
            if !slot.0.contains(&raw) {
                slot.0.push(raw.clone());
            }
            if slot.1.is_empty() {
                slot.1 = queries;
            }
        }
    }
    Ok((normalized, entries))
}

fn query_slots(
    query: &[(std::borrow::Cow<'_, str>, std::borrow::Cow<'_, str>)],
    base: &str,
) -> Result<BTreeMap<usize, Vec<String>>, Error> {
    let mut slots = BTreeMap::<usize, Vec<String>>::new();
    let mut next = 0;
    for (name, value) in query {
        let Some(suffix) = name.strip_prefix(base) else { continue };
        if suffix.is_empty() {
            if base != "project" {
                slots.insert(0, vec![value.to_string()]);
            }
            continue;
        }
        let Some((index, nested)) = suffix.strip_prefix('[').and_then(|rest| rest.split_once(']')) else { continue };
        let index = if index.is_empty() {
            next
        } else if let Ok(index) = index.parse::<usize>() {
            index
        } else {
            continue;
        };
        next = next.max(index.saturating_add(1));
        if index >= MAX_SUBSCRIPTIONS {
            return Err(Error::policy("Connection subscription limit exceeded."));
        }
        let values = slots.entry(index).or_default();
        match nested {
            "" => *values = vec![value.to_string()],
            "[]" => values.push(value.to_string()),
            _ => {}
        }
    }
    Ok(slots)
}

fn indexed(name: &str, base: &str) -> Option<Option<usize>> {
    let slot = name.strip_prefix(base)?.strip_prefix('[')?.strip_suffix(']')?;
    if slot.is_empty() { Some(None) } else { slot.parse().ok().map(Some) }
}

#[derive(Clone, Copy, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Operator {
    Equal,
    NotEqual,
    LessThan,
    LessThanEqual,
    GreaterThan,
    GreaterThanEqual,
    IsNull,
    IsNotNull,
    And,
    Or,
    Select,
}

#[derive(Deserialize)]
struct QueryWire {
    method: Operator,
    #[serde(default)]
    attribute: String,
    #[serde(default)]
    values: Vec<Value>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Query {
    method: Operator,
    attribute: String,
    values: Vec<Value>,
    children: Vec<Query>,
}

impl Query {
    fn parse(encoded: &Value, count: &mut usize, depth: usize) -> Result<Self, Error> {
        *count += 1;
        if *count > MAX_QUERIES || depth > 12 {
            return Err(Error::invalid("Invalid query: subscription query limit exceeded."));
        }
        let decoded = match encoded {
            Value::String(text) if text.len() <= MAX_QUERY_BYTES => serde_json::from_str(text),
            Value::Object(_) => serde_json::from_value(encoded.clone()),
            _ => return Err(Error::invalid("Invalid query.")),
        };
        let Ok(QueryWire { method, attribute, values }) = decoded else {
            return Err(Error::invalid("Invalid query: method or values are not supported."));
        };
        if values.len() > MAX_QUERIES
            || attribute.len() > MAX_CHANNEL_BYTES
            || (method == Operator::Select && values.as_slice() != [json!("*")])
        {
            return Err(Error::invalid("Invalid query: invalid attribute or values."));
        }
        let children = if matches!(method, Operator::And | Operator::Or) {
            if values.len() < 2 {
                return Err(Error::invalid("Invalid query: a logical query must contain at least two queries."));
            }
            values.iter().map(|value| Self::parse(value, count, depth + 1)).collect::<Result<Vec<_>, _>>()?
        } else {
            Vec::new()
        };
        let values = if children.is_empty() { values } else { Vec::new() };
        Ok(Self { method, attribute, values, children })
    }

    fn matches(&self, payload: &Value) -> bool {
        use Operator::*;
        match self.method {
            And => return self.children.iter().all(|query| query.matches(payload)),
            Or => return self.children.iter().any(|query| query.matches(payload)),
            Select => return true,
            _ => {}
        }
        let Some(result) = payload.get(&self.attribute) else {
            return false;
        };
        match self.method {
            Equal => self.values.contains(result),
            NotEqual => !self.values.contains(result),
            IsNull => result.is_null(),
            IsNotNull => !result.is_null(),
            comparison => self.values.iter().any(|test| {
                compare(result, test).is_some_and(|order| match comparison {
                    LessThan => order == Ordering::Less,
                    LessThanEqual => order != Ordering::Greater,
                    GreaterThan => order == Ordering::Greater,
                    GreaterThanEqual => order != Ordering::Less,
                    _ => false,
                })
            }),
        }
    }
}

fn compare(a: &Value, b: &Value) -> Option<Ordering> {
    if let (Some(a), Some(b)) = (a.as_i64(), b.as_i64()) {
        return Some(a.cmp(&b));
    }
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => a.as_f64()?.partial_cmp(&b.as_f64()?),
        (Value::String(a), Value::String(b)) => {
            if let (Ok(a), Ok(b)) = (a.parse::<f64>(), b.parse::<f64>()) {
                a.partial_cmp(&b)
            } else {
                Some(a.cmp(b))
            }
        }
        (Value::Bool(a), Value::Bool(b)) => Some(a.cmp(b)),
        (Value::Null, Value::Null) => Some(Ordering::Equal),
        _ => None,
    }
}

pub struct Error {
    pub code: u16,
    pub message: &'static str,
}

impl Error {
    pub fn invalid(message: &'static str) -> Self {
        Self { code: 1003, message }
    }
    pub fn policy(message: &'static str) -> Self {
        Self { code: 1008, message }
    }
    pub fn unauthorized(message: &'static str) -> Self {
        Self { code: 401, message }
    }
    pub fn data(&self) -> Value {
        json!({"type": "error", "data": {"code": self.code, "message": self.message}})
    }
}
