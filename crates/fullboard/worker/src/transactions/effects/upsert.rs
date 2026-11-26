use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use worker::{
    Response, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use super::{
    EFFECTIVE_ENTRY, NOW,
    bulk::chunks,
    overlay,
    query::{DeferredStage, Expansion, stage_deferred},
};
use crate::{databases::Family, http, records::OperatorUpsert};

pub(crate) struct BulkUpsert<'a> {
    pub args: [&'a str; 5],
    pub family: Family,
    pub transaction: &'a str,
    pub revision: &'a str,
    pub rows: &'a [BulkUpsertRow],
    pub required: &'a [String],
    pub defaults: &'a Map<String, Value>,
    pub hidden: &'a [String],
    pub operators: bool,
}

#[derive(Serialize)]
pub(crate) struct BulkUpsertRow {
    pub id: String,
    pub payload: Map<String, Value>,
    pub validation_error: Option<String>,
}

#[derive(Clone, Copy, Serialize)]
pub(crate) struct UnitUpsertSpec<'a> {
    pub required: &'a [String],
    pub defaults: &'a Map<String, Value>,
    pub hidden: &'a [String],
    pub relations: &'a [String],
    #[serde(skip)]
    pub validation_error: Option<&'a str>,
}

#[derive(Serialize)]
struct Input<'a> {
    ordinal: usize,
    #[serde(flatten)]
    row: &'a BulkUpsertRow,
}

const MARKER_FOR_STAGE: &str = "SELECT * FROM platform_transaction_operations
    WHERE project_id=?1 AND transaction_id=?2 AND token=?3 AND action='bulk_upsert'";

