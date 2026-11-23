use serde::Deserialize;
use serde_json::{Map, Value};
use worker::{
    Error, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{MODEL, NOW, TIMESTAMP, TransactionStatus, missing, owned, privileged, state_error, status_query, wire};
use crate::{
    access::Denial,
    databases::Family,
    http, identifiers, permissions,
    records::{create_target, same_schema, same_unique_values},
};

const MAX_OPERATIONS: u32 = 100;

pub(crate) struct StagedCreate<'a> {
    pub args: [&'a str; 5],
    pub family: Family,
    pub transaction: &'a str,
    pub record: &'a str,
    pub revision: &'a str,
    pub data: &'a Map<String, Value>,
    pub validation_error: Option<&'a str>,
}

pub(crate) async fn stage_create(db: &D1Database, stage: StagedCreate<'_>) -> Result<Option<Response>> {
    let token = identifiers::mutation_token()?;
    let payload = serde_json::to_string(stage.data)?;
    if payload.len() + 512 > 2_000_000 {
        return http::error(413, "general_payload_too_large", "Record exceeds D1's row size limit.").map(Some);
    }
    let types = stage.family.allowed_types();
    let permission = owned("?5", "t");
    let gate = format!(
        "t.project_id=?1 AND t.id=?6 AND coalesce(nullif(t.database_type,''),'legacy') IN {types} AND {permission}"
    );
    let eligible = create_target(stage.family);
    let schema = same_schema("?8");
    let args: Vec<_> = stage
        .args
        .into_iter()
        .chain([stage.transaction, stage.record, stage.revision, &payload, &token, stage.family.name()])
        .map(D1Type::Text)
        .chain([stage.validation_error.map_or(D1Type::Null, D1Type::Text)])
        .collect();
    let state = db
        .prepare(format!(
            "SELECT status,operations,expires_at_ms<{NOW} AS expired FROM platform_transactions t WHERE {gate}"
        ))
        .bind_refs(args[..6].iter())?;
    let insert = db.prepare(format!(
        "INSERT INTO platform_transaction_operations (project_id,transaction_id,position,token,database_id,collection_id,record_id,database_type,schema_revision,action,payload,validation_error)
         SELECT ?1,?6,t.operations+1,?10,?2,?3,?7,?11,?8,'create',?9,?12 FROM platform_transactions t
         WHERE {gate} AND t.status='pending' AND t.expires_at_ms>={NOW} AND t.operations<{MAX_OPERATIONS}
           AND EXISTS({eligible}) AND EXISTS({schema}) RETURNING position"
    )).bind_refs(args.iter())?;
    let increment = db
        .prepare(format!(
            "UPDATE platform_transactions SET operations=operations+1,updated_at={TIMESTAMP}
         WHERE project_id=?1 AND id=?6 AND EXISTS(SELECT 1 FROM platform_transaction_operations
           WHERE project_id=?1 AND transaction_id=?6 AND token=?10)"
        ))
        .bind_refs(args[..10].iter())?;
    let results = db.batch(vec![state, insert, increment]).await?;
    let [state, insert, _] = results.as_slice() else {
        return Err(Error::RustError("invalid transaction staging result".into()));
    };
    let state = state.results::<TransactionStatus>()?.pop();
    if let Some(error) = state_error(state.as_ref(), stage.transaction)? {
        return Ok(Some(error));
    }
    if !insert.results::<Value>()?.is_empty() {
        return Ok(None);
    }
    let operations = state.map_or(0, |state| state.operations);
    if operations >= MAX_OPERATIONS {
        return http::error(
            400,
            "transaction_limit_exceeded",
            &format!(
                "Transaction already has {operations} operations, adding 1 would exceed the maximum of {MAX_OPERATIONS}"
            ),
        )
        .map(Some);
    }
    Denial::Unauthorized.response().map(Some)
}

#[derive(Deserialize)]
struct Finalized {
    response: String,
    failure: Option<String>,
}

pub(super) async fn commit(
    db: &D1Database,
    args: [&str; 3],
    selection: &str,
    actor: &str,
    roles: &[String],
) -> Result<Response> {
    let token = identifiers::mutation_token()?;
    let create_grants =
        serde_json::to_string(&roles.iter().map(|role| permissions::format("create", role)).collect::<Vec<_>>())?;
    let auth = privileged("?2");
    let uniqueness_existing = same_unique_values("operation.payload", "stored.response");
    let uniqueness_pending = same_unique_values("operation.payload", "past.payload");
    let bindings = [args[0], args[1], args[2], &token, &create_grants, actor].map(D1Type::Text);
    let transition = db.prepare(format!(r#"
        WITH ops AS MATERIALIZED (
            SELECT * FROM platform_transaction_operations WHERE project_id=?1 AND transaction_id=?3
        ), reason AS MATERIALIZED (
            SELECT CASE
              WHEN EXISTS(SELECT 1 FROM ops WHERE action<>'create') THEN 'unsupported'
              WHEN EXISTS(SELECT 1 FROM ops operation
                   LEFT JOIN platform_collection_catalog c ON (c.project_id,c.database_id,c.id)=(?1,operation.database_id,operation.collection_id)
                   LEFT JOIN platform_database_catalog d ON (d.project_id,d.id)=(?1,operation.database_id)
                   WHERE c.id IS NULL OR (coalesce(c.source_sequence,c.rowid) || ':' || c.schema_revision)<>operation.schema_revision
                      OR (CASE WHEN operation.database_type IN ('legacy','tablesdb') THEN d.type NOT IN ('legacy','tablesdb')
                            ELSE d.type<>operation.database_type END)) THEN 'conflict'
              WHEN NOT {auth} AND EXISTS(SELECT 1 FROM ops operation
                   JOIN platform_collection_catalog c ON (c.project_id,c.database_id,c.id)=(?1,operation.database_id,operation.collection_id)
                   JOIN platform_database_catalog d ON (d.project_id,d.id)=(?1,operation.database_id)
                   WHERE coalesce(json_extract(d.response,'$.enabled'),0)=0 OR coalesce(json_extract(c.response,'$.enabled'),0)=0
                     OR NOT EXISTS(SELECT 1 FROM json_each(c.response,'$."$permissions"') p JOIN json_each(?5) a ON a.value=p.value)) THEN 'unauthorized'
              WHEN EXISTS(SELECT 1 FROM ops WHERE validation_error IS NOT NULL) THEN
                (SELECT 'invalid:' || validation_error FROM ops WHERE validation_error IS NOT NULL ORDER BY position LIMIT 1)
              WHEN EXISTS(SELECT 1 FROM ops operation
                   WHERE EXISTS(SELECT 1 FROM platform_data_records stored
                           WHERE (stored.project_id,stored.database_id,stored.collection_id,stored.id)=(?1,operation.database_id,operation.collection_id,operation.record_id))
                      OR EXISTS(SELECT 1 FROM ops past WHERE past.position<operation.position
                           AND (past.database_id,past.collection_id,past.record_id)=(operation.database_id,operation.collection_id,operation.record_id))
                      OR EXISTS(SELECT 1 FROM platform_collection_schema idx
                           WHERE (idx.project_id,idx.database_id,idx.collection_id)=(?1,operation.database_id,operation.collection_id)
                             AND idx.kind='index' AND json_extract(idx.definition,'$.type')='unique'
                             AND coalesce(json_extract(idx.definition,'$.status'),'available')='available'
                             AND EXISTS(SELECT 1 FROM json_each(idx.definition,'$.attributes'))
                             AND (EXISTS(SELECT 1 FROM platform_data_records stored
                                   WHERE (stored.project_id,stored.database_id,stored.collection_id)=(?1,operation.database_id,operation.collection_id)
                                     AND {uniqueness_existing})
                               OR EXISTS(SELECT 1 FROM ops past WHERE past.position<operation.position
                                   AND (past.database_id,past.collection_id)=(operation.database_id,operation.collection_id)
                                   AND {uniqueness_pending})))) THEN 'conflict'
              END AS failure
        )
        UPDATE platform_transactions AS t SET finalization_token=?4,updated_at={TIMESTAMP},failure=(SELECT failure FROM reason),
            status=CASE WHEN (SELECT failure FROM reason) IS NULL THEN 'committed' ELSE 'failed' END
        WHERE {selection} AND t.id=?3 AND t.status='pending' AND t.expires_at_ms>={NOW}
        RETURNING {MODEL} AS response,failure
    "#)).bind_refs(bindings[..5].iter())?;
    let committed = "EXISTS(SELECT 1 FROM platform_transactions WHERE project_id=?1 AND id=?3 AND finalization_token=?4 AND status='committed')";
    let write = db.prepare(format!(r#"
        WITH records AS MATERIALIZED (
            SELECT o.*,coalesce(s.last_sequence,0)+row_number() OVER (PARTITION BY o.database_id,o.collection_id ORDER BY o.position) AS sequence
            FROM platform_transaction_operations o LEFT JOIN platform_record_sequences s
              ON (s.project_id,s.database_id,s.collection_id)=(o.project_id,o.database_id,o.collection_id)
            WHERE o.project_id=?1 AND o.transaction_id=?3 AND {committed}
        )
        INSERT INTO platform_data_records (project_id,database_id,collection_id,id,source_sequence,response,mutation_token)
        SELECT project_id,database_id,collection_id,record_id,sequence,
               json_set(payload,'$."$createdAt"',{TIMESTAMP},'$."$updatedAt"',{TIMESTAMP},'$."$sequence"',CAST(sequence AS TEXT)),?4
        FROM records ORDER BY position
    "#)).bind_refs(bindings[..4].iter())?;
    let events = db.prepare(format!(r#"
        INSERT INTO platform_outbox (project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
        SELECT ?1,?6,
            CASE WHEN o.database_type IN ('documentsdb','vectorsdb') THEN o.database_type ELSE 'databases' END || '.' || o.database_id ||
              CASE WHEN o.database_type='tablesdb' THEN '.tables.' || o.collection_id || '.rows.' ELSE '.collections.' || o.collection_id || '.documents.' END || o.record_id || '.create',
            CASE WHEN o.database_type='tablesdb' THEN 'row.create' ELSE 'document.create' END,
            'database/' || o.database_id || CASE WHEN o.database_type='tablesdb' THEN '/table/' ELSE '/collection/' END || o.collection_id,
            CASE WHEN o.database_type='tablesdb' THEN json_set(json_remove(r.response,'$."$collectionId"'),'$."$tableId"',o.collection_id)
                 ELSE r.response END,{TIMESTAMP}
        FROM platform_transaction_operations o JOIN platform_data_records r
          ON (r.project_id,r.database_id,r.collection_id,r.id)=(o.project_id,o.database_id,o.collection_id,o.record_id)
        WHERE o.project_id=?1 AND o.transaction_id=?3 AND r.mutation_token=?4 AND {committed}
        ORDER BY o.position
    "#)).bind_refs(bindings.iter())?;
    let cleanup = db
        .prepare(format!(
            "DELETE FROM platform_transaction_operations WHERE project_id=?1 AND transaction_id=?3 AND {committed}"
        ))
        .bind_refs(bindings[..4].iter())?;
    let result = db.batch(vec![status_query(db, args, selection)?, transition, write, events, cleanup]).await?;
    let [old, finalized, ..] = result.as_slice() else {
        return Err(Error::RustError("invalid transaction commit result".into()));
    };
    if let Some(error) = state_error(old.results::<TransactionStatus>()?.first(), args[2])? {
        return Ok(error);
    }
    let Some(finalized) = finalized.results::<Finalized>()?.pop() else { return missing(args[2]) };
    match finalized.failure.as_deref() {
        None => wire(Some(finalized.response), args[2]),
        Some("conflict") => http::error(
            409,
            "transaction_conflict",
            "The transaction has a conflict. Please resolve the conflict and try again.",
        ),
        Some("unauthorized") => Denial::Unauthorized.response(),
        Some(failure) if failure.starts_with("invalid:") => http::error(
            400,
            "document_invalid_structure",
            &format!("Invalid document structure: {}", &failure["invalid:".len()..]),
        ),
        _ => http::error(
            400,
            "transaction_failed",
            "The transaction has errored. Please check the transaction data and try again.",
        ),
    }
}
