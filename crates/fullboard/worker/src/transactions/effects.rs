use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use worker::{
    Env, Error, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{
    MAX_OPERATIONS, MODEL, NOW, TIMESTAMP, TransactionStatus, overlay, owned, privileged, state_error, status_query,
    wire,
};
use crate::records::{
    decrypt_value, numbers,
    writes::{cascade, deletes, relations},
};

mod bulk;
mod nested;
mod numeric;
mod operators;
mod query;
mod upsert;
use crate::{
    access::Denial,
    databases::Family,
    http, identifiers, permissions,
    records::{create_target, records, same_schema, same_unique_values},
};
pub(crate) use bulk::{BulkCreateRow, stage_bulk_create};
pub(crate) use query::stage_empty_operation;
pub(crate) use query::{QUERY_PARAMETERS, QueryMutation, stage_query};
pub(crate) use upsert::{BulkUpsert, BulkUpsertRow, UnitUpsertSpec, stage_bulk_upsert};

const JOURNAL_END: &str = "SELECT coalesce(max(position),0) FROM platform_transaction_operations
    WHERE (project_id,transaction_id)=(?1,?6)";

#[derive(Deserialize)]
pub(crate) struct Snapshot {
    pub response: String,
    pub wire: Option<String>,
    pub preview_patch: Option<String>,
    pub view_patch: Option<String>,
    pub merge_committed: u8,
    mutation_token: Option<String>,
    pub position: Option<u32>,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum SnapshotAccess {
    Read,
    ReadOrUpdate,
    // Used to plan the commit, with the public view separately filtered by read permissions.
    Upsert,
}

const LAST_OPERATION: &str =
    "SELECT position,action,payload,preview_patch,numeric_error FROM platform_transaction_operations
    WHERE (project_id,database_id,collection_id,transaction_id,record_id)=(?1,?2,?3,?6,?7)
      AND resolution<>2 AND preview_hidden=0
    ORDER BY position DESC LIMIT 1";

pub(crate) async fn snapshot(
    db: &D1Database,
    args: [&str; 5],
    family: Family,
    transaction: &str,
    id: &str,
    roles: &[String],
    access: SnapshotAccess,
) -> Result<Option<Snapshot>> {
    let actions = if access == SnapshotAccess::ReadOrUpdate { &["read", "update"][..] } else { &["read"][..] };
    let grants = serde_json::to_string(
        &actions
            .iter()
            .flat_map(|action| roles.iter().map(move |role| permissions::format(action, role)))
            .collect::<Vec<_>>(),
    )?;
    let source = records(family).replace("?4", "?8");
    let owner = owned("?5", "t");
    let families = family.allowed_types();
    let inspect = if access == SnapshotAccess::Upsert { 1 } else { 0 };
    let upsert_view = overlay("(SELECT response FROM visible)", "v.patch");
    let sql = format!(
        r#"
        WITH visible AS MATERIALIZED (SELECT response FROM ({source}) WHERE cursor_key=?7),
        previous AS MATERIALIZED (
            SELECT last.* FROM ({LAST_OPERATION}) last
            WHERE EXISTS(SELECT 1 FROM platform_transactions t WHERE t.project_id=?1 AND t.id=?6
              AND t.status='pending' AND coalesce(nullif(t.database_type,''),'legacy') IN {families} AND {owner})
        ), origin AS MATERIALIZED (
            SELECT 1 FROM platform_transaction_operations created
            WHERE (created.project_id,created.database_id,created.collection_id,created.transaction_id,created.record_id)=(?1,?2,?3,?6,?7)
              AND created.action='create' AND created.position<=(SELECT position FROM previous)
              AND NOT EXISTS(SELECT 1 FROM platform_transaction_operations deleted
                WHERE (deleted.project_id,deleted.database_id,deleted.collection_id,deleted.transaction_id,deleted.record_id)=(?1,?2,?3,?6,?7)
                AND deleted.action='delete' AND deleted.position>created.position AND deleted.position<=(SELECT position FROM previous))
        )
        SELECT p.payload AS response,p.preview_patch,p.position,NULL AS mutation_token,v.patch AS view_patch,
            coalesce(v.merge_committed,1) AS merge_committed,
            CASE WHEN v.patch IS NOT NULL THEN json_patch(
                CASE WHEN v.merge_committed=0 THEN v.patch ELSE {upsert_view} END,coalesce(p.preview_patch,'{{}}'))
                 WHEN EXISTS(SELECT 1 FROM visible) OR EXISTS(SELECT 1 FROM origin)
                 THEN json_patch(p.payload,coalesce(p.preview_patch,'{{}}')) END AS wire
        FROM previous p LEFT JOIN platform_transaction_views v
          ON (v.project_id,v.transaction_id,v.position)=(?1,?6,p.position)
        WHERE p.action IN ('create','update') AND json_type(p.numeric_error,'$.MissingRecord') IS NULL
          AND ({inspect}=1 OR v.patch IS NOT NULL OR EXISTS(SELECT 1 FROM visible) OR EXISTS(SELECT 1 FROM origin))
        UNION ALL
        SELECT response,NULL AS preview_patch,NULL AS position,mutation_token,NULL AS view_patch,1 AS merge_committed,
            (SELECT response FROM visible) AS wire FROM platform_data_records
        WHERE (project_id,database_id,collection_id,id)=(?1,?2,?3,?7) AND NOT EXISTS(SELECT 1 FROM previous)
          AND ({inspect}=1 OR EXISTS(SELECT 1 FROM visible))
    "#
    );
    db.prepare(sql)
        .bind_refs(args.into_iter().chain([transaction, id, &grants]).map(D1Type::Text).collect::<Vec<_>>().iter())?
        .first(None)
        .await
}

pub(crate) struct StagedWrite<'a> {
    pub args: [&'a str; 5],
    pub family: Family,
    pub transaction: &'a str,
    pub record: &'a str,
    pub revision: &'a str,
    pub data: &'a Map<String, Value>,
    pub validation_error: Option<&'a str>,
    pub action: &'a str,
    pub previous: Option<&'a Snapshot>,
    pub preview_patch: Option<&'a Map<String, Value>>,
    pub patch: Option<&'a Map<String, Value>>,
    pub view_patch: Option<StagedView<'a>>,
    pub relations: &'a [crate::records::writes::relations::Action],
    pub nested: &'a [crate::records::writes::NestedDocument],
    pub special: StagedAction<'a>,
}

pub(crate) struct StagedView<'a> {
    pub patch: &'a Map<String, Value>,
    pub merge_committed: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum StagedAction<'a> {
    Write,
    OperatorPatch,
    Numeric { error: Option<&'a numbers::Failure>, unchanged: bool, spec: &'a numbers::Replay<'a> },
    Upsert { unchanged: bool, operators: bool, spec: UnitUpsertSpec<'a> },
}

pub(crate) async fn stage_write(db: &D1Database, stage: StagedWrite<'_>) -> Result<Option<Response>> {
    let token = identifiers::mutation_token()?;
    let payload = serde_json::to_string(stage.data)?;
    let preview = stage.preview_patch.filter(|patch| !patch.is_empty()).map(serde_json::to_string).transpose()?;
    let upsert = matches!(stage.special, StagedAction::Upsert { .. });
    let numeric = matches!(stage.special, StagedAction::Numeric { .. });
    let (error, unchanged) = match stage.special {
        StagedAction::Write | StagedAction::OperatorPatch => (None, false),
        StagedAction::Numeric { error, unchanged, .. } => (error, unchanged),
        StagedAction::Upsert { unchanged, .. } => (None, unchanged),
    };
    let numeric_error = error.map(serde_json::to_string).transpose()?;
    let patch = stage.patch.map(serde_json::to_string).transpose()?;
    let view_patch = stage.view_patch.as_ref().map(|view| serde_json::to_string(view.patch)).transpose()?;
    let nested_specs = stage
        .nested
        .iter()
        .enumerate()
        .map(|(ordinal, document)| {
            serde_json::json!({
                "ordinal": ordinal,
                "collection": document.collection,
                "record": document.id,
                "revision": document.revision,
                "kind": document.kind,
                "definition": document.payload,
            })
        })
        .collect::<Vec<_>>();
    let nested_specs = serde_json::to_string(&nested_specs)?;
    let upsert_spec = if let StagedAction::Upsert { spec, .. } = stage.special {
        Some((serde_json::to_string(&spec)?, spec.validation_error))
    } else {
        None
    };
    if payload.len() + nested_specs.len() + preview.as_ref().map_or(0, String::len) + 512 > 2_000_000
        || patch.as_ref().is_some_and(|patch| patch.len() + 512 > 2_000_000)
        || view_patch.as_ref().is_some_and(|patch| patch.len() + 512 > 2_000_000)
        || upsert_spec.as_ref().is_some_and(|(definition, _)| definition.len() + 512 > 2_000_000)
    {
        return http::error(413, "general_payload_too_large", "Record exceeds D1's row size limit.").map(Some);
    }
    let types = stage.family.allowed_types();
    let permission = owned("?5", "t");
    let gate = format!(
        "t.project_id=?1 AND t.id=?6 AND coalesce(nullif(t.database_type,''),'legacy') IN {types} AND {permission}"
    );
    let eligible = create_target(stage.family);
    let credential = privileged("?5");
    let write_granted = format!(
        r#"EXISTS(SELECT 1 FROM platform_collection_catalog c JOIN platform_database_catalog d
        ON (d.project_id,d.id)=(c.project_id,c.database_id)
        WHERE (c.project_id,c.database_id,c.id)=(?1,?2,?3) AND d.type IN {types}
          AND ({credential} OR (json_extract(?5,'$.scopes') IS NULL
              AND json_extract(d.response,'$.enabled')=1 AND json_extract(c.response,'$.enabled')=1
              AND (EXISTS(SELECT 1 FROM json_each(c.response,'$."$permissions"') p JOIN json_each(?4) a ON p.value=a.value)
                  OR (json_extract(c.response,'$.documentSecurity')=1
                      AND EXISTS(SELECT 1 FROM json_each(?15,'$."$permissions"') p JOIN json_each(?4) a ON p.value=a.value))))))"#
    );
    let same_snapshot = r#"CASE WHEN json_type(?18,'$.MissingRecord') IS NOT NULL THEN
        NOT EXISTS(SELECT 1 FROM previous WHERE action <> 'delete' AND json_type(numeric_error,'$.MissingRecord') IS NULL)
        WHEN ?14 IS NOT NULL THEN (SELECT position FROM previous)=?14
        ELSE NOT EXISTS(SELECT 1 FROM previous) AND EXISTS(SELECT 1 FROM platform_data_records
            WHERE (project_id,database_id,collection_id,id)=(?1,?2,?3,?7) AND response=?15 AND mutation_token IS ?16) END"#;
    let still_absent = "coalesce((SELECT action='delete' FROM previous), NOT EXISTS(
        SELECT 1 FROM platform_data_records WHERE (project_id,database_id,collection_id,id)=(?1,?2,?3,?7)))";
    let schema = same_schema("?8");
    let args: Vec<_> = stage
        .args
        .into_iter()
        .chain([stage.transaction, stage.record, stage.revision, &payload, &token, stage.family.name()])
        .map(D1Type::Text)
        .chain([
            stage.validation_error.map_or(D1Type::Null, D1Type::Text),
            D1Type::Text(stage.action),
            stage
                .previous
                .and_then(|previous| previous.position)
                .map_or(D1Type::Null, |position| D1Type::Integer(position as i32)),
            stage.previous.map_or(D1Type::Null, |previous| D1Type::Text(&previous.response)),
            stage.previous.and_then(|previous| previous.mutation_token.as_deref()).map_or(D1Type::Null, D1Type::Text),
            preview.as_deref().map_or(D1Type::Null, D1Type::Text),
            numeric_error.as_deref().map_or(D1Type::Null, D1Type::Text),
            D1Type::Integer(i32::from(numeric)),
            D1Type::Integer(i32::from(unchanged)),
            D1Type::Integer(i32::from(upsert)),
            D1Type::Integer(i32::from(matches!(
                stage.special,
                StagedAction::OperatorPatch | StagedAction::Upsert { operators: true, .. }
            ))),
        ])
        .collect();
    let state = db
        .prepare(format!(
            "SELECT status,operations,expires_at_ms<{NOW} AS expired FROM platform_transactions t WHERE {gate}"
        ))
        .bind_refs(args[..6].iter())?;
    let insert = db.prepare(format!(
        "WITH previous AS MATERIALIZED ({LAST_OPERATION})
         INSERT INTO platform_transaction_operations (project_id,transaction_id,position,operation_index,token,database_id,collection_id,record_id,database_type,schema_revision,action,payload,validation_error,preview_patch,numeric_error,skip_write,upsert,operator_patch)
         SELECT ?1,?6,({JOURNAL_END})+1,t.operations+1,?10,?2,?3,?7,?11,?8,?13,?9,?12,?17,?18,?20,?21,?22 FROM platform_transactions t
         WHERE {gate} AND t.status='pending' AND t.expires_at_ms>={NOW} AND t.operations<{MAX_OPERATIONS}
           AND EXISTS({schema})
           AND CASE WHEN ?13='create' THEN CASE WHEN ?21=1 THEN ({still_absent}) ELSE EXISTS({eligible}) END
                ELSE (?19=1 OR ?21=1 OR {write_granted}) AND ({same_snapshot}) END
         RETURNING position"
    )).bind_refs(args.iter())?;
    let baseline = db
        .prepare(
            "INSERT INTO platform_transaction_baselines(project_id,transaction_id,position,response,mutation_token)
        SELECT project_id,transaction_id,position,?15,?16 FROM platform_transaction_operations
        WHERE project_id=?1 AND transaction_id=?6 AND token=?10 AND ?15 IS NOT NULL AND ?14 IS NULL",
        )
        .bind_refs(args[..16].iter())?;
    let increment = db
        .prepare(format!(
            "UPDATE platform_transactions SET operations=operations+1,updated_at={TIMESTAMP}
         WHERE project_id=?1 AND id=?6 AND EXISTS(SELECT 1 FROM platform_transaction_operations
           WHERE project_id=?1 AND transaction_id=?6 AND token=?10)"
        ))
        .bind_refs(args[..10].iter())?;
    let mut statements = vec![state, insert, baseline, increment];
    if let StagedAction::Numeric { spec, .. } = stage.special {
        let definition = serde_json::to_string(spec)?;
        statements.push(
            db.prepare(
                "INSERT INTO platform_transaction_numeric_specs(project_id,transaction_id,position,definition)
             SELECT project_id,transaction_id,position,?4 FROM platform_transaction_operations
             WHERE project_id=?1 AND transaction_id=?2 AND token=?3",
            )
            .bind_refs([stage.args[0], stage.transaction, &token, &definition].map(D1Type::Text).iter())?,
        );
    }
    if let Some((definition, error)) = &upsert_spec {
        statements.push(db.prepare(
            "INSERT INTO platform_transaction_upsert_specs(project_id,transaction_id,position,definition,validation_error)
             SELECT project_id,transaction_id,position,?4,?5 FROM platform_transaction_operations
             WHERE project_id=?1 AND transaction_id=?2 AND token=?3",
        ).bind_refs([stage.args[0],stage.transaction,&token,definition].map(D1Type::Text).iter()
            .chain([&error.map_or(D1Type::Null,D1Type::Text)]))?);
    }
    if !stage.relations.is_empty() {
        let actions = stage
            .relations
            .iter()
            .enumerate()
            .map(|(ordinal, action)| {
                Ok(serde_json::json!({
                    "ordinal": ordinal,
                    "definition": serde_json::to_string(action)?,
                }))
            })
            .collect::<Result<Vec<_>>>()?;
        let actions = serde_json::to_string(&actions)?;
        statements.push(
            db.prepare(
                "INSERT INTO platform_transaction_relations(project_id,transaction_id,position,ordinal,operation_index,definition)
                 SELECT o.project_id,o.transaction_id,o.position,
                        json_extract(item.value,'$.ordinal'),coalesce(o.operation_index,o.position),
                        json_extract(item.value,'$.definition')
                 FROM platform_transaction_operations o CROSS JOIN json_each(?4) item
                 WHERE o.project_id=?1 AND o.transaction_id=?2 AND o.token=?3",
            )
            .bind_refs([stage.args[0], stage.transaction, &token, &actions].map(D1Type::Text).iter())?,
        );
    }
    if !stage.nested.is_empty() {
        statements.push(
            db.prepare(
                "INSERT INTO platform_transaction_nested_specs(project_id,transaction_id,position,ordinal,operation_index,database_id,collection_id,record_id,schema_revision,kind,definition)
                 SELECT o.project_id,o.transaction_id,o.position,json_extract(item.value,'$.ordinal'),coalesce(o.operation_index,o.position),o.database_id,
                        json_extract(item.value,'$.collection'),json_extract(item.value,'$.record'),json_extract(item.value,'$.revision'),
                        json_extract(item.value,'$.kind'),json_extract(item.value,'$.definition')
                 FROM platform_transaction_operations o CROSS JOIN json_each(?4) item
                 WHERE o.project_id=?1 AND o.transaction_id=?2 AND o.token=?3",
            )
            .bind_refs([stage.args[0], stage.transaction, &token, &nested_specs].map(D1Type::Text).iter())?,
        );
    }
    if let Some(patch) = &patch {
        statements.push(
            db.prepare(
                "INSERT INTO platform_transaction_patches(project_id,transaction_id,position,patch)
             SELECT project_id,transaction_id,position,?4 FROM platform_transaction_operations
             WHERE project_id=?1 AND transaction_id=?2 AND token=?3",
            )
            .bind_refs([stage.args[0], stage.transaction, &token, patch].map(D1Type::Text).iter())?,
        );
    }
    if let Some((patch, view)) = view_patch.as_ref().zip(stage.view_patch.as_ref()) {
        statements.push(
            db.prepare(
                "INSERT INTO platform_transaction_views(project_id,transaction_id,position,patch,merge_committed)
             SELECT project_id,transaction_id,position,?4,?5 FROM platform_transaction_operations
             WHERE project_id=?1 AND transaction_id=?2 AND token=?3",
            )
            .bind_refs(
                [stage.args[0], stage.transaction, &token, patch]
                    .map(D1Type::Text)
                    .iter()
                    .chain([&D1Type::Integer(i32::from(view.merge_committed))]),
            )?,
        );
    }
    let results = db.batch(statements).await?;
    let [state, insert, ..] = results.as_slice() else {
        return Err(Error::RustError("invalid transaction staging result".into()));
    };
    let state = state.results::<TransactionStatus>()?.pop();
    if numeric && state.as_ref().is_none_or(|state| state.status != "pending") {
        let different_family = db
            .prepare(format!(
                "SELECT 1 AS found FROM platform_transactions t WHERE t.project_id=?1 AND t.id=?6
             AND coalesce(nullif(t.database_type,''),'legacy') NOT IN {types} AND {permission}"
            ))
            .bind_refs(args[..6].iter())?
            .first::<u8>(Some("found"))
            .await?;
        if different_family.is_none() {
            return http::error(400, "general_bad_request", "Invalid or non‑pending transaction").map(Some);
        }
    }
    if let Some(error) = state_error(state.as_ref(), stage.transaction)? {
        return Ok(Some(error));
    }
    if !insert.results::<Value>()?.is_empty() {
        return Ok(None);
    }
    if let Some(rejected) = stage_limit(state.as_ref())? {
        return Ok(Some(rejected));
    }
    if upsert { conflict().map(Some) } else { Denial::Unauthorized.response().map(Some) }
}

