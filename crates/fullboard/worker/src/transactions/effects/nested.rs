use std::collections::BTreeMap;

use serde::Deserialize;
use worker::{
    Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use super::super::{TIMESTAMP, overlay};
use crate::{
    databases::Family,
    records::same_unique_values,
    records::writes::{
        create_target_using,
        relations::{committed_at, effective_at},
        same_schema_using, update_target_using,
    },
};

#[derive(Deserialize)]
struct Spec {
    operation_index: i64,
    position: i64,
    ordinal: i64,
    record_id: String,
    kind: String,
}

/// Turn the nested documents staged with each write into one statement per record, grouped by the
/// operation they belong to. The children are written before their parent, so the sequence trigger
/// hands creates consecutive numbers and a failing child aborts the whole batch. An update spec
/// patches the child that already existed when the operation was staged; it never changes
/// `$createdAt` or `$sequence`. When that child is gone by the commit, the reference replays the
/// write through `Hook/Relationships.php`, which creates the missing related document with the
/// parent's permissions unless the nested document gave its own; the second statement of an
/// update spec does that.
pub(super) async fn publish(
    db: &D1Database,
    args: [&str; 3],
    token: &str,
    grants: &str,
    family: Family,
) -> Result<BTreeMap<u32, Vec<D1PreparedStatement>>> {
    let [project, proof, transaction] = args;
    let rows = db
        .prepare(
            "SELECT operation_index,position,ordinal,record_id,kind
             FROM platform_transaction_nested_specs
             WHERE project_id=?1 AND transaction_id=?2 ORDER BY operation_index,position,ordinal",
        )
        .bind_refs([project, transaction].map(D1Type::Text).iter())?
        .all()
        .await?
        .results::<Spec>()?;
    let mut statements: BTreeMap<u32, Vec<D1PreparedStatement>> = BTreeMap::new();
    for row in rows {
        let index = row.operation_index as u32;
        let schema = same_schema_using("s.database_id", "s.collection_id", "s.schema_revision");
        let committed = committed_at("?2", "?3");
        let effective = effective_at(6, "?2");
        let sql = if row.kind == "update" {
            let authorized = update_target_using(family, "s.database_id", "s.collection_id", "?5", "?4", "s.record_id");
            format!(
                r#"
                UPDATE platform_data_records AS r
                SET response=json_set({overlay},'$."$updatedAt"',{TIMESTAMP}),mutation_token=?3
                FROM platform_transaction_nested_specs AS s
                WHERE s.project_id=?1 AND s.transaction_id=?2 AND s.operation_index=?6
                  AND s.position=?8 AND s.ordinal=?9 AND s.record_id=?7 AND s.kind='update'
                  AND r.project_id=?1 AND r.database_id=s.database_id
                  AND r.collection_id=s.collection_id AND r.id=s.record_id
                  AND {committed} AND {effective}
                  AND EXISTS({schema}) AND EXISTS({authorized})
                  AND EXISTS(SELECT 1 FROM json_each(s.definition) d
                    WHERE json_extract(r.response,'$.' || json_quote(d.key)) IS NOT d.value)
                "#,
                overlay = overlay("r.response", "s.definition")
            )
        } else {
            let eligible = create_target_using(family, "s.database_id", "s.collection_id", "?5", "?4");
            format!(
                r#"
                INSERT INTO platform_data_records(project_id,database_id,collection_id,id,source_sequence,response,mutation_token)
                SELECT ?1,s.database_id,s.collection_id,s.record_id,coalesce(q.last_sequence,0)+1,
                       json_set(s.definition,'$."$createdAt"',{TIMESTAMP},'$."$updatedAt"',{TIMESTAMP},
                         '$."$sequence"',CAST(coalesce(q.last_sequence,0)+1 AS TEXT)),?3
                FROM platform_transaction_nested_specs s
                LEFT JOIN platform_record_sequences q
                  ON (q.project_id,q.database_id,q.collection_id)=(?1,s.database_id,s.collection_id)
                WHERE s.project_id=?1 AND s.transaction_id=?2 AND s.operation_index=?6
                  AND s.position=?8 AND s.ordinal=?9 AND s.record_id=?7 AND s.kind='create'
                  AND {committed} AND {effective}
                  AND EXISTS({eligible})
                  AND EXISTS({schema})
                "#
            )
        };
        let fallback = (row.kind == "update").then(|| {
            let eligible = create_target_using(family, "s.database_id", "s.collection_id", "?5", "?4");
            format!(
                r#"
                INSERT INTO platform_data_records(project_id,database_id,collection_id,id,source_sequence,response,mutation_token)
                SELECT ?1,s.database_id,s.collection_id,s.record_id,coalesce(q.last_sequence,0)+1,
                       json_set(s.definition,'$."$id"',s.record_id,'$."$databaseId"',s.database_id,
                         '$."$collectionId"',s.collection_id,
                         '$."$permissions"',json(coalesce(json_extract(s.definition,'$."$permissions"'),
                           (SELECT json_extract(o.payload,'$."$permissions"') FROM platform_transaction_operations o
                            WHERE (o.project_id,o.transaction_id,coalesce(o.operation_index,o.position))=(?1,?2,?6)
                            ORDER BY o.position LIMIT 1),'[]')),
                         '$."$createdAt"',{TIMESTAMP},'$."$updatedAt"',{TIMESTAMP},
                         '$."$sequence"',CAST(coalesce(q.last_sequence,0)+1 AS TEXT)),?3
                FROM platform_transaction_nested_specs s
                LEFT JOIN platform_record_sequences q
                  ON (q.project_id,q.database_id,q.collection_id)=(?1,s.database_id,s.collection_id)
                WHERE s.project_id=?1 AND s.transaction_id=?2 AND s.operation_index=?6
                  AND s.position=?8 AND s.ordinal=?9 AND s.record_id=?7 AND s.kind='update'
                  AND NOT EXISTS(SELECT 1 FROM platform_data_records r
                    WHERE (r.project_id,r.database_id,r.collection_id,r.id)=(?1,s.database_id,s.collection_id,s.record_id))
                  AND {committed} AND {effective}
                  AND EXISTS({eligible})
                  AND EXISTS({schema})
                "#
            )
        });
        let bindings = [
            D1Type::Text(project),
            D1Type::Text(transaction),
            D1Type::Text(token),
            D1Type::Text(grants),
            D1Type::Text(proof),
            D1Type::Integer(index as i32),
            D1Type::Text(&row.record_id),
            D1Type::Integer(row.position as i32),
            D1Type::Integer(row.ordinal as i32),
        ];
        let entry = statements.entry(index).or_default();
        entry.push(db.prepare(sql).bind_refs(bindings.iter())?);
        if let Some(fallback) = fallback {
            entry.push(db.prepare(fallback).bind_refs(bindings.iter())?);
        }
    }
    Ok(statements)
}

/// Commit-time checks for nested specs, as CTE fragments (`journal` must already exist) and the
/// matching `reason` branches. They run before the transaction is marked committed so a child that
/// cannot be written fails the whole transaction with the error a direct write would return.
pub(super) fn reasons(family: Family) -> (String, String) {
    let types = family.allowed_types();
    let authorized = update_target_using(family, "n.database_id", "n.collection_id", "?2", "?5", "n.record_id");
    let unique = same_unique_values(&overlay("stored.response", "n.definition"), "other.response");
    let ctes = format!(
        r#"
        , nested AS MATERIALIZED (
            SELECT s.*,o.record_id AS parent_id,o.logical_index AS logical_index,o.position AS parent_position
            FROM platform_transaction_nested_specs s
            JOIN journal o ON (o.transaction_id=s.transaction_id AND o.logical_index=s.operation_index)
            WHERE s.project_id=?1 AND s.transaction_id=?3
        ), nested_conflict AS MATERIALIZED (
            SELECT 1 FROM nested n
            LEFT JOIN platform_collection_catalog c ON (c.project_id,c.database_id,c.id)=(?1,n.database_id,n.collection_id)
            LEFT JOIN platform_database_catalog d ON (d.project_id,d.id)=(?1,n.database_id)
            WHERE c.id IS NULL OR d.id IS NULL OR d.type NOT IN {types}
              OR (coalesce(c.source_sequence,c.rowid) || ':' || c.schema_revision)<>n.schema_revision
        ), nested_unauthorized AS MATERIALIZED (
            SELECT 1 FROM nested n WHERE n.kind='update' AND NOT EXISTS({authorized})
              AND EXISTS(SELECT 1 FROM platform_data_records r
                WHERE (r.project_id,r.database_id,r.collection_id,r.id)=(?1,n.database_id,n.collection_id,n.record_id))
        ), nested_unique AS MATERIALIZED (
            SELECT 1 FROM nested n
            JOIN platform_data_records stored ON
              (stored.project_id,stored.database_id,stored.collection_id,stored.id)=(?1,n.database_id,n.collection_id,n.record_id)
            JOIN platform_collection_schema idx ON
              (idx.project_id,idx.database_id,idx.collection_id)=(?1,n.database_id,n.collection_id)
            JOIN platform_data_records other ON
              (other.project_id,other.database_id,other.collection_id)=(?1,n.database_id,n.collection_id)
            WHERE n.kind='update' AND other.id<>n.record_id
              AND idx.kind='index' AND json_extract(idx.definition,'$.type')='unique'
              AND coalesce(json_extract(idx.definition,'$.status'),'available')='available'
              AND EXISTS(SELECT 1 FROM json_each(idx.definition,'$.attributes'))
              AND NOT EXISTS(SELECT 1 FROM journal removed
                WHERE removed.action='delete'
                  AND (removed.database_id,removed.collection_id,removed.record_id)=(n.database_id,n.collection_id,other.id)
                  AND (removed.logical_index,removed.position)<(n.logical_index,n.parent_position))
              AND {unique}
        )
        "#
    );
    let branches = r#"
              WHEN EXISTS(SELECT 1 FROM nested_conflict) THEN 'conflict'
              WHEN EXISTS(SELECT 1 FROM nested_unauthorized) THEN 'unauthorized'
              WHEN EXISTS(SELECT 1 FROM nested_unique) THEN 'conflict'
    "#
    .to_owned();
    (ctes, branches)
}
