use serde::Serialize;
use serde_json::{Map, Value};
use worker::{
    Date, Error, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{JOURNAL_END, MAX_OPERATIONS, TIMESTAMP, TransactionStatus, conflict, owned, stage_limit, state_error};
use crate::{
    databases::Family,
    http, identifiers,
    records::{create_target, same_schema},
};

pub(crate) struct BulkCreateRow {
    pub id: String,
    pub payload: Map<String, Value>,
    pub view: Option<Map<String, Value>>,
    pub validation_error: Option<String>,
    pub preview_hidden: bool,
}

#[derive(Serialize)]
struct CreateEntry<'a> {
    id: &'a str,
    payload: &'a Map<String, Value>,
    validation_error: Option<&'a str>,
    preview_hidden: bool,
}

#[derive(Serialize)]
struct ViewEntry<'a> {
    ordinal: usize,
    patch: &'a Map<String, Value>,
}

pub(crate) async fn stage_bulk_create(
    db: &D1Database,
    args: [&str; 5],
    family: Family,
    transaction: &str,
    revision: &str,
    records: &[BulkCreateRow],
) -> Result<Option<Response>> {
    let entries = records.iter().map(|entry| CreateEntry {
        id: &entry.id,
        payload: &entry.payload,
        validation_error: entry.validation_error.as_deref(),
        preview_hidden: entry.preview_hidden,
    });
    let views = records
        .iter()
        .enumerate()
        .filter_map(|(index, row)| row.view.as_ref().map(|patch| ViewEntry { ordinal: index + 1, patch }));
    let (Some(entries), Some(views)) = (chunks(entries)?, chunks(views)?) else {
        return http::error(413, "general_payload_too_large", "Record exceeds D1's row size limit.").map(Some);
    };

    let token = identifiers::mutation_token()?;
    let scope =
        args.into_iter().chain([transaction, revision, family.name(), &token]).map(D1Type::Text).collect::<Vec<_>>();
    let families = family.allowed_types();
    let owner = owned("?5", "t");
    let gate = format!(
        "t.project_id=?1 AND t.id=?6 AND coalesce(nullif(t.database_type,''),'legacy') IN {families} AND {owner}"
    );
    let eligible = create_target(family);
    let revision = same_schema("?7");
    let cutoff = D1Type::Real(Date::now().as_millis() as f64);
    let state = db
        .prepare(format!(
            "SELECT status,operations,expires_at_ms<?10 AS expired FROM platform_transactions t WHERE {gate}"
        ))
        .bind_refs(scope.iter().chain([&cutoff]))?;
    let insert = db.prepare(format!(
        r#"
        WITH tail AS MATERIALIZED (SELECT ({JOURNAL_END}) AS position)
        INSERT INTO platform_transaction_operations
          (project_id,transaction_id,position,operation_index,token,database_id,collection_id,record_id,
           database_type,schema_revision,action,payload,validation_error,bulk_create,preview_hidden)
        SELECT ?1,?6,tail.position+item.key+1,t.operations+1,?9,?2,?3,json_extract(item.value,'$.id'),
            ?8,?7,'create',item.value -> '$.payload',json_extract(item.value,'$.validation_error'),1,
            json_extract(item.value,'$.preview_hidden')
        FROM platform_transactions t CROSS JOIN tail CROSS JOIN json_each(?11) item
        WHERE {gate} AND t.status='pending' AND t.expires_at_ms>=?10 AND t.operations<{MAX_OPERATIONS}
          AND EXISTS({eligible}) AND EXISTS({revision})
        ORDER BY item.key
    "#
    ));
    let insert_views = db.prepare(
        r#"
        WITH head AS MATERIALIZED (
            SELECT min(position)-1 AS position FROM platform_transaction_operations
            WHERE project_id=?1 AND transaction_id=?2 AND token=?3
        )
        INSERT INTO platform_transaction_views(project_id,transaction_id,position,patch,merge_committed)
        SELECT ?1,?2,o.position,item.value -> '$.patch',0
        FROM head CROSS JOIN json_each(?4) item
        JOIN platform_transaction_operations o ON (o.project_id,o.transaction_id,o.position)=(
            ?1,?2,head.position+json_extract(item.value,'$.ordinal'))
        WHERE o.token=?3
    "#,
    );
    // Advancing the logical counter also checks that every row was inserted in this batch.
    // A partial insert violates the transaction counter constraint and D1 rolls back the batch.
    let advance = db.prepare(format!(
        "WITH inserted AS MATERIALIZED (
            SELECT count(*) AS total FROM platform_transaction_operations
            WHERE project_id=?1 AND transaction_id=?6 AND token=?9
        )
        UPDATE platform_transactions SET operations=CASE WHEN (SELECT total FROM inserted)=?10 THEN operations+1 ELSE -1 END,
            updated_at={TIMESTAMP}
        WHERE project_id=?1 AND id=?6 AND (SELECT total FROM inserted)>0 RETURNING operations"
    )).bind_refs(scope.iter().chain([&D1Type::Real(records.len() as f64)]))?;
    let mut statements = vec![state];
    for chunk in &entries {
        statements.push(insert.bind_refs(scope.iter().chain([&cutoff, &D1Type::Text(chunk)]))?);
    }
    for chunk in &views {
        statements.push(insert_views.bind_refs([args[0], transaction, &token, chunk].map(D1Type::Text).iter())?);
    }
    statements.push(advance);
    let results = db.batch(statements).await?;
    let [state, .., advance] = results.as_slice() else {
        return Err(Error::RustError("invalid transaction batch staging result".into()));
    };
    let status = state.results::<TransactionStatus>()?.pop();
    if let Some(rejected) = state_error(status.as_ref(), transaction)? {
        return Ok(Some(rejected));
    }
    if let Some(rejected) = stage_limit(status.as_ref())? {
        return Ok(Some(rejected));
    }
    if advance.results::<Value>()?.is_empty() { conflict().map(Some) } else { Ok(None) }
}

pub(super) fn chunks(entries: impl IntoIterator<Item = impl Serialize>) -> Result<Option<Vec<String>>> {
    const BUDGET: usize = 2_000_000;
    let mut chunks = Vec::new();
    let mut current = String::from("[");
    for entry in entries {
        let encoded = serde_json::to_string(&entry)?;
        if encoded.len() + 512 > BUDGET {
            return Ok(None);
        }
        if current.len() + encoded.len() + 2 > BUDGET {
            current.push(']');
            chunks.push(std::mem::replace(&mut current, String::from("[")));
        }
        if current.len() > 1 {
            current.push(',');
        }
        current.push_str(&encoded);
    }
    if current.len() > 1 {
        current.push(']');
        chunks.push(current);
    }
    Ok(Some(chunks))
}
