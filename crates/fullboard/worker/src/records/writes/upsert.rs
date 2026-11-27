use serde_json::{Map, Value};
use worker::{Date, Response, Result, d1::D1Database, js_sys::Date as JsDate};

use super::{
    Change, Schema, Target, nested, schema,
    staged::{OperatorPatchResult, operator_error},
};
use crate::{
    access::Denial,
    databases::Family,
    http,
    permissions::format as permission,
    transactions::{self, SnapshotAccess, StagedAction, StagedView, StagedWrite, UnitUpsertSpec},
};

impl Target<'_> {
    pub(super) async fn upsert(
        &self,
        id: &str,
        data: &Map<String, Value>,
        permissions: Option<Vec<String>>,
        schema: &Schema,
    ) -> Result<Response> {
        let read_grants = self.roles.iter().map(|role| permission("read", role)).collect::<Vec<_>>();
        let read_grants = serde_json::to_string(&read_grants)?;
        let create_grants = self.roles.iter().map(|role| permission("create", role)).collect::<Vec<_>>();
        let create_grants = serde_json::to_string(&create_grants)?;

        for _ in 0..4 {
            let mut next = data.clone();
            let snapshot = self.snapshot(id, &read_grants).await?;
            let now = String::from(JsDate::from(Date::now()).to_iso_string());
            let base_permissions = permissions.clone().unwrap_or_default();
            let nested = match self.prepare_nested(&mut next, schema, &now, &base_permissions, true).await {
                Ok(nested) => nested,
                Err(problem) => return problem.response(self.item()),
            };
            let Some(snapshot) = snapshot else {
                let grants = permissions.clone().unwrap_or_else(|| self.default_grants());
                if grants.is_empty() && !data.keys().any(|key| user_attribute(key)) {
                    // Utopia's upsert drops a document that changes nothing against the (empty)
                    // stored one before any authorization or structure check, so nothing is
                    // written; Appwrite then reads the missing document back and answers `{}`.
                    return http::json_response(&Map::new());
                }
                if let Err(problem) = schema::apply_operators(self.family, &schema.attributes, &mut next, None, &now) {
                    return problem.response(self.item());
                }
                if let Err(problem) = self.prepare_create(&mut next, id, grants, &now, schema) {
                    return problem.response(self.item());
                }
                let change =
                    Change { previous: None, allowed_actions: &create_grants, check_unique: true, write_record: true };
                if let Some(response) = self.store(id, "upsert", next, change, &now, schema, &nested).await? {
                    return Ok(response);
                }
                continue;
            };
            if snapshot.granted == 0 && snapshot.read_granted == 0 {
                return Denial::Unauthorized.response();
            }
            let current: Map<String, Value> = serde_json::from_str(&snapshot.response)?;
            let operator_write =
                match schema::apply_operators(self.family, &schema.attributes, &mut next, Some(&current), &now) {
                    Ok(write) => write,
                    Err(problem) => return problem.response(self.item()),
                };
            let (unchanged, same_permissions) =
                match self.upsert_changes(&mut next, &current, permissions.as_deref(), schema) {
                    Ok(changes) => changes,
                    Err(problem) => return problem.response(self.item()),
                };
            let unchanged = unchanged && !operator_write;
            let (value, allowed_actions) = if unchanged {
                if snapshot.read_granted == 0 {
                    return Denial::Unauthorized.response();
                }
                (current, read_grants.as_str())
            } else {
                if snapshot.granted == 0 {
                    return Denial::Unauthorized.response();
                }
                let replaced_permissions = if same_permissions { None } else { permissions.as_deref() };
                if let Err(problem) = prepare_replacement(&mut next, &current, replaced_permissions, Some(&now), schema)
                {
                    return problem.response(self.item());
                }
                (next, self.args[3])
            };
            let change =
                Change { previous: Some(&snapshot), allowed_actions, check_unique: !unchanged, write_record: true };
            if let Some(response) = self.store(id, "upsert", value, change, &now, schema, &nested).await? {
                return Ok(response);
            }
        }
        self.update_conflict()
    }

    pub(super) async fn staged_upsert(
        &self,
        transaction: &str,
        id: &str,
        data: &Map<String, Value>,
        permissions: Option<&[String]>,
        inherit_permissions_at_commit: bool,
        schema: &Schema,
    ) -> Result<Response> {
        let operators = data.iter().any(|(key, value)| user_attribute(key) && schema::has_mutation(value));
        if operators && schema::encrypted_write(&schema.attributes, data) {
            // The commit evaluates an operator patch against the stored row and persists the
            // result directly; it cannot seal a supplied plaintext, so keep the historical refusal.
            return schema::Problem::Unsupported("Encrypted attributes are not supported on this write path.")
                .response(self.item());
        }
        let proof = transactions::with_client(serde_json::from_str(self.args[4])?, self.session)?;
        let mut args = self.args;
        args[4] = &proof;
        let create_grants =
            serde_json::to_string(&self.roles.iter().map(|role| permission("create", role)).collect::<Vec<_>>())?;
        let (required, mut defaults) = schema::upsert_fields(&schema.attributes);
        // The commit fills an omitted optional attribute from these defaults; an encrypted default
        // must be an envelope for the same reason a supplied value is.
        schema::seal_plain(self.env, &schema.attributes, &mut defaults)?;
        for attempt in 1..=4 {
            let previous =
                transactions::snapshot(self.db, args, self.family, transaction, id, self.roles, SnapshotAccess::Upsert)
                    .await?;
            let grants = match permissions {
                Some(permissions) => permissions.to_vec(),
                None => match previous.as_ref().and_then(|snapshot| snapshot.wire.as_deref()) {
                    Some(wire) => {
                        let wire: Map<String, Value> = serde_json::from_str(wire)?;
                        wire.get("$permissions").cloned().map(serde_json::from_value).transpose()?.unwrap_or_default()
                    }
                    None => self.default_grants(),
                },
            };
            let mut view = data.clone();
            schema::strip_generated_fields(&mut view);
            if !self.privileged {
                view.remove("$createdAt");
                view.remove("$updatedAt");
            }
            self.stamp_create(&mut view, id, grants.clone());

            let now = String::from(JsDate::from(Date::now()).to_iso_string());
            // Nested objects become ids before the parent is validated or merged. The raw view keeps
            // the objects (with generated ids) for the pending response and the commit patch holds ids.
            nested::assign_ids(schema, &mut view)?;
            let mut planned_view = view.clone();
            let (nested, mut validation_error) =
                match nested::plan(self, schema, &mut planned_view, &now, &grants).await {
                    Ok(planned) => planned,
                    Err(problem) => return problem.response(self.item()),
                };
            let mut next = planned_view.clone();
            let mut stage_args = args;
            let action = if previous.is_some() { "update" } else { "create" };
            if previous.is_none() {
                stage_args[3] = &create_grants;
            }
            let result = if operators {
                // The pending response contains the descriptor. Commit evaluates it against the effective prior row.
                Ok(false)
            } else if let Some(previous) = &previous {
                let current: Map<String, Value> = serde_json::from_str(&previous.response)?;
                if previous.position.is_some() {
                    // Appwrite overlays a dependent upsert on the document written earlier in the commit.
                    let mut dependent = current.clone();
                    dependent.append(&mut next);
                    next = dependent;
                }
                self.upsert_changes(&mut next, &current, Some(&grants), schema).and_then(
                    |(unchanged, same_permissions)| {
                        if unchanged {
                            next = current;
                        } else {
                            let replaced = (!same_permissions).then_some(grants.as_slice());
                            prepare_replacement(&mut next, &current, replaced, None, schema)?;
                        }
                        Ok(unchanged)
                    },
                )
            } else {
                schema::validate_immediate(self.family, &schema.attributes, &mut next, None, self.privileged).map(
                    |()| {
                        self.stamp_create(&mut next, id, grants);
                        false
                    },
                )
            };
            let unchanged = match result {
                Ok(unchanged) => unchanged,
                Err(schema::Problem::Invalid(message)) => {
                    next = planned_view.clone();
                    validation_error = validation_error.or(Some(message));
                    false
                }
                Err(problem) => return problem.response(self.item()),
            };
            // A dependent upsert is rebuilt from the earlier commit effect, not the pending document.
            let mut input = planned_view.clone();
            let field_error = if operators {
                None
            } else {
                match schema::validate_fields_immediate(
                    self.family,
                    &schema.attributes,
                    &mut input,
                    None,
                    self.privileged,
                ) {
                    Ok(()) => None,
                    Err(schema::Problem::Invalid(message)) => Some(message),
                    Err(problem) => return problem.response(self.item()),
                }
            };
            for key in ["$id", "$databaseId", "$collectionId", "$permissions"] {
                if key != "$permissions" || !inherit_permissions_at_commit {
                    input.insert(key.to_owned(), planned_view[key].clone());
                } else {
                    input.remove(key);
                }
            }
            // The staged payload, the pending view and the patch carry the envelope; a retained
            // value keeps its stored envelope, a supplied plaintext gets a fresh nonce.
            let current: Option<Map<String, Value>> =
                previous.as_ref().map(|snapshot| serde_json::from_str(&snapshot.response)).transpose()?;
            let plaintext = schema::seal_document(self.env, &schema.attributes, current.as_ref(), &mut next)?;
            for key in plaintext.keys() {
                let Some(sealed) = next.get(key).cloned() else { continue };
                if view.contains_key(key) {
                    view.insert(key.clone(), sealed.clone());
                }
                if input.contains_key(key) {
                    input.insert(key.clone(), sealed);
                }
            }
            nested::pending_fields(schema, &mut view);
            let relation_actions = super::relations::plan(self, schema, data, &next, id, true);
            let virtual_relations = schema
                .attributes
                .iter()
                .filter(|attribute| attribute.kind == "relationship" && !attribute.stores_relationship_key())
                .map(|attribute| attribute.key.clone())
                .collect::<Vec<_>>();
            let mut stored = next.clone();
            schema::strip_relationship_fields(&schema.attributes, &mut stored);
            if let Some(rejected) = transactions::stage_write(
                self.db,
                StagedWrite {
                    args: stage_args,
                    family: self.family,
                    transaction,
                    record: id,
                    revision: &schema.revision,
                    action,
                    data: &stored,
                    previous: previous.as_ref(),
                    validation_error: validation_error.as_deref(),
                    preview_patch: None,
                    patch: (input != view).then_some(&input),
                    view_patch: Some(StagedView { patch: &view, merge_committed: true }),
                    relations: &relation_actions,
                    nested: &nested,
                    special: StagedAction::Upsert {
                        unchanged,
                        operators,
                        spec: UnitUpsertSpec {
                            required: &required,
                            defaults: &defaults,
                            hidden: &schema.hidden,
                            relations: &virtual_relations,
                            validation_error: field_error.as_deref(),
                        },
                    },
                },
            )
            .await?
            {
                if rejected.status_code() == 409 && attempt < 4 {
                    continue;
                }
                return Ok(rejected);
            }
            // The reference answers a staged upsert with the submitted data only, never the record
            // it replaces (`Documents/Upsert.php`: `new Document(['$id', '$collectionId',
            // '$databaseId', ...$data])`); the Document model fills the stored fields with ''.
            let mut response = view;
            for key in ["$createdAt", "$updatedAt", "$sequence"] {
                response.entry(key.to_owned()).or_insert_with(|| Value::from(""));
            }
            let mut model = self.public_record(&serde_json::to_string(&response)?, schema)?;
            schema::reveal(self.env, &schema.attributes, &mut model)?;
            return Ok(http::json_response(&model)?.with_status(201));
        }
        self.update_conflict()
    }

    pub(super) fn upsert_changes(
        &self,
        next: &mut Map<String, Value>,
        current: &Map<String, Value>,
        permissions: Option<&[String]>,
        schema: &Schema,
    ) -> std::result::Result<(bool, bool), schema::Problem> {
        schema::validate_immediate(self.family, &schema.attributes, next, Some(current), self.privileged)?;
        let same_permissions = permissions.is_none_or(|permissions| {
            current.get("$permissions").and_then(Value::as_array).is_some_and(|stored| {
                let mut stored: Vec<_> = stored.iter().filter_map(Value::as_str).collect();
                let mut incoming: Vec<_> = permissions.iter().map(String::as_str).collect();
                stored.sort_unstable();
                incoming.sort_unstable();
                stored == incoming
            })
        });
        let same_data = next
            .iter()
            .filter(|(key, _)| user_attribute(key))
            .all(|(key, value)| current.get(key).unwrap_or(&Value::Null) == value)
            && current.keys().filter(|key| user_attribute(key)).all(|key| next.contains_key(key));
        Ok((same_permissions && same_data, same_permissions))
    }
}

