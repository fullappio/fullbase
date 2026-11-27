use serde_json::{Map, Value};
use worker::{Date, Response, Result, d1::D1Database, js_sys::Date as JsDate};

use super::{Schema, Target, nested, schema};
use crate::{
    collections::collection_missing,
    databases::Family,
    http,
    transactions::{self, SnapshotAccess, StagedAction, StagedView, StagedWrite},
};

impl Target<'_> {
    pub(super) async fn staged_update(
        &self,
        transaction: &str,
        id: &str,
        mut changes: Map<String, Value>,
        permissions: Option<Vec<String>>,
        schema: &Schema,
    ) -> Result<Response> {
        let operators = changes.iter().any(|(key, value)| !key.starts_with('$') && schema::has_mutation(value));
        if operators && schema::encrypted_write(&schema.attributes, &changes) {
            // The commit evaluates an operator patch against the stored row and persists the
            // result directly; it cannot seal a supplied plaintext, so keep the historical refusal.
            return schema::Problem::Unsupported("Encrypted attributes are not supported on this write path.")
                .response(self.item());
        }
        let proof = transactions::with_client(serde_json::from_str(self.args[4])?, self.session)?;
        let mut args = self.args;
        args[4] = &proof;
        let Some(previous) =
            transactions::snapshot(self.db, args, self.family, transaction, id, self.roles, SnapshotAccess::Read)
                .await?
        else {
            return self.missing_staged_record(id);
        };
        let mut current: Map<String, Value> = serde_json::from_str(&previous.response)?;
        let base_permissions = permissions.clone().unwrap_or_else(|| {
            current
                .get("$permissions")
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                .unwrap_or_default()
        });
        let now = String::from(JsDate::from(Date::now()).to_iso_string());
        // Nested objects become ids before the parent is validated, and they are planned before
        // validation so a bad child is the error the caller sees. The raw objects (with generated
        // ids) stay in the pending view and in the response, while the staged payload stores ids.
        nested::assign_ids(schema, &mut changes)?;
        let raw = changes.clone();
        let (nested, nested_error) = match nested::plan(self, schema, &mut changes, &now, &base_permissions).await {
            Ok(planned) => planned,
            Err(problem) => return problem.response(self.item()),
        };
        let mut checked = changes.clone();
        let validation_error = if operators {
            // Appwrite exposes the submitted operator in the pending view and parses it at commit.
            schema::strip_generated_fields(&mut changes);
            if !self.privileged {
                changes.remove("$createdAt");
                changes.remove("$updatedAt");
            }
            None
        } else {
            match schema::validate_immediate(
                self.family,
                &schema.attributes,
                &mut checked,
                Some(&current),
                self.privileged,
            ) {
                Ok(()) => {
                    changes = checked;
                    None
                }
                Err(schema::Problem::Invalid(message)) => {
                    schema::strip_generated_fields(&mut changes);
                    if !self.privileged {
                        changes.remove("$createdAt");
                        changes.remove("$updatedAt");
                    }
                    Some(message)
                }
                Err(problem) => return problem.response(self.item()),
            }
        };
        let validation_error = nested_error.or(validation_error);
        // The staged payload, the pending view and the patch all carry the envelope; the response
        // below reveals it again for the caller.
        let visible = schema::seal_plain(self.env, &schema.attributes, &mut changes)?;
        if let Some(permissions) = permissions {
            changes.insert("$permissions".to_owned(), Value::from(permissions));
        }
        let view_changes = nested::view(schema, &raw, &changes);
        let mut preview: Map<String, Value> =
            previous.preview_patch.as_deref().map(serde_json::from_str).transpose()?.unwrap_or_default();
        preview.retain(|field, _| !changes.contains_key(field));
        current.extend(changes.clone());
        let full_view = nested::view(schema, &raw, &current);
        let mut view_patch: Option<Map<String, Value>> =
            previous.view_patch.as_deref().map(serde_json::from_str).transpose()?;
        if view_patch.is_none()
            && (view_changes != changes || schema::virtual_relationship_write(&schema.attributes, &changes))
        {
            view_patch = Some(full_view);
        }
        let wire = if let Some(patch) = &mut view_patch {
            patch.extend(view_changes.clone());
            let mut wire: Map<String, Value> =
                previous.wire.as_deref().map(serde_json::from_str).transpose()?.unwrap_or_default();
            wire.extend(view_changes);
            Some(wire)
        } else {
            None
        };
        let relation_actions = super::relations::plan(self, schema, &changes, &current, id, false);
        let mut stored = current.clone();
        schema::strip_relationship_fields(&schema.attributes, &mut stored);
        if let Some(rejected) = transactions::stage_write(
            self.db,
            StagedWrite {
                args,
                family: self.family,
                transaction,
                record: id,
                revision: &schema.revision,
                data: &stored,
                validation_error: validation_error.as_deref(),
                action: "update",
                previous: Some(&previous),
                preview_patch: Some(&preview),
                patch: Some(&changes),
                view_patch: view_patch
                    .as_ref()
                    .map(|patch| StagedView { patch, merge_committed: previous.merge_committed != 0 }),
                relations: &relation_actions,
                nested: &nested,
                special: if operators { StagedAction::OperatorPatch } else { StagedAction::Write },
            },
        )
        .await?
        {
            return Ok(rejected);
        }
        if let Some(wire) = wire {
            current = wire;
        } else {
            current.extend(preview);
        }
        for key in ["$createdAt", "$updatedAt", "$sequence"] {
            current.entry(key.to_owned()).or_insert_with(|| Value::from(""));
        }
        let mut model = self.public_record(&serde_json::to_string(&current)?, schema)?;
        schema::integral_integers(&schema.attributes, &mut model);
        schema::reveal(self.env, &schema.attributes, &mut model)?;
        for (key, value) in visible {
            if !schema.hidden.iter().any(|hidden| hidden == &key) {
                model.insert(key, value);
            }
        }
        http::json_response(&model)
    }

    pub(in crate::records) async fn staged_delete(&self, transaction: &str, id: &str) -> Result<Response> {
        let Some(schema) = self.schema().await? else { return collection_missing(self.tables(), self.args[2]) };
        let proof = transactions::with_client(serde_json::from_str(self.args[4])?, self.session)?;
        let mut args = self.args;
        args[4] = &proof;
        let Some(previous) =
            transactions::snapshot(self.db, args, self.family, transaction, id, self.roles, SnapshotAccess::Read)
                .await?
        else {
            return self.missing_staged_record(id);
        };
        let data = serde_json::from_str(&previous.response)?;
        if let Some(rejected) = transactions::stage_write(
            self.db,
            StagedWrite {
                args,
                family: self.family,
                transaction,
                record: id,
                revision: &schema.revision,
                data: &data,
                validation_error: None,
                action: "delete",
                previous: Some(&previous),
                preview_patch: None,
                patch: None,
                view_patch: None,
                relations: &[],
                nested: &[],
                special: StagedAction::Write,
            },
        )
        .await?
        {
            return Ok(rejected);
        }
        Ok(Response::empty()?.with_status(204))
    }

    fn missing_staged_record(&self, id: &str) -> Result<Response> {
        let item = self.item();
        let entity = if self.tables() { "Row" } else { "Document" };
        http::error(
            404,
            &format!("{item}_not_found"),
            &format!("{entity} with the requested ID '{id}' could not be found."),
        )
    }
}

