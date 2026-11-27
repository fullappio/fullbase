use std::{collections::BTreeSet, fmt::Write};

use chrono::{SecondsFormat, TimeDelta};
use serde::Deserialize;
use serde_json::{Map, Value};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
    js_sys::Date as JsDate,
};

mod bulk;
pub(crate) mod cascade;
pub(crate) mod deletes;
mod mutations;
mod nested;
mod numeric;
mod operations;
pub(crate) mod relations;
mod staged;
mod upsert;
pub(super) use mutations::prune_filtered_operators;
pub(crate) use operations::stage_operation;
pub(crate) use staged::{OperatorQuery, resolve_operator_patch};
pub(crate) use upsert::OperatorUpsert;

use super::{decrypt_value, encrypt_value, privileged_gate, record_event_namespace, records, schema};
use crate::{
    access::Denial,
    collections::{collection_missing, invalid_id},
    databases::{Family, valid_id},
    http, identifiers,
    permissions::{self, format as permission},
    session::SessionUser,
    transactions::{self, StagedAction, StagedView, StagedWrite},
};

pub(super) struct Target<'a> {
    pub db: &'a D1Database,
    pub env: &'a Env,
    pub args: [&'a str; 5],
    pub roles: &'a [String],
    pub actor: Option<&'a str>,
    pub session: Option<&'a SessionUser>,
    pub family: Family,
    pub privileged: bool,
    pub collection_granted: bool,
}

#[derive(Deserialize)]
struct Snapshot {
    response: String,
    mutation_token: Option<String>,
    granted: u8,
    read_granted: u8,
}

struct Change<'a> {
    previous: Option<&'a Snapshot>,
    allowed_actions: &'a str,
    check_unique: bool,
    write_record: bool,
}

#[derive(Deserialize)]
struct Check {
    eligible: u8,
    duplicate_value: u8,
    schema_current: u8,
    record_exists: u8,
}

#[derive(Deserialize)]
struct NestedRow {
    #[serde(rename = "response")]
    response: String,
    update_granted: u8,
}

#[derive(Deserialize)]
struct SchemaRow {
    revision: String,
    definition: Option<String>,
    hidden_key: Option<String>,
    relationship: u8,
}

struct Schema {
    revision: String,
    attributes: Vec<schema::Attribute>,
    hidden: Vec<String>,
    has_relationships: bool,
}

const RECORD_KEY: &str = "project_id = ?1 AND database_id = ?2 AND collection_id = ?3 AND id = ?6";
pub(crate) fn same_schema_using(database: &str, collection: &str, revision: &str) -> String {
    format!(
        "SELECT 1 FROM platform_collection_catalog
         WHERE project_id = ?1 AND database_id = {database} AND id = {collection}
           AND (coalesce(source_sequence, rowid) || ':' || schema_revision) = {revision}"
    )
}

pub(crate) fn same_schema(revision: &str) -> String {
    same_schema_using("?2", "?3", revision)
}

pub(crate) fn create_target_using(
    family: Family,
    database: &str,
    collection: &str,
    proofs: &str,
    grants: &str,
) -> String {
    let types = family.allowed_types();
    let authorized = privileged_gate();
    format!(
        r#"
    SELECT coalesce(seq.last_sequence, 0) + 1 AS sequence
    FROM platform_collection_catalog c
    JOIN platform_database_catalog d ON d.project_id = c.project_id AND d.id = c.database_id
    LEFT JOIN platform_record_sequences seq
      ON seq.project_id = c.project_id AND seq.database_id = c.database_id AND seq.collection_id = c.id
    WHERE c.project_id = ?1 AND c.database_id = {database} AND c.id = {collection} AND d.type IN {types}
      AND ({authorized} OR (json_extract({proofs}, '$.scopes') IS NULL
        AND json_extract(d.response, '$.enabled') AND json_extract(c.response, '$.enabled') AND
        EXISTS (SELECT 1 FROM json_each(c.response, '$."$permissions"') p JOIN json_each({grants}) a ON a.value = p.value)))
"#
    )
}

pub(crate) fn create_target(family: Family) -> String {
    create_target_using(family, "?2", "?3", "?5", "?4")
}

/// An update of an existing record needs the record and its update permission, from the collection
/// ACL or from the document ACL when document security is on.
pub(crate) fn update_target_using(
    family: Family,
    database: &str,
    collection: &str,
    proofs: &str,
    grants: &str,
    record: &str,
) -> String {
    let types = family.allowed_types();
    let authorized = crate::project::GRANTED
        .replace("?3", "json_extract(credential, '$.scopes')")
        .replace("?2", "credential")
        .replace("credential", proofs);
    format!(
        r#"
    SELECT 1
    FROM platform_collection_catalog c
    JOIN platform_database_catalog d ON d.project_id = c.project_id AND d.id = c.database_id
    JOIN platform_data_records r ON r.project_id = c.project_id AND r.database_id = c.database_id
      AND r.collection_id = c.id AND r.id = {record}
    WHERE c.project_id = ?1 AND c.database_id = {database} AND c.id = {collection} AND d.type IN {types}
      AND ({authorized} OR (json_extract({proofs}, '$.scopes') IS NULL
        AND json_extract(d.response, '$.enabled') AND json_extract(c.response, '$.enabled') AND (
          EXISTS (SELECT 1 FROM json_each(c.response, '$."$permissions"') p JOIN json_each({grants}) a ON a.value = p.value
                  WHERE substr(p.value, 1, 7) = 'update(')
          OR (json_extract(c.response, '$.documentSecurity')=1
            AND EXISTS (SELECT 1 FROM json_each(r.response, '$."$permissions"') p JOIN json_each({grants}) a ON a.value = p.value
                        WHERE substr(p.value, 1, 7) = 'update(')))))
"#
    )
}

// The target's unique index can contain several attributes. A different
// value in any component, including NULL, makes the other row distinct.
const UNIQUE_INDEXES: &str = "
    SELECT s.definition FROM platform_collection_schema s
    WHERE (s.project_id,s.database_id,s.collection_id) = (?1,?2,?3) AND s.kind = 'index'
      AND json_extract(s.definition, '$.type') = 'unique'
      AND coalesce(json_extract(s.definition, '$.status'), 'available') = 'available'
      AND EXISTS (SELECT 1 FROM json_each(s.definition, '$.attributes'))";

pub(crate) fn same_unique_values(candidate: &str, existing: &str) -> String {
    format!(
        "NOT EXISTS (
        SELECT 1 FROM (
          SELECT json_extract({candidate}, '$.' || json_quote(a.value)) AS candidate,
                 json_extract({existing}, '$.' || json_quote(a.value)) AS existing,
                 json_extract(idx.definition, '$.lengths[' || a.key || ']') AS prefix
          FROM json_each(idx.definition, '$.attributes') a
        ) AS parts
        WHERE candidate IS NULL
           OR CASE WHEN prefix > 0 AND typeof(candidate) = 'text' THEN substr(candidate, 1, prefix) ELSE candidate END
              IS NOT
              CASE WHEN prefix > 0 AND typeof(existing) = 'text' THEN substr(existing, 1, prefix) ELSE existing END
      )"
    )
}

#[derive(serde::Deserialize)]
struct IdRow {
    id: String,
}

/// The immediate parent of a nested document, and the relationship attribute that reaches it.
/// Immediate writes insert the parent before the child and guard the child's insert on the
/// parent's mutation token, so a second nesting level can gate on the middle document.
#[derive(Clone)]
pub(crate) struct NestedEdge {
    pub(crate) collection: String,
    pub(crate) id: String,
    pub(crate) key: String,
    pub(crate) relation_type: String,
    pub(crate) side: Option<String>,
    pub(crate) two_way: bool,
    pub(crate) two_way_key: Option<String>,
}

pub(crate) struct NestedDocument {
    pub(crate) collection: String,
    pub(crate) id: String,
    pub(crate) revision: String,
    pub(crate) kind: &'static str,
    pub(crate) permissions: Option<Vec<String>>,
    pub(crate) payload: Map<String, Value>,
    /// `None` for a document nested directly in the written parent; a deeper document points at
    /// the middle document that contains it.
    pub(crate) parent: Option<NestedEdge>,
    /// True when this document itself contains planned children; an unchanged nested update then
    /// still refreshes its mutation token so the children's inserts can gate on it.
    pub(crate) has_children: bool,
}

