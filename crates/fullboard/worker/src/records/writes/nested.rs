use serde_json::{Map, Value};
use worker::Result;

use super::{NestedDocument, Schema, Target, schema};
use crate::{databases::valid_id, identifiers};

/// Give every nested document its final `$id` at staging time, so the pending view can show the
/// complete objects and the commit can refer to them without generating ids again. An invalid
/// `$id` supplied by the caller is left untouched: the planner rejects it like a direct reference.
pub(super) fn assign_ids(schema: &Schema, data: &mut Map<String, Value>) -> Result<()> {
    for attribute in schema.attributes.iter().filter(|attribute| attribute.kind == "relationship") {
        let Some(value) = data.get_mut(&attribute.key) else { continue };
        match value {
            Value::Array(items) => {
                for item in items {
                    assign(item)?;
                }
            }
            value => assign(value)?,
        }
    }
    Ok(())
}

fn assign(value: &mut Value) -> Result<()> {
    if super::nested_fields(value).is_none() {
        return Ok(());
    }
    let Value::Object(fields) = value else { return Ok(()) };
    match fields.get("$id") {
        Some(Value::String(id)) if valid_id(id) => {}
        Some(Value::Null) | None => {
            fields.insert("$id".to_owned(), Value::String(identifiers::unique()?));
        }
        Some(_) => {}
    }
    Ok(())
}

/// Plan the nested documents of a staged create. An invalid child leaves the parent staged with a
/// validation error, like the rest of the deferred write: the transaction fails at commit. A
/// document nested in a nested document is planned too when its link fits the staged spec.
pub(super) async fn plan(
    target: &Target<'_>,
    schema: &Schema,
    data: &mut Map<String, Value>,
    now: &str,
    permissions: &[String],
) -> std::result::Result<(Vec<NestedDocument>, Option<String>), schema::Problem> {
    match target.prepare_nested(data, schema, now, permissions, false).await {
        Ok(nested) => Ok((nested, None)),
        Err(schema::Problem::Invalid(message)) => {
            schema::normalize_relationships(&schema.attributes, data);
            Ok((Vec::new(), Some(message)))
        }
        Err(problem) => Err(problem),
    }
}

/// Keep the submitted nested documents in the pending view while the staged payload stores ids.
/// A pure link stays an id, like a direct relationship write.
pub(super) fn view(
    schema: &Schema,
    submitted: &Map<String, Value>,
    planned: &Map<String, Value>,
) -> Map<String, Value> {
    let mut view = planned.clone();
    for attribute in schema.attributes.iter().filter(|attribute| attribute.kind == "relationship") {
        let (Some(raw), Some(value)) = (submitted.get(&attribute.key), planned.get(&attribute.key)) else { continue };
        if let (Value::Array(items), Value::Array(ids)) = (raw, value)
            && items.len() == ids.len()
        {
            let items = items
                .iter()
                .zip(ids)
                .map(|(raw, id)| if super::nested_fields(raw).is_some() { pending(raw) } else { id.clone() })
                .collect();
            view.insert(attribute.key.clone(), Value::Array(items));
        } else if super::nested_fields(raw).is_some() {
            view.insert(attribute.key.clone(), pending(raw));
        }
    }
    view
}

/// Give the nested documents of a staged create or upsert view the model's empty fields.
pub(super) fn pending_fields(schema: &Schema, view: &mut Map<String, Value>) {
    for attribute in schema.attributes.iter().filter(|attribute| attribute.kind == "relationship") {
        match view.get_mut(&attribute.key) {
            Some(Value::Array(items)) => {
                for item in items.iter_mut().filter(|item| super::nested_fields(item).is_some()) {
                    *item = pending(item);
                }
            }
            Some(value) if super::nested_fields(value).is_some() => *value = pending(value),
            _ => {}
        }
    }
}

/// A nested document of a pending view as the reference's response model writes it: it has
/// no sequence or timestamps until the commit creates it, so those rules fall back to "". The
/// model renders a document nested in it the same way.
fn pending(raw: &Value) -> Value {
    let mut document = raw.clone();
    if let Value::Object(fields) = &mut document {
        for (_, value) in fields.iter_mut().filter(|(key, _)| !key.starts_with('$')) {
            match value {
                Value::Array(items) => {
                    for item in items.iter_mut().filter(|item| super::nested_fields(item).is_some()) {
                        *item = pending(item);
                    }
                }
                value if super::nested_fields(value).is_some() => *value = pending(value),
                _ => {}
            }
        }
        for key in ["$sequence", "$createdAt", "$updatedAt"] {
            fields.entry(key.to_owned()).or_insert_with(|| Value::from(""));
        }
    }
    document
}