fn stage_limit(state: Option<&TransactionStatus>) -> Result<Option<Response>> {
    let operations = state.map_or(0, |state| state.operations);
    if operations < MAX_OPERATIONS {
        return Ok(None);
    }
    http::error(
        400,
        "transaction_limit_exceeded",
        &format!(
            "Transaction already has {operations} operations, adding 1 would exceed the maximum of {MAX_OPERATIONS}"
        ),
    )
    .map(Some)
}

#[derive(Deserialize)]
struct Finalized {
    response: String,
    failure: Option<String>,
}

pub(super) async fn commit(
    db: &D1Database,
    env: &Env,
    args: [&str; 3],
    selection: &str,
    actor: &str,
    roles: &[String],
    family: Family,
) -> Result<Response> {
    let grants = serde_json::to_string(
        &["create", "update", "delete", "read"]
            .into_iter()
            .flat_map(|action| roles.iter().map(move |role| permissions::format(action, role)))
            .collect::<Vec<_>>(),
    )?;
    for _ in 0..4 {
        let transaction = status_query(db, args, selection)?.first::<TransactionStatus>(None).await?;
        if let Some(error) = state_error(transaction.as_ref(), args[2])? {
            return Ok(error);
        }
        let Some(transaction) = transaction else { return conflict() };
        // The staging gate keeps a live transaction under MAX_OPERATIONS. A
        // journal seeded past that gate (or one whose cascade grew after
        // staging) is judged by the statement budget below, which is the limit
        // that actually decides whether one D1 batch can replay it.
        let token = identifiers::mutation_token()?;
        let expansion =
            query::Expansion { args, selection, token: &token, count: transaction.operations, grants: &grants };
        let draft = if transaction.has_operators != 0 {
            let Some(draft) = operators::prepare(db, &expansion).await? else { continue };
            Some(draft)
        } else {
            None
        };
        let result =
            commit_batch(db, env, expansion, actor, transaction.has_deferred != 0, draft.as_ref(), family).await;
        if let Some(draft) = &draft
            && result.is_err()
        {
            operators::forget(db, args[0], draft).await;
        }
        if let Some(response) = result? {
            return Ok(response);
        }
    }
    conflict()
}