pub(super) fn prepare_replacement(
    next: &mut Map<String, Value>,
    current: &Map<String, Value>,
    permissions: Option<&[String]>,
    now: Option<&str>,
    schema: &Schema,
) -> std::result::Result<(), schema::Problem> {
    schema::complete_upsert(&schema.attributes, next, current)?;
    for key in ["$id", "$databaseId", "$collectionId", "$sequence", "$createdAt"]
        .into_iter()
        .chain(schema.hidden.iter().map(String::as_str))
    {
        if let Some(value) = current.get(key) {
            next.entry(key.to_owned()).or_insert_with(|| value.clone());
        }
    }
    if let Some(permissions) = permissions {
        next.insert("$permissions".to_owned(), serde_json::json!(permissions));
    } else if let Some(value) = current.get("$permissions") {
        next.insert("$permissions".to_owned(), value.clone());
    }
    if let Some(now) = now {
        next.entry("$updatedAt".to_owned()).or_insert_with(|| Value::from(now));
    }
    schema::normalize_relationships(&schema.attributes, next);
    Ok(())
}

fn user_attribute(key: &str) -> bool {
    !matches!(
        key,
        "$id"
            | "$databaseId"
            | "$collectionId"
            | "$tableId"
            | "$sequence"
            | "$permissions"
            | "$createdAt"
            | "$updatedAt"
            | "$tenant"
            | "$collection"
    )
}

