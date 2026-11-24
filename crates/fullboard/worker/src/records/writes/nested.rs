use serde_json::{Map, Value};
use worker::Result;

use super::{NestedDocument, Schema, Target, schema};
use crate::{databases::valid_id, identifiers};

/// Give every nested document its final `$id` at staging time, so the pending view can show the
/// complete objects and the commit can refer to them without generating ids again.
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
    if fields.get("$id").and_then(Value::as_str).is_some_and(valid_id) {
        return Ok(());
    }
    fields.insert("$id".to_owned(), Value::String(identifiers::unique()?));
    Ok(())
}

/// Plan the nested documents of a staged create. An invalid child leaves the parent staged with a
/// validation error, like the rest of the deferred write: the transaction fails at commit.
pub(super) async fn plan(
    target: &Target<'_>,
    schema: &Schema,
    data: &mut Map<String, Value>,
    now: &str,
    permissions: &[String],
) -> std::result::Result<(Vec<NestedDocument>, Option<String>), schema::Problem> {
    match target.prepare_nested(data, schema, now, permissions).await {
        Ok(nested) => Ok((nested, None)),
        Err(schema::Problem::Invalid(message)) => {
            schema::normalize_relationships(&schema.attributes, data);
            Ok((Vec::new(), Some(message)))
        }
        Err(problem) => Err(problem),
    }
}
