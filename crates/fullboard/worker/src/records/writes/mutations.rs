use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{Date, Env, Error, Request, Response, Result, d1::D1Type, js_sys::Date as JsDate};

use super::{
    ColumnResponse, Target, UNIQUE_INDEXES, bulk, create_target, invalid_data, object_data, record_event_namespace,
    records, same_schema, same_unique_values, schema, unsupported,
};
use crate::{
    access::Denial,
    catalog_page::cursor_gate,
    collections::{collection_missing, invalid_id},
    database_queries::{Catalog, QueryError, QueryPlan, STORED_FIELDS},
    databases::valid_id,
    http, identifiers,
};

#[derive(Deserialize)]
struct State {
    authorized: u8,
    schema_current: u8,
    cursor_present: u8,
    cursor_valid: u8,
    has_relationships: u8,
}

const READY: &str = "EXISTS (SELECT 1 FROM platform_record_batch WHERE token=?4 AND position=0 AND rejection IS NULL)";
const RECORD_SCOPE: &str = "(stored.project_id,stored.database_id,stored.collection_id)=(?1,?2,?3)";

// Replace fields at the root, including explicit JSON nulls. Nested objects and arrays are indivisible values.
const PATCH_RECORD: &str = r#"(SELECT json_group_object(name,json(encoded)) FROM (
    SELECT old.key AS name, records.response -> old.fullkey AS encoded
    FROM json_each(records.response) old WHERE NOT EXISTS (SELECT 1 FROM json_each(?8) patch WHERE patch.key=old.key)
    UNION ALL
    SELECT patch.key, ?8 -> patch.fullkey FROM json_each(?8) patch
))"#;