pub(crate) struct OperatorUpsert {
    schema: Schema,
    family: Family,
}

impl OperatorUpsert {
    pub(crate) async fn load(db: &D1Database, scope: [&str; 3], family: Family) -> Result<Option<Self>> {
        Ok(Schema::load(db, scope).await?.map(|schema| Self { schema, family }))
    }

    pub(crate) fn evaluate(
        &self,
        supplied: &str,
        stored: Option<&str>,
        now: &str,
    ) -> Result<Option<OperatorPatchResult>> {
        let mut changes: Map<String, Value> = serde_json::from_str(supplied)?;
        if !changes.iter().any(|(key, value)| user_attribute(key) && schema::has_mutation(value)) {
            return Ok(None);
        }
        let prior: Option<Map<String, Value>> = stored.map(serde_json::from_str).transpose()?;
        let metadata = ["$id", "$databaseId", "$collectionId", "$permissions"]
            .into_iter()
            .filter_map(|key| changes.remove(key).map(|value| (key.to_owned(), value)))
            .collect::<Map<_, _>>();
        let evaluated =
            schema::apply_operators(self.family, &self.schema.attributes, &mut changes, prior.as_ref(), now).and_then(
                |write| {
                    schema::validate_fields(self.family, &self.schema.attributes, &mut changes, prior.as_ref(), true)?;
                    let changed = write
                        || stored.is_none()
                        || changes.iter().any(|(key, value)| {
                            user_attribute(key)
                                && prior.as_ref().is_none_or(|prior| prior.get(key).unwrap_or(&Value::Null) != value)
                        });
                    Ok(changed)
                },
            );
        match evaluated {
            Ok(force_write) => {
                changes.extend(metadata);
                let payload = serde_json::to_string(&changes)?;
                if payload.len() + 512 <= 2_000_000 {
                    return Ok(Some(OperatorPatchResult { payload, unchanged: !force_write, validation_error: None }));
                }
                Ok(Some(OperatorPatchResult {
                    payload: serde_json::to_string(&Map::from_iter(
                        changes.into_iter().filter(|(key, _)| !user_attribute(key)),
                    ))?,
                    unchanged: false,
                    validation_error: Some("operator_size:".to_owned()),
                }))
            }
            Err(problem) => Ok(Some(OperatorPatchResult {
                payload: serde_json::to_string(&metadata)?,
                unchanged: false,
                validation_error: Some(operator_error(problem)),
            })),
        }
    }
}
