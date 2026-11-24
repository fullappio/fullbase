use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use worker::{
    Error, Response, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use super::{
    EFFECTIVE_ENTRY, JOURNAL_END, MAX_OPERATIONS, NOW, TIMESTAMP, TransactionStatus, conflict, overlay, owned,
    privileged, stage_limit, state_error,
};
use crate::{
    database_queries::{Catalog, QueryPlan, STORED_FIELDS},
    databases::Family,
    http, identifiers,
    records::{OperatorQuery, columns, create_target, same_schema},
};

pub(crate) const QUERY_PARAMETERS: usize = 12;

pub(crate) struct QueryMutation<'a> {
    pub args: [&'a str; 5],
    pub family: Family,
    pub transaction: &'a str,
    pub revision: &'a str,
    pub updating: bool,
    pub filters: &'a [String],
    pub changes: &'a Map<String, Value>,
    pub validation_error: Option<&'a str>,
    pub operators: bool,
}

#[derive(Deserialize, Serialize)]
struct QuerySpec {
    filters: Vec<String>,
    changes: Map<String, Value>,
}

#[derive(Deserialize)]
struct QueryEntry {
    database_id: String,
    collection_id: String,
    database_type: String,
    logical_index: u32,
    action: String,
    payload: String,
}

pub(crate) async fn stage_query(
    db: &D1Database,
    request: QueryMutation<'_>,
    plan: &QueryPlan<'_>,
) -> Result<Option<Response>> {
    let action = if request.updating { "update" } else { "delete" };
    let spec =
        serde_json::to_string(&QuerySpec { filters: request.filters.to_vec(), changes: request.changes.clone() })?;
    let patch = serde_json::to_string(request.changes)?;
    stage_deferred(
        db,
        DeferredStage {
            args: request.args,
            family: request.family,
            transaction: request.transaction,
            revision: request.revision,
            action: if request.updating { "query_update" } else { "query_delete" },
            spec: &spec,
            validation_error: request.validation_error,
            operators: request.operators,
        },
        |token| {
            Ok(vec![bind_selection(
                db,
                Selection {
                    target: [request.args[0], request.args[1], request.args[2], request.transaction, token],
                    index: 0,
                    action,
                    patch: &patch,
                    count: 0,
                    proof: request.args[4],
                    grants: "[]",
                    event_fields: None,
                    resolve_in_rust: false,
                },
                plan,
            )?])
        },
    )
    .await
}

pub(super) struct DeferredStage<'a> {
    pub args: [&'a str; 5],
    pub family: Family,
    pub transaction: &'a str,
    pub revision: &'a str,
    pub action: &'a str,
    pub spec: &'a str,
    pub validation_error: Option<&'a str>,
    pub operators: bool,
}

pub(crate) async fn stage_empty_operation(
    db: &D1Database,
    args: [&str; 5],
    family: Family,
    transaction: &str,
    revision: &str,
) -> Result<Option<Response>> {
    stage_deferred(
        db,
        DeferredStage {
            args,
            family,
            transaction,
            revision,
            action: "noop",
            spec: "{}",
            validation_error: None,
            operators: false,
        },
        |_| Ok(Vec::new()),
    )
    .await
}

pub(super) async fn stage_deferred(
    db: &D1Database,
    request: DeferredStage<'_>,
    prepare: impl FnOnce(&str) -> Result<Vec<D1PreparedStatement>>,
) -> Result<Option<Response>> {
    let token = identifiers::mutation_token()?;
    if request.spec.len() + 512 > 2_000_000 {
        return http::error(413, "general_payload_too_large", "Record exceeds D1's row size limit.").map(Some);
    }
    let scope = request
        .args
        .into_iter()
        .chain([request.transaction, request.revision, request.family.name(), &token, request.action, request.spec])
        .map(D1Type::Text)
        .collect::<Vec<_>>();
    let families = request.family.allowed_types();
    let owner = owned("?5", "t");
    let gate = format!("t.project_id=?1 AND t.id=?6 AND {owner}");
    let matches_family = format!("coalesce(nullif(t.database_type,''),'legacy') IN {families}");
    let eligible = create_target(request.family);
    let schema = same_schema("?7");
    let state = db
        .prepare(format!(
            "SELECT status,operations,expires_at_ms<{NOW} AS expired,
            ({matches_family}) AS matches_family FROM platform_transactions t WHERE {gate}"
        ))
        .bind_refs(scope[..6].iter())?;
    let insert = db
        .prepare(format!(
            r#"
        INSERT INTO platform_transaction_operations
            (project_id,transaction_id,position,operation_index,token,database_id,collection_id,record_id,
            database_type,schema_revision,action,payload,validation_error,queued_at_ms,operator_patch)
        SELECT ?1,?6,({JOURNAL_END})+1,t.operations+1,?9,?2,?3,'',?8,?7,?10,?11,?12,{NOW},?13
        FROM platform_transactions t WHERE {gate} AND {matches_family} AND t.status='pending'
          AND t.operations<{MAX_OPERATIONS} AND t.expires_at_ms>={NOW} AND EXISTS({eligible}) AND EXISTS({schema})
    "#
        ))
        .bind_refs(scope.iter().chain([
            &request.validation_error.map_or(D1Type::Null, D1Type::Text),
            &D1Type::Integer(i32::from(request.operators)),
        ]))?;
    let advance = db
        .prepare(format!(
            "UPDATE platform_transactions SET operations=operations+1,updated_at={TIMESTAMP}
         WHERE project_id=?1 AND id=?6 AND EXISTS(SELECT 1 FROM platform_transaction_operations
           WHERE project_id=?1 AND transaction_id=?6 AND token=?9 AND action=?10)
         RETURNING operations"
        ))
        .bind_refs(scope[..10].iter())?;
    let mut statements = vec![state, insert];
    statements.extend(prepare(&token)?);
    statements.push(advance);
    let results = db.batch(statements).await?;
    let [state, _, .., advance] = results.as_slice() else {
        return Err(Error::RustError("invalid transaction query staging result".into()));
    };
    let row = state.results::<StagingStatus>()?.pop();
    if row.as_ref().is_none_or(|row| row.status.status != "pending" && row.matches_family != 0) {
        return http::error(400, "general_bad_request", "Invalid or non‑pending transaction").map(Some);
    }
    let matching = row.as_ref().filter(|row| row.matches_family != 0).map(|row| &row.status);
    if let Some(error) = state_error(matching, request.transaction)? {
        return Ok(Some(error));
    }
    if let Some(error) = stage_limit(matching)? {
        return Ok(Some(error));
    }
    if advance.results::<Value>()?.is_empty() { conflict().map(Some) } else { Ok(None) }
}

#[derive(Deserialize)]
struct StagingStatus {
    #[serde(flatten)]
    status: TransactionStatus,
    matches_family: u8,
}

pub(super) struct Expansion<'a> {
    pub args: [&'a str; 3],
    pub selection: &'a str,
    pub token: &'a str,
    pub count: u32,
    pub grants: &'a str,
}

pub(super) async fn prepare(
    db: &D1Database,
    request: Expansion<'_>,
    batch: &mut Vec<D1PreparedStatement>,
    operator_draft: bool,
) -> Result<()> {
    let [project, owner, transaction] = request.args;
    let gate = request.selection;
    let jobs = db
        .prepare(format!(
            "SELECT o.database_id,o.collection_id,o.database_type,coalesce(o.operation_index,o.position) AS logical_index,
                CASE WHEN o.operator_patch=1 AND o.action='query_update' THEN 'operator_query'
                     WHEN o.operator_patch=1 AND o.action='bulk_upsert' THEN 'operator_bulk_upsert'
                     WHEN o.operator_patch=1 AND o.upsert=1 THEN 'operator_unit_upsert'
                     WHEN o.operator_patch=1 THEN 'operator_patch'
                     WHEN o.upsert=1 THEN 'unit_upsert' WHEN n.position IS NOT NULL THEN 'numeric'
                     ELSE o.action END AS action,
                CASE WHEN o.action IN ('query_update','query_delete') THEN o.payload ELSE '{{}}' END AS payload
         FROM platform_transaction_operations o JOIN platform_transactions t
           ON (t.project_id,t.id)=(o.project_id,o.transaction_id)
         LEFT JOIN platform_transaction_numeric_specs n
           ON (n.project_id,n.transaction_id,n.position)=(o.project_id,o.transaction_id,o.position)
         WHERE {gate} AND t.id=?3 AND (o.action IN ('query_update','query_delete','bulk_upsert')
           OR (o.upsert=1 AND o.resolution=0 AND EXISTS(
             SELECT 1 FROM platform_transaction_upsert_specs s
             WHERE (s.project_id,s.transaction_id,s.position)=(o.project_id,o.transaction_id,o.position)))
           OR (n.position IS NOT NULL AND o.resolution=0)
           OR (o.operator_patch=1 AND o.resolution=0))
         ORDER BY logical_index"
        ))
        .bind_refs(request.args.map(D1Type::Text).iter())?
        .all()
        .await?
        .results::<QueryEntry>()?;
    if jobs.is_empty() {
        return Ok(());
    }
    let mut jobs = jobs.into_iter().peekable();
    let mut after_query = false;
    for index in 1..=request.count {
        if jobs.peek().is_some_and(|job| job.logical_index == index) {
            let job = jobs.next().ok_or_else(|| Error::RustError("missing deferred query".into()))?;
            if job.action == "operator_patch" {
                if !operator_draft {
                    return Err(Error::RustError("transaction operators require a private draft".into()));
                }
                if !batch.is_empty() {
                    db.batch(std::mem::take(batch)).await?;
                }
                super::operators::resolve(db, &request, index).await?;
                after_query = true;
                continue;
            }
            if matches!(job.action.as_str(), "numeric" | "unit_upsert") {
                if after_query {
                    let resolution = if job.action == "numeric" {
                        super::numeric::resolve(db, &request, index)?
                    } else {
                        super::upsert::resolve(db, &request, index, super::upsert::Source::Unit, false)?
                    };
                    batch.push(resolution);
                }
                continue;
            }
            after_query = true;
            if job.action == "bulk_upsert" {
                batch.push(super::upsert::resolve(db, &request, index, super::upsert::Source::Bulk, false)?);
                continue;
            }
            let family = if job.database_type == "legacy" {
                Some(Family::Legacy)
            } else {
                Family::from_namespace(&job.database_type)
            };
            let family = family.ok_or_else(|| Error::RustError("invalid deferred query database family".into()))?;
            let scope = [project, &job.database_id, &job.collection_id];
            if matches!(job.action.as_str(), "operator_bulk_upsert" | "operator_unit_upsert") {
                if !operator_draft {
                    return Err(Error::RustError("transaction operators require a private draft".into()));
                }
                if !batch.is_empty() {
                    db.batch(std::mem::take(batch)).await?;
                }
                let source = if job.action == "operator_bulk_upsert" {
                    super::upsert::Source::Bulk
                } else {
                    super::upsert::Source::Unit
                };
                super::upsert::resolve_operators(db, &request, index, source, family, scope).await?;
                continue;
            }
            let mut spec: QuerySpec = serde_json::from_str(&job.payload)?;
            let fields = columns(db, &[project, &job.database_id, &job.collection_id]).await?;
            let plan = match QueryPlan::mutation(&spec.filters, Catalog::Records(&fields, family), QUERY_PARAMETERS) {
                Ok(plan) if plan.cursor.is_none() => plan,
                // A new schema revision is checked before any writes. An invalid stored plan also fails closed.
                _ => {
                    batch.push(query_error(db, &request, index, "query_invalid")?);
                    continue;
                }
            };
            spec.changes.remove("$createdAt");
            spec.changes.remove("$updatedAt");
            let resolve_in_rust = job.action == "operator_query";
            let mut now = String::new();
            let operator_query = if resolve_in_rust {
                if !operator_draft {
                    return Err(Error::RustError("transaction operators require a private draft".into()));
                }
                now = super::operators::timestamp();
                let Some(query) =
                    OperatorQuery::prepare(db, scope, family, std::mem::take(&mut spec.changes), &now).await?
                else {
                    continue;
                };
                if let Some(error) = &query.validation_error {
                    batch.push(query_error(db, &request, index, error)?);
                    continue;
                }
                if query.patch.is_empty() {
                    continue;
                }
                Some(query)
            } else {
                None
            };
            let changes = operator_query.as_ref().map_or(&spec.changes, |query| &query.patch);
            let patch = serde_json::to_string(changes)?;
            let action = if job.action == "query_delete" { "delete" } else { "update" };
            let event_fields = if plan.selections.is_empty() || plan.selections.iter().any(|key| key == "*") {
                None
            } else {
                let keys = plan
                    .selections
                    .iter()
                    .chain(changes.keys())
                    .map(String::as_str)
                    .chain(STORED_FIELDS.iter().copied())
                    .collect::<Vec<_>>();
                Some(serde_json::to_string(&keys)?)
            };
            batch.push(bind_selection(
                db,
                Selection {
                    target: [project, &job.database_id, &job.collection_id, transaction, request.token],
                    index,
                    action,
                    patch: &patch,
                    count: request.count,
                    proof: owner,
                    grants: request.grants,
                    event_fields: event_fields.as_deref(),
                    resolve_in_rust,
                },
                &plan,
            )?);
            if let Some(query) = operator_query {
                db.batch(std::mem::take(batch)).await?;
                super::operators::resolve_query(db, &request, index, &query, &now).await?;
            }
        } else if after_query {
            batch.push(rebase_patch(db, &request, index)?);
        }
    }
    Ok(())
}

struct Selection<'a> {
    target: [&'a str; 5],
    index: u32,
    action: &'a str,
    patch: &'a str,
    count: u32,
    proof: &'a str,
    grants: &'a str,
    event_fields: Option<&'a str>,
    resolve_in_rust: bool,
}

fn bind_selection(db: &D1Database, selection: Selection<'_>, plan: &QueryPlan<'_>) -> Result<D1PreparedStatement> {
    let Selection { target, index, action, patch, count, proof, grants, event_fields, resolve_in_rust } = selection;
    let owner = owned("?10", "t");
    let privileged = privileged("?10");
    let preview = index == 0;
    let role = if preview { 1 } else { 2 };
    let predicate =
        std::iter::once("1").chain(plan.predicates.iter().map(String::as_str)).collect::<Vec<_>>().join(" AND ");
    let order = plan
        .order
        .iter()
        .map(|sort| {
            let direction = if sort.descending { "DESC" } else { "ASC" };
            format!("{} {direction}", sort.field.sql())
        })
        .collect::<Vec<_>>()
        .join(", ");
    let range = if preview { String::new() } else { format!("LIMIT {} OFFSET {}", plan.limit, plan.offset) };
    let committed = if preview {
        String::new()
    } else {
        r#"UNION ALL
        SELECT r.id,r.response,coalesce(r.source_sequence,r.rowid)
        FROM platform_data_records r
        WHERE (r.project_id,r.database_id,r.collection_id)=(?1,?2,?3)
          AND NOT EXISTS(SELECT 1 FROM previous p WHERE p.record_id=r.id AND p.latest=1)"#
            .to_owned()
    };
    let previous_resolution = if preview { "o.resolution<>2 AND o.preview_hidden=0" } else { EFFECTIVE_ENTRY };
    let wire = overlay("r.response", "v.patch");
    let response = if preview {
        format!(
            "json_patch(CASE WHEN v.patch IS NULL THEN p.payload WHEN v.merge_committed=0 THEN v.patch
            ELSE {wire} END,coalesce(p.preview_patch,'{{}}'))"
        )
    } else {
        "p.payload".to_owned()
    };
    let patched = if resolve_in_rust { "records.response".to_owned() } else { overlay("records.response", "?8") };
    let sql = format!(
        r#"
        WITH marker AS MATERIALIZED (
            SELECT o.* FROM platform_transaction_operations o JOIN platform_transactions t
              ON (t.project_id,t.id)=(o.project_id,o.transaction_id)
            JOIN platform_collection_catalog c ON (c.project_id,c.database_id,c.id)=(o.project_id,o.database_id,o.collection_id)
            WHERE (o.project_id,o.database_id,o.collection_id,o.transaction_id)=(?1,?2,?3,?4)
              AND o.action='query_' || ?7 AND {owner}
              AND (coalesce(c.source_sequence,c.rowid) || ':' || c.schema_revision)=o.schema_revision
              AND ((?6=0 AND o.token=?5) OR (?6>0 AND o.operation_index=?6 AND t.operations=?9
                AND t.status='pending' AND t.expires_at_ms>={NOW}))
        ), previous AS MATERIALIZED (
            SELECT o.*,row_number() OVER(PARTITION BY o.record_id ORDER BY
                coalesce(o.operation_index,o.position) DESC,o.position DESC) AS latest
            FROM platform_transaction_operations o CROSS JOIN marker
            WHERE (o.project_id,o.database_id,o.collection_id,o.transaction_id)=(?1,?2,?3,?4)
              AND coalesce(o.operation_index,o.position)<marker.operation_index
              AND o.action IN ('create','update','delete') AND {previous_resolution}
              AND json_type(o.numeric_error,'$.MissingRecord') IS NULL
        ), records(cursor_key,response,sequence) AS (
            SELECT p.record_id,{response},coalesce(r.source_sequence,r.rowid,coalesce(s.last_sequence,0)+p.position)
            FROM previous p LEFT JOIN platform_data_records r
              ON (r.project_id,r.database_id,r.collection_id,r.id)=(p.project_id,p.database_id,p.collection_id,p.record_id)
            LEFT JOIN platform_record_sequences s ON (s.project_id,s.database_id,s.collection_id)=(p.project_id,p.database_id,p.collection_id)
            LEFT JOIN platform_transaction_views v ON (v.project_id,v.transaction_id,v.position)=(p.project_id,p.transaction_id,p.position)
            WHERE p.latest=1 AND p.action<>'delete'
            {committed}
        ), collection_access AS MATERIALIZED (
            SELECT json_extract(c.response,'$.documentSecurity') AS secured,
                {privileged} AS privileged,
                coalesce(json_extract(c.response,'$.enabled') AND json_extract(d.response,'$.enabled'),0) AS enabled,
                EXISTS(SELECT 1 FROM json_each(c.response,'$."$permissions"') p JOIN json_each(?11) a ON a.value=p.value
                    WHERE substr(p.value,1,length(?7)+1)=?7 || '(') AS granted
            FROM platform_collection_catalog c JOIN platform_database_catalog d ON (d.project_id,d.id)=(c.project_id,c.database_id)
            WHERE (c.project_id,c.database_id,c.id)=(?1,?2,?3)
        ), chosen AS MATERIALIZED (
            SELECT cursor_key,response,row_number() OVER(ORDER BY {order}) AS ordinal
            FROM records WHERE {predicate} AND (?7='delete' OR ?8<>'{{}}')
              AND (?6=0 OR EXISTS(SELECT 1 FROM collection_access a WHERE a.privileged OR (a.enabled AND (a.granted
                OR (a.secured AND EXISTS(SELECT 1 FROM json_each(records.response,'$."$permissions"') p JOIN json_each(?11) g
                  ON g.value=p.value WHERE substr(p.value,1,length(?7)+1)=?7 || '('))))))
            ORDER BY {order} {range}
        ), tail AS MATERIALIZED (
            SELECT coalesce(max(position),0) AS position FROM platform_transaction_operations
            WHERE project_id=?1 AND transaction_id=?4
        )
        INSERT INTO platform_transaction_operations
          (project_id,transaction_id,position,operation_index,token,database_id,collection_id,record_id,database_type,
           schema_revision,action,payload,resolution,queued_at_ms,event_fields)
        SELECT ?1,?4,tail.position+records.ordinal,marker.operation_index,?5,?2,?3,records.cursor_key,marker.database_type,
            marker.schema_revision,?7,CASE WHEN ?7='update' THEN {patched} ELSE records.response END,{role},marker.queued_at_ms,?12
        FROM marker CROSS JOIN tail CROSS JOIN chosen records
    "#
    );
    let args = target.map(D1Type::Text);
    db.prepare(sql).bind_refs(
        args.iter()
            .chain([
                &D1Type::Integer(index as i32),
                &D1Type::Text(action),
                &D1Type::Text(patch),
                &D1Type::Integer(count as i32),
                &D1Type::Text(proof),
                &D1Type::Text(grants),
                &event_fields.map_or(D1Type::Null, D1Type::Text),
            ])
            .chain(plan.values.iter().map(|value| D1Type::Text(value)).collect::<Vec<_>>().iter()),
    )
}

