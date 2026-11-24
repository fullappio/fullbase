use std::collections::BTreeMap;

use serde::Deserialize;
use worker::{
    Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use super::super::TIMESTAMP;
use crate::{
    databases::Family,
    records::writes::{
        create_target_using,
        relations::{committed_at, effective_at},
        same_schema_using,
    },
};

#[derive(Deserialize)]
struct Spec {
    operation_index: i64,
    record_id: String,
}

/// Turn the nested documents staged with each create into one insert per record, grouped by the
/// operation they belong to. The children are written before their parent, so the sequence trigger
/// hands them consecutive numbers and a failing child aborts the whole batch.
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
            "SELECT operation_index,database_id,collection_id,record_id,schema_revision,definition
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
        let eligible = create_target_using(family, "s.database_id", "s.collection_id", "?5", "?4");
        let schema = same_schema_using("s.database_id", "s.collection_id", "s.schema_revision");
        let committed = committed_at("?2", "?3");
        let effective = effective_at(6, "?2");
        let sql = format!(
            r#"
            INSERT INTO platform_data_records(project_id,database_id,collection_id,id,source_sequence,response,mutation_token)
            SELECT ?1,s.database_id,s.collection_id,s.record_id,coalesce(q.last_sequence,0)+1,
                   json_set(s.definition,'$."$createdAt"',{TIMESTAMP},'$."$updatedAt"',{TIMESTAMP},
                     '$."$sequence"',CAST(coalesce(q.last_sequence,0)+1 AS TEXT)),?3
            FROM platform_transaction_nested_specs s
            LEFT JOIN platform_record_sequences q
              ON (q.project_id,q.database_id,q.collection_id)=(?1,s.database_id,s.collection_id)
            WHERE s.project_id=?1 AND s.transaction_id=?2 AND s.operation_index=?6 AND s.record_id=?7
              AND {committed} AND {effective}
              AND EXISTS({eligible})
              AND EXISTS({schema})
        "#
        );
        let bindings = [
            D1Type::Text(project),
            D1Type::Text(transaction),
            D1Type::Text(token),
            D1Type::Text(grants),
            D1Type::Text(proof),
            D1Type::Integer(index as i32),
            D1Type::Text(&row.record_id),
        ];
        statements.entry(index).or_default().push(db.prepare(sql).bind_refs(bindings.iter())?);
    }
    Ok(statements)
}