fn relationship_failure(error: &worker::Error) -> Option<String> {
    let message = error.to_string();
    let marker = "relationship_value_invalid:";
    if let Some(start) = message.find(marker) {
        let id = message[start + marker.len()..]
            .chars()
            .take_while(|character| character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_'))
            .collect::<String>();
        if !id.is_empty() {
            return Some(format!("Relationship value '{id}' does not exist in the related collection."));
        }
    }
    message
        .contains("relationship_value_invalid")
        .then(|| "A related document does not exist in the related collection.".to_owned())
}

/// A deferred commit writes each staged nested document from its spec alone, so a document
/// nested in a nested document carries its link in the payload: the middle document keeps the
/// related id when its own column stores the key, and the child gets the middle id under the
/// two-way key when the inverse side stores it. A link that only a junction row could hold
/// (`manyToMany`, or a one-way virtual key) has no spec form and stays unsupported.
fn deferred_links(
    children: &mut [NestedDocument],
    collection: &str,
    id: &str,
) -> std::result::Result<(), schema::Problem> {
    for child in children.iter_mut() {
        let Some(edge) = child.parent.as_ref().filter(|edge| edge.collection == collection && edge.id == id) else {
            continue;
        };
        let side = edge.side.as_deref().unwrap_or("parent");
        let inverse = if side == "parent" { "child" } else { "parent" };
        let middle_stores = edge.relation_type != "manyToMany"
            && schema::relationship_stores_key(&edge.relation_type, side, edge.two_way);
        let inverse_key = edge
            .two_way_key
            .clone()
            .filter(|_| edge.two_way && edge.relation_type != "manyToMany")
            .filter(|_| schema::relationship_stores_key(&edge.relation_type, inverse, true));
        if let Some(key) = &inverse_key {
            child.payload.insert(key.clone(), Value::String(id.to_owned()));
        }
        if !middle_stores && inverse_key.is_none() {
            return Err(schema::Problem::Unsupported("Nested relationship documents have not been ported."));
        }
    }
    Ok(())
}

fn nested_fields(value: &Value) -> Option<Map<String, Value>> {
    let Value::Object(fields) = value else { return None };
    const METADATA: &[&str] = &[
        "$id",
        "$createdAt",
        "$updatedAt",
        "$databaseId",
        "$collectionId",
        "$tableId",
        "$sequence",
        "$tenant",
        "$collection",
    ];
    let user = fields.keys().any(|key| !METADATA.contains(&key.as_str()));
    user.then(|| fields.clone())
}

/// The related id one item of a relationship list names: the id itself or a nested
/// document's `$id`; `None` for a nested document still without one.
fn relation_item_id(value: &Value) -> Option<String> {
    match value {
        Value::String(id) => Some(id.clone()),
        Value::Object(fields) => fields.get("$id").and_then(Value::as_str).map(str::to_owned),
        _ => None,
    }
}

fn relationship_ids(value: Option<&Value>) -> BTreeSet<String> {
    fn add(value: &Value, ids: &mut BTreeSet<String>) {
        let id = match value {
            Value::String(id) => Some(id.as_str()),
            Value::Object(fields) => fields.get("$id").and_then(Value::as_str),
            _ => None,
        };
        if let Some(id) = id.filter(|id| valid_id(id)) {
            ids.insert(id.to_owned());
        }
    }
    let mut ids = BTreeSet::new();
    match value {
        Some(Value::Array(items)) => items.iter().for_each(|item| add(item, &mut ids)),
        Some(value) => add(value, &mut ids),
        None => {}
    }
    ids
}

impl Target<'_> {
    fn tables(&self) -> bool {
        self.family == Family::Tables
    }

    pub async fn respond(&self, request: &mut Request, env: &Env, id: Option<&str>) -> Result<Response> {
        let creating = id.is_none();
        let item = self.item();
        let collection = self.args[2];
        let body = match request.json::<Map<String, Value>>().await {
            Ok(body) => body,
            Err(_) => return http::error(400, "general_argument_invalid", "Invalid JSON object"),
        };
        // Utopia reads a POST/PUT/PATCH param from the body only (`packages/http` Swoole
        // `Request::generateInput`): a `transactionId` in the query string is ignored.
        let transaction = match body.get("transactionId").filter(|value| !value.is_null()) {
            Some(value) => match value.as_str() {
                Some(value) => Some(std::borrow::Cow::Borrowed(value)),
                None => return invalid_id("transactionId"),
            },
            None => None,
        };
        if transaction.as_deref().is_some_and(|id| !valid_id(id)) {
            return invalid_id("transactionId");
        }
        if creating && request.method() == Method::Put {
            return self.bulk_upsert(env, &body, transaction.as_deref()).await;
        }
        let Some(mut data) = object_data(body.get("data")) else {
            return invalid_data();
        };
        let group = if self.tables() { "rows" } else { "documents" };
        if creating && body.get(group).is_some_and(|value| !value.is_null()) {
            match body[group].as_array() {
                Some(items) if items.is_empty() => {}
                Some(_) if !data.is_empty() => {
                    return http::error(
                        400,
                        "general_bad_request",
                        &format!("You can only send one of the following parameters: data, {group}"),
                    );
                }
                Some(items) => return self.bulk_create(env, &body, items, transaction.as_deref()).await,
                None => {
                    return http::error(
                        400,
                        "general_argument_invalid",
                        &format!("Invalid `{group}` param: Value must be an array"),
                    );
                }
            }
        }
        if creating && data.is_empty() && matches!(self.family, Family::Tables | Family::Vectors) {
            let message = format!("The {item} data is missing. Try again with {item} data populated");
            return http::error(400, &format!("{item}_missing_data"), &message);
        }
        let provided = body.get("permissions").filter(|value| !value.is_null());
        if !creating && data.is_empty() && provided.is_none() {
            let message = format!(
                "The {item} data and permissions are missing. You must provide either {item} data or permissions to be updated."
            );
            return http::error(400, &format!("{item}_missing_payload"), &message);
        }
        let id_parameter = if self.tables() { "rowId" } else { "documentId" };
        let generated;
        let id = match id.or_else(|| body.get(id_parameter).and_then(Value::as_str)) {
            Some("unique()") if creating => {
                generated = identifiers::unique()?;
                generated.as_str()
            }
            Some(value) if valid_id(value) => value,
            None if creating && !body.contains_key(id_parameter) => {
                let entity = if self.tables() { "Row" } else { "Document" };
                return http::error(
                    400,
                    &format!("{item}_missing_data"),
                    &format!("{entity} ID is required when creating a single {item}."),
                );
            }
            _ => return invalid_id(id_parameter),
        };
        if creating && !self.privileged && !self.collection_granted {
            return Denial::Unauthorized.response();
        }
        let permissions = match self.grants(provided, creating, self.privileged) {
            Ok(grants) => grants,
            Err(rejection) => return rejection,
        };
        let Some(schema) = self.schema().await? else {
            return collection_missing(self.tables(), collection);
        };
        let attributes = &schema.attributes;
        let operation = if creating { "create" } else { "update" };

        if creating {
            if let Some(transaction) = transaction {
                let proof = transactions::with_client(serde_json::from_str(self.args[4])?, self.session)?;
                let permissions = permissions.unwrap_or_default();
                let mut data = data;
                nested::assign_ids(&schema, &mut data)?;
                let now = String::from(JsDate::from(Date::now()).to_iso_string());
                let supplied = data.clone();
                // The pending view keeps the nested objects so callers see the full documents, while the
                // plan replaces them with their ids for the staged parent and the commit.
                let mut pending = data.clone();
                schema::strip_generated_fields(&mut pending);
                self.stamp_create(&mut pending, id, permissions.clone());
                nested::pending_fields(&schema, &mut pending);
                let (nested, nested_error) = match nested::plan(self, &schema, &mut data, &now, &permissions).await {
                    Ok(planned) => planned,
                    Err(problem) => return problem.response(item),
                };
                let validation_error = match self.prepare_staged_create(&mut data, id, permissions, &schema) {
                    Ok(error) => error,
                    Err(problem) => return problem.response(item),
                }
                .or(nested_error);
                // Appwrite stages the raw descriptor and parses it at commit. Keep the pending view raw while
                // storing the value the commit will write.
                let mut parsed = data.clone();
                let operator_error =
                    schema::parse_nested_fields(attributes, &mut parsed).err().map(staged::operator_error);
                if operator_error.is_none() {
                    data = parsed;
                }
                let validation_error = operator_error.or(validation_error);
                let relation_actions = relations::plan(self, &schema, &supplied, &data, id, false);
                // The staged payload, the pending view and the commit patch keep the envelope; the
                // response below puts the caller's plaintext back.
                schema::seal_plain(self.env, attributes, &mut data)?;
                let mut stored = data.clone();
                schema::strip_relationship_fields(&schema.attributes, &mut stored);
                let mut args = self.args;
                args[4] = &proof;
                // The answer keeps what the caller sent (`new Document($data)`); the stored value is the
                // validated one, so a number for an encrypted string is answered as sent.
                let visible = schema::seal_plain(self.env, attributes, &mut pending)?;
                let view_patch = (data != pending || schema::virtual_relationship_write(attributes, &stored))
                    .then_some(StagedView { patch: &pending, merge_committed: false });
                let result = transactions::stage_write(
                    self.db,
                    StagedWrite {
                        args,
                        family: self.family,
                        transaction: &transaction,
                        record: id,
                        revision: &schema.revision,
                        data: &stored,
                        validation_error: validation_error.as_deref(),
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
                if let Some(rejected) = result {
                    return Ok(rejected);
                }
                pending.entry("$createdAt".to_owned()).or_insert_with(|| Value::from(""));
                pending.entry("$updatedAt".to_owned()).or_insert_with(|| Value::from(""));
                pending.insert("$sequence".to_owned(), Value::from(""));
                let mut response = self.public_record(&serde_json::to_string(&pending)?, &schema)?;
                for (key, value) in visible {
                    if !schema.hidden.iter().any(|hidden| hidden == &key) {
                        response.insert(key, value);
                    }
                }
                return Ok(http::json_response(&response)?.with_status(201));
            }
            let now = String::from(JsDate::from(Date::now()).to_iso_string());
            let base_permissions = permissions.clone().unwrap_or_default();
            let nested = match self.prepare_nested(&mut data, &schema, &now, &base_permissions, true).await {
                Ok(nested) => nested,
                Err(problem) => return problem.response(item),
            };
            if let Err(problem) =
                self.prepare_immediate_create(&mut data, id, permissions.unwrap_or_default(), &now, &schema)
            {
                return problem.response(item);
            }
            let change =
                Change { previous: None, allowed_actions: self.args[3], check_unique: true, write_record: true };
            return self
                .store(id, operation, data, change, &now, &schema, &nested)
                .await?
                .ok_or_else(|| worker::Error::RustError("record creation completed without a response".to_owned()));
        }

        if let Some(transaction) = transaction {
            if request.method() == Method::Put {
                return self.staged_upsert(&transaction, id, &data, permissions.as_deref(), false, &schema).await;
            }
            return self.staged_update(&transaction, id, data, permissions, &schema).await;
        }

        let request_time = match request.headers().get("x-appwrite-timestamp")?.filter(|value| !value.is_empty()) {
            Some(value) => match schema::parse_timestamp(&value) {
                Some(time) => Some(time),
                None => {
                    return http::error(400, "general_argument_invalid", "Invalid X-Appwrite-Timestamp header value");
                }
            },
            None => None,
        };
        if request.method() == Method::Put {
            return self.upsert(id, &data, permissions, &schema).await;
        }
        let read_grants = self.roles.iter().map(|role| permission("read", role)).collect::<Vec<_>>();
        let read_grants = serde_json::to_string(&read_grants)?;
        for _ in 0..4 {
            let Some(snapshot) = self.snapshot(id, &read_grants).await? else {
                let entity = if self.tables() { "Row" } else { "Document" };
                return http::error(
                    404,
                    &format!("{item}_not_found"),
                    &format!("{entity} with the requested ID '{id}' could not be found."),
                );
            };
            if snapshot.granted == 0 && snapshot.read_granted == 0 {
                return Denial::Unauthorized.response();
            }
            let mut current: Map<String, Value> = serde_json::from_str(&snapshot.response)?;
            let mut patch = data.clone();
            let now = String::from(JsDate::from(Date::now()).to_iso_string());
            let base_permissions = permissions.clone().unwrap_or_else(|| {
                current
                    .get("$permissions")
                    .and_then(Value::as_array)
                    .map(|items| items.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                    .unwrap_or_default()
            });
            let nested = match self.prepare_nested(&mut patch, &schema, &now, &base_permissions, true).await {
                Ok(nested) => nested,
                Err(problem) => return problem.response(item),
            };
            let operator_write =
                match schema::apply_operators(self.family, attributes, &mut patch, Some(&current), &now) {
                    Ok(write) => write,
                    Err(problem) => return problem.response(item),
                };
            if let Err(problem) =
                schema::validate_immediate(self.family, attributes, &mut patch, Some(&current), self.privileged)
            {
                return problem.response(item);
            }
            if let Some(permissions) = &permissions {
                patch.insert("$permissions".to_owned(), Value::from(permissions.clone()));
            }
            let changed =
                operator_write || patch.iter().any(|(key, value)| current.get(key).unwrap_or(&Value::Null) != value);
            // A virtual relationship (one the parent does not store) is not part of the stored
            // patch; only a change of its related ids refreshes the parent's `$updatedAt`.
            let mut stored_patch = patch.clone();
            schema::strip_relationship_fields(attributes, &mut stored_patch);
            let mut stored_changed = operator_write
                || stored_patch.iter().any(|(key, value)| current.get(key).unwrap_or(&Value::Null) != value);
            // The reference's `updateDocument()` compares a virtual relationship's related ids,
            // in order, with the ones the row has: a different list refreshes `$updatedAt`,
            // the same ids (even as nested documents) do not.
            if !stored_changed {
                stored_changed = self.virtual_relations_changed(attributes, &patch, id).await?;
            }
            let (granted, allowed_actions) = if changed {
                (snapshot.granted != 0, self.args[3])
            } else {
                (snapshot.read_granted != 0, read_grants.as_str())
            };
            if !granted {
                return Denial::Unauthorized.response();
            }
            let old_updated_at = current.get("$updatedAt").and_then(Value::as_str).and_then(schema::parse_timestamp);
            if old_updated_at.zip(request_time).is_some_and(|(old, requested)| old > requested) {
                return self.update_conflict();
            }
            if stored_changed && !patch.contains_key("$updatedAt") {
                let last = old_updated_at.and_then(|value| value.checked_add_signed(TimeDelta::milliseconds(1)));
                let next = last
                    .filter(|value| schema::parse_timestamp(&now).is_some_and(|now| *value > now))
                    .map_or_else(|| now.clone(), |value| value.to_rfc3339_opts(SecondsFormat::Millis, true));
                patch.insert("$updatedAt".to_owned(), Value::from(next));
            }
            current.extend(patch);
            schema::normalize_relationships(attributes, &mut current);
            let change = Change { previous: Some(&snapshot), allowed_actions, check_unique: true, write_record: true };
            if let Some(response) = self.store(id, operation, current, change, &now, &schema, &nested).await? {
                return Ok(response);
            }
        }
        self.update_conflict()
    }

    /// Create a document for an immediate write. The caller seals the encrypted plaintext in
    /// `store` once this validation succeeds, so encrypted attributes validate like any string.
    fn prepare_create(
        &self,
        document: &mut Map<String, Value>,
        id: &str,
        permissions: Vec<String>,
        now: &str,
        schema: &Schema,
    ) -> std::result::Result<(), schema::Problem> {
        schema::validate_immediate(self.family, &schema.attributes, document, None, self.privileged)?;
        self.stamp_create(document, id, permissions);
        document.entry("$createdAt").or_insert_with(|| Value::from(now));
        document.entry("$updatedAt").or_insert_with(|| Value::from(now));
        Ok(())
    }

    /// The single immediate create validates and seals encrypted attributes in `store`.
    fn prepare_immediate_create(
        &self,
        document: &mut Map<String, Value>,
        id: &str,
        permissions: Vec<String>,
        now: &str,
        schema: &Schema,
    ) -> std::result::Result<(), schema::Problem> {
        schema::validate_immediate(self.family, &schema.attributes, document, None, self.privileged)?;
        self.stamp_create(document, id, permissions);
        document.entry("$createdAt").or_insert_with(|| Value::from(now));
        document.entry("$updatedAt").or_insert_with(|| Value::from(now));
        Ok(())
    }

    fn prepare_staged_create(
        &self,
        document: &mut Map<String, Value>,
        id: &str,
        permissions: Vec<String>,
        schema: &Schema,
    ) -> std::result::Result<Option<String>, schema::Problem> {
        let mut checked = document.clone();
        let error =
            match schema::validate_immediate(self.family, &schema.attributes, &mut checked, None, self.privileged) {
                Ok(()) => {
                    *document = checked;
                    None
                }
                Err(schema::Problem::Invalid(message)) => {
                    schema::strip_generated_fields(document);
                    if !self.privileged {
                        document.remove("$createdAt");
                        document.remove("$updatedAt");
                    }
                    Some(message)
                }
                Err(problem) => return Err(problem),
            };
        self.stamp_create(document, id, permissions);
        Ok(error)
    }

    fn stamp_create(&self, document: &mut Map<String, Value>, id: &str, permissions: Vec<String>) {
        let [_, database, collection, _, _] = self.args;
        document.insert("$id".to_owned(), Value::from(id));
        document.insert("$databaseId".to_owned(), Value::from(database));
        document.insert("$collectionId".to_owned(), Value::from(collection));
        document.insert("$permissions".to_owned(), Value::from(permissions));
    }

    async fn schema(&self) -> Result<Option<Schema>> {
        Schema::load(self.db, [self.args[0], self.args[1], self.args[2]]).await
    }
}

impl Schema {
    async fn load(db: &D1Database, scope: [&str; 3]) -> Result<Option<Self>> {
        let rows = db
            .prepare(
                "SELECT (coalesce(c.source_sequence, c.rowid) || ':' || c.schema_revision) AS revision,
                        CASE WHEN coalesce(json_extract(s.definition, '$.status'), 'available') = 'available'
                             THEN coalesce(s.validation, s.definition) END AS definition,
                        CASE WHEN json_extract(s.definition, '$.status') <> 'available' THEN s.key END AS hidden_key,
                        coalesce(json_extract(s.definition, '$.type') = 'relationship', 0) AS relationship
                 FROM platform_collection_catalog c
                 LEFT JOIN platform_collection_schema s
                   ON s.project_id = c.project_id AND s.database_id = c.database_id AND s.collection_id = c.id
                  AND s.kind = 'attribute'
                 WHERE c.project_id = ?1 AND c.database_id = ?2 AND c.id = ?3 ORDER BY s.position",
            )
            .bind_refs(scope.map(D1Type::Text).iter())?
            .all()
            .await?
            .results::<SchemaRow>()?;
        let Some(revision) = rows.first().map(|row| row.revision.clone()) else {
            return Ok(None);
        };
        let mut attributes = Vec::new();
        let mut hidden = Vec::new();
        let has_relationships = rows.iter().any(|row| row.relationship != 0);
        for row in rows {
            if let Some(definition) = row.definition {
                attributes.push(serde_json::from_str(&definition)?);
            }
            if let Some(key) = row.hidden_key {
                hidden.push(key);
            }
        }
        Ok(Some(Schema { revision, attributes, hidden, has_relationships }))
    }
}

impl Target<'_> {
    async fn snapshot(&self, id: &str, read_grants: &str) -> Result<Option<Snapshot>> {
        let source = records(self.family);
        let read = source.replace("?4", "?7");
        self.db
            .prepare(format!(
                "SELECT stored.response, stored.mutation_token,
                    EXISTS (SELECT 1 FROM ({source}) WHERE cursor_key = ?6) AS granted,
                    EXISTS (SELECT 1 FROM ({read}) WHERE cursor_key = ?6) AS read_granted
                 FROM platform_data_records stored WHERE {RECORD_KEY}"
            ))
            .bind_refs(self.args.into_iter().chain([id, read_grants]).map(D1Type::Text).collect::<Vec<_>>().iter())?
            .first::<Snapshot>(None)
            .await
    }

    async fn store(
        &self,
        id: &str,
        operation: &str,
        data: Map<String, Value>,
        change: Change<'_>,
        now: &str,
        schema: &Schema,
        nested: &[NestedDocument],
    ) -> Result<Option<Response>> {
        let creating = change.previous.is_none();
        let item = self.item();
        let [project, database, collection, _, _] = self.args;
        let (parents, children, parent) =
            if self.tables() { ("tables", "rows", "table") } else { ("collections", "documents", "collection") };
        let namespace = record_event_namespace(self.family);
        let event = format!("{namespace}.{database}.{parents}.{collection}.{children}.{id}.{operation}");
        let audit = format!("{item}.{operation}");
        let mut resource = format!("database/{database}/{parent}/{collection}");
        if operation != "create" {
            write!(&mut resource, "/{item}/{id}").expect("String writes cannot fail");
        }
        let mut stored = data.clone();
        for attribute in schema.attributes.iter().filter(|attribute| attribute.kind == "relationship") {
            if !attribute.stores_relationship_key() {
                stored.remove(&attribute.key);
            }
        }
        // Values retained from an existing row already carry their envelope. A supplied value,
        // including the same plaintext again, is sealed with a fresh nonce.
        let current: Option<Map<String, Value>> =
            change.previous.map(|previous| serde_json::from_str(&previous.response)).transpose()?;
        let mut visible = Map::new();
        for attribute in schema.attributes.iter().filter(|attribute| attribute.encrypts()) {
            let Some(value) = stored.get(&attribute.key).cloned() else { continue };
            if value.is_null() {
                continue;
            }
            let retained = current.as_ref().is_some_and(|current| current.get(&attribute.key) == Some(&value));
            let plaintext = if retained { decrypt_value(self.env, &value)? } else { value.clone() };
            if !retained {
                stored.insert(attribute.key.clone(), encrypt_value(self.env, &value)?);
            }
            visible.insert(attribute.key.clone(), plaintext);
        }
        let payload = serde_json::to_string(&stored)?;
        // Both the record and the event payload must fit a D1 row.
        if payload.len() + project.len() + self.actor.unwrap_or("").len() + event.len() + resource.len() + 256
            > 2_000_000
        {
            return Ok(Some(http::error(413, "general_payload_too_large", "Record exceeds D1's row size limit.")?));
        }
        let token = identifiers::mutation_token()?;
        let mut scope = self.args;
        scope[3] = change.allowed_actions;
        let mut args: Vec<_> = scope.into_iter().chain([id, &payload, &schema.revision]).map(D1Type::Text).collect();
        let eligible = if let Some(previous) = change.previous {
            args.push(previous.mutation_token.as_deref().map_or(D1Type::Null, D1Type::Text));
            args.push(D1Type::Text(&previous.response));
            let source = records(self.family);
            format!(
                "SELECT 1 FROM platform_data_records WHERE {RECORD_KEY}
                     AND mutation_token IS ?9 AND response = ?10
                     AND EXISTS (SELECT 1 FROM ({source}) WHERE cursor_key = ?6)"
            )
        } else {
            create_target(self.family)
        };
        let same_schema = same_schema("?8");
        let same_values = same_unique_values("?7", "other.response");
        let unique_collision = if change.check_unique {
            format!(
                "SELECT 1 FROM ({UNIQUE_INDEXES}) idx CROSS JOIN platform_data_records other
                 WHERE (other.project_id,other.database_id,other.collection_id)=(?1,?2,?3)
                   AND other.id<>?6 AND {same_values}"
            )
        } else {
            "SELECT 1 WHERE 0".to_owned()
        };
        let check = self
            .db
            .prepare(format!(
                "SELECT EXISTS ({eligible}) AS eligible, EXISTS ({unique_collision}) AS duplicate_value,
                              EXISTS ({same_schema}) AS schema_current,
                              EXISTS (SELECT 1 FROM platform_data_records WHERE {RECORD_KEY}) AS record_exists"
            ))
            .bind_refs(args.iter())?;
        if change.write_record {
            args.push(D1Type::Text(&token));
        }
        let write = if !change.write_record {
            format!(
                "SELECT response FROM platform_data_records WHERE {RECORD_KEY} AND EXISTS ({eligible}) AND EXISTS ({same_schema})"
            )
        } else if !creating {
            format!(
                "UPDATE platform_data_records SET response = ?7, mutation_token = ?11
                     WHERE {RECORD_KEY} AND EXISTS ({eligible}) AND EXISTS ({same_schema}) AND NOT EXISTS ({unique_collision})
                     RETURNING response"
            )
        } else {
            let sequence_text = self.family.sequence_text("sequence");
            format!(
                r#"INSERT INTO platform_data_records (project_id, database_id, collection_id, id, source_sequence, response, mutation_token)
                       SELECT ?1, ?2, ?3, ?6, sequence, json_set(?7, '$."$sequence"', {sequence_text}), ?9
                       FROM ({eligible}) WHERE EXISTS ({same_schema}) AND NOT EXISTS ({unique_collision})
                       ON CONFLICT (project_id, database_id, collection_id, id) DO NOTHING
                       RETURNING response"#
            )
        };
        let write = self.db.prepare(write).bind_refs(args.iter())?;
        let published = if !change.write_record {
            format!("EXISTS ({eligible}) AND EXISTS ({same_schema})")
        } else if creating {
            "mutation_token=?9".to_owned()
        } else {
            "mutation_token=?11".to_owned()
        };
        // The event keeps the plaintext caller value while the row keeps only the envelope.
        let mut event_expression = "response".to_owned();
        if !visible.is_empty() {
            for key in visible.keys() {
                event_expression = format!("json_set({event_expression}, '$.\"{key}\"', json(?18 -> '$.\"{key}\"'))");
            }
        }
        let event_overrides = (!visible.is_empty()).then(|| serde_json::to_string(&visible)).transpose()?;
        args.resize_with(11, || D1Type::Null);
        args.extend([self.actor.unwrap_or(""), &event, &audit, &resource, item, now].map(D1Type::Text));
        if let Some(event_overrides) = &event_overrides {
            args.push(D1Type::Text(event_overrides));
        }
        let outbox = self.db
            .prepare(format!(r#"INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
                        SELECT ?1, ?12, ?13, ?14, ?15,
                               CASE WHEN ?16 = 'row' THEN json_set(json_remove({event_expression}, '$."$collectionId"'), '$."$tableId"', ?3)
                                    ELSE {event_expression} END, ?17
                        FROM platform_data_records WHERE {RECORD_KEY} AND ({published})"#))
            .bind_refs(args.iter())?;
        let mut statements = vec![check, write, outbox];
        if change.write_record {
            for document in nested {
                statements.push(self.nested_insert(document, id, &token, now)?);
                if document.kind == "update" && document.has_children {
                    statements.push(self.nested_touch(document, id, &token)?);
                }
                statements.extend(self.nested_links(document, &token)?);
            }
            let relations = match self
                .relationship_statements(&data, change.previous, schema, id, &token, now, nested, operation)
                .await
            {
                Ok(relations) => relations,
                Err(error) => {
                    worker::console_error!("relationship statements failed: {error}");
                    if let Some(detail) = relationship_failure(&error) {
                        return Ok(Some(http::error(400, "relationship_value_invalid", &detail)?));
                    }
                    return Err(error);
                }
            };
            statements.extend(relations);
        }
        let results = match self.db.batch(statements).await {
            Ok(results) => results,
            Err(error) => {
                worker::console_error!("record store batch failed: {error}");
                if let Some(detail) = relationship_failure(&error) {
                    return Ok(Some(http::error(400, "relationship_value_invalid", &detail)?));
                }
                return Err(error);
            }
        };
        let (Some(check), Some(write)) = (results.first(), results.get(1)) else {
            return Err(worker::Error::RustError("unexpected record write result count".to_owned()));
        };
        let response = if let Some(row) = write.results::<ColumnResponse>()?.pop() {
            let mut data = self.public_record(&row.response, schema)?;
            schema::decode_arrays(&schema.attributes, &mut data);
            for (key, value) in &visible {
                if !schema.hidden.iter().any(|hidden| hidden == key) {
                    data.insert(key.clone(), value.clone());
                }
            }
            http::json_response(&data)?.with_status(if operation == "create" { 201 } else { 200 })
        } else {
            let check = check
                .results::<Check>()?
                .pop()
                .ok_or_else(|| worker::Error::RustError("missing record write precondition result".to_owned()))?;
            // An upsert that lost the insert race must re-read the winning record and its ACL.
            if operation == "upsert" && creating && check.record_exists != 0 {
                return Ok(None);
            }
            if check.eligible == 0 {
                return if creating { Ok(Some(Denial::Unauthorized.response()?)) } else { Ok(None) };
            }
            if check.schema_current == 0 {
                return Ok(Some(self.update_conflict()?));
            }
            if check.duplicate_value != 0 {
                self.unique_conflict()?
            } else if creating {
                self.duplicate_record(id)?
            } else {
                return Ok(None);
            }
        };
        Ok(Some(response))
    }

    async fn prepare_nested(
        &self,
        data: &mut Map<String, Value>,
        schema: &Schema,
        now: &str,
        default_permissions: &[String],
        immediate: bool,
    ) -> std::result::Result<Vec<NestedDocument>, schema::Problem> {
        let [project, database, _, _, _] = self.args;
        let mut nested = Vec::new();
        for attribute in schema.attributes.iter().filter(|attribute| attribute.kind == "relationship") {
            let Some(related) = &attribute.related_collection else { continue };
            let Some(value) = data.get_mut(&attribute.key) else { continue };
            match value {
                Value::Array(items) => {
                    for item in items {
                        self.prepare_nested_value(
                            item,
                            project,
                            database,
                            related,
                            now,
                            default_permissions,
                            immediate,
                            None,
                            &mut nested,
                        )
                        .await?;
                    }
                }
                _ => {
                    self.prepare_nested_value(
                        value,
                        project,
                        database,
                        related,
                        now,
                        default_permissions,
                        immediate,
                        None,
                        &mut nested,
                    )
                    .await?
                }
            }
        }
        Ok(nested)
    }

    /// Plan the documents nested in one related document. A middle document may itself contain
    /// relationship objects, planned one level deeper for an immediate write and for deferred
    /// staging alike. The middle document is pushed before its children so its mutation token
    /// gates their inserts.
    async fn plan_nested_children(
        &self,
        fields: &mut Map<String, Value>,
        project: &str,
        database: &str,
        parent_collection: &str,
        schema: &Schema,
        now: &str,
        default_permissions: &[String],
        parent_id: &str,
        immediate: bool,
        nested: &mut Vec<NestedDocument>,
    ) -> std::result::Result<Vec<String>, schema::Problem> {
        let mut virtual_keys = Vec::new();
        for attribute in schema.attributes.iter().filter(|attribute| attribute.kind == "relationship") {
            let Some(related) = &attribute.related_collection else { continue };
            let Some(value) = fields.get_mut(&attribute.key) else { continue };
            let edge = NestedEdge {
                collection: parent_collection.to_owned(),
                id: parent_id.to_owned(),
                key: attribute.key.clone(),
                relation_type: attribute.relation_type.clone().unwrap_or_default(),
                side: attribute.side.clone(),
                two_way: attribute.two_way,
                two_way_key: attribute.two_way_key.clone(),
            };
            let mut planned = false;
            match value {
                Value::Array(items) => {
                    for item in items {
                        if nested_fields(item).is_none() {
                            continue;
                        }
                        planned = true;
                        Box::pin(self.prepare_nested_value(
                            item,
                            project,
                            database,
                            related,
                            now,
                            default_permissions,
                            immediate,
                            Some(edge.clone()),
                            nested,
                        ))
                        .await?;
                    }
                }
                item if nested_fields(item).is_some() => {
                    planned = true;
                    Box::pin(self.prepare_nested_value(
                        item,
                        project,
                        database,
                        related,
                        now,
                        default_permissions,
                        immediate,
                        Some(edge),
                        nested,
                    ))
                    .await?;
                }
                _ => {}
            }
            // A virtual column never lives on the row. Only strip when this write planned children
            // through it, so a one-level nested document keeps its previous payload.
            if planned && !attribute.stores_relationship_key() {
                virtual_keys.push(attribute.key.clone());
            }
        }
        Ok(virtual_keys)
    }

    async fn prepare_nested_value(
        &self,
        value: &mut Value,
        project: &str,
        database: &str,
        related: &str,
        now: &str,
        default_permissions: &[String],
        immediate: bool,
        parent: Option<NestedEdge>,
        nested: &mut Vec<NestedDocument>,
    ) -> std::result::Result<(), schema::Problem> {
        let Some(mut fields) = nested_fields(value) else { return Ok(()) };
        let explicit = fields.remove("$id");
        let id = match explicit {
            None | Some(Value::Null) => {
                identifiers::unique().map_err(|error| schema::Problem::Invalid(error.to_string()))?
            }
            Some(Value::String(id)) if valid_id(&id) => id,
            Some(_) => {
                return Err(schema::Problem::Relationship("Relationship value must have a valid $id.".to_owned()));
            }
        };
        let permissions: Option<Vec<String>> = fields.remove("$permissions").and_then(|value| {
            value.as_array().map(|items| items.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        });
        let Some(related_schema) = Schema::load(self.db, [project, database, related])
            .await
            .map_err(|error| schema::Problem::Invalid(error.to_string()))?
        else {
            return Err(schema::Problem::Invalid(format!("Related collection '{related}' could not be found")));
        };
        let existing = self
            .nested_snapshot(project, database, related, &id)
            .await
            .map_err(|error| schema::Problem::Invalid(error.to_string()))?;
        let existing_permissions = existing.as_ref().and_then(|row| {
            let document = serde_json::from_str::<Map<String, Value>>(&row.response).ok()?;
            let permissions = document.get("$permissions")?.as_array()?;
            Some(permissions.iter().filter_map(Value::as_str).map(str::to_owned).collect::<Vec<_>>())
        });
        // Every remaining metadata key is readonly for a nested write; only `$permissions` is kept,
        // and only when the caller supplied it for an update.
        for key in fields.keys().filter(|key| key.starts_with('$')).cloned().collect::<Vec<_>>() {
            fields.remove(&key);
        }
        let inherited = permissions.clone().or(existing_permissions).unwrap_or_else(|| default_permissions.to_vec());
        let mut children = Vec::new();
        let virtual_keys = self
            .plan_nested_children(
                &mut fields,
                project,
                database,
                related,
                &related_schema,
                now,
                &inherited,
                &id,
                immediate,
                &mut children,
            )
            .await?;
        if !immediate {
            deferred_links(&mut children, related, &id)?;
        }
        let has_children = !children.is_empty();
        let document = match existing {
            None => {
                schema::validate(self.family, &related_schema.attributes, &mut fields, None, true)?;
                for key in &virtual_keys {
                    fields.remove(key);
                }
                fields.insert("$id".to_owned(), Value::String(id.clone()));
                fields.insert("$databaseId".to_owned(), Value::String(database.to_owned()));
                fields.insert("$collectionId".to_owned(), Value::String(related.to_owned()));
                fields.insert(
                    "$permissions".to_owned(),
                    serde_json::to_value(inherited.clone())
                        .map_err(|error| schema::Problem::Invalid(error.to_string()))?,
                );
                fields.insert("$createdAt".to_owned(), Value::String(now.to_owned()));
                fields.insert("$updatedAt".to_owned(), Value::String(now.to_owned()));
                fields.insert("$sequence".to_owned(), Value::String(String::new()));
                NestedDocument {
                    collection: related.to_owned(),
                    id: id.clone(),
                    revision: related_schema.revision,
                    kind: "create",
                    permissions: Some(inherited),
                    payload: fields,
                    parent,
                    has_children,
                }
            }
            Some(existing) => {
                // Updating a nested document requires update permission on it, exactly like a
                // direct update; a read-only grant is not enough.
                if immediate && !self.privileged && existing.update_granted == 0 {
                    return Err(schema::Problem::Unauthorized);
                }
                schema::validate_fields(self.family, &related_schema.attributes, &mut fields, None, self.privileged)?;
                for key in fields.keys().filter(|key| key.starts_with('$')).cloned().collect::<Vec<_>>() {
                    fields.remove(&key);
                }
                for key in &virtual_keys {
                    fields.remove(key);
                }
                if let Some(permissions) = &permissions {
                    fields.insert(
                        "$permissions".to_owned(),
                        serde_json::to_value(permissions)
                            .map_err(|error| schema::Problem::Invalid(error.to_string()))?,
                    );
                }
                NestedDocument {
                    collection: related.to_owned(),
                    id: id.clone(),
                    revision: related_schema.revision,
                    kind: "update",
                    permissions,
                    payload: fields,
                    parent,
                    has_children,
                }
            }
        };
        nested.push(document);
        nested.append(&mut children);
        *value = Value::String(id);
        Ok(())
    }

    /// Read the nested target once: its presence decides create or update, and its grants decide
    /// whether the caller may update it. Staging never writes or alters the child row.
    async fn nested_snapshot(
        &self,
        project: &str,
        database: &str,
        related: &str,
        id: &str,
    ) -> Result<Option<NestedRow>> {
        let update_grants =
            serde_json::to_string(&self.roles.iter().map(|role| permission("update", role)).collect::<Vec<_>>())?;
        let source = records(self.family).replace("?4", "?6");
        self.db
            .prepare(format!(
                "SELECT stored.response,
                    EXISTS(SELECT 1 FROM ({source}) WHERE cursor_key=?4) AS update_granted
                 FROM platform_data_records stored
                 WHERE stored.project_id=?1 AND stored.database_id=?2 AND stored.collection_id=?3 AND stored.id=?4"
            ))
            .bind_refs([project, database, related, id, self.args[4], &update_grants].map(D1Type::Text).iter())?
            .first(None)
            .await
    }

    fn nested_insert(
        &self,
        document: &NestedDocument,
        current: &str,
        token: &str,
        now: &str,
    ) -> Result<D1PreparedStatement> {
        let [project, database, collection, _, proof] = self.args;
        let eligible = create_target(self.family);
        let schema = same_schema("?8");
        let permissions = serde_json::to_string(document.permissions.as_deref().unwrap_or(&[]))?;
        let payload = serde_json::to_string(&document.payload)?;
        // A document nested directly in the written parent gates on that row. A deeper document
        // gates on its middle parent, which the same batch inserted with the same token.
        let (parent_collection, parent_id) =
            document.parent.as_ref().map_or((collection, current), |edge| (edge.collection.as_str(), edge.id.as_str()));
        let primary = "EXISTS(SELECT 1 FROM platform_data_records p
            WHERE p.project_id=?1 AND p.database_id=?2 AND p.collection_id=?9
              AND p.id=?10 AND p.mutation_token=?11)";
        let statement = if document.kind == "update" {
            format!(
                "UPDATE platform_data_records
                 SET response=json_set({overlay},'$.\"$updatedAt\"',?12),mutation_token=?11
                 WHERE project_id=?1 AND database_id=?2 AND collection_id=?3 AND id=?6
                   AND EXISTS({schema}) AND {primary}
                   AND EXISTS(SELECT 1 FROM json_each(?7) d
                     WHERE json_extract(response,'$.' || json_quote(d.key)) IS NOT d.value)",
                overlay = crate::transactions::overlay("response", "?7")
            )
        } else {
            format!(
                "INSERT INTO platform_data_records
                   (project_id, database_id, collection_id, id, source_sequence, response, mutation_token)
                 SELECT ?1,?2,?3,?6,sequence,
                        json_set(?7,'$.\"$sequence\"',CAST(sequence AS TEXT),'$.\"$updatedAt\"',?12),?11
                 FROM ({eligible})
                 WHERE EXISTS({schema}) AND {primary}
                 ON CONFLICT (project_id,database_id,collection_id,id) DO NOTHING"
            )
        };
        self.db.prepare(statement).bind_refs(
            [
                project,
                database,
                &document.collection,
                &permissions,
                proof,
                &document.id,
                &payload,
                &document.revision,
                parent_collection,
                parent_id,
                token,
                now,
            ]
            .map(D1Type::Text)
            .iter(),
        )
    }

    /// Refresh a nested update's mutation token without touching its response, so children planned
    /// under an unchanged middle document can still gate their inserts on it.
    fn nested_touch(&self, document: &NestedDocument, current: &str, token: &str) -> Result<D1PreparedStatement> {
        let [project, database, collection, _, _] = self.args;
        let (parent_collection, parent_id) =
            document.parent.as_ref().map_or((collection, current), |edge| (edge.collection.as_str(), edge.id.as_str()));
        let primary = "EXISTS(SELECT 1 FROM platform_data_records p
            WHERE p.project_id=?1 AND p.database_id=?2 AND p.collection_id=?9
              AND p.id=?10 AND p.mutation_token=?11)";
        self.db
            .prepare(format!(
                "UPDATE platform_data_records SET mutation_token=?11
                 WHERE project_id=?1 AND database_id=?2 AND collection_id=?3 AND id=?6
                   AND EXISTS({}) AND {primary}",
                same_schema("?8")
            ))
            .bind_refs(
                [
                    D1Type::Text(project),
                    D1Type::Text(database),
                    D1Type::Text(&document.collection),
                    D1Type::Null,
                    D1Type::Null,
                    D1Type::Text(&document.id),
                    D1Type::Null,
                    D1Type::Text(&document.revision),
                    D1Type::Text(parent_collection),
                    D1Type::Text(parent_id),
                    D1Type::Text(token),
                ]
                .iter(),
            )
    }

    /// Links a middle document to the documents nested under it. The parent's stored key, the
    /// inverse key and many-to-many junctions follow the same rules as `relationship_statements`;
    /// the guard only applies the link when the middle row was written by this batch.
    fn nested_links(&self, document: &NestedDocument, token: &str) -> Result<Vec<D1PreparedStatement>> {
        let [project, database, ..] = self.args;
        let Some(edge) = &document.parent else { return Ok(Vec::new()) };
        let primary = "EXISTS(SELECT 1 FROM platform_data_records p
            WHERE p.project_id=?1 AND p.database_id=?2 AND p.collection_id=?9
              AND p.id=?10 AND p.mutation_token=?11)";
        if edge.relation_type == "manyToMany" {
            let Some(two_way_key) = &edge.two_way_key else { return Ok(Vec::new()) };
            let parent = edge.side.as_deref() == Some("parent");
            let (parent_collection, parent_key, parent_id, child_collection, child_key, child_id) = if parent {
                (
                    edge.collection.as_str(),
                    edge.key.as_str(),
                    edge.id.as_str(),
                    document.collection.as_str(),
                    two_way_key.as_str(),
                    document.id.as_str(),
                )
            } else {
                (
                    document.collection.as_str(),
                    two_way_key.as_str(),
                    document.id.as_str(),
                    edge.collection.as_str(),
                    edge.key.as_str(),
                    edge.id.as_str(),
                )
            };
            return Ok(vec![
                self.db
                    .prepare(format!(
                        "INSERT INTO platform_record_relations
                           (project_id,database_id,parent_collection_id,parent_key,parent_id,
                            child_collection_id,child_key,child_id,created_at)
                         SELECT ?1,?2,?3,?4,?5,?6,?7,?8,
                           strftime('%Y-%m-%dT%H:%M:%fZ','now')
                         WHERE {primary}
                         ON CONFLICT DO NOTHING"
                    ))
                    .bind_refs(
                        [
                            project,
                            database,
                            parent_collection,
                            parent_key,
                            parent_id,
                            child_collection,
                            child_key,
                            child_id,
                            &edge.collection,
                            &edge.id,
                            token,
                        ]
                        .map(D1Type::Text)
                        .iter(),
                    )?,
            ]);
        }
        if !edge.two_way {
            return Ok(Vec::new());
        }
        let inverse_side = if edge.side.as_deref() == Some("parent") { "child" } else { "parent" };
        if !schema::relationship_stores_key(&edge.relation_type, inverse_side, true) {
            return Ok(Vec::new());
        }
        let Some(two_way_key) = &edge.two_way_key else { return Ok(Vec::new()) };
        let path = format!("$.{}", serde_json::json!(two_way_key));
        Ok(vec![
            self.db
                .prepare(
                    "UPDATE platform_data_records SET response=json_set(response,?6,?5)
                     WHERE project_id=?1 AND database_id=?2 AND collection_id=?3 AND id=?4
                       AND EXISTS(SELECT 1 FROM platform_data_records p
                         WHERE p.project_id=?1 AND p.database_id=?2 AND p.collection_id=?7
                           AND p.id=?5 AND p.mutation_token=?8)",
                )
                .bind_refs(
                    [project, database, &document.collection, &document.id, &edge.id, &path, &edge.collection, token]
                        .map(D1Type::Text)
                        .iter(),
                )?,
        ])
    }

    /// The first related id that is absent from the related collection, or
    /// `None` when every id exists in this project and database.
    async fn missing_related(&self, related: &str, ids: &[String]) -> Result<Option<String>> {
        let [project, database, ..] = self.args;
        let ids = serde_json::to_string(ids)?;
        self.db
            .prepare(
                "SELECT value AS id FROM json_each(?4)
                 WHERE value NOT IN (
                   SELECT id FROM platform_data_records
                   WHERE project_id=?1 AND database_id=?2 AND collection_id=?3)
                 LIMIT 1",
            )
            .bind_refs(
                [D1Type::Text(project), D1Type::Text(database), D1Type::Text(related), D1Type::Text(&ids)].iter(),
            )?
            .first::<String>(Some("id"))
            .await
    }

    /// Whether a supplied virtual relationship (`oneToMany` parent, `manyToOne` child or
    /// `manyToMany`) names other related ids, or the same ids in another order, than the row
    /// has now. The order is the one the reference populates: the related rows' sequence for a
    /// key stored on the related row, the junction order for a `manyToMany`.
    async fn virtual_relations_changed(
        &self,
        attributes: &[schema::Attribute],
        patch: &Map<String, Value>,
        id: &str,
    ) -> Result<bool> {
        let [project, database, collection, _, _] = self.args;
        for attribute in attributes.iter().filter(|attribute| attribute.kind == "relationship") {
            if attribute.stores_relationship_key() {
                continue;
            }
            let (Some(Value::Array(items)), Some(related), Some(two_way_key)) =
                (patch.get(&attribute.key), &attribute.related_collection, &attribute.two_way_key)
            else {
                continue;
            };
            let new = items.iter().map(relation_item_id).collect::<Vec<_>>();
            let old = if attribute.relation_type.as_deref() == Some("manyToMany") {
                let sql = if attribute.side.as_deref() == Some("parent") {
                    "SELECT child_id AS id FROM platform_record_relations
                     WHERE project_id=?1 AND database_id=?2 AND parent_collection_id=?3
                       AND parent_key=?4 AND parent_id=?5 ORDER BY rowid"
                } else {
                    "SELECT parent_id AS id FROM platform_record_relations
                     WHERE project_id=?1 AND database_id=?2 AND child_collection_id=?3
                       AND child_key=?4 AND child_id=?5 ORDER BY rowid"
                };
                self.db
                    .prepare(sql)
                    .bind_refs([project, database, collection, &attribute.key, id].map(D1Type::Text).iter())?
                    .all()
                    .await?
                    .results::<IdRow>()?
            } else {
                let path = format!("$.{}", serde_json::json!(two_way_key));
                self.db
                    .prepare(
                        "SELECT id FROM platform_data_records
                         WHERE project_id=?1 AND database_id=?2 AND collection_id=?3
                           AND json_extract(response, ?4)=?5
                         ORDER BY coalesce(source_sequence, rowid)",
                    )
                    .bind_refs([project, database, related, &path, id].map(D1Type::Text).iter())?
                    .all()
                    .await?
                    .results::<IdRow>()?
            };
            if old.len() != new.len() || old.iter().zip(&new).any(|(old, new)| new.as_deref() != Some(old.id.as_str()))
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    #[allow(clippy::too_many_arguments)]
    async fn relationship_statements(
        &self,
        data: &Map<String, Value>,
        previous: Option<&Snapshot>,
        schema: &Schema,
        id: &str,
        token: &str,
        now: &str,
        nested: &[NestedDocument],
        operation: &str,
    ) -> Result<Vec<worker::d1::D1PreparedStatement>> {
        let [project, database, collection, _, _] = self.args;
        // An upsert relates its documents the way a create does (`Trait/Documents.php` `upsert()`
        // calls `afterDocumentCreate()`): a relationship list gains the supplied links and keeps
        // the ones it had. An update (`afterDocumentUpdate()`) replaces the list.
        let keep_links = operation == "upsert" && previous.is_some();
        let previous: Option<Map<String, Value>> =
            previous.map(|snapshot| serde_json::from_str(&snapshot.response)).transpose()?;
        // A related id supplied by the caller must name an existing record of
        // the related collection before the junction/scalar write reaches the
        // foreign key. Documents created nested in this same request are
        // written by the batch itself and are skipped here.
        for attribute in schema.attributes.iter().filter(|attribute| attribute.kind == "relationship") {
            let Some(related) = &attribute.related_collection else { continue };
            let Some(value) = data.get(&attribute.key) else { continue };
            let ids = relationship_ids(Some(value))
                .into_iter()
                .filter(|candidate| !nested.iter().any(|document| &document.id == candidate))
                .collect::<Vec<_>>();
            if !ids.is_empty()
                && let Some(missing) = self.missing_related(related, &ids).await?
            {
                return Err(worker::Error::RustError(format!("relationship_value_invalid:{missing}")));
            }
        }
        let primary = "EXISTS(SELECT 1 FROM platform_data_records p
            WHERE p.project_id=?1 AND p.database_id=?2 AND p.collection_id=?3 AND p.id=?6 AND p.mutation_token=?7)";
        let mut statements = Vec::new();
        for attribute in schema.attributes.iter().filter(|attribute| attribute.kind == "relationship") {
            let (Some(related), Some(two_way_key)) = (&attribute.related_collection, &attribute.two_way_key) else {
                continue;
            };
            let Some(value) = data.get(&attribute.key) else { continue };
            if attribute.relation_type.as_deref() == Some("manyToMany") {
                let (parent_collection, parent_key, child_collection, child_key) =
                    if attribute.side.as_deref() == Some("parent") {
                        (collection, attribute.key.as_str(), related.as_str(), two_way_key.as_str())
                    } else {
                        (related.as_str(), two_way_key.as_str(), collection, attribute.key.as_str())
                    };
                let old = if attribute.side.as_deref() == Some("parent") {
                    self.db
                        .prepare(
                            "SELECT child_id AS id FROM platform_record_relations
                             WHERE project_id=?1 AND database_id=?2 AND parent_collection_id=?3
                               AND parent_key=?4 AND parent_id=?5",
                        )
                        .bind_refs([project, database, collection, &attribute.key, id].map(D1Type::Text).iter())?
                        .all()
                        .await?
                        .results::<IdRow>()?
                } else {
                    self.db
                        .prepare(
                            "SELECT parent_id AS id FROM platform_record_relations
                             WHERE project_id=?1 AND database_id=?2 AND child_collection_id=?3
                               AND child_key=?4 AND child_id=?5",
                        )
                        .bind_refs([project, database, collection, &attribute.key, id].map(D1Type::Text).iter())?
                        .all()
                        .await?
                        .results::<IdRow>()?
                };
                let old: BTreeSet<String> = old.into_iter().map(|row| row.id).collect();
                let new = relationship_ids(Some(value));
                let primary = "EXISTS(SELECT 1 FROM platform_data_records p
                    WHERE p.project_id=?1 AND p.database_id=?2 AND p.collection_id=?9
                      AND p.id=?10 AND p.mutation_token=?11)";
                let unlinked: BTreeSet<String> =
                    if keep_links { BTreeSet::new() } else { old.difference(&new).cloned().collect() };
                for related_id in &unlinked {
                    let (parent_id, child_id) = if attribute.side.as_deref() == Some("parent") {
                        (id, related_id.as_str())
                    } else {
                        (related_id.as_str(), id)
                    };
                    statements.push(
                        self.db
                            .prepare(format!(
                                "DELETE FROM platform_record_relations
                                 WHERE project_id=?1 AND database_id=?2 AND parent_collection_id=?3
                                   AND parent_key=?4 AND parent_id=?5 AND child_collection_id=?6
                                   AND child_key=?7 AND child_id=?8 AND {primary}"
                            ))
                            .bind_refs(
                                [
                                    project,
                                    database,
                                    parent_collection,
                                    parent_key,
                                    parent_id,
                                    child_collection,
                                    child_key,
                                    child_id,
                                    collection,
                                    id,
                                    token,
                                ]
                                .map(D1Type::Text)
                                .iter(),
                            )?,
                    );
                }
                for related_id in new.difference(&old) {
                    let (parent_id, child_id) = if attribute.side.as_deref() == Some("parent") {
                        (id, related_id.as_str())
                    } else {
                        (related_id.as_str(), id)
                    };
                    statements.push(
                        self.db
                            .prepare(format!(
                                "INSERT INTO platform_record_relations
                                   (project_id,database_id,parent_collection_id,parent_key,parent_id,
                                    child_collection_id,child_key,child_id,created_at)
                                 SELECT ?1,?2,?3,?4,?5,?6,?7,?8,
                                   strftime('%Y-%m-%dT%H:%M:%fZ','now')
                                 WHERE {primary}
                                 ON CONFLICT DO NOTHING"
                            ))
                            .bind_refs(
                                [
                                    project,
                                    database,
                                    parent_collection,
                                    parent_key,
                                    parent_id,
                                    child_collection,
                                    child_key,
                                    child_id,
                                    collection,
                                    id,
                                    token,
                                ]
                                .map(D1Type::Text)
                                .iter(),
                            )?,
                    );
                }
                continue;
            }
            // Only a two-way scalar has an inverse attribute to update. A one-way
            // scalar already lives in this row, written by the record statement.
            if !attribute.two_way {
                continue;
            }
            let inverse_side = if attribute.side.as_deref() == Some("parent") { "child" } else { "parent" };
            let inverse_stores = schema::relationship_stores_key(
                attribute.relation_type.as_deref().unwrap_or("oneToOne"),
                inverse_side,
                attribute.two_way,
            );
            if !inverse_stores {
                continue;
            }
            let old = if attribute.stores_relationship_key() {
                relationship_ids(previous.as_ref().and_then(|document| document.get(&attribute.key)))
            } else {
                let path = format!("$.{}", serde_json::json!(two_way_key));
                let ids = self
                    .db
                    .prepare(
                        "SELECT id FROM platform_data_records
                     WHERE project_id=?1 AND database_id=?2 AND collection_id=?3
                       AND json_extract(response, ?4)=?5",
                    )
                    .bind_refs([project, database, related, &path, id].map(D1Type::Text).iter())?
                    .all()
                    .await?
                    .results::<IdRow>()?;
                ids.into_iter().map(|row| row.id).collect()
            };
            let new = relationship_ids(Some(value));
            let path = format!("$.{}", serde_json::json!(two_way_key));
            // Only a list (`oneToMany` parent, `manyToOne` child) keeps its links on an upsert; a
            // single related row stored on either side is replaced as before.
            let unlinked: BTreeSet<String> = if keep_links && !attribute.stores_relationship_key() {
                BTreeSet::new()
            } else {
                old.difference(&new).cloned().collect()
            };
            for related_id in &unlinked {
                statements.push(
                    self.db
                        .prepare(format!(
                            "UPDATE platform_data_records
                             SET response=CASE WHEN json_extract(response,?8)=?6
                               THEN json_set(response,?8,json('null'),'$.\"$updatedAt\"',?9) ELSE response END
                             WHERE project_id=?1 AND database_id=?2 AND collection_id=?4 AND id=?5 AND {primary}"
                        ))
                        .bind_refs(
                            [project, database, collection, related, related_id, id, token, &path, now]
                                .map(D1Type::Text)
                                .iter(),
                        )?,
                );
            }
            for related_id in new.difference(&old) {
                statements.push(
                    self.db
                        .prepare(format!(
                            "UPDATE platform_data_records
                             SET response=json_set(response,?8,?6,'$.\"$updatedAt\"',?9)
                             WHERE project_id=?1 AND database_id=?2 AND collection_id=?4 AND id=?5 AND {primary}"
                        ))
                        .bind_refs(
                            [project, database, collection, related, related_id, id, token, &path, now]
                                .map(D1Type::Text)
                                .iter(),
                        )?,
                );
            }
        }
        Ok(statements)
    }

    fn public_record(&self, response: &str, schema: &Schema) -> Result<Map<String, Value>> {
        let mut data: Map<String, Value> = serde_json::from_str(response)?;
        for key in &schema.hidden {
            data.remove(key);
        }
        for attribute in schema.attributes.iter().filter(|attribute| attribute.kind == "datetime") {
            if let Some(value) = data.get_mut(&attribute.key) {
                schema::wire_datetime_value(value);
            }
        }
        if self.tables() {
            data.remove("$collectionId");
            data.insert("$tableId".to_owned(), Value::from(self.args[2]));
        }
        Ok(data)
    }

    fn unique_conflict(&self) -> Result<Response> {
        let (entity, column) = if self.tables() { ("Row", "column") } else { ("Document", "attribute") };
        http::error(
            409,
            &format!("{}_unique_constraint_violation", self.item()),
            &format!("{entity} violates a unique {column} constraint. Try again with different value(s)."),
        )
    }

    fn duplicate_record(&self, id: &str) -> Result<Response> {
        let entity = if self.tables() { "Row" } else { "Document" };
        http::error(
            409,
            &format!("{}_already_exists", self.item()),
            &format!(
                "{entity} with the requested ID '{id}' already exists. Try again with a different ID or use ID.unique() to generate a unique ID."
            ),
        )
    }

    fn item(&self) -> &'static str {
        if self.tables() { "row" } else { "document" }
    }

    fn update_conflict(&self) -> Result<Response> {
        http::error(409, &format!("{}_update_conflict", self.item()), "Remote document is newer than local.")
    }

    fn grants(
        &self,
        provided: Option<&Value>,
        creating: bool,
        project_key: bool,
    ) -> std::result::Result<Option<Vec<String>>, Result<Response>> {
        let Some(provided) = provided else {
            return Ok(creating.then(|| self.default_grants()));
        };
        let invalid = || {
            http::error(
                400,
                "general_argument_invalid",
                "Invalid `permissions` param: Expected up to 100 valid permissions",
            )
        };
        let array = provided.as_array().filter(|items| items.len() <= 100).ok_or_else(invalid)?;
        let mut result = Vec::new();
        for raw in array {
            let (action, role) = raw.as_str().and_then(|raw| permissions::parse(raw, false)).ok_or_else(invalid)?;
            if !project_key && !self.roles.iter().any(|owned| owned == role) {
                return Err(http::error(401, "user_unauthorized", &permissions::ungranted_roles_message(self.roles)));
            }
            let actions: &[&str] = if action == "write" { &["update", "delete"] } else { &[action] };
            for action in actions {
                let grant = permission(action, role);
                if !result.contains(&grant) {
                    result.push(grant);
                }
            }
        }
        Ok(Some(result))
    }

    fn default_grants(&self) -> Vec<String> {
        self.actor.map_or_else(Vec::new, |actor| {
            ["read", "update", "delete"].iter().map(|action| permission(action, &format!("user:{actor}"))).collect()
        })
    }
}

#[derive(Deserialize)]
struct ColumnResponse {
    response: String,
}

fn unsupported(reason: &str) -> Result<Response> {
    http::error(501, "general_query_unsupported", reason)
}

fn invalid_data() -> Result<Response> {
    http::error(400, "general_argument_invalid", "Invalid `data` param: Expected a JSON object")
}

fn object_data(raw: Option<&Value>) -> Option<Map<String, Value>> {
    match raw {
        None | Some(Value::Null) => Some(Map::new()),
        Some(Value::Object(data)) => Some(data.clone()),
        Some(Value::Array(data)) if data.is_empty() => Some(Map::new()),
        Some(Value::String(data)) => serde_json::from_str(data).ok(),
        _ => None,
    }
}