fn conflict() -> Result<Response> {
    http::error(
        409,
        "transaction_conflict",
        "The transaction has a conflict. Please resolve the conflict and try again.",
    )
}

fn delete_restricted(family: Family) -> Result<Response> {
    let (item, entity) = if family == Family::Tables { ("row", "Row") } else { ("document", "Document") };
    http::error(
        403,
        &format!("{item}_delete_restricted"),
        &format!("{entity} cannot be deleted because it is referenced by another {}.", entity.to_lowercase()),
    )
}

const COMMITTED: &str = "EXISTS(SELECT 1 FROM platform_transactions
    WHERE project_id=?1 AND id=?3 AND finalization_token=?4 AND status='committed')";
const EFFECTIVE_ENTRY: &str = "o.resolution<>1 AND NOT EXISTS(SELECT 1 FROM platform_transaction_operations replacement
    WHERE (replacement.project_id,replacement.transaction_id,replacement.replaces_position)=(o.project_id,o.transaction_id,o.position))";

/// The commit replays the whole journal as one `db.batch`, so a transaction's operations, delete
/// cascades, relations and nested documents share a single statement list. D1 budgets 1,000
/// queries per Worker invocation and 30 s per query; a journal that would need more statements than
/// that budget can never be replayed as one batch, so it is refused before anything is applied
/// instead of failing the batch wholesale and leaving the transaction pending and uncommittable.
/// Per-statement payloads stay bounded by the 2 MB staging cap, so the statement count is the
/// dimension that grows with the journal. The estimate below counts five statements per replayed
/// logical operation (write, capture, delete, a deferred selection and a rebased patch), two per
/// delete (descendant and junction closure), three per relation definition and one per nested
/// document, plus the fixed header, transition, cleanup, event and audit statements.
pub(super) const MAX_COMMIT_STATEMENTS: i64 = 1000;