fn query_error(db: &D1Database, request: &Expansion<'_>, index: u32, error: &str) -> Result<D1PreparedStatement> {
    let [project, owner, transaction] = request.args;
    let gate = request.selection;
    db.prepare(format!(
        "UPDATE platform_transaction_operations SET validation_error=?6
         WHERE project_id=?1 AND transaction_id=?3 AND operation_index=?4 AND action IN ('query_update','query_delete')
           AND EXISTS(SELECT 1 FROM platform_transactions t WHERE {gate} AND t.id=?3
               AND t.status='pending' AND t.operations=?5 AND t.expires_at_ms>={NOW})"
    ))
    .bind_refs([project, owner, transaction].map(D1Type::Text).iter().chain([
        &D1Type::Integer(index as i32),
        &D1Type::Integer(request.count as i32),
        &D1Type::Text(error),
    ]))
}

fn rebase_patch(db: &D1Database, request: &Expansion<'_>, index: u32) -> Result<D1PreparedStatement> {
    let patch = overlay("prior.payload", "change.patch");
    let gate = request.selection;
    db.prepare(format!(r#"
        WITH tail AS MATERIALIZED (
          SELECT coalesce(max(position),0) AS position FROM platform_transaction_operations WHERE project_id=?1 AND transaction_id=?3
        ), earlier AS MATERIALIZED (
          SELECT o.*,row_number() OVER (PARTITION BY o.database_id,o.collection_id,o.record_id
            ORDER BY coalesce(o.operation_index,o.position) DESC,o.position DESC) AS latest
          FROM platform_transaction_operations o
          WHERE o.project_id=?1 AND o.transaction_id=?3 AND {EFFECTIVE_ENTRY}
            AND coalesce(o.operation_index,o.position)<?5 AND o.action IN ('create','update','delete')
        )
        INSERT INTO platform_transaction_operations
          (project_id,transaction_id,position,operation_index,token,database_id,collection_id,record_id,database_type,
           schema_revision,action,payload,validation_error,resolution,replaces_position)
        SELECT ?1,?3,tail.position+1,?5,?4,o.database_id,o.collection_id,o.record_id,o.database_type,
           o.schema_revision,'update',{patch},o.validation_error,2,o.position
        FROM platform_transaction_operations o JOIN platform_transaction_patches change
          ON (change.project_id,change.transaction_id,change.position)=(o.project_id,o.transaction_id,o.position)
        JOIN earlier prior ON (prior.database_id,prior.collection_id,prior.record_id)=(o.database_id,o.collection_id,o.record_id)
        CROSS JOIN tail
        WHERE o.project_id=?1 AND o.transaction_id=?3 AND coalesce(o.operation_index,o.position)=?5
          AND o.action='update' AND o.resolution=0 AND o.upsert=0 AND o.operator_patch=0
          AND prior.latest=1 AND prior.resolution=2 AND prior.action<>'delete'
          AND EXISTS(SELECT 1 FROM platform_transactions t WHERE {gate} AND t.id=?3 AND t.status='pending'
            AND t.operations=?6 AND t.expires_at_ms>={NOW})
    "#)).bind_refs(request.args.into_iter().chain([request.token]).map(D1Type::Text).collect::<Vec<_>>().iter().chain([
        &D1Type::Integer(index as i32),&D1Type::Integer(request.count as i32),
    ]))
}