pub(crate) struct OperatorPatchResult {
    pub payload: String,
    pub unchanged: bool,
    pub validation_error: Option<String>,
}

pub(crate) async fn resolve_operator_patch(
    db: &D1Database,
    scope: [&str; 3],
    family: Family,
    stored: &str,
    patch: &str,
    now: &str,
) -> Result<OperatorPatchResult> {
    let Some(schema) = Schema::load(db, scope).await? else {
        return Ok(OperatorPatchResult { payload: stored.to_owned(), unchanged: true, validation_error: None });
    };
    evaluate_operator_patch(&schema, family, stored, serde_json::from_str(patch)?, now, false)
}

pub(crate) struct OperatorQuery {
    schema: Schema,
    family: Family,
    pub patch: Map<String, Value>,
    pub validation_error: Option<String>,
}

impl OperatorQuery {
    pub(crate) async fn prepare(
        db: &D1Database,
        scope: [&str; 3],
        family: Family,
        mut patch: Map<String, Value>,
        now: &str,
    ) -> Result<Option<Self>> {
        let Some(schema) = Schema::load(db, scope).await? else { return Ok(None) };
        let permissions = patch.remove("$permissions");
        let validation_error =
            schema::prepare_bulk_operators(family, &schema.attributes, &mut patch, now).err().map(operator_error);
        if let Some(permissions) = permissions {
            patch.insert("$permissions".to_owned(), permissions);
        }
        Ok(Some(Self { schema, family, patch, validation_error }))
    }

    pub(crate) fn evaluate(&self, stored: &str, now: &str) -> Result<OperatorPatchResult> {
        evaluate_operator_patch(&self.schema, self.family, stored, self.patch.clone(), now, true)
    }
}

pub(super) fn operator_error(problem: schema::Problem) -> String {
    match problem {
        schema::Problem::Invalid(message) => message,
        schema::Problem::Relationship(message) => format!("relationship:{message}"),
        schema::Problem::OperatorSyntax(message) => format!("operator_argument:{message}"),
        schema::Problem::OperatorResultTooLarge => "operator_size:".to_owned(),
        schema::Problem::Unauthorized => "unauthorized".to_owned(),
        schema::Problem::Unsupported(message) => format!("operator_unsupported:{message}"),
    }
}

fn evaluate_operator_patch(
    schema: &Schema,
    family: Family,
    stored: &str,
    mut patch: Map<String, Value>,
    now: &str,
    bulk: bool,
) -> Result<OperatorPatchResult> {
    let mut previous: Map<String, Value> = serde_json::from_str(stored)?;
    let permissions = patch.remove("$permissions");
    let evaluation = if bulk {
        schema::apply_bulk_operators(family, &schema.attributes, &mut patch, &previous, now).map(|()| true)
    } else {
        schema::apply_operators(family, &schema.attributes, &mut patch, Some(&previous), now)
    };
    let evaluated = evaluation.and_then(|operator_write| {
        schema::validate(family, &schema.attributes, &mut patch, Some(&previous), true)?;
        if let Some(permissions) = permissions {
            patch.insert("$permissions".to_owned(), permissions);
        }
        Ok(operator_write || patch.iter().any(|(key, value)| previous.get(key).unwrap_or(&Value::Null) != value))
    });
    let changed = match evaluated {
        Ok(changed) => changed,
        Err(problem) => {
            return Ok(OperatorPatchResult {
                payload: stored.to_owned(),
                unchanged: true,
                validation_error: Some(operator_error(problem)),
            });
        }
    };
    if changed {
        previous.extend(patch);
        let payload = serde_json::to_string(&previous)?;
        if payload.len() + 512 <= 2_000_000 {
            return Ok(OperatorPatchResult { payload, unchanged: false, validation_error: None });
        }
        return Ok(OperatorPatchResult {
            payload: stored.to_owned(),
            unchanged: true,
            validation_error: Some("operator_size:".to_owned()),
        });
    }
    Ok(OperatorPatchResult { payload: stored.to_owned(), unchanged: true, validation_error: None })
}
