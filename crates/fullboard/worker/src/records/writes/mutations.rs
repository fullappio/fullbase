use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{Date, Env, Error, Request, Response, Result, d1::D1Type, js_sys::Date as JsDate, url::Url};

use super::{
    ColumnResponse, Target, UNIQUE_INDEXES, bulk, create_target, invalid_data, object_data, record_event_namespace,
    records, same_schema, same_unique_values, schema, unsupported,
};
use crate::{
    access::Denial,
    collections::{collection_missing, invalid_id},
    database_queries::{Catalog, QueryError, QueryPlan, STORED_FIELDS},
    databases::valid_id,
    http, identifiers,
    transactions::{self, QueryMutation},
};

#[derive(Deserialize)]
struct State {
    authorized: u8,
    schema_current: u8,
    has_relationships: u8,
}

const READY: &str = "EXISTS (SELECT 1 FROM platform_record_batch WHERE token=?4 AND position=0 AND rejection IS NULL)";
const RECORD_SCOPE: &str = "(stored.project_id,stored.database_id,stored.collection_id)=(?1,?2,?3)";

impl Target<'_> {
    pub(in crate::records) async fn bulk_mutate(
        &self,
        request: &mut Request,
        env: &Env,
        action: &str,
    ) -> Result<Response> {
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
        self.mutate_batch(&body, Some(&url), env, action, false).await
    }

    pub(super) async fn mutate_batch(
        &self,
        body: &Map<String, Value>,
        url: Option<&Url>,
        env: &Env,
        action: &str,
        allow_empty: bool,
    ) -> Result<Response> {
        let updating = action == "update";
        let item = self.item();
        let [project, database, collection, _, _] = self.args;
        let transaction = if let Some(transaction) = body.get("transactionId").filter(|value| !value.is_null()) {
            let Some(transaction) = transaction.as_str() else { return invalid_id("transactionId") };
            Some(std::borrow::Cow::Borrowed(transaction))
        } else {
            url.and_then(|url| url.query_pairs().find(|(key, _)| key == "transactionId").map(|(_, value)| value))
        };
        if transaction.as_deref().is_some_and(|id| !valid_id(id)) {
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
            url.into_iter()
                .flat_map(Url::query_pairs)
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
        let mut validation_error = None;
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
            if data.iter().any(|(key, value)| !key.starts_with('$') && schema::has_mutation(value)) {
                return unsupported("Attribute mutation operators have not been ported.");
            }
            let permissions = data.remove("$permissions");
            match schema::validate_fields(self.family, &schema.attributes, &mut data, None, true) {
                Err(schema::Problem::Invalid(message)) if transaction.is_some() => validation_error = Some(message),
                Err(problem) => return problem.response(item),
                Ok(()) => {}
            }
            if let Some(permissions) = permissions.filter(|value| !value.is_null()) {
                match bulk::batch_permissions(Some(permissions), false) {
                    Ok(grants) => {
                        data.insert("$permissions".to_owned(), Value::from(grants));
                    }
                    Err(message) => return http::error(400, "general_bad_request", message),
                }
            }
            if transaction.is_none() {
                data.entry("$updatedAt".to_owned()).or_insert_with(|| Value::from(now.as_str()));
            }
            updates = data;
        }
        let fields = super::super::columns(self.db, &self.args[..3]).await?;
        let fixed_parameters = if transaction.is_some() { transactions::QUERY_PARAMETERS } else { 8 };
        let mut plan = match QueryPlan::mutation(&filters, Catalog::Records(&fields, self.family), fixed_parameters) {
            Ok(plan) => plan,
            Err(QueryError::Invalid) => return http::error(400, "general_query_invalid", "Invalid query"),
            Err(QueryError::Unsupported) => return unsupported("This catalog query method has not been ported to D1."),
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
                transaction: &transaction,
                revision: &schema.revision,
                updating,
                filters: &filters,
                changes: &updates,
                validation_error: validation_error.as_deref(),
            };
            if let Some(rejected) = transactions::stage_query(self.db, request, &plan).await? {
                return Ok(rejected);
            }
            let group = if self.tables() { "rows" } else { "documents" };
            return http::json_response(&json!({"total":0,(group):[]}));
        }
        if !plan.selections.is_empty() && !plan.selections.iter().any(|key| key == "*") {
            plan.selections.extend(updates.keys().cloned());
        }

        let source = records(self.family);
        let gate = create_target(self.family);
        let check_schema = same_schema("?7");
        let relationships = if updating { "0".to_owned() } else { format!("EXISTS({})", super::super::RELATIONSHIPS) };

        let token = identifiers::mutation_token()?;
        let patch = if updating { serde_json::to_string(&updates)? } else { String::new() };
        let args: Vec<_> =
            self.args.into_iter().chain([token.as_str(), &schema.revision, &patch]).map(D1Type::Text).collect();
        let check = self
            .db
            .prepare(format!(
                "SELECT EXISTS({gate}) AS authorized, EXISTS({check_schema}) AS schema_current,
                    {relationships} AS has_relationships"
            ))
            .bind_refs(args[..7].iter())?;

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
        let patch_record = transactions::overlay("records.response", "?8");
        let values: Vec<_> = plan.values.iter().map(|value| D1Type::Text(value)).collect();
        let stage = self
            .db
            .prepare(format!(
                "INSERT INTO platform_record_batch (token,position,id,response)
             SELECT ?6,row_number() OVER (ORDER BY {order})-{offset}-1,cursor_key,
                    CASE WHEN ?8='' THEN records.response ELSE {patch_record} END
             FROM ({source}) records
             WHERE {conditions} AND EXISTS({gate}) AND EXISTS({check_schema}) AND NOT ({relationships})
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
