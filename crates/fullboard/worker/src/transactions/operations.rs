use serde::Deserialize;
use serde_json::{Map, Value};
use worker::{
    Env, Request, Response, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use super::{
    MAX_OPERATIONS, MODEL, NOW, TIMESTAMP, TransactionStatus, effects, read_body, state_error, status_query, wire,
};
use crate::{
    account::invalid_parameter,
    databases::{Family, valid_id},
    http, identifiers, records,
};

/// Rows removed by one sweep. Matches the other bounded Cron cleanups (500).
const PRUNE_BATCH: i32 = 500;

/// Remove the interim copies of a transaction journal that the operations route owns.
///
/// `POST /transactions/{id}/operations` stages into a private copy of the transaction so a
/// rejected batch leaves the real journal untouched; the copy is deleted when the batch lands, and
/// this sweep is the safety net for a request that never finished. The transactions themselves,
/// of every status, are removed by the bounded `workers::database::transactions` scheduled job;
/// deleting a transaction cascades its journal, pending view, baselines, numeric and upsert specs,
/// patches, relations and nested specs with it, so no staged object is left behind.
///
/// The sweep is bounded like every other Cron task: a backlog left by a long outage drains over
/// several invocations instead of letting one statement hold the matrix lease past its deadline.
pub(crate) async fn prune_expired(env: &Env) -> Result<()> {
    env.d1("PLATFORM")?
        .prepare(format!(
            "DELETE FROM platform_transactions WHERE rowid IN (
                 SELECT rowid FROM platform_transactions
                 WHERE operation_batch_token IS NOT NULL AND expires_at_ms<{NOW}
                 ORDER BY expires_at_ms LIMIT {PRUNE_BATCH})"
        ))
        .run()
        .await?;
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    Create,
    Update,
    Upsert,
    Delete,
    Increment,
    Decrement,
    BulkCreate,
    BulkUpdate,
    BulkUpsert,
    BulkDelete,
}

impl Action {
    fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "create" => Self::Create,
            "update" => Self::Update,
            "upsert" => Self::Upsert,
            "delete" => Self::Delete,
            "increment" => Self::Increment,
            "decrement" => Self::Decrement,
            "bulkCreate" => Self::BulkCreate,
            "bulkUpdate" => Self::BulkUpdate,
            "bulkUpsert" => Self::BulkUpsert,
            "bulkDelete" => Self::BulkDelete,
            _ => return None,
        })
    }

    pub(crate) fn bulk(self) -> bool {
        matches!(self, Self::BulkCreate | Self::BulkUpdate | Self::BulkUpsert | Self::BulkDelete)
    }
}

pub(crate) struct Operation {
    pub database: String,
    pub collection: String,
    pub record: Option<String>,
    pub action: Action,
    pub data: Value,
}

impl Operation {
    fn parse(value: &Value, family: Family) -> std::result::Result<Self, String> {
        let operation = value.as_object().ok_or("Value must be an array")?;
        let tables = family == Family::Tables;
        let parent_key = if tables { "tableId" } else { "collectionId" };
        let record_key = if tables { "rowId" } else { "documentId" };
        let field_key = if tables { "column" } else { "attribute" };
        for key in ["databaseId", "action", parent_key] {
            if !operation.contains_key(key) {
                return Err(format!("Missing required key: {key}"));
            }
        }
        let get = |key: &str| {
            operation
                .get(key)
                .and_then(Value::as_str)
                .filter(|key| !key.trim().is_empty())
                .ok_or_else(|| format!("Key '{key}' must be a non‑empty string"))
        };
        let database = get("databaseId")?;
        let collection = get(parent_key)?;
        let name = get("action")?;
        let action=Action::parse(name).ok_or("Key 'action' must be one of: create, update, upsert, delete, increment, decrement, bulkCreate, bulkUpdate, bulkUpsert, bulkDelete")?;
        let record = match operation.get(record_key) {
            Some(value) => Some(
                value
                    .as_str()
                    .filter(|value| !value.trim().is_empty())
                    .ok_or_else(|| format!("Key '{record_key}' must be a non-empty string"))?
                    .to_owned(),
            ),
            None if !action.bulk() => return Err(format!("Key '{record_key}' is required for action '{name}'")),
            None => None,
        };
        let data = match operation.get("data") {
            Some(value) if value.is_array() || value.is_object() => value.clone(),
            Some(_) => return Err("Key 'data' must be an array".into()),
            None if action == Action::Delete => Value::Object(Map::new()),
            None => return Err("Missing required key: data".into()),
        };
        if action == Action::Delete
            && data
                .as_object()
                .map_or_else(|| data.as_array().is_some_and(|values| !values.is_empty()), |fields| !fields.is_empty())
        {
            return Err("Key 'data' must be empty for delete".into());
        }
        if matches!(action, Action::BulkUpdate | Action::BulkDelete) {
            let queries = data
                .get("queries")
                .ok_or_else(|| format!("Key 'queries' is required in data for {name}"))?
                .as_array()
                .ok_or_else(|| format!("Key 'queries' must be an array for {name}"))?;
            if queries.iter().any(|query| !query.is_string()) {
                return Err(format!("Key 'data.queries' must contain only strings for {name}"));
            }
            if action == Action::BulkUpdate
                && !data.get("data").is_some_and(|value| value.is_array() || value.is_object())
            {
                return Err(format!("Key 'data' is required in data for {name}"));
            }
        }
        if matches!(action, Action::Increment | Action::Decrement) && !data.get(field_key).is_some_and(Value::is_string)
        {
            return Err(format!("Key '{field_key}' is required in data for {name}"));
        }
        if record.as_deref().is_some_and(|value| !valid_id(value)) {
            return Err(format!("Key '{record_key}' must be a valid ID"));
        }
        Ok(Self { database: database.to_owned(), collection: collection.to_owned(), record, action, data })
    }
}

