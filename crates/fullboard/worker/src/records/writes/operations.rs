use serde_json::{Map, Number, Value};
use worker::{Date, Env, Error, Response, Result, d1::D1Database, js_sys::Date as JsDate};

use super::{Schema, Target, numeric::number, object_data, schema, staged};
use crate::{
    access::Denial,
    account::invalid_parameter,
    collections::{collection_missing, database_missing},
    databases::{Family, valid_id},
    http, permissions,
    records::{
        numbers::{self, Direction},
        parent,
    },
    transactions::{
        self, SnapshotAccess, StagedAction, StagedView, StagedWrite,
        operations::{Action, Operation, StageContext},
    },
};

pub(crate) async fn stage_operation(
    db: &D1Database,
    env: &Env,
    scope: &StageContext<'_>,
    operation: &Operation,
) -> Result<Response> {
    let action = operation.action;
    if action.bulk() && !scope.privileged {
        return http::error(
            401,
            "general_unauthorized_scope",
            "The current user or API key does not have the required scopes to access the requested resource.",
        );
    }
    let grant_action = match action {
        Action::Create | Action::BulkCreate => "create",
        Action::Delete | Action::BulkDelete => "delete",
        _ => "update",
    };
    let grants = serde_json::to_string(
        &scope.roles.iter().map(|role| permissions::format(grant_action, role)).collect::<Vec<_>>(),
    )?;
    let args = [scope.project, &operation.database, &operation.collection, grants.as_str(), scope.proof];
    let Some(parent) =
        parent(db, &args[..4], scope.family).await?.filter(|parent| scope.privileged || parent.db_enabled != 0)
    else {
        return database_missing(&operation.database);
    };
    let tables = scope.family == Family::Tables;
    if parent.collection_enabled.is_none_or(|enabled| enabled == 0 && !scope.privileged) {
        return collection_missing(tables, &operation.collection);
    }
    let target = Target {
        db,
        env,
        args,
        roles: scope.roles,
        actor: (!scope.actor.is_empty()).then_some(scope.actor),
        session: None,
        family: scope.family,
        privileged: scope.privileged,
        collection_granted: parent.collection_granted != 0,
    };
    let Some(schema) = target.schema().await? else {
        return collection_missing(tables, &operation.collection);
    };
    if action.bulk() {
        if schema.has_relationships {
            let name = if tables { "tableId" } else { "collectionId" };
            return http::error(
                400,
                "general_bad_request",
                &format!("Bulk operations are not supported for {name} with relationship attributes"),
            );
        }
        return target.stage_group_operation(env, scope.transaction, operation, &schema).await;
    }
    let id = operation
        .record
        .as_deref()
        .ok_or_else(|| Error::RustError("missing validated transaction record ID".into()))?;
    let Some(mut data) = object_data(Some(&operation.data)) else {
        return invalid_parameter("operations", "Key 'data' must be an array");
    };
    let permissions = match target.operation_permissions(data.remove("$permissions"))? {
        Ok(permissions) => permissions,
        Err(rejected) => return Ok(rejected),
    };
    let snapshot = if action == Action::Create {
        None
    } else {
        transactions::snapshot(db, args, scope.family, scope.transaction, id, scope.roles, SnapshotAccess::Read).await?
    };
    if !matches!(action, Action::Create | Action::Upsert) && snapshot.is_none() {
        return numbers::Failure::MissingRecord(id.to_owned()).response(scope.family, None);
    }
    match action {
        Action::Create => {
            if !scope.privileged && !target.collection_granted {
                return Denial::Unauthorized.response();
            }
            let omitted = permissions.is_none();
            let permissions = permissions.unwrap_or_default();
            super::nested::assign_ids(&schema, &mut data)?;
            let now = String::from(JsDate::from(Date::now()).to_iso_string());
            let supplied = data.clone();
            let mut pending = data.clone();
            schema::strip_generated_fields(&mut pending);
            target.stamp_create(&mut pending, id, permissions.clone());
            if omitted {
                // The reference stages the operation's data as sent (`Operations/Create.php`), so its
                // pending view has no `$permissions` until the commit writes the record with none.
                pending.remove("$permissions");
            }
            // The plan replaces the nested objects with their ids before the parent is validated.
            let (nested, nested_error) =
                match super::nested::plan(&target, &schema, &mut data, &now, &permissions).await {
                    Ok(planned) => planned,
                    Err(problem) => return problem.response(target.item()),
                };
            let invalid = match target.prepare_staged_create(&mut data, id, permissions, &schema) {
                Ok(invalid) => invalid,
                Err(problem) => return problem.response(target.item()),
            }
            .or(nested_error);
            let mut parsed = data.clone();
            let operator_error =
                schema::parse_nested_fields(&schema.attributes, &mut parsed).err().map(staged::operator_error);
            if operator_error.is_none() {
                data = parsed;
            }
            let invalid = operator_error.or(invalid);
            // Deferred creates stage the envelope in the journal and in the pending view; the
            // transaction reader decrypts it for an authorized caller.
            schema::seal_plain(target.env, &schema.attributes, &mut data)?;
            schema::seal_plain(target.env, &schema.attributes, &mut pending)?;
            let relation_actions = super::relations::plan(&target, &schema, &supplied, &data, id, false);
            let mut stored = data.clone();
            schema::strip_relationship_fields(&schema.attributes, &mut stored);
            let view_patch = (data != pending || schema::virtual_relationship_write(&schema.attributes, &stored))
                .then_some(StagedView { patch: &pending, merge_committed: false });
            let rejected = transactions::stage_write(
                db,
                StagedWrite {
                    args,
                    family: scope.family,
                    transaction: scope.transaction,
                    record: id,
                    revision: &schema.revision,
                    data: &stored,
                    validation_error: invalid.as_deref(),
                    action: "create",
                    previous: None,
                    preview_patch: None,
                    patch: None,
                    view_patch,
                    relations: &relation_actions,
                    nested: &nested,
                    special: StagedAction::Write,
                },
            )
            .await?;
            match rejected {
                Some(response) => Ok(response),
                None => Response::empty(),
            }
        }
        Action::Update => target.staged_update(scope.transaction, id, data, permissions, &schema).await,
        Action::Delete => target.staged_delete(scope.transaction, id).await,
        Action::Upsert => {
            if !scope.privileged {
                let allowed = if let Some(previous) = &snapshot {
                    has_record_grant(
                        &previous.response,
                        parent.record_security == Some(1),
                        target.collection_granted,
                        &grants,
                    )?
                } else {
                    let create = serde_json::to_string(
                        &scope.roles.iter().map(|role| permissions::format("create", role)).collect::<Vec<_>>(),
                    )?;
                    parent_for_create(db, args, &create, scope.family).await?
                };
                if !allowed {
                    return Denial::Unauthorized.response();
                }
            }
            let inherit_permissions = permissions.is_none();
            let permissions = permissions.as_deref().or_else(|| snapshot.is_none().then_some(&[][..]));
            target.staged_upsert(scope.transaction, id, &data, permissions, inherit_permissions, &schema).await
        }
        Action::Increment | Action::Decrement => {
            let field_key = if tables { "column" } else { "attribute" };
            let Some(field) = data.get(field_key).and_then(Value::as_str).filter(|field| valid_id(field)) else {
                return invalid_parameter("operations", &format!("Key '{field_key}' must be a valid key"));
            };
            let direction = if action == Action::Increment { Direction::Increment } else { Direction::Decrement };
            let amount = match data.get("value") {
                None => Number::from(1),
                Some(value) => match number(value) {
                    Some(number) => number,
                    None => return invalid_parameter("operations", "Key 'value' must be a numeric value"),
                },
            };
            let bound = match data.get(direction.bound_name()).filter(|value| !value.is_null()) {
                None => None,
                Some(value) => match number(value) {
                    Some(number) => Some(number),
                    None => return invalid_parameter("operations", "The numeric bound must be a number"),
                },
            };
            if !scope.privileged
                && let Some(previous) = &snapshot
                && !has_record_grant(
                    &previous.response,
                    parent.record_security == Some(1),
                    target.collection_granted,
                    &grants,
                )?
            {
                return Denial::Unauthorized.response();
            }
            let change = numbers::Change { field, direction, amount: &amount, bound: bound.as_ref() };
            target.stage_number(id, scope.transaction, &change, &schema).await
        }
        _ => unreachable!("bulk operations were dispatched before the record-specific branches"),
    }
}

