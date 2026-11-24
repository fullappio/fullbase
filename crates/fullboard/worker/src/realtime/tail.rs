//! Console live tail (`console.tail.<projectId>`).
//!
//! The reference keeps a per-worker tail registry beside the realtime firehose,
//! so a console tail sees every event of the project it names, whether or not
//! the caller could read the resource through the project API. A project
//! Durable Object already owns exactly one project's outbox, so the tail reads
//! the same rows the socket delivers: no cross-project read and no second
//! stream to keep in sync. It stays console-only — an ordinary project
//! connection must not receive the compact metadata of resources it could not
//! read — and only an admin-mode console session on that project may subscribe
//! (`super::tail_refusal`).
//!
//! A frame carries the reference's `Realtime::toTailMetadata()`: the concrete
//! event name, the type and action derived from it, the actor, the event
//! timestamp and the resource id, plus the scope ids the event name encodes.
//! The payload body is never copied, so no document field, credential or
//! session secret can leak through a tail.

use serde_json::{Map, Value, json};

use super::{delivery::Outbox, protocol::ACTIONS};

pub const PREFIX: &str = "console.tail";

/// Every database projection shares the `databases.<db>.<collections|tables>…`
/// shape, so scope ids are read for the whole family while `type` keeps the
/// actual prefix, as in the reference.
const DATABASE: &[&str] = &["databases", "tablesdb", "documentsdb", "vectorsdb"];

/// The project a `console.tail.<projectId>` channel names.
pub(crate) fn project(channel: &str) -> Option<&str> {
    channel.strip_prefix(PREFIX)?.strip_prefix('.').filter(|id| !id.is_empty())
}

pub(crate) fn channel(project: &str) -> String {
    format!("{PREFIX}.{project}")
}

/// The compact metadata of one outbox row, or `None` when the row carries no
/// event name (deleted projects blank their pending rows).
pub(crate) fn metadata(row: &Outbox) -> Option<Value> {
    if row.event.is_empty() {
        return None;
    }
    let parts = row.event.split('.').collect::<Vec<_>>();
    let kind = parts.first().copied().unwrap_or_default();
    // `users.<id>.update.email` puts the action second to last; every other
    // name ends with it.
    let action = parts.last().copied().filter(|part| ACTIONS.contains(part)).or_else(|| {
        parts.len().checked_sub(2).and_then(|index| parts.get(index).copied()).filter(|part| ACTIONS.contains(part))
    });
    let payload: Value = serde_json::from_str(&row.payload).ok()?;
    let mut metadata = Map::new();
    metadata.insert("event".to_owned(), Value::from(row.event.as_str()));
    metadata.insert("type".to_owned(), Value::from(kind));
    metadata.insert("action".to_owned(), action.map_or(Value::Null, Value::from));
    metadata.insert(
        "userId".to_owned(),
        if row.actor_id.is_empty() { Value::Null } else { Value::from(row.actor_id.as_str()) },
    );
    metadata.insert("timestamp".to_owned(), Value::from(row.created_at.as_str()));
    metadata.insert("resourceId".to_owned(), payload.get("$id").cloned().unwrap_or(Value::Null));
    for (key, value) in scope(kind, &parts) {
        // Wildcard and empty segments carry no scope (defensive: the row names
        // one concrete event).
        if !value.is_empty() && value != "*" {
            metadata.insert(key.to_owned(), Value::from(value));
        }
    }
    Some(Value::Object(metadata))
}

/// The batching frame the reference's registry flushes: one subscription id,
/// the tail channel and event name, and a chunk of compact metadata.
pub(crate) fn frame(project: &str, subscription: &str, events: &[Value]) -> Value {
    json!({"type": "event", "data": {
        "subscriptions": [subscription],
        "channels": [channel(project)],
        "events": ["console.tail"],
        "payload": events,
    }})
}

fn scope<'a>(kind: &str, parts: &[&'a str]) -> Vec<(&'static str, &'a str)> {
    let mut scope = Vec::new();
    if DATABASE.contains(&kind) {
        if let Some(id) = parts.get(1) {
            scope.push(("databaseId", *id));
        }
        if let (Some(parent), Some(id)) = (parts.get(2), parts.get(3))
            && matches!(*parent, "collections" | "tables")
        {
            scope.push(("collectionId", *id));
        }
        return scope;
    }
    let key = match kind {
        "buckets" => "bucketId",
        "functions" => "functionId",
        "teams" => "teamId",
        "videos" => "videoId",
        _ => return scope,
    };
    if let Some(id) = parts.get(1) {
        scope.push((key, *id));
    }
    scope
}