const COMMIT_VOLUME: &str = r#"
SELECT
  5 * coalesce((SELECT count(DISTINCT coalesce(o.operation_index,o.position))
                FROM platform_transaction_operations o
                WHERE o.project_id=?1 AND o.transaction_id=?2 AND o.resolution<>1
                  AND o.action IN ('create','update','delete')),0)
  + 2 * coalesce((SELECT count(*) FROM platform_transaction_operations o
                  WHERE o.project_id=?1 AND o.transaction_id=?2 AND o.resolution<>1
                    AND o.action='delete' AND o.skip_write=0),0)
  + 3 * coalesce((SELECT count(*) FROM platform_transaction_relations
                  WHERE project_id=?1 AND transaction_id=?2),0)
  + coalesce((SELECT count(*) FROM platform_transaction_nested_specs
              WHERE project_id=?1 AND transaction_id=?2),0)
  + 40 AS statements
"#;

#[derive(Deserialize)]
struct Volume {
    statements: i64,
}

/// The statements the commit of this transaction would need.
pub(super) async fn commit_statements(db: &D1Database, project: &str, transaction: &str) -> Result<i64> {
    Ok(db
        .prepare(COMMIT_VOLUME)
        .bind_refs([project, transaction].map(D1Type::Text).iter())?
        .first::<Volume>(None)
        .await?
        .map_or(0, |volume| volume.statements))
}

pub(super) fn oversize(statements: i64) -> Result<Response> {
    http::error(
        400,
        "transaction_limit_exceeded",
        &format!(
            "The transaction needs {statements} commit statements, over the maximum of {MAX_COMMIT_STATEMENTS} a single D1 batch can replay."
        ),
    )
}

/// Claim the transaction as `failed` and answer with the reference limit error, without replaying
/// any operation. The claim keeps a concurrent commit from claiming the same transaction, and the
/// staged journal is kept like the journal of any other failed commit.
async fn refuse_oversize(
    db: &D1Database,
    args: [&str; 3],
    selection: &str,
    count: u32,
    token: &str,
    statements: i64,
) -> Result<Option<Response>> {
    let failure = format!("limit:{statements}");
    let claimed = db
        .prepare(format!(
            "UPDATE platform_transactions AS t SET finalization_token=?4,updated_at={TIMESTAMP},failure=?6,status='failed'
             WHERE {selection} AND t.id=?3 AND t.status='pending' AND t.expires_at_ms>={NOW} AND t.operations=?5
             RETURNING finalization_token"
        ))
        .bind_refs(
            [args[0], args[1], args[2], token]
                .map(D1Type::Text)
                .iter()
                .chain([&D1Type::Integer(count as i32), &D1Type::Text(&failure)]),
        )?
        .first::<String>(Some("finalization_token"))
        .await?;
    if claimed.is_none() {
        return Ok(None);
    }
    oversize(statements).map(Some)
}

