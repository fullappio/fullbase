use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{Date, Env, Error, Response, Result, d1::D1Type, js_sys::Date as JsDate};

use super::{
    ColumnResponse, Schema, Target, UNIQUE_INDEXES, create_target, record_event_namespace, same_schema,
    same_unique_values, schema, staged, upsert::prepare_replacement,
};
use crate::{
    access::Denial,
    collections::collection_missing,
    databases::valid_id,
    http, identifiers, origin, permissions,
    transactions::{self, BulkCreateRow, BulkUpsert, BulkUpsertRow},
};

#[derive(Deserialize)]
struct Decision {
    rejection: Option<String>,
}

#[derive(Deserialize)]
struct StoredRecord {
    id: String,
    response: String,
    mutation_token: Option<String>,
}

struct RecordInput {
    id: String,
    data: Map<String, Value>,
    permissions: Option<Vec<String>>,
    preview_hidden: bool,
}

impl Target<'_> {
    pub(super) async fn bulk_upsert(
        &self,
        env: &Env,
        body: &Map<String, Value>,
        transaction: Option<&str>,
    ) -> Result<Response> {
        let group = if self.tables() { "rows" } else { "documents" };
        let Some(items) = body.get(group).and_then(Value::as_array) else {
            return http::error(
                400,
                "general_argument_invalid",
                &format!("Invalid `{group}` param: Value must be an array"),
            );
        };
        self.write_batch(body, items, "upsert", transaction, Some(batch_size(env))).await
    }

    pub(super) async fn bulk_create(
        &self,
        env: &Env,
        body: &Map<String, Value>,
        items: &[Value],
        transaction: Option<&str>,
    ) -> Result<Response> {
        self.write_batch(body, items, "create", transaction, Some(batch_size(env))).await
    }

    pub(super) async fn write_batch(
        &self,
        body: &Map<String, Value>,
        items: &[Value],
        action: &str,
        transaction: Option<&str>,
        maximum: Option<usize>,
    ) -> Result<Response> {
        let upsert = action == "upsert";
        let group = if self.tables() { "rows" } else { "documents" };
        let id_parameter = if self.tables() { "rowId" } else { "documentId" };
        let [_, _, collection, _, _] = self.args;
        if let Some(max_items) = maximum.filter(|&max_items| items.len() > max_items) {
            return http::error(
                400,
                "general_argument_invalid",
                &format!("Invalid `{group}` param: Value must be a valid array with no more than {max_items} items"),
            );
        }
        if !upsert && body.get(id_parameter).is_some_and(|value| !value.is_null() && value.as_str() != Some("")) {
            return http::error(
                400,
                "general_bad_request",
                &format!(
                    r#"Param "{id_parameter}" is not allowed when creating multiple {group}, set "$id" on each instead."#
                ),
            );
        }
        if !upsert
            && body
                .get("permissions")
                .is_some_and(|value| !value.is_null() && value.as_array().is_none_or(|a| !a.is_empty()))
        {
            return http::error(
                400,
                "general_bad_request",
                &format!(
                    r#"Param "permissions" is disallowed when creating multiple {group}, set "$permissions" on each instead"#
                ),
            );
        }
        if !self.privileged {
            return http::error(
                401,
                "general_unauthorized_scope",
                "The current user or API key does not have the required scopes to access the requested resource.",
            );
        }
        let Some(schema) = self.schema().await? else {
            return collection_missing(self.tables(), collection);
        };
        if schema.has_relationships {
            let namespace = if self.tables() { "tablesDB" } else { "databases" };
            // PHP `Documents/Create` names the structure context, `Bulk/Upsert` hardcodes attributes.
            let structure = if action == "create" && self.tables() { "columns" } else { "attributes" };
            return http::error(
                400,
                "general_bad_request",
                &format!("Bulk {action} is not supported for {namespace} with relationship {structure}"),
            );
        }
        if items.is_empty() && transaction.is_none() {
            return http::json_response(&json!({"total":0,group:[]}));
        }
        let mut input = Vec::with_capacity(items.len());
        for value in items {
            let Some(mut document) = (match value {
                Value::Object(fields) => Some(fields.clone()),
                Value::Array(empty) if empty.is_empty() => Some(Map::new()),
                Value::String(encoded) => serde_json::from_str(encoded).ok(),
                _ => None,
            }) else {
                return http::error(
                    400,
                    "general_argument_invalid",
                    &format!("Invalid `{group}` param: Expected JSON objects"),
                );
            };
            let supplied_id = document.remove("$id");
            let preview_hidden = maximum.is_none()
                && !upsert
                && supplied_id.as_ref().is_none_or(|id| id.is_null() || id.as_str() == Some(""));
            let id = match supplied_id {
                None | Some(Value::Null) if upsert && transaction.is_some() => String::new(),
                Some(Value::String(id)) if upsert && transaction.is_some() && id.is_empty() => id,
                Some(Value::String(id)) if preview_hidden && id.is_empty() => identifiers::unique()?,
                None | Some(Value::Null) => identifiers::unique()?,
                Some(Value::String(id)) if (!upsert && id == "unique()") || (upsert && id.is_empty()) => {
                    identifiers::unique()?
                }
                Some(Value::String(id)) if valid_id(&id) => id,
                _ => {
                    return http::error(
                        400,
                        "general_bad_request",
                        "Parameter must contain at most 36 chars. Valid chars are a-z, A-Z, 0-9, period, hyphen, and underscore. Can't start with a special char",
                    );
                }
            };
            if id.is_empty() {
                input.push(RecordInput { id, data: Map::new(), permissions: None, preview_hidden });
                continue;
            }
            let provided = document.remove("$permissions").filter(|value| !value.is_null());
            let permissions = match provided.map(|value| batch_permissions(Some(value), !upsert)).transpose() {
                Ok(grants) => grants,
                Err(message) => return http::error(400, "general_bad_request", message),
            };
            input.push(RecordInput { id, data: document, permissions, preview_hidden });
        }
        if let Some(transaction) = transaction {
            if upsert {
                return self.stage_bulk_upsert(input, transaction, &schema).await;
            }
            return self.stage_bulk_create(input, transaction, &schema).await;
        }
        for _ in 0..4 {
            let snapshots = if upsert { self.batch_snapshots(&input).await? } else { BTreeMap::new() };
            if let Some(response) = self.persist_batch(&input, &snapshots, action, &schema).await? {
                return Ok(response);
            }
        }
        self.update_conflict()
    }

    async fn stage_bulk_upsert(&self, input: Vec<RecordInput>, transaction: &str, schema: &Schema) -> Result<Response> {
        let total = input.len();
        let mut rows = Vec::with_capacity(total);
        let mut operators = false;
        for RecordInput { id, mut data, permissions, .. } in input {
            // The historical transaction replay skips entries with no record ID.
            if id.is_empty() {
                continue;
            }
            let validation_error = if data
                .iter()
                .any(|(key, value)| !key.starts_with('$') && schema::has_mutation(value))
            {
                if schema::encrypted_write(&schema.attributes, &data) {
                    // Operators are evaluated at commit against the stored envelope; the
                    // resolved payload is not sealed, so keep the historical refusal.
                    return schema::Problem::Unsupported("Encrypted attributes are not supported on this write path.")
                        .response(self.item());
                }
                operators = true;
                schema::strip_generated_fields(&mut data);
                None
            } else {
                match schema::validate_fields_immediate(self.family, &schema.attributes, &mut data, None, true) {
                    Ok(()) => None,
                    Err(schema::Problem::Invalid(error)) => Some(error),
                    Err(problem) => return problem.response(self.item()),
                }
            };
            // The commit rebuilds the row from this payload, the pending view and the patch, and
            // the event keeps the caller's plaintext: stage the envelope everywhere.
            schema::seal_plain(self.env, &schema.attributes, &mut data)?;
            data.insert("$id".to_owned(), Value::from(id.as_str()));
            data.insert("$databaseId".to_owned(), Value::from(self.args[1]));
            data.insert("$collectionId".to_owned(), Value::from(self.args[2]));
            if let Some(permissions) = permissions {
                data.insert("$permissions".to_owned(), Value::from(permissions));
            }
            rows.push(BulkUpsertRow { id, payload: data, validation_error });
        }
        let (required, mut defaults) = schema::upsert_fields(&schema.attributes);
        // An omitted optional attribute is filled from these defaults at commit.
        schema::seal_plain(self.env, &schema.attributes, &mut defaults)?;
        let proof = transactions::with_client(serde_json::from_str(self.args[4])?, self.session)?;
        let mut args = self.args;
        args[4] = &proof;
        let stage = BulkUpsert {
            args,
            family: self.family,
            transaction,
            revision: &schema.revision,
            rows: &rows,
            required: &required,
            defaults: &defaults,
            hidden: &schema.hidden,
            operators,
        };
        if let Some(rejected) = transactions::stage_bulk_upsert(self.db, stage).await? {
            return Ok(rejected);
        }
        let group = if self.tables() { "rows" } else { "documents" };
        http::json_response(&json!({"total":total,(group):[]}))
    }

    async fn stage_bulk_create(
        &self,
        inputs: Vec<RecordInput>,
        transaction: &str,
        schema: &Schema,
    ) -> Result<Response> {
        let mut rows = Vec::with_capacity(inputs.len());
        for RecordInput { id, data, permissions, preview_hidden } in inputs {
            let permissions = permissions.unwrap_or_default();
            let mut payload = data.clone();
            let validation_error = match self.prepare_staged_create(&mut payload, &id, permissions.clone(), schema) {
                Ok(error) => error,
                Err(problem) => return problem.response(self.item()),
            };
            let mut parsed = payload.clone();
            let operator_error =
                schema::parse_nested_fields(&schema.attributes, &mut parsed).err().map(staged::operator_error);
            if operator_error.is_none() {
                payload = parsed;
            }
            let validation_error = operator_error.or(validation_error);
            let mut view = data;
            schema::strip_generated_fields(&mut view);
            self.stamp_create(&mut view, &id, permissions);
            // The staged payload is what the replay writes; the pending view must carry the same
            // envelope for the transaction reader to decrypt.
            let plaintext = schema::seal_plain(self.env, &schema.attributes, &mut payload)?;
            for key in plaintext.keys() {
                if view.contains_key(key) {
                    view.insert(key.clone(), payload[key].clone());
                }
            }
            let view = (view != payload).then_some(view);
            rows.push(BulkCreateRow { id, payload, view, validation_error, preview_hidden });
        }
        let proof = transactions::with_client(serde_json::from_str(self.args[4])?, self.session)?;
        let mut args = self.args;
        args[4] = &proof;
        if let Some(rejected) =
            transactions::stage_bulk_create(self.db, args, self.family, transaction, &schema.revision, &rows).await?
        {
            return Ok(rejected);
        }
        let group = if self.tables() { "rows" } else { "documents" };
        http::json_response(&json!({"total":rows.len(),(group):[]}))
    }

    async fn batch_snapshots(&self, input: &[RecordInput]) -> Result<BTreeMap<String, StoredRecord>> {
        let ids = serde_json::to_string(&input.iter().map(|input| input.id.as_str()).collect::<Vec<_>>())?;
        let eligible = create_target(self.family);
        let snapshots = self
            .db
            .prepare(format!(
                "SELECT id, response, mutation_token FROM platform_data_records
             WHERE (project_id,database_id,collection_id)=(?1,?2,?3)
               AND id IN (SELECT value FROM json_each(?6)) AND EXISTS({eligible})"
            ))
            .bind_refs(self.args.into_iter().chain([ids.as_str()]).map(D1Type::Text).collect::<Vec<_>>().iter())?
            .all()
            .await?
            .results::<StoredRecord>()?;
        Ok(snapshots.into_iter().map(|record| (record.id.clone(), record)).collect())
    }

    async fn persist_batch(
        &self,
        input: &[RecordInput],
        snapshots: &BTreeMap<String, StoredRecord>,
        action: &str,
        schema: &Schema,
    ) -> Result<Option<Response>> {
        let upsert = action == "upsert";
        let group = if self.tables() { "rows" } else { "documents" };
        let item = self.item();
        let [project, database, collection, _, _] = self.args;
        let namespace = record_event_namespace(self.family);
        let (parents, parent) = if self.tables() { ("tables", "table") } else { ("collections", "collection") };
        let resource = format!("database/{database}/{parent}/{collection}");
        let prefix = format!("{namespace}.{database}.{parents}.{collection}.{group}.");
        let audit = format!("{item}.{action}");
        let actor = self.actor.unwrap_or("");
        let now = String::from(JsDate::from(Date::now()).to_iso_string());
        let token = identifiers::mutation_token()?;
        let stage = self.db.prepare(
            "INSERT INTO platform_record_batch (token, position, id, response, changed, snapshot_matches)
             SELECT ?1,?2,?3,?4,?5,
                    CASE WHEN ?6 IS NULL THEN NOT EXISTS(
                           SELECT 1 FROM platform_data_records WHERE (project_id,database_id,collection_id,id)=(?8,?9,?10,?3)
                         ) ELSE EXISTS(
                           SELECT 1 FROM platform_data_records WHERE (project_id,database_id,collection_id,id)=(?8,?9,?10,?3)
                             AND response=?6 AND mutation_token IS ?7
                         ) END"
        );
        let mut statements = Vec::with_capacity(input.len() + 5);
        let mut changed = 0;
        let mut plaintext_overrides: Vec<Option<String>> = vec![None; input.len()];
        for (position, RecordInput { id, data, permissions, .. }) in input.iter().enumerate() {
            let previous = snapshots.get(id);
            let mut document = data.clone();
            let mut write = true;
            if let Some(previous) = previous {
                let current: Map<String, Value> = serde_json::from_str(&previous.response)?;
                let operator_write =
                    match schema::apply_operators(self.family, &schema.attributes, &mut document, Some(&current), &now)
                    {
                        Ok(write) => write,
                        Err(problem) => return problem.response(item).map(Some),
                    };
                let (unchanged, same_permissions) =
                    match self.upsert_changes(&mut document, &current, permissions.as_deref(), schema) {
                        Ok(changes) => changes,
                        Err(problem) => return problem.response(item).map(Some),
                    };
                if unchanged && !operator_write {
                    write = false;
                    document.clear();
                } else {
                    let replaced_permissions = if same_permissions { None } else { permissions.as_deref() };
                    if let Err(problem) =
                        prepare_replacement(&mut document, &current, replaced_permissions, Some(&now), schema)
                    {
                        return problem.response(item).map(Some);
                    }
                }
            } else {
                if action == "upsert"
                    && let Err(problem) =
                        schema::apply_operators(self.family, &schema.attributes, &mut document, None, &now)
                {
                    return problem.response(item).map(Some);
                }
                if let Err(problem) =
                    self.prepare_create(&mut document, id, permissions.clone().unwrap_or_default(), &now, schema)
                {
                    return problem.response(item).map(Some);
                }
            }
            if write {
                // Each row of an encrypted collection is sealed like the immediate single write:
                // the row keeps the envelope, the event payload keeps the plaintext.
                let current: Option<Map<String, Value>> =
                    previous.map(|row| serde_json::from_str(&row.response)).transpose()?;
                let plaintext = schema::seal_document(self.env, &schema.attributes, current.as_ref(), &mut document)?;
                if !plaintext.is_empty() {
                    plaintext_overrides[position] = Some(serde_json::to_string(&plaintext)?);
                }
            }
            let payload = serde_json::to_string(&document)?;
            if payload.len()
                + token.len()
                + project.len()
                + actor.len()
                + prefix.len()
                + resource.len()
                + id.len()
                + 256
                > 2_000_000
            {
                return http::error(413, "general_payload_too_large", "Record exceeds D1's row size limit.").map(Some);
            }
            changed += usize::from(write);
            statements.push(
                stage.bind_refs(
                    [
                        D1Type::Text(&token),
                        D1Type::Integer(position as i32),
                        D1Type::Text(id),
                        D1Type::Text(&payload),
                        D1Type::Integer(i32::from(write)),
                        previous.map_or(D1Type::Null, |row| D1Type::Text(&row.response)),
                        previous.and_then(|row| row.mutation_token.as_deref()).map_or(D1Type::Null, D1Type::Text),
                        D1Type::Text(project),
                        D1Type::Text(database),
                        D1Type::Text(collection),
                    ]
                    .iter(),
                )?,
            );
        }
        let eligible = create_target(self.family);
        let same_schema = same_schema("?7");
        let existing_values = same_unique_values("candidate.response", "stored.response");
        let staged_values = same_unique_values("candidate.response", "prior.response");
        statements.push(self.db.prepare(format!(r#"
            WITH candidates AS MATERIALIZED (
                SELECT position,id,response,snapshot_matches,changed FROM platform_record_batch WHERE token=?6
            ), writes AS MATERIALIZED (
                SELECT position,id,response FROM candidates WHERE changed=1
            ), eligible AS MATERIALIZED ({eligible})
            UPDATE platform_record_batch
            SET first_sequence=(SELECT sequence FROM eligible),
                rejection=CASE
                  WHEN NOT EXISTS(SELECT 1 FROM eligible) THEN 'unauthorized'
                  WHEN NOT EXISTS({same_schema}) THEN 'schema_changed'
                  WHEN ?8=1 AND EXISTS(SELECT 1 FROM candidates WHERE snapshot_matches=0) THEN 'retry'
                  ELSE coalesce(
                    (SELECT 'duplicate:' || candidate.id FROM writes candidate
                     WHERE EXISTS(SELECT 1 FROM writes prior WHERE prior.id=candidate.id AND prior.position<candidate.position)
                     ORDER BY candidate.position LIMIT 1),
                    (SELECT 'duplicate:' || candidate.id FROM candidates candidate
                     WHERE ?8=0 AND snapshot_matches=0 ORDER BY candidate.position LIMIT 1),
                    CASE WHEN EXISTS(
                      SELECT 1 FROM ({UNIQUE_INDEXES}) idx CROSS JOIN writes candidate
                      WHERE EXISTS(SELECT 1 FROM platform_data_records stored
                          WHERE (stored.project_id,stored.database_id,stored.collection_id)=(?1,?2,?3)
                            AND NOT EXISTS(SELECT 1 FROM writes sibling WHERE sibling.id=stored.id)
                            AND {existing_values})
                        OR EXISTS(SELECT 1 FROM writes prior WHERE prior.position<candidate.position AND {staged_values})
                    ) THEN 'unique_conflict' END
                  ) END
            WHERE token=?6 AND position=0 RETURNING rejection
        "#)).bind_refs(self.args.into_iter().chain([token.as_str(), &schema.revision]).map(D1Type::Text)
            .chain([D1Type::Integer(i32::from(upsert))]).collect::<Vec<_>>().iter())?);

        let scope = [project, database, collection, &token].map(D1Type::Text);
        let sequence_text = self.family.sequence_text("sequence");
        statements.push(self.db.prepare(format!(r#"
            WITH prepared AS MATERIALIZED (
                SELECT item.id,item.position,item.response,stored.id IS NULL AS inserting,
                       CASE WHEN stored.id IS NULL THEN decision.first_sequence-1
                            + sum(stored.id IS NULL) OVER (ORDER BY item.position)
                            ELSE stored.source_sequence END AS sequence
                FROM platform_record_batch item
                JOIN platform_record_batch decision ON decision.token=item.token AND decision.position=0
                LEFT JOIN platform_data_records stored
                  ON (stored.project_id,stored.database_id,stored.collection_id,stored.id)=(?1,?2,?3,item.id)
                WHERE item.token=?4 AND item.changed=1 AND decision.rejection IS NULL AND decision.first_sequence IS NOT NULL
            )
            INSERT INTO platform_data_records (project_id,database_id,collection_id,id,source_sequence,response,mutation_token)
            SELECT ?1,?2,?3,id,sequence,
                   CASE WHEN inserting THEN json_set(response,'$."$sequence"',{sequence_text}) ELSE response END,?4
            FROM prepared WHERE true ORDER BY position
            ON CONFLICT(project_id,database_id,collection_id,id) DO UPDATE
               SET response=excluded.response, mutation_token=excluded.mutation_token
               WHERE ?5=1
        "#)).bind_refs(scope.iter().chain([&D1Type::Integer(i32::from(upsert))]))?);
        let written = r#"
            FROM platform_record_batch item
            JOIN platform_data_records stored
              ON (stored.project_id,stored.database_id,stored.collection_id,stored.id)=(?1,?2,?3,item.id)
            WHERE item.token=?4 AND item.changed=1 AND stored.mutation_token=?4
            ORDER BY item.position
        "#;
        let encrypted = schema.attributes.iter().any(|attribute| attribute.encrypts());
        if encrypted {
            // The bulk statement writes every row in one SQL statement, so a single outbox
            // statement cannot inject the caller's plaintext per row. Emit one event per row with
            // a bound plaintext overlay; rows the batch did not write match no row.
            for (position, RecordInput { id, .. }) in input.iter().enumerate() {
                let event = format!("{prefix}{id}.{action}");
                let audit_resource = if upsert { format!("{resource}/{item}/{id}") } else { resource.clone() };
                statements.push(
                    self.db
                        .prepare(
                            r#"
                    INSERT INTO platform_outbox (project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
                    SELECT ?1,?5,?6,?7,?8,
                           CASE WHEN ?9='row' THEN json_set(json_remove(json_patch(stored.response,coalesce(?10,'{}')),
                                 '$."$collectionId"'),'$."$tableId"',?3)
                                ELSE json_patch(stored.response,coalesce(?10,'{}')) END,?11
                    FROM platform_data_records stored
                    WHERE (stored.project_id,stored.database_id,stored.collection_id,stored.id)=(?1,?2,?3,?4)
                      AND stored.mutation_token=?12
                "#,
                        )
                        .bind_refs(
                            [
                                D1Type::Text(project),
                                D1Type::Text(database),
                                D1Type::Text(collection),
                                D1Type::Text(id),
                                D1Type::Text(actor),
                                D1Type::Text(&event),
                                D1Type::Text(&audit),
                                D1Type::Text(&audit_resource),
                                D1Type::Text(item),
                                plaintext_overrides[position]
                                    .as_deref()
                                    .map_or(D1Type::Null, D1Type::Text),
                                D1Type::Text(&now),
                                D1Type::Text(&token),
                            ]
                            .iter(),
                        )?,
                );
            }
        } else {
            statements.push(
                self.db
                    .prepare(format!(
                        r#"
            INSERT INTO platform_outbox (project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
            SELECT ?1,?5,?6 || item.id || '.' || ?11,?7,
                   CASE WHEN ?11='upsert' THEN ?8 || '/' || ?9 || '/' || item.id ELSE ?8 END,
                   CASE WHEN ?9='row' THEN json_set(json_remove(stored.response,'$."$collectionId"'),'$."$tableId"',?3)
                        ELSE stored.response END,?10
            {written}
        "#
                    ))
                    .bind_refs(
                        scope
                            .iter()
                            .chain([actor, &prefix, &audit, &resource, item, &now, action].map(D1Type::Text).iter()),
                    )?,
            );
        }
        statements.push(self.db.prepare(format!("SELECT stored.response {written}")).bind_refs(scope.iter())?);
        statements.push(
            self.db
                .prepare("DELETE FROM platform_record_batch WHERE token=?1")
                .bind_refs([D1Type::Text(&token)].iter())?,
        );

        let results = self.db.batch(statements).await?;
        let Some(tail) = results.get(input.len()..).filter(|tail| tail.len() >= 4) else {
            return Err(Error::RustError("unexpected record batch result count".to_owned()));
        };
        let decision = &tail[0];
        let read = &tail[tail.len() - 2];
        let decision = decision
            .results::<Decision>()?
            .pop()
            .ok_or_else(|| Error::RustError("missing record batch decision".to_owned()))?;
        if let Some(rejection) = decision.rejection {
            return match rejection.as_str() {
                "retry" => Ok(None),
                "unauthorized" => Denial::Unauthorized.response().map(Some),
                "schema_changed" => self.update_conflict().map(Some),
                "unique_conflict" => self.unique_conflict().map(Some),
                duplicate if duplicate.starts_with("duplicate:") => {
                    self.duplicate_record(&duplicate["duplicate:".len()..]).map(Some)
                }
                _ => Err(Error::RustError("unknown record batch rejection".to_owned())),
            };
        }
        let documents: Vec<_> = read
            .results::<ColumnResponse>()?
            .into_iter()
            .map(|row| {
                let mut data = self.public_record(&row.response, schema)?;
                schema::decode_arrays(&schema.attributes, &mut data);
                schema::reveal(self.env, &schema.attributes, &mut data)?;
                Ok(data)
            })
            .collect::<Result<_>>()?;
        if documents.len() != changed {
            return Err(Error::RustError("incomplete record batch result".to_owned()));
        }
        Ok(Some(http::json_response(&json!({"total":documents.len(), group:documents}))?.with_status(if upsert {
            200
        } else {
            201
        })))
    }
}

pub(super) fn batch_size(env: &Env) -> usize {
    origin::variable(env, "_APP_LIMIT_DATABASE_BATCH")
        .map_or(100, |value| value.parse::<isize>().unwrap_or_default().max(1) as usize)
}

pub(super) fn batch_permissions(
    provided: Option<Value>,
    aggregate: bool,
) -> std::result::Result<Vec<String>, &'static str> {
    let grants = match provided {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(grants)) => grants,
        _ => return Err("Permissions must be an array of strings."),
    };
    let mut result = Vec::new();
    for grant in grants {
        let grant = grant.as_str().ok_or("Every permission must be of type string.")?;
        let (action, role) = permissions::parse(grant, true).ok_or("Expected a valid permission")?;
        if !aggregate {
            result.push(grant.to_owned());
            continue;
        }
        let actions: &[&str] = if action == "write" { &["update", "delete"] } else { &[action] };
        for action in actions {
            let permission = permissions::format(action, role);
            if !result.contains(&permission) {
                result.push(permission);
            }
        }
    }
    Ok(result)
}