impl Target<'_> {
    pub(in crate::records) async fn bulk_mutate(
        &self,
        request: &mut Request,
        env: &Env,
        action: &str,
    ) -> Result<Response> {
        let updating = action == "update";
        let item = self.item();
        let [project, database, collection, _, _] = self.args;
        let url = request.url()?;
        let raw = request.text().await?;
        let body = if raw.trim().is_empty() {
            Map::new()
        } else {
            match serde_json::from_str::<Map<String, Value>>(&raw) {
                Ok(body) => body,
                Err(_) => return http::error(400, "general_argument_invalid", "Invalid JSON object"),
            }
        };
        if let Some(transaction) = body.get("transactionId").filter(|value| !value.is_null()) {
            if !transaction.as_str().is_some_and(valid_id) {
                return invalid_id("transactionId");
            }
            return unsupported("Transactional writes have not been ported.");
        }
        if let Some((_, transaction)) = url.query_pairs().find(|(key, _)| key == "transactionId") {
            return if valid_id(&transaction) {
                unsupported("Transactional writes have not been ported.")
            } else {
                invalid_id("transactionId")
            };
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
            url.query_pairs()
                .filter(|(key, _)| key == "queries" || key.starts_with("queries[") && key.ends_with(']'))
                .map(|(_, value)| value.into_owned())
                .collect()
        };
        let Some(schema) = self.schema().await? else {
            return collection_missing(self.tables(), collection);
        };
        if schema.has_relationships {
            let (namespace, structure) =
                if self.tables() { ("tablesDB", "columns") } else { ("databases", "attributes") };
            return http::error(
                400,
                "general_bad_request",
                &format!("Bulk {action} is not supported for {namespace} with relationship {structure}"),
            );
        }

        let now = String::from(JsDate::from(Date::now()).to_iso_string());
        let mut updates = Map::new();
        if updating {
            let Some(mut data) = object_data(body.get("data")) else { return invalid_data() };
            if data.is_empty() {
                return http::error(
                    400,
                    &format!("{item}_missing_payload"),
                    &format!(
                        "The {item} data and permissions are missing. You must provide either {item} data or permissions to be updated."
                    ),
                );
            }
            if data.iter().any(|(key, value)| !key.starts_with('$') && schema::has_mutation(value)) {
                return unsupported("Attribute mutation operators have not been ported.");
            }
            let permissions = data.remove("$permissions");
            if let Err(problem) = schema::validate_fields(self.family, &schema.attributes, &mut data, None, true) {
                return problem.response(item);
            }
            if let Some(permissions) = permissions.filter(|value| !value.is_null()) {
                match bulk::batch_permissions(Some(permissions), false) {
                    Ok(grants) => {
                        data.insert("$permissions".to_owned(), Value::from(grants));
                    }
                    Err(message) => return http::error(400, "general_bad_request", message),
                }
            }
            data.entry("$updatedAt".to_owned()).or_insert_with(|| Value::from(now.as_str()));
            updates = data;
        }
        let fields = super::super::columns(self.db, &self.args[..3]).await?;
        let mut plan = match QueryPlan::mutation(&filters, Catalog::Records(&fields, self.family), 9) {
            Ok(plan) => plan,
            Err(QueryError::Invalid) => return http::error(400, "general_query_invalid", "Invalid query"),
            Err(QueryError::Unsupported) => return unsupported("This catalog query method has not been ported to D1."),
        };
        if !plan.selections.is_empty() && !plan.selections.iter().any(|key| key == "*") {
            plan.selections.extend(updates.keys().cloned());
        }

        let source = records(self.family);
        let order_fields = plan.order.iter().map(|item| item.field.sql()).collect::<Vec<_>>().join(", ");
        let cursor_id = plan.cursor.as_ref().map_or("", |cursor| cursor.id.as_str());
        let before = plan.cursor.as_ref().is_some_and(|cursor| cursor.before);
        let cursor = format!("SELECT json_array({order_fields}) AS sort FROM ({source}) WHERE cursor_key=?9");
        let valid_anchor = "NOT EXISTS (SELECT 1 FROM json_each((SELECT sort FROM anchor)) WHERE type='null')";
        let cursor_ready = format!("(?9='' OR (EXISTS(SELECT 1 FROM anchor) AND {valid_anchor}))");
        let gate = create_target(self.family);
        let check_schema = same_schema("?7");
        let relationships = if updating { "0".to_owned() } else { format!("EXISTS({})", super::super::RELATIONSHIPS) };

        let token = identifiers::mutation_token()?;
        let patch = serde_json::to_string(&updates)?;
        let args: Vec<_> = self
            .args
            .into_iter()
            .chain([token.as_str(), &schema.revision, &patch, cursor_id])
            .map(D1Type::Text)
            .collect();
        let check = self.db.prepare(format!(
            "WITH anchor AS ({cursor}) SELECT EXISTS({gate}) AS authorized, EXISTS({check_schema}) AS schema_current,
             EXISTS(SELECT 1 FROM anchor) AS cursor_present, {valid_anchor} AS cursor_valid, {relationships} AS has_relationships"
        )).bind_refs(args.iter())?;

        let conditions = std::iter::once("eligible")
            .chain(plan.predicates.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" AND ");
        let compare_cursor = cursor_gate(&plan.order, "(SELECT sort FROM anchor)", before);
        let order = plan
            .order
            .iter()
            .map(|item| {
                let direction = if item.descending != before { "DESC" } else { "ASC" };
                format!("{} {direction}", item.field.sql())
            })
            .collect::<Vec<_>>()
            .join(", ");
        let input = if updating { PATCH_RECORD } else { "records.response" };
        let limit = plan.limit;
        let offset = plan.offset;
        let values: Vec<_> = plan.values.iter().map(|value| D1Type::Text(value)).collect();
        let stage = self
            .db
            .prepare(format!(
                "WITH anchor AS MATERIALIZED ({cursor})
             INSERT INTO platform_record_batch (token,position,id,response)
             SELECT ?6,row_number() OVER (ORDER BY {order})-{offset}-1,cursor_key,{input}
             FROM ({source}) records
             WHERE {conditions} AND EXISTS({gate}) AND EXISTS({check_schema}) AND NOT ({relationships})
               AND {cursor_ready} AND (?9='' OR {compare_cursor})
             ORDER BY {order} LIMIT {limit} OFFSET {offset}"
            ))
            .bind_refs(args.iter().chain(values.iter()))?;

        let mut statements = vec![check, stage];
        let scope = [project, database, collection, &token].map(D1Type::Text);
        if updating {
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
                 WHERE {RECORD_SCOPE} AND {READY} AND EXISTS(SELECT 1 FROM platform_record_batch item WHERE item.token=?4 AND item.id=stored.id)"
            )).bind_refs(scope.iter())?);
        }

        let group = if self.tables() { "rows" } else { "documents" };
        let (parents, parent) = if self.tables() { ("tables", "table") } else { ("collections", "collection") };
        let namespace = record_event_namespace(self.family);
        let prefix = format!("{namespace}.{database}.{parents}.{collection}.{group}.");
        let resource = format!("database/{database}/{parent}/{collection}/{item}/");
        let audit = format!("{item}.{action}");
        let cap = i64::try_from(bulk::batch_size(env)).unwrap_or(i64::MAX);
        let result_order = if before { "DESC" } else { "ASC" };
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
                ORDER BY position {result_order} LIMIT {cap}
            ) ORDER BY position {result_order}
        "#
                ))
                .bind_refs(
                    scope.iter().chain(
                        [self.actor.unwrap_or(""), &prefix, &audit, &resource, item, &now, action, &selections]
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
                 AND EXISTS(SELECT 1 FROM platform_record_batch item WHERE item.token=?4 AND item.id=stored.id)"
                    ))
                    .bind_refs(scope.iter())?,
            );
        }
        let result_index = statements.len();
        statements.push(self.db.prepare(format!(
            "SELECT response FROM platform_record_batch WHERE token=?1 ORDER BY position {result_order} LIMIT {cap}"
        )).bind_refs([D1Type::Text(&token)].iter())?);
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
        let results = self.db.batch(statements).await?;
        let ([check, _, ..], Some([rows, total, _])) = (results.as_slice(), results.get(result_index..)) else {
            return Err(Error::RustError("unexpected bulk mutation result count".to_owned()));
        };
        let state = check
            .results::<State>()?
            .pop()
            .ok_or_else(|| Error::RustError("missing bulk mutation state".to_owned()))?;
        if state.authorized == 0 {
            return Denial::Unauthorized.response();
        }
        if state.schema_current == 0 {
            return self.update_conflict();
        }
        if state.has_relationships != 0 {
            return unsupported("Deletion with relationships has not been ported.");
        }
        if !cursor_id.is_empty() && state.cursor_present == 0 {
            let entity = if self.tables() { "Row" } else { "Document" };
            return http::error(
                404,
                "general_cursor_not_found",
                &format!("{entity} '{cursor_id}' for the 'cursor' value not found."),
            );
        }
        if !cursor_id.is_empty() && state.cursor_valid == 0 {
            return http::error(400, "database_query_order_null", "Cursor pagination requires non-null order values.");
        }
        if updating && !results[2].results::<Value>()?.is_empty() {
            return self.unique_conflict();
        }
        let rows = rows
            .results::<ColumnResponse>()?
            .into_iter()
            .map(|row| {
                let mut document = self.public_record(&row.response, &schema)?;
                plan.project(&mut document);
                Ok(document)
            })
            .collect::<Result<Vec<_>>>()?;
        let total = total
            .results::<Value>()?
            .pop()
            .and_then(|value| value["total"].as_u64())
            .ok_or_else(|| Error::RustError("missing bulk mutation total".to_owned()))?;
        http::json_response(&json!({"total": total, group: rows}))
    }
}
