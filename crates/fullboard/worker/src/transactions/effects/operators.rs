use serde::Deserialize;
use serde_json::{Map, Value};
use worker::{
    Date, Error, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
    js_sys::Date as JsDate,
};

use super::{
    EFFECTIVE_ENTRY, NOW,
    query::{self, Expansion},
};
use crate::{
    databases::Family,
    records::{OperatorQuery, resolve_operator_patch},
    transactions::operations::{Draft, copy_resolved},
};

pub(super) async fn prepare(db: &D1Database, request: &Expansion<'_>) -> Result<Option<Draft>> {
    let Some(draft) = Draft::begin(db, request.args, request.selection, request.count).await? else {
        return Ok(None);
    };
    let [project, owner, _] = request.args;
    let result = async {
        db.prepare(
            "INSERT INTO platform_transaction_operator_fences(project_id,transaction_id,database_id,collection_id)
             SELECT DISTINCT project_id,transaction_id,database_id,collection_id
             FROM platform_transaction_operations WHERE project_id=?1 AND transaction_id=?2",
        )
        .bind_refs([project, draft.id.as_str()].map(D1Type::Text).iter())?
        .run()
        .await?;
        let mut proof: Map<String, Value> = serde_json::from_str(owner)?;
        proof.insert("operationBatch".to_owned(), Value::from(draft.token.as_str()));
        let proof = serde_json::to_string(&proof)?;
        let mut batch = Vec::new();
        let expansion = Expansion {
            args: [project, &proof, &draft.id],
            selection: request.selection,
            token: request.token,
            count: request.count,
            grants: request.grants,
        };
        query::prepare(db, expansion, &mut batch, true).await?;
        if !batch.is_empty() {
            db.batch(batch).await?;
        }
        Result::Ok(())
    }
    .await;
    if let Err(error) = result {
        forget(db, project, &draft).await;
        return Err(error);
    }
    Ok(Some(draft))
}

pub(super) fn publish(db: &D1Database, request: &Expansion<'_>, draft: &Draft) -> Result<[D1PreparedStatement; 3]> {
    let [project, _, transaction] = request.args;
    let gate = request.selection;
    let claim = db
        .prepare(format!(
            "UPDATE platform_transactions SET finalization_token=?4
         WHERE project_id=?1 AND id=?5 AND operation_batch_token=?6 AND status='pending' AND expires_at_ms>={NOW}
           AND operations=?7 AND EXISTS(
               SELECT 1 FROM platform_transactions t WHERE {gate} AND t.id=?3 AND t.status='pending'
                 AND t.expires_at_ms>={NOW} AND t.operations=?7)
           AND NOT EXISTS(SELECT 1 FROM platform_transaction_operator_fences
               WHERE project_id=?1 AND transaction_id=?5 AND changed=1)",
        ))
        .bind_refs(
            request
                .args
                .into_iter()
                .chain([request.token, draft.id.as_str(), draft.token.as_str()])
                .map(D1Type::Text)
                .collect::<Vec<_>>()
                .iter()
                .chain([&D1Type::Integer(request.count as i32)]),
        )?;
    let copy = copy_resolved(db, [project, &draft.id, transaction, request.token])?;
    let errors = db
        .prepare(
            "UPDATE platform_transaction_operations AS original SET validation_error=(
                SELECT checked.validation_error FROM platform_transaction_operations checked
                WHERE checked.project_id=?1 AND checked.transaction_id=?3 AND checked.position=original.position)
         WHERE original.project_id=?1 AND original.transaction_id=?2 AND original.action IN ('query_update','query_delete')
           AND EXISTS(SELECT 1 FROM platform_transactions draft WHERE draft.project_id=?1
                AND draft.id=?3 AND draft.finalization_token=?4)
           AND EXISTS(SELECT 1 FROM platform_transaction_operations checked WHERE checked.project_id=?1
                AND checked.transaction_id=?3 AND checked.position=original.position
                AND checked.validation_error IS NOT original.validation_error)",
        )
        .bind_refs([project, transaction, &draft.id, request.token].map(D1Type::Text).iter())?;
    Ok([claim, copy, errors])
}

pub(super) async fn forget(db: &D1Database, project: &str, draft: &Draft) {
    if let Err(error) = draft.remove(db, project).await {
        worker::console_error!("Failed to remove a transaction operator draft: {error}");
    }
}

#[derive(Deserialize)]
struct Input {
    position: u32,
    database_id: String,
    collection_id: String,
    database_type: String,
    patch: String,
    original: Option<String>,
}