async fn parent_for_create(db: &D1Database, args: [&str; 5], create: &str, family: Family) -> Result<bool> {
    Ok(parent(db, &[args[0], args[1], args[2], create], family)
        .await?
        .is_some_and(|parent| parent.collection_granted != 0))
}

fn has_record_grant(response: &str, secured: bool, parent_granted: bool, required: &str) -> Result<bool> {
    if parent_granted {
        return Ok(true);
    }
    if !secured {
        return Ok(false);
    }
    let record: Value = serde_json::from_str(response)?;
    let required: Vec<String> = serde_json::from_str(required)?;
    Ok(record["$permissions"].as_array().is_some_and(|grants| {
        grants
            .iter()
            .any(|grant| grant.as_str().is_some_and(|grant| required.iter().any(|permission| permission == grant)))
    }))
}

impl Target<'_> {
    fn operation_permissions(
        &self,
        supplied: Option<Value>,
    ) -> Result<std::result::Result<Option<Vec<String>>, Response>> {
        let supplied = supplied.filter(|value| !value.is_null());
        if supplied.as_ref().is_some_and(|value| !value.is_array()) {
            return Ok(Err(http::error(
                400,
                "general_bad_request",
                "Permissions must be an array of permission strings.",
            )?));
        }
        match self.grants(supplied.as_ref(), false, self.privileged) {
            Ok(permissions) => Ok(Ok(permissions)),
            Err(rejected) => {
                let response = rejected?;
                if response.status_code() == 400 {
                    Ok(Err(http::error(
                        400,
                        "general_bad_request",
                        "Permissions must contain valid permission strings.",
                    )?))
                } else {
                    Ok(Err(response))
                }
            }
        }
    }

    async fn stage_group_operation(
        &self,
        env: &Env,
        transaction: &str,
        operation: &Operation,
        schema: &Schema,
    ) -> Result<Response> {
        if matches!(operation.action, Action::BulkCreate | Action::BulkUpsert) {
            let Some(items) = operation.data.as_array() else {
                return invalid_parameter("operations", "Key 'data' must contain an array of records");
            };
            let mut input = Vec::with_capacity(items.len());
            for item in items {
                let Some(mut record) = object_data(Some(item)) else {
                    return invalid_parameter("operations", "Every bulk record must be an object");
                };
                if let Some(grants) = match self.operation_permissions(record.remove("$permissions"))? {
                    Ok(grants) => grants,
                    Err(rejected) => return Ok(rejected),
                } {
                    record.insert("$permissions".to_owned(), Value::from(grants));
                }
                input.push(Value::Object(record));
            }
            if operation.action == Action::BulkUpsert {
                return self.write_batch(&Map::new(), &input, "upsert", Some(transaction), None).await;
            }
            if input.is_empty() {
                let rejected =
                    transactions::stage_empty_operation(self.db, self.args, self.family, transaction, &schema.revision)
                        .await?;
                return match rejected {
                    Some(response) => Ok(response),
                    None => Response::empty(),
                };
            }
            return self.write_batch(&Map::new(), &input, "create", Some(transaction), None).await;
        }
        let mut body = Map::from_iter([
            ("transactionId".to_owned(), Value::from(transaction)),
            ("queries".to_owned(), operation.data["queries"].clone()),
        ]);
        let action = if operation.action == Action::BulkUpdate {
            let Some(mut patch) = object_data(operation.data.get("data")) else {
                return invalid_parameter("operations", "Key 'data.data' must be an array for bulkUpdate");
            };
            if let Some(permissions) = match self.operation_permissions(patch.remove("$permissions"))? {
                Ok(permissions) => permissions,
                Err(rejected) => return Ok(rejected),
            } {
                patch.insert("$permissions".to_owned(), Value::from(permissions));
            }
            body.insert("data".to_owned(), Value::Object(patch));
            "update"
        } else {
            "delete"
        };
        self.mutate_batch(&body, env, action, true).await
    }
}
