use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{Date, Env, Error, Request, Response, Result, d1::D1Type, js_sys::Date as JsDate};

use super::{
    ColumnResponse, Schema, Target, UNIQUE_INDEXES, bulk, cascade, create_target, deletes, invalid_data, object_data,
    record_event_namespace, records, same_schema, same_unique_values, schema, unsupported,
};
use crate::{
    access::Denial,
    collections::{collection_missing, invalid_id},
    database_queries::{Catalog, QueryError, QueryPlan, STORED_FIELDS},
    databases::valid_id,
    http, identifiers,
    transactions::{self, QueryMutation},
};

mod filtered_operators;
pub(in crate::records) use filtered_operators::prune as prune_filtered_operators;

#[derive(Deserialize)]
struct State {
    authorized: u8,
    schema_current: u8,
    has_relationships: u8,
}

const READY: &str = "EXISTS (SELECT 1 FROM platform_record_batch WHERE token=?4 AND position=0 AND rejection IS NULL)";
const RECORD_SCOPE: &str = "(stored.project_id,stored.database_id,stored.collection_id)=(?1,?2,?3)";

struct FilteredWrite<'a, 'catalog> {
    schema: &'a Schema,
    plan: &'a QueryPlan<'catalog>,
    updates: &'a Map<String, Value>,
    now: &'a str,
    action: &'a str,
    cap: i64,
    operators: bool,
}

struct Selection<'a> {
    sql: String,
    args: Vec<D1Type<'a>>,
}