/// A relationship rejection raised by the edge table's foreign key or its `BEFORE INSERT`
/// existence trigger (0134). The message carries the rejected id when the trigger raised it.
fn relationship_detail(error: &worker::Error) -> Option<String> {
    let message = error.to_string();
    let marker = "relationship_value_invalid:";
    if let Some(start) = message.find(marker) {
        let id: String = message[start + marker.len()..]
            .chars()
            .take_while(|character| character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_'))
            .collect();
        if !id.is_empty() {
            return Some(format!("Relationship value '{id}' does not exist in the related collection."));
        }
    }
    message
        .contains("relationship_value_invalid")
        .then(|| "A related document does not exist in the related collection.".to_owned())
}

/// Mark a transaction whose commit batch was rolled back as `failed`, dropping the scratch rows
/// the attempt wrote so the retained journal holds only the caller's operations. The reference
/// marks a RelationshipException failed the same way; the transaction can still be deleted or
/// rolled back and never becomes committable again.
async fn fail_commit(
    db: &D1Database,
    args: [&str; 3],
    selection: &str,
    token: &str,
    draft: Option<&super::operations::Draft>,
    reason: &str,
) -> Result<()> {
    db.batch(vec![
        db.prepare(
            "DELETE FROM platform_transaction_operations WHERE project_id=?1 AND transaction_id=?2 AND token=?3 AND resolution=2",
        )
        .bind_refs([args[0], args[2], token].map(D1Type::Text).iter())?,
        db.prepare(format!(
            "UPDATE platform_transactions AS t SET status='failed',failure=?4,updated_at={TIMESTAMP}
             WHERE {selection} AND t.id=?3 AND t.status='pending' AND t.expires_at_ms>={NOW}"
        ))
        .bind_refs([args[0], args[1], args[2], reason].map(D1Type::Text).iter())?,
    ])
    .await?;
    if let Some(draft) = draft {
        operators::forget(db, args[0], draft).await;
    }
    Ok(())
}

async fn commit_batch(
    db: &D1Database,
    env: &Env,
    expansion: query::Expansion<'_>,
    actor: &str,
    has_deferred: bool,
    draft: Option<&super::operations::Draft>,
    family: Family,
) -> Result<Option<Response>> {
    let query::Expansion { args, selection, token, count, grants } = expansion;
    // A journal too large for one batch is refused before the delete closure is planned or any
    // operation is replayed, so the refusal leaves the records untouched.
    let statements = commit_statements(db, args[0], args[2]).await?;
    if statements > MAX_COMMIT_STATEMENTS {
        return refuse_oversize(db, args, selection, count, token, statements).await;
    }
    let draft_gate = if draft.is_some() {
        "EXISTS(SELECT 1 FROM platform_transactions d WHERE d.project_id=?1 AND d.id=?9 AND d.finalization_token=?4)"
    } else {
        "1"
    };
    let authorized = privileged("?2");
    // The granted predicate is a large expression. Referencing it through one
    // materialized CTE keeps every branch under SQLite's expression-depth limit.
    let authorized_ref = "(SELECT ok FROM auth)";
    let descendant_unauthorized = cascade::commit_descendant_unauthorized(authorized_ref);
    let descendant_restrict = cascade::descendant_restrict_exists(cascade::commit_scope());
    let descendant_restrict_id = cascade::descendant_restrict_reason(cascade::commit_scope());
    let unique_existing = same_unique_values("operation.payload", "stored.response");
    let unique_pending = same_unique_values("operation.payload", "past.payload");
    let bindings = [args[0], args[1], args[2], token, grants, actor].map(D1Type::Text);
    let delete_effects = deletes::publish(db, args, &token, actor, family).await?;
    let (nested_ctes, nested_reasons) = nested::reasons(family);
    let draft_binding = draft.map(|draft| D1Type::Text(&draft.id));
    // A restrict/cascade check must treat a peer deleted at an earlier logical index
    // as already gone: `deleted`/`del_guard`/`del_blocked` run before replay and
    // exclude those peers, matching the order the journal will apply.
    let transition_sql = format!(
        r#"
        WITH auth AS MATERIALIZED (SELECT ({authorized}) AS ok), journal AS MATERIALIZED (
            SELECT o.*,coalesce(o.operation_index,o.position) AS logical_index
            FROM platform_transaction_operations o WHERE o.project_id=?1 AND o.transaction_id=?3 AND {EFFECTIVE_ENTRY}
        ), ops AS MATERIALIZED (
            SELECT *,lag(action) OVER history AS previous_action,lag(payload) OVER history AS previous_payload,
                lag(resolution) OVER history AS previous_resolution,lag(skip_write) OVER history AS previous_skip
            FROM journal WHERE action IN ('create','update','delete')
            WINDOW history AS (PARTITION BY database_id,collection_id,record_id ORDER BY logical_index,position)
        ), deleted AS MATERIALIZED (
            SELECT logical_index,position,database_id,collection_id,record_id
            FROM ops WHERE action='delete' AND skip_write=0
        ), del_guard AS MATERIALIZED (
            SELECT d.logical_index,d.position,d.database_id,d.collection_id,d.record_id,
                json_extract(g.value,'$.kind') AS kind,json_extract(g.value,'$.block') AS block,
                json_extract(g.value,'$.related') AS related,json_extract(g.value,'$.path') AS path,
                json_extract(g.value,'$.parent_key') AS parent_key,json_extract(g.value,'$.child') AS child,
                json_extract(g.value,'$.child_key') AS child_key
            FROM deleted d JOIN json_each(?8) g
              ON json_extract(g.value,'$.database')=d.database_id
             AND json_extract(g.value,'$.collection')=d.collection_id
             AND json_extract(g.value,'$.operation_index')=d.logical_index
        ), del_blocked AS MATERIALIZED (
            SELECT g.* FROM del_guard g WHERE EXISTS(
                SELECT 1 FROM platform_data_records peer
                WHERE g.kind='scalar' AND peer.project_id=?1 AND peer.database_id=g.database_id
                  AND peer.collection_id=g.related AND peer.id<>g.record_id
                  AND json_extract(peer.response,g.path)=g.record_id
                  AND NOT EXISTS(SELECT 1 FROM deleted prior
                    WHERE prior.database_id=peer.database_id AND prior.collection_id=peer.collection_id
                      AND prior.record_id=peer.id
                      AND (prior.logical_index,prior.position)<(g.logical_index,g.position))
            ) OR EXISTS(
                SELECT 1 FROM platform_record_relations rel
                WHERE g.kind='junction' AND rel.project_id=?1 AND rel.database_id=g.database_id
                  AND rel.parent_collection_id=g.collection_id AND rel.parent_key=g.parent_key
                  AND rel.parent_id=g.record_id
                  AND rel.child_collection_id=g.child AND rel.child_key=g.child_key
                  AND NOT EXISTS(SELECT 1 FROM deleted prior
                    WHERE prior.database_id=rel.database_id AND prior.collection_id=rel.child_collection_id
                      AND prior.record_id=rel.child_id
                      AND (prior.logical_index,prior.position)<(g.logical_index,g.position))
            )
        ){nested_ctes}, reason AS MATERIALIZED (
            SELECT CASE
              WHEN (SELECT count(DISTINCT logical_index) FROM journal)<>?7
                OR EXISTS(SELECT 1 FROM journal WHERE logical_index>?7
                    OR action NOT IN ('create','update','delete','query_update','query_delete','bulk_upsert','noop'))
                OR EXISTS(SELECT 1 FROM journal GROUP BY logical_index HAVING count(*)>1
                     AND min(bulk_create)=0 AND sum(action IN ('query_update','query_delete','bulk_upsert'))=0)
                THEN 'unsupported'
              WHEN NOT {authorized_ref} AND EXISTS(SELECT 1 FROM journal job
                   JOIN platform_collection_catalog c ON (c.project_id,c.database_id,c.id)=(?1,job.database_id,job.collection_id)
                   JOIN platform_database_catalog d ON (d.project_id,d.id)=(?1,job.database_id)
                   WHERE job.action IN ('query_update','query_delete')
                     AND (coalesce(json_extract(d.response,'$.enabled'),0)=0 OR coalesce(json_extract(c.response,'$.enabled'),0)=0
                     OR (coalesce(json_extract(c.response,'$.documentSecurity'),0)=0 AND NOT EXISTS(
                         SELECT 1 FROM json_each(c.response,'$."$permissions"') p JOIN json_each(?5) a ON a.value=p.value
                         WHERE substr(p.value,1,instr(p.value,'(')-1)=substr(job.action,7)))))
                THEN 'unauthorized'
              WHEN EXISTS(SELECT 1 FROM journal operation
                   LEFT JOIN platform_collection_catalog c ON (c.project_id,c.database_id,c.id)=(?1,operation.database_id,operation.collection_id)
                   LEFT JOIN platform_database_catalog d ON (d.project_id,d.id)=(?1,operation.database_id)
                   WHERE c.id IS NULL OR d.id IS NULL OR (coalesce(c.source_sequence,c.rowid) || ':' || c.schema_revision)<>operation.schema_revision
                      OR (CASE WHEN operation.database_type IN ('legacy','tablesdb') THEN d.type NOT IN ('legacy','tablesdb')
                            ELSE d.type<>operation.database_type END)) THEN 'conflict'
              WHEN EXISTS(SELECT 1 FROM ops WHERE action IN ('update','delete') AND previous_action='delete' AND previous_resolution=2)
                THEN (SELECT 'missing:' || record_id FROM ops WHERE action IN ('update','delete') AND previous_action='delete'
                      AND previous_resolution=2 ORDER BY logical_index,position LIMIT 1)
              WHEN EXISTS(SELECT 1 FROM ops WHERE action='update' AND resolution=0 AND previous_resolution=2 AND previous_skip=0)
                THEN 'unsupported'
              WHEN EXISTS(SELECT 1 FROM ops operation
                   LEFT JOIN platform_data_records stored ON
                     (stored.project_id,stored.database_id,stored.collection_id,stored.id)=(?1,operation.database_id,operation.collection_id,operation.record_id)
                   WHERE operation.action='delete' AND operation.previous_action IS NULL AND stored.id IS NULL)
                THEN (SELECT 'missing:' || operation.record_id FROM ops operation
                      LEFT JOIN platform_data_records stored ON
                        (stored.project_id,stored.database_id,stored.collection_id,stored.id)=(?1,operation.database_id,operation.collection_id,operation.record_id)
                      WHERE operation.action='delete' AND operation.previous_action IS NULL AND stored.id IS NULL
                      ORDER BY operation.logical_index,operation.position LIMIT 1)
              WHEN EXISTS(SELECT 1 FROM ops WHERE bulk_upsert=1 AND skip_write=0
                   GROUP BY logical_index,database_id,collection_id,record_id HAVING count(*)>1)
                THEN 'conflict'
              WHEN EXISTS(SELECT 1 FROM ops operation
                   LEFT JOIN platform_transaction_baselines baseline
                     ON (baseline.project_id,baseline.transaction_id,baseline.position)=(
                            ?1,?3,coalesce(operation.replaces_position,operation.position))
                   LEFT JOIN platform_data_records stored ON
                     (stored.project_id,stored.database_id,stored.collection_id,stored.id)=(?1,operation.database_id,operation.collection_id,operation.record_id)
                   WHERE (operation.action='create' AND (coalesce(operation.previous_action,'delete')<>'delete'
                            OR (operation.previous_action IS NULL AND stored.id IS NOT NULL)))
                      OR (operation.action='create' AND operation.replaces_position IS NOT NULL
                            AND operation.previous_action IS NULL AND baseline.position IS NOT NULL)
                      OR (operation.action<>'create' AND json_type(operation.numeric_error,'$.MissingRecord') IS NULL
                            AND (operation.previous_action='delete'
                            OR (operation.previous_action IS NULL AND (stored.id IS NULL
                                OR (CASE WHEN operation.resolution=2 AND operation.replaces_position IS NULL THEN
                                    operation.skip_write=0 AND
                                      unixepoch(json_extract(stored.response,'$."$updatedAt"'),'subsec')*1000>operation.queued_at_ms
                                  ELSE baseline.position IS NULL OR stored.response<>baseline.response
                                    OR stored.mutation_token IS NOT baseline.mutation_token END)))))) THEN 'conflict'
              WHEN NOT {authorized_ref} AND EXISTS(SELECT 1 FROM ops operation
                   JOIN platform_collection_catalog c ON (c.project_id,c.database_id,c.id)=(?1,operation.database_id,operation.collection_id)
                   JOIN platform_database_catalog d ON (d.project_id,d.id)=(?1,operation.database_id)
                   LEFT JOIN platform_data_records stored ON
                     (stored.project_id,stored.database_id,stored.collection_id,stored.id)=(?1,operation.database_id,operation.collection_id,operation.record_id)
                   WHERE json_type(operation.numeric_error,'$.MissingRecord') IS NULL
                     AND (operation.skip_write=0 OR (operation.upsert=0 AND operation.bulk_upsert=0))
                     AND (coalesce(json_extract(d.response,'$.enabled'),0)=0 OR coalesce(json_extract(c.response,'$.enabled'),0)=0
                     OR NOT (
                       EXISTS(SELECT 1 FROM json_each(c.response,'$."$permissions"') p JOIN json_each(?5) a ON a.value=p.value
                            WHERE substr(p.value,1,length(operation.action)+1)=operation.action || '(')
                       OR (operation.action<>'create' AND json_extract(c.response,'$.documentSecurity')=1
                           AND EXISTS(SELECT 1 FROM json_each(coalesce(operation.previous_payload,stored.response),'$."$permissions"') p
                             JOIN json_each(?5) a ON a.value=p.value
                             WHERE substr(p.value,1,length(operation.action)+1)=operation.action || '('))
                     ))) THEN 'unauthorized'
              {nested_reasons}
              WHEN EXISTS(SELECT 1 FROM del_blocked WHERE block='restrict')
                THEN (SELECT 'restrict:' || record_id FROM del_blocked WHERE block='restrict'
                      ORDER BY logical_index,position LIMIT 1)
              WHEN {descendant_unauthorized} THEN 'unauthorized'
              WHEN {descendant_restrict} THEN {descendant_restrict_id}
              WHEN EXISTS(SELECT 1 FROM journal WHERE validation_error IS NOT NULL OR numeric_error IS NOT NULL) THEN
                (SELECT CASE WHEN validation_error='query_invalid' OR validation_error GLOB 'operator_*:*'
                          OR validation_error GLOB 'relationship:*' THEN validation_error
                        WHEN numeric_error IS NULL THEN 'invalid:' || validation_error
                        ELSE 'numeric:' || json_array(record_id,json(numeric_error)) END
                 FROM journal WHERE validation_error IS NOT NULL OR numeric_error IS NOT NULL ORDER BY logical_index,position LIMIT 1)
              WHEN EXISTS(SELECT 1 FROM ops operation
                    JOIN platform_collection_schema idx ON
                       (idx.project_id,idx.database_id,idx.collection_id)=(?1,operation.database_id,operation.collection_id)
                    WHERE operation.action<>'delete' AND operation.skip_write=0
                      AND idx.kind='index' AND json_extract(idx.definition,'$.type')='unique'
                      AND coalesce(json_extract(idx.definition,'$.status'),'available')='available'
                      AND EXISTS(SELECT 1 FROM json_each(idx.definition,'$.attributes'))
                      AND (EXISTS(SELECT 1 FROM platform_data_records stored
                             WHERE (stored.project_id,stored.database_id,stored.collection_id)=(?1,operation.database_id,operation.collection_id)
                               AND stored.id<>operation.record_id AND {unique_existing}
                               AND NOT EXISTS(SELECT 1 FROM ops prior WHERE (prior.logical_index,prior.position)<(operation.logical_index,operation.position)
                                   AND (prior.database_id,prior.collection_id,prior.record_id)=(operation.database_id,operation.collection_id,stored.id)))
                           OR EXISTS(SELECT 1 FROM ops past WHERE (past.logical_index,past.position)<(operation.logical_index,operation.position)
                               AND (past.database_id,past.collection_id)=(operation.database_id,operation.collection_id)
                               AND past.record_id<>operation.record_id AND past.action<>'delete' AND {unique_pending}
                               AND NOT EXISTS(SELECT 1 FROM ops later
                                   WHERE (later.logical_index,later.position)>(past.logical_index,past.position)
                                   AND (later.logical_index,later.position)<(operation.logical_index,operation.position)
                                   AND (later.database_id,later.collection_id,later.record_id)=(past.database_id,past.collection_id,past.record_id)))))
                THEN 'conflict'
              END AS failure
        )
        UPDATE platform_transactions AS t SET finalization_token=?4,updated_at={TIMESTAMP},failure=(SELECT failure FROM reason),
            status=CASE WHEN (SELECT failure FROM reason) IS NULL THEN 'committed' ELSE 'failed' END
        WHERE {selection} AND t.id=?3 AND t.status='pending' AND t.expires_at_ms>={NOW} AND t.operations=?7 AND {draft_gate}
        RETURNING {MODEL} AS response,failure
    "#
    );
    let transition = db.prepare(&transition_sql).bind_refs(
        bindings
            .iter()
            .chain([&D1Type::Integer(count as i32), &D1Type::Text(&delete_effects.guards)])
            .chain(draft_binding.iter()),
    )?;
    let mut batch = vec![status_query(db, args, selection)?];
    if let Some(draft) = draft {
        batch.extend(operators::publish(db, &query::Expansion { args, selection, token, count, grants }, draft)?);
    } else if has_deferred {
        query::prepare(db, query::Expansion { args, selection, token, count, grants }, &mut batch, false).await?;
    }
    batch.extend(delete_effects.plan);
    let transition_index = batch.len();
    batch.push(transition);
    let relation_statements = relations::publish(db, args, &token).await?;
    let nested_statements = nested::publish(db, args, &token, grants, family).await?;
    replay(db, &bindings[..4], count, &mut batch, relation_statements, delete_effects.statements, nested_statements)?;
    batch.push(delete_effects.cleanup);
    batch.push(
        db.prepare(format!(
            "DELETE FROM platform_transaction_relations WHERE project_id=?1 AND transaction_id=?3 AND {COMMITTED}"
        ))
        .bind_refs(bindings[..4].iter())?,
    );
    batch.push(
        db.prepare(format!(
            "DELETE FROM platform_transaction_nested_specs WHERE project_id=?1 AND transaction_id=?3 AND {COMMITTED}"
        ))
        .bind_refs(bindings[..4].iter())?,
    );
    batch.push(event_publication(db, &bindings, family)?);
    batch.push(historical_audiences(db, &bindings[..4])?);
    batch.push(
        db.prepare(format!(
            "DELETE FROM platform_transaction_operations WHERE project_id=?1 AND transaction_id=?3 AND {COMMITTED}"
        ))
        .bind_refs(bindings[..4].iter())?,
    );
    if has_deferred || draft.is_some() {
        batch.push(db.prepare(
            "DELETE FROM platform_transaction_operations WHERE project_id=?1 AND transaction_id=?3 AND token=?4 AND resolution=2",
        ).bind_refs(bindings[..4].iter())?);
    }
    if let Some(draft) = draft {
        batch.push(draft.remove_statement(db, args[0])?);
    }
    // The estimate above covers every path that adds statements; this is the belt-and-braces gate
    // on the exact list, so a future statement added to the assembly can never make the batch
    // exceed the budget silently. Nothing has run yet: discarding the batch applies no operation.
    if batch.len() > MAX_COMMIT_STATEMENTS as usize {
        db.prepare(
            "DELETE FROM platform_transaction_operations WHERE project_id=?1 AND transaction_id=?3 AND token=?4 AND resolution=2",
        )
        .bind_refs(bindings[..4].iter())?
        .run()
        .await?;
        if let Some(draft) = draft {
            operators::forget(db, args[0], draft).await;
        }
        return refuse_oversize(db, args, selection, count, token, statements).await;
    }
    let result = match db.batch(batch).await {
        Ok(result) => result,
        Err(error) => {
            worker::console_log!("commit batch failed: {error:?}");
            // The edge table rejects an unknown endpoint from its BEFORE INSERT trigger (0134) or
            // its foreign key (0131). The reference reports a RelationshipException as a failed
            // transaction and a 400; the batch is atomic, so nothing was applied.
            if let Some(detail) = relationship_detail(&error) {
                fail_commit(db, args, selection, token, draft, "relationship").await?;
                return http::error(400, "relationship_value_invalid", &detail).map(Some);
            }
            return Err(error);
        }
    };
    let Some((old, finalized)) = result.first().zip(result.get(transition_index)) else {
        return Err(Error::RustError("invalid transaction commit result".into()));
    };
    if let Some(error) = state_error(old.results::<TransactionStatus>()?.first(), args[2])? {
        return Ok(Some(error));
    }
    let Some(finalized) = finalized.results::<Finalized>()?.pop() else { return Ok(None) };
    if finalized.failure.is_none()
        && let Err(error) = reveal_events(db, env, args[0], &token).await
    {
        // The record rows already hold the envelope; leaving the event payload encrypted keeps
        // ciphertext away from callers and never leaks a partially revealed payload.
        worker::console_error!("failed to reveal encrypted event payloads: {error:?}");
    }
    match finalized.failure.as_deref() {
        None => wire(Some(finalized.response), args[2]).map(Some),
        Some("conflict") => conflict().map(Some),
        Some("unauthorized") => Denial::Unauthorized.response().map(Some),
        Some("query_invalid") => http::error(400, "general_query_invalid", "Invalid query").map(Some),
        Some("operator_size:") => {
            http::error(413, "general_payload_too_large", "Record exceeds D1's row size limit.").map(Some)
        }
        Some(failure) if failure.starts_with("operator_argument:") => {
            http::error(400, "general_bad_request", &failure["operator_argument:".len()..]).map(Some)
        }
        Some(failure) if failure.starts_with("relationship:") => {
            http::error(400, "relationship_value_invalid", &failure["relationship:".len()..]).map(Some)
        }
        Some(failure) if failure.starts_with("operator_unsupported:") => {
            http::error(501, "general_query_unsupported", &failure["operator_unsupported:".len()..]).map(Some)
        }
        Some(failure) if failure.starts_with("missing:") => {
            numbers::Failure::MissingRecord(failure["missing:".len()..].to_owned()).response(family, None).map(Some)
        }
        Some(failure) if failure.starts_with("restrict:") => delete_restricted(family).map(Some),
        Some(failure) if failure.starts_with("numeric:") => {
            let (record, error): (String, numbers::Failure) = serde_json::from_str(&failure["numeric:".len()..])?;
            error.response(family, Some(&record)).map(Some)
        }
        Some(failure) if failure.starts_with("invalid:") => http::error(
            400,
            "document_invalid_structure",
            &format!("Invalid document structure: {}", &failure["invalid:".len()..]),
        )
        .map(Some),
        _ => http::error(
            400,
            "transaction_failed",
            "The transaction has errored. Please check the transaction data and try again.",
        )
        .map(Some),
    }
}

// Each logical operation sees the earlier operations. Keep the row at the time of a bulk create or
// delete. Record writes, nested documents and cascade deletes replay first, relation edges second,
// so an edge can name a record that a later operation of the same transaction creates.
fn replay(
    db: &D1Database,
    scope: &[D1Type<'_>],
    count: u32,
    batch: &mut Vec<worker::d1::D1PreparedStatement>,
    relations: BTreeMap<u32, Vec<worker::d1::D1PreparedStatement>>,
    mut deletes: BTreeMap<u32, Vec<worker::d1::D1PreparedStatement>>,
    mut nested: BTreeMap<u32, Vec<worker::d1::D1PreparedStatement>>,
) -> Result<()> {
    // A DocumentsDB create is answered with a UUIDv7 `$sequence`, every other family with its integer.
    let sequence_text = crate::databases::sequence_text_for_type(
        "(SELECT d.type FROM platform_database_catalog d WHERE d.project_id=staged.project_id AND d.id=staged.database_id)",
        "sequence",
    );
    let write = db.prepare(format!(r#"
        WITH staged AS MATERIALIZED (
            SELECT o.*,CASE WHEN o.action='create' THEN coalesce(s.last_sequence,0)+
                    row_number() OVER (PARTITION BY o.database_id,o.collection_id ORDER BY o.position)
                    ELSE r.source_sequence END AS sequence,
                json_extract(r.response,'$."$createdAt"') AS original_creation,
                coalesce(json_extract(r.response,'$."$sequence"'),'') AS original_sequence,
                r.response AS previous_response
            FROM platform_transaction_operations o
            LEFT JOIN platform_record_sequences s ON (s.project_id,s.database_id,s.collection_id)=(o.project_id,o.database_id,o.collection_id)
            LEFT JOIN platform_data_records r ON (r.project_id,r.database_id,r.collection_id,r.id)=(o.project_id,o.database_id,o.collection_id,o.record_id)
            WHERE (o.project_id,o.transaction_id,coalesce(o.operation_index,o.position))=(?1,?3,?5)
              AND o.action IN ('create','update') AND o.skip_write=0 AND {COMMITTED} AND {EFFECTIVE_ENTRY}
        )
        INSERT INTO platform_data_records(project_id,database_id,collection_id,id,source_sequence,response,mutation_token)
        SELECT project_id,database_id,collection_id,record_id,sequence,
            CASE WHEN action='create' THEN json_set(payload,'$."$createdAt"',{TIMESTAMP},'$."$updatedAt"',{TIMESTAMP},
                '$."$sequence"',{sequence_text})
            WHEN previous_response IS NOT NULL
              AND (SELECT count(*) FROM json_each(payload))=(SELECT count(*) FROM json_each(previous_response))
              AND NOT EXISTS(SELECT 1 FROM json_each(payload) changed
                WHERE json_extract(previous_response,'$.' || json_quote(changed.key)) IS NOT changed.value)
            THEN previous_response
            ELSE json_set(payload,'$."$createdAt"',original_creation,'$."$updatedAt"',{TIMESTAMP},
                '$."$sequence"',original_sequence) END, ?4
        FROM staged WHERE 1 ORDER BY position
        ON CONFLICT(project_id,database_id,collection_id,id) DO UPDATE SET response=excluded.response,mutation_token=excluded.mutation_token
    "#));
    let capture = db.prepare(format!(r#"
        UPDATE platform_transaction_operations AS o SET (payload,deleted_sequence)=(
            SELECT r.response,CASE WHEN o.action='delete' THEN CAST(coalesce(r.source_sequence,r.rowid) AS TEXT) END
            FROM platform_data_records r
            WHERE (r.project_id,r.database_id,r.collection_id,r.id)=(o.project_id,o.database_id,o.collection_id,o.record_id))
        WHERE (o.project_id,o.transaction_id,coalesce(o.operation_index,o.position))=(?1,?3,?5)
          AND (o.action='delete' OR o.bulk_create=1 OR (o.resolution=2 AND o.replaces_position IS NULL))
          AND {COMMITTED} AND {EFFECTIVE_ENTRY}
    "#));
    let delete = db.prepare(format!(
        r#"
        DELETE FROM platform_data_records AS r WHERE r.project_id=?1 AND {COMMITTED} AND EXISTS(
            SELECT 1 FROM platform_transaction_operations o
            WHERE (o.project_id,o.transaction_id,coalesce(o.operation_index,o.position))=(?1,?3,?5)
              AND o.action='delete' AND {EFFECTIVE_ENTRY}
              AND (o.database_id,o.collection_id,o.record_id)=(r.database_id,r.collection_id,r.id))
    "#
    ));
    for operation in 1..=count {
        let index = D1Type::Integer(operation as i32);
        // Nested documents must exist before their parent and its relations reference them.
        if let Some(statements) = nested.remove(&operation) {
            batch.extend(statements);
        }
        for statement in [&write, &capture, &delete] {
            batch.push(statement.bind_refs(scope.iter().chain([&index]))?);
        }
        if let Some(statements) = deletes.remove(&operation) {
            batch.extend(statements);
        }
    }
    // Relation edges run in a second pass, after every record write, nested document and cascade
    // delete of the transaction. An edge may name a record a later operation creates, and the edge
    // table's foreign keys (0131) and existence triggers (0134) only accept rows that already
    // exist: creating the edge next to its own operation would reject a forward reference that the
    // reference accepts. The order inside each phase is unchanged, so the last write of a record
    // still wins, a delete still sees the row it removes, and the gates keep a retry idempotent.
    for statements in relations.into_values() {
        batch.extend(statements);
    }
    Ok(())
}

#[derive(Deserialize)]
struct EventPayload {
    id: i64,
    payload: String,
}

#[derive(Deserialize)]
struct EncryptedAttributeKey {
    database_id: String,
    collection_id: String,
    key: String,
}

/// Events publish the caller's plaintext while the record row keeps the envelope. A deferred write
/// staged the envelope only, so the committed outbox payload is revealed here, after the commit
/// batch made the rows durable. If a key or an envelope cannot be opened the update is skipped:
/// the event keeps its envelope and no caller ever receives ciphertext.
async fn reveal_events(db: &D1Database, env: &Env, project: &str, token: &str) -> Result<()> {
    let keys = db
        .prepare(
            "SELECT s.database_id,s.collection_id,json_extract(s.definition,'$.key') AS key
             FROM platform_collection_schema s
             WHERE s.project_id=?1 AND s.kind='attribute'
               AND (json_extract(s.definition,'$.encrypt')=1
                 OR EXISTS(SELECT 1 FROM json_each(s.definition,'$.filters') f WHERE f.value='encrypt'))",
        )
        .bind_refs([D1Type::Text(project)].iter())?
        .all()
        .await?
        .results::<EncryptedAttributeKey>()?;
    if keys.is_empty() {
        return Ok(());
    }
    let mut encrypted: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for key in keys {
        encrypted.entry((key.database_id, key.collection_id)).or_default().push(key.key);
    }
    let rows = db
        .prepare("SELECT id,payload FROM platform_outbox WHERE project_id=?1 AND transaction_token=?2 ORDER BY id")
        .bind_refs([D1Type::Text(project), D1Type::Text(token)].iter())?
        .all()
        .await?
        .results::<EventPayload>()?;
    let mut updates = Vec::new();
    for row in rows {
        let Ok(mut payload) = serde_json::from_str::<Map<String, Value>>(&row.payload) else { continue };
        let Some(database) = payload.get("$databaseId").and_then(Value::as_str).map(str::to_owned) else { continue };
        let Some(collection) =
            payload.get("$collectionId").or_else(|| payload.get("$tableId")).and_then(Value::as_str).map(str::to_owned)
        else {
            continue;
        };
        let Some(attributes) = encrypted.get(&(database, collection)) else { continue };
        let mut changed = false;
        for attribute in attributes {
            let Some(value) = payload.get(attribute) else { continue };
            if value.is_null() {
                continue;
            }
            let plaintext = decrypt_value(env, value)?;
            if plaintext.is_null() {
                continue;
            }
            payload.insert(attribute.clone(), plaintext);
            changed = true;
        }
        if changed {
            updates.push((row.id, serde_json::to_string(&payload)?));
        }
    }
    if updates.is_empty() {
        return Ok(());
    }
    let update = db.prepare("UPDATE platform_outbox SET payload=?2 WHERE id=?1");
    let mut statements = Vec::with_capacity(updates.len());
    for (id, payload) in updates {
        statements.push(update.bind_refs([D1Type::Real(id as f64), D1Type::Text(&payload)].iter())?);
    }
    db.batch(statements).await?;
    Ok(())
}

fn event_publication(
    db: &D1Database,
    bindings: &[D1Type<'_>],
    family: Family,
) -> Result<worker::d1::D1PreparedStatement> {
    let authorized = privileged("?2");
    let payload = r#"(CASE WHEN o.event_fields IS NULL THEN o.wire ELSE (
        SELECT json_group_object(field.key,json(o.wire -> field.fullkey)) FROM json_each(o.wire) field
        WHERE field.key IN (SELECT value FROM json_each(o.event_fields))
    ) END)"#;
    db.prepare(format!(r#"
        INSERT INTO platform_outbox (project_id,actor_id,event,audit_event,audit_resource,payload,created_at,transaction_token,transaction_position)
        SELECT ?1,?6,
            CASE WHEN ?7 IN ('documentsdb','vectorsdb') THEN ?7 ELSE 'databases' END || '.' || o.database_id ||
              CASE WHEN ?7='tablesdb' THEN '.tables.' || o.collection_id || '.rows.' ELSE '.collections.' || o.collection_id || '.documents.' END || o.record_id || '.' || o.event_action,
            CASE WHEN ?7='tablesdb' THEN 'row.' ELSE 'document.' END || o.event_action,
            'database/' || o.database_id || CASE WHEN ?7='tablesdb' THEN '/table/' ELSE '/collection/' END || o.collection_id ||
              CASE WHEN o.event_action='create' THEN '' WHEN ?7='tablesdb' THEN '/row/' || o.record_id ELSE '/document/' || o.record_id END,
            CASE WHEN ?7='tablesdb' THEN json_set(json_remove({payload},'$."$collectionId"'),'$."$tableId"',o.collection_id)
                 ELSE {payload} END,{TIMESTAMP},?4,o.position
        FROM (
            SELECT o.*,CASE WHEN o.bulk_upsert=1 THEN 'upsert' WHEN o.upsert=1 THEN 'update' ELSE o.action END AS event_action,
                CASE WHEN o.action='delete' OR o.bulk_create=1 OR (o.resolution=2 AND o.replaces_position IS NULL)
                    THEN o.payload ELSE r.response END AS wire
            FROM platform_transaction_operations o LEFT JOIN platform_data_records r
              ON (r.project_id,r.database_id,r.collection_id,r.id)=(o.project_id,o.database_id,o.collection_id,o.record_id)
            WHERE o.project_id=?1 AND o.transaction_id=?3 AND {COMMITTED} AND {EFFECTIVE_ENTRY}
              AND o.action IN ('create','update','delete')
              AND (o.bulk_upsert=0 OR o.skip_write=0)
              AND (o.action='delete' OR o.bulk_create=1 OR (o.resolution=2 AND o.replaces_position IS NULL)
                OR r.mutation_token=?4 OR (o.skip_write=1 AND r.id IS NOT NULL))
              AND (o.upsert=0 OR {authorized} OR EXISTS(
                SELECT 1 FROM platform_collection_catalog c
                WHERE (c.project_id,c.database_id,c.id)=(o.project_id,o.database_id,o.collection_id)
                AND (
                    EXISTS(SELECT 1 FROM json_each(c.response,'$."$permissions"') p JOIN json_each(?5) a ON a.value=p.value
                        WHERE substr(p.value,1,5)='read(')
                    OR (json_extract(c.response,'$.documentSecurity')=1 AND EXISTS(
                        SELECT 1 FROM json_each(r.response,'$."$permissions"') p JOIN json_each(?5) a ON a.value=p.value
                        WHERE substr(p.value,1,5)='read('))
                )))
        ) o ORDER BY coalesce(o.operation_index,o.position),o.position
    "#)).bind_refs(bindings.iter().chain([&D1Type::Text(family.name())]))
}

fn historical_audiences(db: &D1Database, bindings: &[D1Type<'_>]) -> Result<worker::d1::D1PreparedStatement> {
    db.prepare(format!(r#"
        INSERT INTO platform_realtime_acl(outbox_id,parent_acl,child_security,resource_version,hidden_fields)
        SELECT e.id,coalesce(json_extract(c.response,'$."$permissions"'),'[]'),
            coalesce(json_extract(c.response,'$.documentSecurity'),0),
            CASE WHEN o.action='delete' THEN o.deleted_sequence ELSE json_extract(o.payload,'$."$sequence"') END,
            (SELECT json_group_array(s.key) FROM platform_collection_schema s
              WHERE (s.project_id,s.database_id,s.collection_id)=(o.project_id,o.database_id,o.collection_id)
                AND s.kind='attribute' AND (coalesce(json_extract(s.definition,'$.status'),'available')<>'available'
                    OR json_extract(s.definition,'$.type')='relationship' OR json_extract(s.definition,'$.encrypt')=1
                    OR json_extract(s.definition,'$.encrypted')=1))
        FROM platform_transaction_operations o JOIN platform_outbox e
          ON e.project_id=o.project_id AND e.transaction_token=?4 AND e.transaction_position=o.position
        JOIN platform_collection_catalog c ON (c.project_id,c.database_id,c.id)=(o.project_id,o.database_id,o.collection_id)
        JOIN platform_database_catalog d ON (d.project_id,d.id)=(o.project_id,o.database_id)
        WHERE o.project_id=?1 AND o.transaction_id=?3 AND e.realtime_only=0
          AND (o.action='delete' OR o.bulk_create=1 OR (o.resolution=2 AND o.replaces_position IS NULL)) AND {COMMITTED}
          AND json_extract(c.response,'$.enabled')=1 AND json_extract(d.response,'$.enabled')=1
        ON CONFLICT(outbox_id) DO UPDATE SET parent_acl=excluded.parent_acl,child_security=excluded.child_security,
             resource_version=excluded.resource_version,hidden_fields=excluded.hidden_fields
    "#)).bind_refs(bindings.iter())
}