pub(crate) async fn stage_bulk_upsert(db: &D1Database, stage: BulkUpsert<'_>) -> Result<Option<Response>> {
    let rows = stage.rows.iter().enumerate().map(|(index, row)| Input { ordinal: index + 1, row });
    let Some(rows) = chunks(rows)? else {
        return http::error(413, "general_payload_too_large", "Record exceeds D1's row size limit.").map(Some);
    };
    let spec = serde_json::to_string(&serde_json::json!({
        "required":stage.required,"defaults":stage.defaults,"hidden":stage.hidden,
    }))?;
    stage_deferred(
        db,
        DeferredStage {
            args: stage.args,
            family: stage.family,
            transaction: stage.transaction,
            revision: stage.revision,
            action: "bulk_upsert",
            spec: &spec,
            validation_error: None,
            operators: stage.operators,
        },
        |token| {
            let scope = [stage.args[0], stage.transaction, token].map(D1Type::Text);
            let insert = db.prepare(format!(
                r#"
            WITH marker AS MATERIALIZED ({MARKER_FOR_STAGE})
            INSERT INTO platform_transaction_upsert_inputs
              (project_id,transaction_id,operation_position,ordinal,record_id,payload,validation_error)
            SELECT m.project_id,m.transaction_id,m.position,json_extract(item.value,'$.ordinal'),
                json_extract(item.value,'$.id'),item.value -> '$.payload',json_extract(item.value,'$.validation_error')
            FROM marker m CROSS JOIN json_each(?4) item
        "#
            ));
            let mut statements = Vec::new();
            for batch in &rows {
                statements.push(insert.bind_refs(scope.iter().chain([&D1Type::Text(batch)]))?);
            }
            if !rows.is_empty() {
                statements.push(preview_records(db, &scope)?);
                statements.push(preview_views(db, &scope)?);
            }
            Ok(statements)
        },
    )
    .await
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Source {
    Unit,
    Bulk,
}

// Gives each input row the state immediately before its logical operation.
fn state_source(preview: bool, source: Source, operators: bool) -> String {
    let unit = source == Source::Unit;
    let resolution = if preview { "o.resolution<>2 AND o.preview_hidden=0" } else { EFFECTIVE_ENTRY };
    let supplied = if unit {
        r#"SELECT m.*,spec.definition,1 AS ordinal,coalesce(raw.patch,v.patch) AS supplied,
                  spec.validation_error AS input_error,m.position AS replaces
            FROM marker m JOIN platform_transaction_upsert_specs spec USING(project_id,transaction_id,position)
            JOIN platform_transaction_views v USING(project_id,transaction_id,position)
            LEFT JOIN platform_transaction_patches raw USING(project_id,transaction_id,position)"#
    } else {
        r#"SELECT m.project_id,m.transaction_id,m.position,m.operation_index,m.database_id,m.collection_id,
                  m.database_type,m.schema_revision,m.queued_at_ms,m.payload AS definition,
                  i.ordinal,i.record_id,i.payload AS supplied,i.validation_error AS input_error,NULL AS replaces
            FROM marker m JOIN platform_transaction_upsert_inputs i
              ON (i.project_id,i.transaction_id,i.operation_position)=(m.project_id,m.transaction_id,m.position)"#
    };
    let affected = if unit && !operators { "WHERE p.resolution=2" } else { "" };
    format!(
        r#"
        earlier AS MATERIALIZED (
            SELECT o.*,row_number() OVER(PARTITION BY o.record_id ORDER BY
                coalesce(o.operation_index,o.position) DESC,o.position DESC) AS latest
            FROM platform_transaction_operations o JOIN marker m ON
              (m.project_id,m.transaction_id,m.database_id,m.collection_id)=(o.project_id,o.transaction_id,o.database_id,o.collection_id)
            WHERE coalesce(o.operation_index,o.position)<m.operation_index
              AND o.action IN ('create','update','delete') AND {resolution}
              AND json_type(o.numeric_error,'$.MissingRecord') IS NULL
        ), supplied AS MATERIALIZED ({supplied}), inputs AS MATERIALIZED (
            SELECT i.project_id,i.transaction_id,i.operation_index,i.database_id,i.collection_id,
                i.database_type,i.schema_revision,i.queued_at_ms,i.definition,i.ordinal,i.record_id,
                i.supplied,i.input_error,i.replaces,i.position AS input_position,
                CASE WHEN p.action='delete' THEN NULL WHEN p.position IS NULL THEN r.response ELSE p.payload END AS original,
                p.position AS predecessor,p.action AS predecessor_action,
                EXISTS(SELECT 1 FROM earlier born WHERE born.record_id=i.record_id AND born.action='create'
                  AND NOT EXISTS(SELECT 1 FROM earlier removed WHERE removed.record_id=born.record_id
                    AND removed.action='delete' AND removed.latest<born.latest)) AS created_here
            FROM supplied i
            LEFT JOIN earlier p ON p.latest=1 AND p.record_id=i.record_id
            LEFT JOIN platform_data_records r
              ON (r.project_id,r.database_id,r.collection_id,r.id)=(i.project_id,i.database_id,i.collection_id,i.record_id)
            {affected}
        )
    "#
    )
}

fn preview_records(db: &D1Database, scope: &[D1Type<'_>]) -> Result<D1PreparedStatement> {
    let state = state_source(true, Source::Bulk, false);
    let payload = overlay("i.original", "i.supplied");
    db.prepare(format!(
        r#"
        WITH marker AS MATERIALIZED ({MARKER_FOR_STAGE}),{state},
        tail AS MATERIALIZED (
            SELECT coalesce(max(position),0) AS position FROM platform_transaction_operations
            WHERE project_id=?1 AND transaction_id=?2
        )
        INSERT INTO platform_transaction_operations
          (project_id,transaction_id,position,operation_index,token,database_id,collection_id,record_id,
           database_type,schema_revision,action,payload,resolution,bulk_upsert)
        SELECT i.project_id,i.transaction_id,tail.position+i.ordinal,i.operation_index,?3,i.database_id,i.collection_id,
           i.record_id,i.database_type,i.schema_revision,CASE WHEN i.original IS NULL THEN 'create' ELSE 'update' END,
           {payload},1,1
        FROM inputs i CROSS JOIN tail ORDER BY i.ordinal
    "#
    ))
    .bind_refs(scope.iter())
}

fn preview_views(db: &D1Database, scope: &[D1Type<'_>]) -> Result<D1PreparedStatement> {
    let state = state_source(true, Source::Bulk, false);
    let base = r#"CASE WHEN i.created_here THEN coalesce(v.patch,p.payload)
        WHEN i.predecessor_action='update' THEN coalesce(v.patch,change.patch,'{}') ELSE '{}' END"#;
    let view = overlay(base, "i.supplied");
    db.prepare(format!(r#"
        WITH marker AS MATERIALIZED ({MARKER_FOR_STAGE}),{state},
        created AS MATERIALIZED (
            SELECT min(o.position)-1 AS base FROM platform_transaction_operations o
            WHERE project_id=?1 AND transaction_id=?2 AND token=?3 AND resolution=1
        )
        INSERT INTO platform_transaction_views(project_id,transaction_id,position,patch,merge_committed)
        SELECT i.project_id,i.transaction_id,created.base+i.ordinal,{view},
            CASE WHEN i.created_here OR i.predecessor_action='delete' OR v.merge_committed=0 THEN 0 ELSE 1 END
        FROM inputs i CROSS JOIN created
        LEFT JOIN platform_transaction_operations p ON (p.project_id,p.transaction_id,p.position)=(i.project_id,i.transaction_id,i.predecessor)
        LEFT JOIN platform_transaction_views v ON (v.project_id,v.transaction_id,v.position)=(i.project_id,i.transaction_id,i.predecessor)
        LEFT JOIN platform_transaction_patches change ON (change.project_id,change.transaction_id,change.position)=(i.project_id,i.transaction_id,i.predecessor)
    "#)).bind_refs(scope.iter())
}

fn commit_marker(request: &Expansion<'_>, source: Source, operators: bool) -> String {
    let gate = request.selection;
    let action = if source == Source::Unit { "o.upsert=1 AND o.resolution=0" } else { "o.action='bulk_upsert'" };
    let operators = u8::from(operators);
    format!(
        "SELECT o.* FROM platform_transaction_operations o JOIN platform_transactions t
           ON (t.project_id,t.id)=(o.project_id,o.transaction_id)
         JOIN platform_collection_catalog c ON (c.project_id,c.database_id,c.id)=(o.project_id,o.database_id,o.collection_id)
         WHERE {gate} AND t.id=?3 AND t.status='pending' AND t.operations=?6 AND t.expires_at_ms>={NOW}
           AND coalesce(o.operation_index,o.position)=?5 AND {action} AND o.operator_patch={operators}
           AND (coalesce(c.source_sequence,c.rowid) || ':' || c.schema_revision)=o.schema_revision",
    )
}

fn operator_inputs(db: &D1Database, request: &Expansion<'_>, source: Source) -> D1PreparedStatement {
    let marker = commit_marker(request, source, true);
    let state = state_source(false, source, true);
    db.prepare(format!(
        "WITH marker AS MATERIALIZED ({marker}),{state},
         page AS MATERIALIZED (
            SELECT input_position,ordinal,supplied,original FROM inputs
            WHERE ?4 IS NOT NULL AND ordinal>=?7 ORDER BY ordinal LIMIT 64
         ), sizes AS (
            SELECT *,sum(length(CAST(supplied AS BLOB))+coalesce(length(CAST(original AS BLOB)),0))
                         OVER(ORDER BY ordinal) AS bytes FROM page
         )
         SELECT input_position,ordinal,supplied,original FROM sizes WHERE bytes<=4000000 ORDER BY ordinal",
    ))
}

#[derive(Deserialize)]
struct OperatorInput {
    input_position: u64,
    ordinal: u64,
    supplied: String,
    original: Option<String>,
}

pub(super) async fn resolve_operators(
    db: &D1Database,
    request: &Expansion<'_>,
    index: u32,
    source: Source,
    family: Family,
    target: [&str; 3],
) -> Result<()> {
    let Some(operator) = OperatorUpsert::load(db, target, family).await? else { return Ok(()) };
    let page = operator_inputs(db, request, source);
    let stage = db.prepare(
        "INSERT INTO platform_transaction_upsert_resolved_inputs
           (project_id,transaction_id,operation_position,ordinal,payload,force_write,validation_error)
         SELECT ?1,?2,?3,?4,?5,?6,?7 FROM platform_transactions t
         WHERE t.project_id=?1 AND t.id=?2 AND t.operation_batch_token IS NOT NULL",
    );
    let scope = request.args.into_iter().chain([request.token]).map(D1Type::Text).collect::<Vec<_>>();
    let [project, _, transaction] = request.args;
    let target = [project, transaction].map(D1Type::Text);
    let now = super::operators::timestamp();
    let mut next = 1;
    loop {
        let rows = page
            .bind_refs(scope.iter().chain([
                &D1Type::Integer(index as i32),
                &D1Type::Integer(request.count as i32),
                &D1Type::Real(next as f64),
            ]))?
            .all()
            .await?
            .results::<OperatorInput>()?;
        if rows.is_empty() {
            break;
        }
        let mut statements = Vec::new();
        let mut bytes = 0;
        for row in rows {
            next = row.ordinal + 1;
            let Some(result) = operator.evaluate(&row.supplied, row.original.as_deref(), &now)? else { continue };
            if bytes + result.payload.len() > 4_000_000 && !statements.is_empty() {
                db.batch(std::mem::take(&mut statements)).await?;
                bytes = 0;
            }
            bytes += result.payload.len();
            statements.push(stage.bind_refs(target.iter().chain([
                &D1Type::Real(row.input_position as f64),
                &D1Type::Real(row.ordinal as f64),
                &D1Type::Text(&result.payload),
                &D1Type::Integer(i32::from(!result.unchanged)),
                &result.validation_error.as_deref().map_or(D1Type::Null, D1Type::Text),
            ]))?);
        }
        if !statements.is_empty() {
            db.batch(statements).await?;
        }
    }
    resolve(db, request, index, source, true)?.run().await?;
    Ok(())
}

pub(super) fn resolve(
    db: &D1Database,
    request: &Expansion<'_>,
    index: u32,
    source: Source,
    operators: bool,
) -> Result<D1PreparedStatement> {
    let is_unit = source == Source::Unit;
    let state = state_source(false, source, operators);
    let marker = commit_marker(request, source, operators);
    let drafts = if operators {
        r#"SELECT i.project_id,i.transaction_id,i.operation_index,i.database_id,i.collection_id,i.database_type,
                i.schema_revision,i.queued_at_ms,i.definition,i.ordinal,i.record_id,
                coalesce(draft.payload,i.supplied) AS supplied,
                CASE WHEN draft.ordinal IS NOT NULL THEN draft.validation_error ELSE i.input_error END AS input_error,
                i.replaces,i.original,i.predecessor,coalesce(draft.force_write,0) AS force_write
           FROM inputs i LEFT JOIN platform_transaction_upsert_resolved_inputs draft
             ON (draft.project_id,draft.transaction_id,draft.operation_position,draft.ordinal)=
                (i.project_id,i.transaction_id,i.input_position,i.ordinal)"#
    } else {
        "SELECT i.*,0 AS force_write FROM inputs i"
    };
    let bulk = u8::from(!is_unit);
    let unit = u8::from(is_unit);
    let dependent = overlay("i.original", "i.supplied");
    let filled = overlay("m.defaults", "m.requested");
    // Optional and hidden fields are retained from the current record if omitted.
    let defaults = r#"(SELECT json_group_object(optional.key,json(optional.encoded)) FROM (
        SELECT property.key,coalesce(r.original -> ('$.' || json_quote(property.key)),r.definition -> property.fullkey) AS encoded
        FROM json_each(r.definition,'$.defaults') property
        UNION ALL
        SELECT field.value,r.original -> ('$.' || json_quote(field.value))
        FROM json_each(r.definition,'$.hidden') field
        WHERE json_type(r.original,'$.' || json_quote(field.value)) IS NOT NULL
    ) optional)"#;
    let wire = r#"json_set(json_remove({payload},'$."$createdAt"','$."$updatedAt"','$."$sequence"'),
        '$."$permissions"',json(m.grants))"#
        .replace("{payload}", &filled);
    // `json_each(...).value` is the SQL value (a bare string for a text member), so each kept
    // member is re-read as JSON text through `->` before it is grouped back into the object.
    let wire = format!(
        "CASE WHEN json_type(m.definition,'$.relations') IS NULL THEN {wire} ELSE (
            SELECT json_group_object(f.key,json(w.document -> f.fullkey)) FROM (SELECT {wire} AS document) w
            JOIN json_each(w.document) f
            WHERE f.key NOT IN (SELECT value FROM json_each(m.definition,'$.relations'))) END"
    );
    let fields = "'$id','$databaseId','$collectionId','$tableId','$sequence','$createdAt','$updatedAt','$permissions','$tenant','$collection'";
    db.prepare(format!(r#"
        WITH marker AS MATERIALIZED ({marker}),{state}, evaluated AS MATERIALIZED ({drafts}), requested AS MATERIALIZED (
            SELECT i.*,CASE WHEN i.predecessor IS NOT NULL AND i.original IS NOT NULL THEN {dependent} ELSE i.supplied END AS requested
            FROM evaluated i
        ), prepared AS MATERIALIZED (
            SELECT r.*,{defaults} AS defaults,
                coalesce(json_extract(r.requested,'$."$permissions"'),json_extract(r.original,'$."$permissions"'),'[]') AS grants
            FROM requested r
        ), assessed AS MATERIALIZED (
            SELECT p.*,
                CASE WHEN p.force_write=1 THEN 1
                WHEN p.original IS NULL THEN json_array_length(p.grants)>0 OR EXISTS(
                     SELECT 1 FROM json_each(p.requested) f WHERE f.key NOT IN ({fields}) AND f.type<>'null')
                ELSE EXISTS(
                        SELECT 1 FROM json_each(p.requested) f WHERE f.key NOT IN ({fields})
                          AND coalesce(p.original -> f.fullkey,'null') IS NOT (p.requested -> f.fullkey))
                     OR EXISTS(
                        SELECT 1 FROM json_each(p.original) f WHERE f.key NOT IN ({fields})
                          AND json_type(p.requested,f.fullkey) IS NULL)
                     OR EXISTS(SELECT value FROM json_each(p.grants)
                               EXCEPT SELECT value FROM json_each(p.original,'$."$permissions"'))
                     OR EXISTS(SELECT value FROM json_each(p.original,'$."$permissions"')
                               EXCEPT SELECT value FROM json_each(p.grants))
                END AS changed
            FROM prepared p
        ), tail AS MATERIALIZED (
            SELECT coalesce(max(position),0) AS position FROM platform_transaction_operations
            WHERE project_id=?1 AND transaction_id=?3
        )
        INSERT INTO platform_transaction_operations
          (project_id,transaction_id,position,operation_index,token,database_id,collection_id,record_id,database_type,
           schema_revision,action,payload,resolution,queued_at_ms,skip_write,bulk_upsert,upsert,validation_error,replaces_position)
        SELECT m.project_id,m.transaction_id,tail.position+m.ordinal,m.operation_index,?4,m.database_id,m.collection_id,
            m.record_id,m.database_type,m.schema_revision,
            CASE WHEN m.original IS NOT NULL THEN 'update' WHEN m.changed THEN 'create' ELSE 'noop' END,
            CASE WHEN m.changed THEN {wire} ELSE coalesce(m.original,'{{}}') END,2,m.queued_at_ms,NOT m.changed,{bulk},{unit},
            CASE WHEN m.changed THEN coalesce(m.input_error,(
                SELECT 'Missing required attribute "' || f.value || '"' FROM json_each(m.definition,'$.required') f
                WHERE coalesce(json_type(m.requested,'$.' || json_quote(f.value)),'null')='null' ORDER BY f.key LIMIT 1
            )) END,m.replaces
        FROM assessed m CROSS JOIN tail WHERE m.changed OR m.original IS NOT NULL OR m.replaces IS NOT NULL ORDER BY m.ordinal
    "#)).bind_refs(request.args.into_iter().chain([request.token]).map(D1Type::Text).collect::<Vec<_>>().iter().chain([
        &D1Type::Integer(index as i32), &D1Type::Integer(request.count as i32),
    ]))
}