impl Target<'_> {
    pub(in crate::records) async fn bulk_mutate(
        &self,
        request: &mut Request,
        env: &Env,
        action: &str,
    ) -> Result<Response> {
        // Utopia reads a PATCH/DELETE param from the body only (`packages/http`
        // Swoole `Request::generateInput`): the query string is never consulted.
        let raw = request.text().await?;
        let body = if raw.trim().is_empty() {
            Map::new()
        } else {
            match serde_json::from_str::<Map<String, Value>>(&raw) {
                Ok(body) => body,
                Err(_) => return http::error(400, "general_argument_invalid", "Invalid JSON object"),
            }
        };
        self.mutate_batch(&body, env, action, false).await
    }

    pub(super) async fn mutate_batch(
        &self,
        body: &Map<String, Value>,
        env: &Env,
        action: &str,
        allow_empty: bool,
    ) -> Result<Response> {
        let updating = action == "update";
        let item = self.item();
        let [_, _, collection, _, _] = self.args;
        let transaction = match body.get("transactionId").filter(|value| !value.is_null()) {
            Some(transaction) => match transaction.as_str() {
                Some(transaction) => Some(transaction),
                None => return invalid_id("transactionId"),
            },
            None => None,
        };
        if transaction.is_some_and(|id| !valid_id(id)) {
            return invalid_id("transactionId");
        }
        let filters: Vec<String> = if let Some(queries) = body.get("queries").filter(|value| !value.is_null()) {
            match serde_json::from_value(queries.clone()) {
                Ok(filters) => filters,
                Err(_) => {
                    return http::error(
                        400,
                        "general_argument_invalid",
                        "Invalid `queries` param: Expected an array of query strings",
                    );
                }
            }
        } else {
            Vec::new()
        };
        let Some(schema) = self.schema().await? else {
            return collection_missing(self.tables(), collection);
        };
        if schema.has_relationships {
            // PHP `Bulk/{Update,Delete}` hardcodes attributes, even on tablesDB.
            let namespace = if self.tables() { "tablesDB" } else { "databases" };
            return http::error(
                400,
                "general_bad_request",
                &format!("Bulk {action} is not supported for {namespace} with relationship attributes"),
            );
        }

        let now = String::from(JsDate::from(Date::now()).to_iso_string());
        let mut updates = Map::new();
        let mut validation_error = None;
        let mut operators = false;
        if updating {
            let Some(mut data) = object_data(body.get("data")) else { return invalid_data() };
            if data.is_empty() && !allow_empty {
                return http::error(
                    400,
                    &format!("{item}_missing_payload"),
                    &format!(
                        "The {item} data and permissions are missing. You must provide either {item} data or permissions to be updated."
                    ),
                );
            }
            let has_operators = data.iter().any(|(key, value)| !key.starts_with('$') && schema::has_mutation(value));
            let permissions = data.remove("$permissions");
            if has_operators {
                if transaction.is_some() {
                    schema::strip_generated_fields(&mut data);
                    operators = true;
                } else {
                    operators = match schema::prepare_bulk_operators(self.family, &schema.attributes, &mut data, &now) {
                        Ok(operators) => operators,
                        Err(problem) => return problem.response(item),
                    };
                }
            } else {
                match schema::validate_fields(self.family, &schema.attributes, &mut data, None, true) {
                    Err(schema::Problem::Invalid(message)) if transaction.is_some() => validation_error = Some(message),
                    Err(problem) => return problem.response(item),
                    Ok(()) => {}
                }
            }
            if let Some(permissions) = permissions.filter(|value| !value.is_null()) {
                match bulk::batch_permissions(Some(permissions), false) {
                    Ok(grants) => {
                        data.insert("$permissions".to_owned(), Value::from(grants));
                    }
                    Err(message) => return http::error(400, "general_bad_request", message),
                }
            }
            if transaction.is_none() && (!has_operators || !data.is_empty()) {
                data.entry("$updatedAt".to_owned()).or_insert_with(|| Value::from(now.as_str()));
            }
            updates = data;
        }
        let fields = super::super::columns(self.db, &self.args[..3]).await?;
        let fixed_parameters = if transaction.is_some() { transactions::QUERY_PARAMETERS } else { 8 };
        if let Some(message) = filters.iter().find_map(|filter| unparsable_query(filter)) {
            return http::error(400, "general_query_invalid", &message);
        }
        let mut plan = match QueryPlan::mutation(&filters, Catalog::Records(&fields, self.family), fixed_parameters) {
            Ok(plan) => plan,
            Err(QueryError::Invalid) => return http::error(400, "general_query_invalid", "Invalid query"),
            Err(QueryError::Reason(reason)) => {
                return http::error(400, "general_query_invalid", &format!("Invalid query: {reason}"));
            }
            Err(QueryError::Unsupported) => {
                return unsupported(
                    "REGEXP filters are evaluated in the Worker for reads and have no D1 form for a bulk mutation.",
                );
            }
        };
        if plan.cursor.is_some() {
            return http::error(
                400,
                "general_query_invalid",
                "Invalid query: Invalid cursor: a cursor must be a document, string given",
            );
        }
        if let Some(transaction) = transaction {
            let proof = transactions::with_client(serde_json::from_str(self.args[4])?, self.session)?;
            let mut args = self.args;
            args[4] = &proof;
            let request = QueryMutation {
                args,
                family: self.family,
                transaction,
                revision: &schema.revision,
                updating,
                filters: &filters,
                changes: &updates,
                validation_error: validation_error.as_deref(),
                operators,
            };
            if let Some(rejected) = transactions::stage_query(self.db, request, &plan).await? {
                return Ok(rejected);
            }
            let group = if self.tables() { "rows" } else { "documents" };
            return http::json_response(&json!({"total":0,(group):[]}));
        }
        // `updateDocuments()` decodes a plain batch with the selected keys plus the updated
        // ones, but refetches an operator batch with the selections alone.
        if !operators && !plan.selections.is_empty() && !plan.selections.iter().any(|key| key == "*") {
            plan.selections.extend(updates.keys().cloned());
        }
        let write = FilteredWrite {
            schema: &schema,
            plan: &plan,
            updates: &updates,
            action,
            now: &now,
            operators,
            cap: i64::try_from(bulk::batch_size(env)).unwrap_or(i64::MAX),
        };
        for _ in 0..4 {
            if let Some(response) = self.persist_filtered(&write).await? {
                return Ok(response);
            }
        }
        self.update_conflict()
    }

    async fn persist_filtered(&self, write: &FilteredWrite<'_, '_>) -> Result<Option<Response>> {
        let [project, database, collection, _, _] = self.args;
        let FilteredWrite { schema, plan, updates, now, action, cap, operators } = *write;
        let item = self.item();
        let updating = action == "update";
        let source = records(self.family);
        let gate = create_target(self.family);
        let check_schema = same_schema("?7");
        let relationships = if updating { "0".to_owned() } else { format!("EXISTS({})", super::super::RELATIONSHIPS) };

        let token = identifiers::mutation_token()?;
        let patch = if updating && !operators { serde_json::to_string(updates)? } else { String::new() };
        let check_args: Vec<_> =
            self.args.into_iter().chain([token.as_str(), &schema.revision]).map(D1Type::Text).collect();
        let check = self
            .db
            .prepare(format!(
                "SELECT EXISTS({gate}) AS authorized, EXISTS({check_schema}) AS schema_current,
                    {relationships} AS has_relationships"
            ))
            .bind_refs(check_args.iter())?;

        let conditions = std::iter::once("eligible")
            .chain(plan.predicates.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" AND ");
        let order = plan
            .order
            .iter()
            .map(|item| {
                let direction = if item.descending { "DESC" } else { "ASC" };
                format!("{} {direction}", item.field.sql())
            })
            .collect::<Vec<_>>()
            .join(", ");
        let limit = plan.limit;
        let offset = plan.offset;
        let mut args: Vec<_> =
            self.args.into_iter().chain([token.as_str(), &schema.revision, &patch]).map(D1Type::Text).collect();
        args.extend(plan.values.iter().map(|value| D1Type::Text(value)));
        let writes = i32::from(!updating || !updates.is_empty());
        let selection = Selection {
            sql: format!(
                "SELECT row_number() OVER (ORDER BY {order})-{offset}-1 AS position,
                    cursor_key AS id,records.response,records.mutation_token AS mutation_token
             FROM ({source}) records
             WHERE {writes}=1 AND ?8 IS NOT NULL AND {conditions} AND EXISTS({gate})
                AND EXISTS({check_schema}) AND NOT ({relationships})
             ORDER BY {order} LIMIT {limit} OFFSET {offset}"
            ),
            args,
        };
        let mut statements = vec![check];
        // Non-operator patches are staged from a snapshot taken before the write
        // batch. The guard below refuses the batch if a row changed in between,
        // like the single-record update's previous-response predicate.
        let verification_index = if operators {
            let index = statements.len();
            statements.push(filtered_operators::verify(self.db, &selection)?);
            statements.push(filtered_operators::publish_rows(self.db, project, &token)?);
            Some(index)
        } else {
            let patch_record = transactions::overlay("chosen.response", "?8");
            let capture = self
                .db
                .prepare(format!(
                    "WITH chosen AS MATERIALIZED ({})
                 INSERT INTO platform_record_batch (token,position,id,response,previous,previous_token)
                 SELECT ?6,position,id,CASE WHEN ?8='' THEN response ELSE {patch_record} END,response,mutation_token
                 FROM chosen",
                    selection.sql
                ))
                .bind_refs(selection.args.iter())?;
            self.db.batch(vec![capture]).await?;
            None
        };
        let scope = [project, database, collection, &token].map(D1Type::Text);
        let snapshot_index = if operators {
            None
        } else {
            let index = statements.len();
            statements.push(
                self.db
                    .prepare(format!(
                        "UPDATE platform_record_batch SET rejection='retry'
                 WHERE token=?4 AND position=0 AND EXISTS(
                    SELECT 1 FROM platform_record_batch item
                    JOIN platform_data_records stored
                      ON (stored.project_id,stored.database_id,stored.collection_id,stored.id)=(?1,?2,?3,item.id)
                    WHERE item.token=?4
                      AND (stored.response IS NOT item.previous OR stored.mutation_token IS NOT item.previous_token)
                 ) RETURNING rejection"
                    ))
                    .bind_refs(scope.iter())?,
            );
            Some(index)
        };
        let unique_check_index = if updating {
            let index = statements.len();
            let match_current = same_unique_values("candidate.response", "stored.response");
            let match_batch = same_unique_values("candidate.response", "other.response");
            statements.push(self.db.prepare(format!(
                "UPDATE platform_record_batch SET rejection='unique_conflict'
                 WHERE token=?4 AND position=0 AND EXISTS(
                    SELECT 1 FROM ({UNIQUE_INDEXES}) idx CROSS JOIN platform_record_batch candidate
                    WHERE candidate.token=?4 AND (
                        EXISTS(SELECT 1 FROM platform_data_records stored WHERE {RECORD_SCOPE}
                               AND NOT EXISTS(SELECT 1 FROM platform_record_batch item WHERE item.token=?4 AND item.id=stored.id)
                               AND {match_current})
                        OR EXISTS(SELECT 1 FROM platform_record_batch other WHERE other.token=?4
                                  AND other.position<candidate.position AND {match_batch})
                    )
                 ) RETURNING rejection"
            )).bind_refs(scope.iter())?);
            statements.push(self.db.prepare(format!(
                "UPDATE platform_data_records AS stored SET mutation_token=?4,
                    response=(SELECT item.response FROM platform_record_batch item WHERE item.token=?4 AND item.id=stored.id)
                 WHERE {RECORD_SCOPE} AND {READY} AND EXISTS(SELECT 1 FROM platform_record_batch item
                    WHERE item.token=?4 AND item.id=stored.id
                      AND stored.response IS item.previous AND stored.mutation_token IS item.previous_token)"
            )).bind_refs(scope.iter())?);
            Some(index)
        } else {
            None
        };
        // A query delete has no single row schema to read, so it derives the relation outcome
        // from the one-way attributes other collections declare against this one and stores the
        // cascade closure in the same plan the immediate delete uses. One plan row per captured
        // row makes a bulk delete cascade, detach and refuse exactly like a single delete.
        let filtered_delete =
            if updating { None } else { Some(deletes::filtered_delete(self.db, project, database, collection).await?) };
        let mut restrict_index = None;
        if let Some(delete) = &filtered_delete
            && delete.active
        {
            statements.push(self.db.prepare(deletes::batch_roots()).bind_refs(scope.iter())?);
            for depth in 0..cascade::CLOSURE_STEPS {
                statements.push(
                    self.db
                        .prepare(cascade::expand(&format!(
                            "src.project_id=?1 AND src.scope_id=?2 AND src.depth={depth}"
                        )))
                        .bind_refs([D1Type::Text(project), D1Type::Text(&token)].iter())?,
                );
            }
            restrict_index = Some(statements.len());
            statements.push(
                self.db
                    .prepare(format!(
                        "UPDATE platform_record_batch SET rejection='restricted'
                         WHERE token=?3 AND position=0 AND rejection IS NULL AND {} RETURNING rejection",
                        deletes::batch_guard()
                    ))
                    .bind_refs([D1Type::Text(&delete.guards), D1Type::Text(project), D1Type::Text(&token)].iter())?,
            );
            // Peers are detached (and publish their realtime update) before the roots disappear,
            // like the immediate delete's peer statements.
            for (related, key) in &delete.detaches {
                statements.extend(deletes::batch_detach(
                    self.db,
                    deletes::BatchDetach {
                        project,
                        database,
                        collection,
                        token: &token,
                        related,
                        key,
                        actor: self.actor.unwrap_or(""),
                        now,
                        family: self.family,
                    },
                )?);
            }
        }

        let group = if self.tables() { "rows" } else { "documents" };
        let (parents, parent) = if self.tables() { ("tables", "table") } else { ("collections", "collection") };
        let namespace = record_event_namespace(self.family);
        let prefix = format!("{namespace}.{database}.{parents}.{collection}.{group}.");
        let resource = format!("database/{database}/{parent}/{collection}/{item}/");
        let audit = format!("{item}.{action}");
        let selections = if plan.selections.is_empty() || plan.selections.iter().any(|key| key == "*") {
            "[]".to_owned()
        } else {
            serde_json::to_string(
                &plan.selections.iter().map(String::as_str).chain(STORED_FIELDS.iter().copied()).collect::<Vec<_>>(),
            )?
        };
        statements.push(
            self.db
                .prepare(format!(
                    r#"
            INSERT INTO platform_outbox (project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
            SELECT ?1,?5,?6 || id || '.' || ?11,?7,?8 || id,
                   CASE WHEN ?9='row' THEN json_set(json_remove(payload,'$."$collectionId"'),'$."$tableId"',?3)
                        ELSE payload END,?10
            FROM (
                SELECT id, position, CASE WHEN ?12='[]' THEN response ELSE (
                    SELECT json_group_object(field.key,json(item.response -> field.fullkey))
                    FROM json_each(item.response) field WHERE field.key IN (SELECT value FROM json_each(?12))
                ) END AS payload
                FROM platform_record_batch item WHERE item.token=?4 AND {READY}
                ORDER BY position LIMIT {cap}
            ) ORDER BY position
        "#
                ))
                .bind_refs(
                    scope.iter().chain(
                        [self.actor.unwrap_or(""), &prefix, &audit, &resource, item, now, action, &selections]
                            .map(D1Type::Text)
                            .iter(),
                    ),
                )?,
        );
        if !updating {
            statements.push(
                self.db
                    .prepare(format!(
                        "DELETE FROM platform_data_records AS stored WHERE {RECORD_SCOPE} AND {READY}
                 AND EXISTS(SELECT 1 FROM platform_record_batch item WHERE item.token=?4 AND item.id=stored.id
                            AND stored.response IS item.previous AND stored.mutation_token IS item.previous_token)"
                    ))
                    .bind_refs(scope.iter())?,
            );
            if let Some(delete) = &filtered_delete
                && delete.active
            {
                statements.push(
                    self.db
                        .prepare(cascade::delete_descendants("", "p.scope_id=?4", deletes::batch_ready()))
                        .bind_refs(scope.iter())?,
                );
                statements.push(
                    self.db
                        .prepare(cascade::delete_junctions("", "p.scope_id=?4", deletes::batch_ready()))
                        .bind_refs(scope.iter())?,
                );
                statements.push(self.db.prepare(deletes::batch_cleanup()).bind_refs(scope.iter())?);
            }
        }
        let result_index = statements.len();
        statements.push(
            self.db
                .prepare(format!(
                    "SELECT response FROM platform_record_batch WHERE token=?1 ORDER BY position LIMIT {cap}"
                ))
                .bind_refs([D1Type::Text(&token)].iter())?,
        );
        statements.push(
            self.db
                .prepare("SELECT count(*) AS total FROM platform_record_batch WHERE token=?1")
                .bind_refs([D1Type::Text(&token)].iter())?,
        );
        statements.push(
            self.db
                .prepare("DELETE FROM platform_record_batch WHERE token=?1")
                .bind_refs([D1Type::Text(&token)].iter())?,
        );
        if operators {
            statements.push(filtered_operators::cleanup(self.db, project, &token)?);
        }
        if operators && let Some(rejected) = self.prepare_operator_run(&selection, write, &token).await? {
            return Ok(Some(rejected));
        }
        let results = self.db.batch(statements).await;
        if operators && results.is_err() {
            filtered_operators::forget(self.db, project, &token).await;
        }
        let results = results?;
        let (Some(check), Some(rows), Some(total)) =
            (results.first(), results.get(result_index), results.get(result_index + 1))
        else {
            return Err(Error::RustError("unexpected bulk mutation result count".to_owned()));
        };
        let state = check
            .results::<State>()?
            .pop()
            .ok_or_else(|| Error::RustError("missing bulk mutation state".to_owned()))?;
        if state.authorized == 0 {
            return Denial::Unauthorized.response().map(Some);
        }
        if state.schema_current == 0 {
            return self.update_conflict().map(Some);
        }
        if state.has_relationships != 0 && filtered_delete.as_ref().is_none_or(|delete| !delete.active) {
            // A peer attribute that is not `available` is skipped by the schema scan, so the
            // closure cannot be derived; keep the historical refusal instead of dropping links.
            return unsupported("Deletion with relationships has not been ported.").map(Some);
        }
        if filtered_delete.as_ref().is_some_and(|delete| delete.unsupported) {
            return unsupported("Deletion with relationships has not been ported.").map(Some);
        }
        if let Some(index) = restrict_index
            && !results[index].results::<Value>()?.is_empty()
        {
            return self.delete_restricted().map(Some);
        }
        if let Some(index) = verification_index
            && results[index].results::<Value>()?.is_empty()
        {
            return Ok(None);
        }
        if let Some(index) = snapshot_index
            && !results[index].results::<Value>()?.is_empty()
        {
            return Ok(None);
        }
        if let Some(index) = unique_check_index
            && !results[index].results::<Value>()?.is_empty()
        {
            return self.unique_conflict().map(Some);
        }
        let rows = rows
            .results::<ColumnResponse>()?
            .into_iter()
            .map(|row| {
                let mut document = self.public_record(&row.response, schema)?;
                schema::decode_arrays(&schema.attributes, &mut document);
                plan.project(&mut document);
                Ok(document)
            })
            .collect::<Result<Vec<_>>>()?;
        let total = total
            .results::<Value>()?
            .pop()
            .and_then(|value| value["total"].as_u64())
            .ok_or_else(|| Error::RustError("missing bulk mutation total".to_owned()))?;
        http::json_response(&json!({"total": total, group: rows})).map(Some)
    }
}

/// `Query::parse()` (`packages/query/src/Query.php`): the bulk actions parse their `queries`
/// themselves and answer with the parser's message. A malformed string is a JSON syntax error;
/// a JSON scalar is not an array. Anything else is validated by the plan.
fn unparsable_query(filter: &str) -> Option<String> {
    let kind = match serde_json::from_str::<Value>(filter) {
        Err(_) => return Some("Invalid query: Syntax error".to_owned()),
        Ok(Value::Object(_) | Value::Array(_)) => return None,
        Ok(Value::Null) => "NULL",
        Ok(Value::Bool(_)) => "boolean",
        Ok(Value::Number(number)) if number.is_f64() => "double",
        Ok(Value::Number(_)) => "integer",
        Ok(Value::String(_)) => "string",
    };
    Some(format!("Invalid query. Must be an array, got {kind}"))
}