pub(crate) struct StageContext<'a> {
    pub project: &'a str,
    pub proof: &'a str,
    pub transaction: &'a str,
    pub roles: &'a [String],
    pub actor: &'a str,
    pub family: Family,
    pub privileged: bool,
}

pub(super) async fn append(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    args: [&str; 3],
    selection: &str,
    roles: &[String],
    actor: &str,
    family: Family,
) -> Result<Response> {
    let body = match read_body(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    let input = match body.get("operations") {
        Some(Value::Array(items)) => items.as_slice(),
        None => &[],
        // `ArrayList::getDescription()` before any item was checked: the `Operation` description is ''.
        Some(_) => return invalid_parameter("operations", "Value must a valid array"),
    };
    if input.is_empty() {
        return http::error(400, "general_bad_request", "Operations array cannot be empty");
    }
    let items = match input
        .iter()
        .map(|operation| Operation::parse(operation, family))
        .collect::<std::result::Result<Vec<_>, _>>()
    {
        Ok(items) => items,
        // `ArrayList::getDescription()` wraps the description of the item that failed.
        Err(message) => return invalid_parameter("operations", &format!("Value must a valid array and {message}")),
    };
    let mut proof: Map<String, Value> = serde_json::from_str(args[1])?;
    let privileged = proof.contains_key("scopes");
    for _ in 0..4 {
        let state = status_query(db, args, selection)?.first::<TransactionStatus>(None).await?;
        if let Some(response) = append_state(state.as_ref(), args[2], items.len())? {
            return Ok(response);
        }
        let initial = state.map_or(0, |state| state.operations);
        let Some(draft) = Draft::begin(db, args, selection, initial).await? else { continue };
        proof.insert("operationBatch".to_owned(), Value::from(draft.token.as_str()));
        let private_proof = serde_json::to_string(&proof)?;
        let scope = StageContext {
            project: args[0],
            proof: &private_proof,
            transaction: &draft.id,
            roles,
            actor,
            family,
            privileged,
        };
        match prepare(db, env, &scope, &items).await {
            Ok(None) => {
                // The batch is staged into a private copy, so a journal the commit could never
                // replay as one D1 batch is refused here, before the real journal grows.
                let needed = effects::commit_statements(db, args[0], &draft.id).await?;
                if needed > effects::MAX_COMMIT_STATEMENTS {
                    draft.remove(db, args[0]).await?;
                    return effects::oversize(needed);
                }
                let final_state = match draft.publish(db, args, selection, initial, items.len() as u32).await {
                    Ok(state) => state,
                    Err(error) => {
                        let _ = draft.remove(db, args[0]).await;
                        return Err(error);
                    }
                };
                if let Some(value) = final_state {
                    return Ok(wire(Some(value), args[2])?.with_status(201));
                }
            }
            Ok(Some(response)) => {
                draft.remove(db, args[0]).await?;
                let current = status_query(db, args, selection)?.first::<TransactionStatus>(None).await?;
                if let Some(error) = append_state(current.as_ref(), args[2], items.len())? {
                    return Ok(error);
                }
                if current.is_some_and(|state| state.operations != initial) {
                    continue;
                }
                return Ok(response);
            }
            Err(error) => {
                let _ = draft.remove(db, args[0]).await;
                return Err(error);
            }
        }
    }
    let state = status_query(db, args, selection)?.first::<TransactionStatus>(None).await?;
    if let Some(response) = append_state(state.as_ref(), args[2], items.len())? {
        return Ok(response);
    }
    http::error(
        409,
        "transaction_conflict",
        "The transaction has a conflict. Please resolve the conflict and try again.",
    )
}

async fn prepare(
    db: &D1Database,
    env: &Env,
    scope: &StageContext<'_>,
    items: &[Operation],
) -> Result<Option<Response>> {
    for operation in items {
        let response = records::stage_operation(db, env, scope, operation).await?;
        if response.status_code() >= 400 {
            return Ok(Some(response));
        }
    }
    Ok(None)
}

fn append_state(state: Option<&TransactionStatus>, id: &str, added: usize) -> Result<Option<Response>> {
    if state.is_some_and(|state| state.status != "pending") {
        return http::error(400, "general_bad_request", "Invalid or non‑pending transaction").map(Some);
    }
    if let Some(response) = state_error(state, id)? {
        return Ok(Some(response));
    }
    let existing = state.map_or(0, |state| state.operations) as usize;
    if existing.saturating_add(added) > MAX_OPERATIONS as usize {
        return http::error(400,"transaction_limit_exceeded",&format!(
            "Transaction already has {existing} operations, adding {added} would exceed the maximum of {MAX_OPERATIONS}"
        )).map(Some);
    }
    Ok(None)
}

pub(super) struct Draft {
    pub(super) id: String,
    pub(super) token: String,
    tail: u32,
}

#[derive(Deserialize)]
struct Tail {
    tail: u32,
}

impl Draft {
    pub(super) async fn begin(db: &D1Database, args: [&str; 3], selection: &str, initial: u32) -> Result<Option<Self>> {
        let id = identifiers::unique()?;
        let token = identifiers::mutation_token()?;
        // A lapsed copy of a project's journal is invisible to callers; keep it from piling up
        // between two runs of the scheduled sweep.
        let prune = db
            .prepare(format!(
                "DELETE FROM platform_transactions WHERE rowid IN (
               SELECT rowid FROM platform_transactions WHERE project_id=?1
                 AND operation_batch_token IS NOT NULL AND expires_at_ms<{NOW}
               ORDER BY expires_at_ms LIMIT 64)"
            ))
            .bind_refs([D1Type::Text(args[0])].iter())?;
        let start=db.prepare(format!(r#"
            INSERT INTO platform_transactions(project_id,id,database_type,owner_id,status,operations,created_at,updated_at,expires_at_ms,operation_batch_token)
            SELECT t.project_id,?4,t.database_type,t.owner_id,'pending',t.operations,t.created_at,t.updated_at,
                min(t.expires_at_ms,{NOW}+3600000),?5
            FROM platform_transactions t WHERE {selection} AND t.id=?3 AND t.status='pending'
              AND t.expires_at_ms>={NOW} AND t.operations=?6 RETURNING id
        "#)).bind_refs(args.into_iter().chain([id.as_str(),&token]).map(D1Type::Text).collect::<Vec<_>>().iter()
            .chain([&D1Type::Integer(initial as i32)]))?;
        let gate =
            "EXISTS(SELECT 1 FROM platform_transactions WHERE project_id=?1 AND id=?3 AND operation_batch_token=?4)";
        let mut statements = vec![prune, start];
        statements.extend(copy_journal(db, [args[0], args[2], &id, &token], 0, gate)?);
        statements.push(db.prepare(
            "SELECT coalesce(max(position),0) AS tail FROM platform_transaction_operations WHERE project_id=?1 AND transaction_id=?2"
        ).bind_refs([args[0],&id].map(D1Type::Text).iter())?);
        let result = db.batch(statements).await?;
        if result.get(1).map_or(Ok(true), |value| value.results::<Value>().map(|value| value.is_empty()))? {
            return Ok(None);
        }
        let tail = result
            .last()
            .map_or(Ok(0), |value| value.results::<Tail>().map(|rows| rows.first().map_or(0, |row| row.tail)))?;
        Ok(Some(Self { id, token, tail }))
    }

    async fn publish(
        &self,
        db: &D1Database,
        args: [&str; 3],
        selection: &str,
        initial: u32,
        added: u32,
    ) -> Result<Option<String>> {
        let claim=db.prepare(format!(r#"
            UPDATE platform_transactions AS t SET operations=operations+?7,finalization_token=?5,updated_at={TIMESTAMP}
            WHERE {selection} AND t.id=?3 AND t.status='pending' AND t.expires_at_ms>={NOW} AND t.operations=?6
              AND EXISTS(SELECT 1 FROM platform_transactions draft WHERE draft.project_id=?1 AND draft.id=?4
                AND draft.operation_batch_token=?5 AND draft.status='pending' AND draft.operations=?6+?7)
              AND NOT EXISTS(SELECT 1 FROM platform_transaction_operations entry
                LEFT JOIN platform_collection_catalog c
                  ON (c.project_id,c.database_id,c.id)=(entry.project_id,entry.database_id,entry.collection_id)
                WHERE entry.project_id=?1 AND entry.transaction_id=?4 AND entry.position>?8
                  AND (c.id IS NULL OR (coalesce(c.source_sequence,c.rowid)||':'||c.schema_revision)<>entry.schema_revision))
            RETURNING {MODEL} AS response
        "#)).bind_refs(args.into_iter().chain([self.id.as_str(),&self.token]).map(D1Type::Text).collect::<Vec<_>>().iter()
            .chain([&D1Type::Integer(initial as i32),&D1Type::Integer(added as i32),&D1Type::Real(f64::from(self.tail))]))?;
        let published = "EXISTS(SELECT 1 FROM platform_transactions WHERE project_id=?1 AND id=?3 AND finalization_token=?4 AND status='pending')";
        let mut statements = vec![claim];
        statements.extend(copy_journal(db, [args[0], &self.id, args[2], &self.token], self.tail, published)?);
        statements.push(db.prepare("UPDATE platform_transactions SET finalization_token=NULL WHERE project_id=?1 AND id=?2 AND finalization_token=?3")
            .bind_refs([args[0],args[2],&self.token].map(D1Type::Text).iter())?);
        statements.push(self.remove_statement(db, args[0])?);
        let result = db.batch(statements).await?;
        let row = result[0].results::<Value>()?.pop();
        Ok(row.and_then(|value| value["response"].as_str().map(str::to_owned)))
    }

    pub(super) fn remove_statement(&self, db: &D1Database, project: &str) -> Result<D1PreparedStatement> {
        db.prepare("DELETE FROM platform_transactions WHERE project_id=?1 AND id=?2 AND operation_batch_token=?3")
            .bind_refs([project, self.id.as_str(), &self.token].map(D1Type::Text).iter())
    }

    pub(super) async fn remove(&self, db: &D1Database, project: &str) -> Result<()> {
        self.remove_statement(db, project)?.run().await?;
        Ok(())
    }
}

const JOURNAL_COLUMNS: &str =
    "position,token,database_id,collection_id,record_id,database_type,
     schema_revision,action,payload,validation_error,deleted_sequence,preview_patch,numeric_error,skip_write,
     upsert,operation_index,bulk_create,resolution,queued_at_ms,replaces_position,event_fields,bulk_upsert,preview_hidden,operator_patch";

pub(super) fn copy_resolved(db: &D1Database, scope: [&str; 4]) -> Result<D1PreparedStatement> {
    db.prepare(format!(
        "INSERT INTO platform_transaction_operations(project_id,transaction_id,{JOURNAL_COLUMNS})
         SELECT ?1,?3,{JOURNAL_COLUMNS} FROM platform_transaction_operations
         WHERE project_id=?1 AND transaction_id=?2 AND resolution=2 AND EXISTS(
             SELECT 1 FROM platform_transactions WHERE project_id=?1 AND id=?2 AND finalization_token=?4)",
    ))
    .bind_refs(scope.map(D1Type::Text).iter())
}

fn copy_journal(db: &D1Database, scope: [&str; 4], after: u32, gate: &str) -> Result<Vec<D1PreparedStatement>> {
    let tables = [
        ("platform_transaction_operations", JOURNAL_COLUMNS, "position"),
        ("platform_transaction_baselines", "position,response,mutation_token", "position"),
        ("platform_transaction_views", "position,patch,merge_committed", "position"),
        ("platform_transaction_patches", "position,patch", "position"),
        ("platform_transaction_upsert_specs", "position,definition,validation_error", "position"),
        ("platform_transaction_numeric_specs", "position,definition", "position"),
        (
            "platform_transaction_upsert_inputs",
            "operation_position,ordinal,record_id,payload,validation_error",
            "operation_position",
        ),
        ("platform_transaction_relations", "position,ordinal,operation_index,definition", "position"),
        (
            "platform_transaction_nested_specs",
            "position,ordinal,operation_index,database_id,collection_id,record_id,schema_revision,kind,definition",
            "position",
        ),
    ];
    tables
        .into_iter()
        .map(|(table, columns, position)| {
            db.prepare(format!(
            "INSERT INTO {table}(project_id,transaction_id,{columns})
             SELECT ?1,?3,{columns} FROM {table} WHERE project_id=?1 AND transaction_id=?2 AND {position}>?5 AND {gate}"
        ))
            .bind_refs(scope.map(D1Type::Text).iter().chain([&D1Type::Real(f64::from(after))]))
        })
        .collect()
}