pub(super) async fn resolve(db: &D1Database, request: &Expansion<'_>, index: u32) -> Result<()> {
    let gate = request.selection;
    let mut scope: Vec<_> = request.args.into_iter().chain([request.token]).map(D1Type::Text).collect();
    scope.extend([D1Type::Integer(index as i32), D1Type::Integer(request.count as i32)]);
    let input = db.prepare(format!(
        "WITH target AS MATERIALIZED (
             SELECT o.*,p.patch FROM platform_transaction_operations o
             JOIN platform_transactions t ON (t.project_id,t.id)=(o.project_id,o.transaction_id)
             JOIN platform_transaction_patches p ON (p.project_id,p.transaction_id,p.position)=(o.project_id,o.transaction_id,o.position)
             WHERE {gate} AND t.id=?3 AND t.status='pending' AND t.expires_at_ms>={NOW} AND t.operations=?6
               AND coalesce(o.operation_index,o.position)=?5 AND o.operator_patch=1 AND o.resolution=0
         ), prior AS MATERIALIZED (
             SELECT o.action,o.payload,o.position FROM platform_transaction_operations o JOIN target m
               ON (o.project_id,o.transaction_id,o.database_id,o.collection_id,o.record_id)=
                  (m.project_id,m.transaction_id,m.database_id,m.collection_id,m.record_id)
             WHERE coalesce(o.operation_index,o.position)<?5 AND o.action IN ('create','update','delete')
               AND {EFFECTIVE_ENTRY} AND json_type(o.numeric_error,'$.MissingRecord') IS NULL
             ORDER BY coalesce(o.operation_index,o.position) DESC,o.position DESC LIMIT 1
         )
         SELECT m.position,m.database_id,m.collection_id,m.database_type,m.patch,
             CASE WHEN prior.action='delete' THEN NULL WHEN prior.position IS NOT NULL THEN prior.payload ELSE r.response END AS original
         FROM target m LEFT JOIN prior ON 1 LEFT JOIN platform_data_records r
           ON (r.project_id,r.database_id,r.collection_id,r.id)=(m.project_id,m.database_id,m.collection_id,m.record_id)
         WHERE ?4 IS NOT NULL",
    )).bind_refs(scope.iter())?.first::<Input>(None).await?;
    let Some(input) = input else { return Ok(()) };
    let Some(original) = input.original else { return Ok(()) };
    let family = if input.database_type == "legacy" {
        Some(Family::Legacy)
    } else {
        Family::from_namespace(&input.database_type)
    }
    .ok_or_else(|| Error::RustError("invalid operator patch database family".into()))?;
    let now = timestamp();
    let result = resolve_operator_patch(
        db,
        [request.args[0], &input.database_id, &input.collection_id],
        family,
        &original,
        &input.patch,
        &now,
    )
    .await?;
    scope.extend([
        D1Type::Real(f64::from(input.position)),
        D1Type::Text(&result.payload),
        result.validation_error.as_deref().map_or(D1Type::Null, D1Type::Text),
        D1Type::Integer(i32::from(result.unchanged)),
    ]);
    db.prepare(format!(
        "INSERT INTO platform_transaction_operations
           (project_id,transaction_id,position,operation_index,token,database_id,collection_id,record_id,database_type,
            schema_revision,action,payload,resolution,replaces_position,validation_error,skip_write)
         SELECT ?1,?3,tail.position+1,?5,?4,o.database_id,o.collection_id,o.record_id,o.database_type,
            o.schema_revision,'update',?8,2,o.position,?9,?10
         FROM platform_transaction_operations o JOIN platform_transactions t
           ON (t.project_id,t.id)=(o.project_id,o.transaction_id)
         CROSS JOIN (SELECT coalesce(max(position),0) AS position FROM platform_transaction_operations
             WHERE project_id=?1 AND transaction_id=?3) tail
         WHERE {gate} AND t.id=?3 AND t.status='pending' AND t.expires_at_ms>={NOW} AND t.operations=?6
           AND o.position=?7 AND o.operator_patch=1 AND o.resolution=0",
    ))
    .bind_refs(scope.iter())?
    .run()
    .await?;
    Ok(())
}

pub(super) fn timestamp() -> String {
    String::from(JsDate::from(Date::now()).to_iso_string())
}

#[derive(Deserialize)]
struct SelectedRow {
    position: u64,
    payload: String,
}

pub(super) async fn resolve_query(
    db: &D1Database,
    request: &Expansion<'_>,
    index: u32,
    query: &OperatorQuery,
    now: &str,
) -> Result<()> {
    let [project, _, transaction] = request.args;
    let scope = [project, transaction, request.token].map(D1Type::Text);
    let page = db.prepare(
        "WITH page AS MATERIALIZED (
            SELECT position,payload FROM platform_transaction_operations
            WHERE project_id=?1 AND transaction_id=?2 AND token=?3 AND resolution=2
              AND operation_index=?4 AND position>=?5
            ORDER BY position LIMIT 128
         ), sizes AS (
             SELECT *,sum(length(CAST(payload AS BLOB))) OVER(ORDER BY position) AS bytes FROM page
         )
         SELECT position,payload FROM sizes WHERE bytes<=4000000 ORDER BY position",
    );
    let update = db.prepare(
        "UPDATE platform_transaction_operations SET payload=?5,validation_error=?6,skip_write=?7
         WHERE (project_id,transaction_id,token,position)=(?1,?2,?3,?4) AND resolution=2",
    );
    let mut next = 0;
    loop {
        let rows = page
            .bind_refs(scope.iter().chain([&D1Type::Integer(index as i32), &D1Type::Real(next as f64)]))?
            .all()
            .await?
            .results::<SelectedRow>()?;
        if rows.is_empty() {
            return Ok(());
        }
        let mut statements = Vec::with_capacity(rows.len());
        let mut bytes = 0;
        for row in rows {
            next = row.position + 1;
            let result = query.evaluate(&row.payload, now)?;
            if bytes + result.payload.len() > 4_000_000 && !statements.is_empty() {
                db.batch(std::mem::take(&mut statements)).await?;
                bytes = 0;
            }
            bytes += result.payload.len();
            statements.push(update.bind_refs(scope.iter().chain([
                &D1Type::Real(row.position as f64),
                &D1Type::Text(&result.payload),
                &result.validation_error.as_deref().map_or(D1Type::Null, D1Type::Text),
                &D1Type::Integer(i32::from(result.unchanged)),
            ]))?);
        }
        db.batch(statements).await?;
    }
}
