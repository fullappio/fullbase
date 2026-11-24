use serde_json::{Map, Value};
use worker::{Response, Result, d1::D1Type};

use super::{Schema, Target, schema, unsupported};
use crate::{
    collections::collection_missing,
    http,
    records::RELATIONSHIPS,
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
        if changes.iter().any(|(key, value)| !key.starts_with('$') && schema::has_mutation(value)) {
            return unsupported("Attribute mutation operators have not been ported.");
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
        let mut checked = changes.clone();
        let validation_error =
            match schema::validate(self.family, &schema.attributes, &mut checked, Some(&current), self.privileged) {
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
            };
        if let Some(permissions) = permissions {
            changes.insert("$permissions".to_owned(), Value::from(permissions));
        }
        let mut preview: Map<String, Value> =
            previous.preview_patch.as_deref().map(serde_json::from_str).transpose()?.unwrap_or_default();
        preview.retain(|field, _| !changes.contains_key(field));
        let mut view_patch: Option<Map<String, Value>> =
            previous.view_patch.as_deref().map(serde_json::from_str).transpose()?;
        let wire = if let Some(patch) = &mut view_patch {
            patch.extend(changes.clone());
            let mut wire: Map<String, Value> =
                previous.wire.as_deref().map(serde_json::from_str).transpose()?.unwrap_or_default();
            wire.extend(changes.clone());
            Some(wire)
        } else {
            None
        };
        current.extend(changes.clone());
        if let Some(rejected) = transactions::stage_write(
            self.db,
            StagedWrite {
                args,
                family: self.family,
                transaction,
                record: id,
                revision: &schema.revision,
                data: &current,
                validation_error: validation_error.as_deref(),
                action: "update",
                previous: Some(&previous),
                preview_patch: Some(&preview),
                patch: Some(&changes),
                view_patch: view_patch
                    .as_ref()
                    .map(|patch| StagedView { patch, merge_committed: previous.merge_committed != 0 }),
                special: StagedAction::Write,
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
        let model = self.public_record(&serde_json::to_string(&current)?, schema)?;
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
        if self
            .db
            .prepare(format!("SELECT EXISTS({RELATIONSHIPS}) AS related"))
            .bind_refs(args[..3].iter().copied().map(D1Type::Text).collect::<Vec<_>>().iter())?
            .first::<u8>(Some("related"))
            .await?
            == Some(1)
        {
            return unsupported("Deletion with relationships has not been ported.");
        }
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
