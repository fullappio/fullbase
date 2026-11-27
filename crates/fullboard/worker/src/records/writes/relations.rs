use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use worker::{
    Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use super::{Schema, Target, record_event_namespace, relationship_ids, schema};
use crate::databases::Family;

/// One relation attribute supplied by a staged operation. The action stores the target set of
/// related ids, not a delta: the commit reconciles the stored state against it in the same batch,
/// so several operations on one relation compose in order and no stale read leaks in.
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Action {
    Scalar {
        database: String,
        collection: String,
        key: String,
        record: String,
        ids: Vec<String>,
        /// Collection of `record` when it does not store the relation itself (`oneToMany`
        /// parent, `manyToOne` child): a different set of related ids refreshes its
        /// `$updatedAt`, as the reference's replayed `updateDocument()` does.
        #[serde(default)]
        owner: Option<String>,
        /// A staged upsert of a relationship list: the commit adds the supplied links and keeps
        /// the others, as the reference's replayed `upsertDocuments()` relates like a create.
        #[serde(default)]
        keep: bool,
    },
    Junction {
        database: String,
        collection: String,
        key: String,
        record: String,
        self_is_parent: bool,
        related_collection: String,
        related_key: String,
        ids: Vec<String>,
        /// See `Scalar::keep`.
        #[serde(default)]
        keep: bool,
    },
}

pub(super) fn plan(
    target: &Target<'_>,
    schema: &Schema,
    supplied: &Map<String, Value>,
    data: &Map<String, Value>,
    id: &str,
    upsert: bool,
) -> Vec<Action> {
    let [_, database, collection, _, _] = target.args;
    let mut actions = Vec::new();
    for attribute in schema.attributes.iter().filter(|attribute| attribute.kind == "relationship") {
        if !supplied.contains_key(&attribute.key) {
            continue;
        }
        let Some(related) = &attribute.related_collection else { continue };
        // `prepare_staged_create` strips relationship fields from the stored
        // document before the plan runs, so the supplied value is authoritative.
        let Some(value) = supplied.get(&attribute.key).or_else(|| data.get(&attribute.key)) else { continue };
        let ids = relationship_ids(Some(value)).into_iter().collect::<Vec<_>>();
        if attribute.relation_type.as_deref() == Some("manyToMany") {
            // A junction row is the whole storage of a `manyToMany`, and it needs no
            // inverse attribute: a one-way relation stores it exactly like a two-way one.
            let Some(two_way_key) = &attribute.two_way_key else { continue };
            actions.push(Action::Junction {
                database: database.to_owned(),
                collection: collection.to_owned(),
                key: attribute.key.clone(),
                record: id.to_owned(),
                self_is_parent: attribute.side.as_deref() == Some("parent"),
                related_collection: related.clone(),
                related_key: two_way_key.clone(),
                ids,
                keep: upsert,
            });
            continue;
        }
        // A scalar action updates the inverse attribute, which only exists when the
        // relation is two-way. A one-way scalar is stored on the primary row by the
        // ordinary write path, before this plan runs.
        if !attribute.two_way {
            continue;
        }
        let Some(two_way_key) = &attribute.two_way_key else { continue };
        let inverse_side = if attribute.side.as_deref() == Some("parent") { "child" } else { "parent" };
        if !schema::relationship_stores_key(
            attribute.relation_type.as_deref().unwrap_or("oneToOne"),
            inverse_side,
            attribute.two_way,
        ) {
            continue;
        }
        actions.push(Action::Scalar {
            database: database.to_owned(),
            collection: related.clone(),
            key: two_way_key.clone(),
            record: id.to_owned(),
            ids,
            owner: (!attribute.stores_relationship_key()).then(|| collection.to_owned()),
            // Only a list keeps its links; a single related row is replaced.
            keep: upsert && !attribute.stores_relationship_key(),
        });
    }
    actions
}

pub(crate) const COMMITTED: &str = "EXISTS(SELECT 1 FROM platform_transactions
    WHERE project_id=?1 AND id=?3 AND finalization_token=?4 AND status='committed')";

pub(crate) fn effective(index: usize) -> String {
    format!(
        "EXISTS(SELECT 1 FROM platform_transaction_operations effective
          WHERE effective.project_id=?1 AND effective.transaction_id=?3
            AND coalesce(effective.operation_index,effective.position)=?{index}
            AND effective.action IN ('create','update') AND effective.skip_write=0 AND effective.resolution<>1
            AND NOT EXISTS(SELECT 1 FROM platform_transaction_operations replacement
              WHERE replacement.project_id=?1 AND replacement.transaction_id=?3
                AND replacement.replaces_position=effective.position))"
    )
}

pub(crate) fn committed_at(transaction: &str, token: &str) -> String {
    format!(
        "EXISTS(SELECT 1 FROM platform_transactions
         WHERE project_id=?1 AND id={transaction} AND finalization_token={token} AND status='committed')"
    )
}

pub(crate) fn effective_at(index: usize, transaction: &str) -> String {
    format!(
        "EXISTS(SELECT 1 FROM platform_transaction_operations effective
          WHERE effective.project_id=?1 AND effective.transaction_id={transaction}
            AND coalesce(effective.operation_index,effective.position)=?{index}
            AND effective.action IN ('create','update') AND effective.skip_write=0 AND effective.resolution<>1
            AND NOT EXISTS(SELECT 1 FROM platform_transaction_operations replacement
              WHERE replacement.project_id=?1 AND replacement.transaction_id={transaction}
                AND replacement.replaces_position=effective.position))"
    )
}

/// One peer `update` event: a `setNull` detach changes a related row before the deleted
/// row disappears, so realtime receives that peer's new state too.
///
/// The peers are read from `platform_data_records` through `gate`, which the caller also
/// applies to the detach UPDATE, so the event never announces a row the write skipped.
/// These rows are realtime only: the reference publishes no webhook, function or audit.
pub(crate) struct PeerUpdate<'a> {
    /// Optional CTE the gate refers to, e.g. the immediate delete's `guard`.
    pub cte: &'a str,
    pub gate: &'a str,
    /// Bindings of the gate, numbered from `?1`.
    pub bindings: &'a [D1Type<'a>],
    pub project: &'a str,
    pub database: &'a str,
    /// Collection of the peer that still stores the inverse key.
    pub related: &'a str,
    /// Deleted record the peer still points at.
    pub target: &'a str,
    /// JSON path of the inverse key in the peer response.
    pub path: &'a str,
    pub actor: &'a str,
    /// Timestamp of the detach UPDATE, shared with the event payload.
    pub now: &'a str,
    pub family: Family,
    pub token: Option<&'a str>,
    pub position: Option<u32>,
}

pub(crate) fn peer_update(db: &D1Database, update: PeerUpdate<'_>) -> Result<D1PreparedStatement> {
    let PeerUpdate {
        cte,
        gate,
        bindings,
        project,
        database,
        related,
        target,
        path,
        actor,
        now,
        family,
        token,
        position,
    } = update;
    let (parents, children) = if family == Family::Tables { ("tables", "rows") } else { ("collections", "documents") };
    let event = format!("{}.{database}.{parents}.{related}.{children}.", record_event_namespace(family));
    let audit = if family == Family::Tables { "row.update" } else { "document.update" };
    let first = bindings.len() + 1;
    let (project_key, database_key, related_key, target_key) = (first, first + 1, first + 2, first + 3);
    let (path_key, actor_key, now_key, event_key) = (first + 4, first + 5, first + 6, first + 7);
    let (audit_key, token_key, position_key) = (first + 8, first + 9, first + 10);
    // The peer stores the inverse key as a scalar, never a virtual `children`/`links` list.
    let payload = if family == Family::Tables {
        format!(
            "json_set(json_remove(response,'$.\"$collectionId\"'),'$.\"$tableId\"',?{related_key},\
             '$.\"$updatedAt\"',?{now_key},?{path_key},json('null'))"
        )
    } else {
        format!("json_set(response,'$.\"$updatedAt\"',?{now_key},?{path_key},json('null'))")
    };
    let values = [
        D1Type::Text(project),
        D1Type::Text(database),
        D1Type::Text(related),
        D1Type::Text(target),
        D1Type::Text(path),
        D1Type::Text(actor),
        D1Type::Text(now),
        D1Type::Text(&event),
        D1Type::Text(audit),
        token.map_or(D1Type::Null, D1Type::Text),
        position.map_or(D1Type::Null, |position| D1Type::Integer(position as i32)),
    ];
    db.prepare(format!(
        r#"{cte}
           INSERT INTO platform_outbox
             (project_id,actor_id,event,audit_event,audit_resource,payload,created_at,realtime_only,transaction_token,transaction_position)
           SELECT ?{project_key},?{actor_key},?{event_key} || json_extract(response,'$."$id"') || '.update',
                  ?{audit_key},'',{payload},?{now_key},1,?{token_key},?{position_key}
           FROM platform_data_records
           WHERE project_id=?{project_key} AND database_id=?{database_key} AND collection_id=?{related_key}
             AND json_extract(response,?{path_key})=?{target_key} AND {gate}"#
    ))
    .bind_refs(bindings.iter().chain(values.iter()))
}

pub(crate) async fn publish(
    db: &D1Database,
    args: [&str; 3],
    token: &str,
) -> Result<BTreeMap<u32, Vec<D1PreparedStatement>>> {
    let [project, _, transaction] = args;
    let rows = db
        .prepare(
            "SELECT operation_index,definition FROM platform_transaction_relations
             WHERE project_id=?1 AND transaction_id=?2 ORDER BY operation_index,position,ordinal",
        )
        .bind_refs([project, transaction].map(D1Type::Text).iter())?
        .all()
        .await?
        .results::<Definition>()?;
    let mut statements: BTreeMap<u32, Vec<D1PreparedStatement>> = BTreeMap::new();
    for row in rows {
        let action: Action = serde_json::from_str(&row.definition)?;
        let index = row.operation_index as u32;
        let list = statements.entry(index).or_default();
        match action {
            Action::Scalar { database, collection, key, record, ids, owner, keep } => {
                let ids = serde_json::to_string(&ids)?;
                let path = format!("$.\"{}\"", key.replace('"', "\\\""));
                let bindings = [
                    D1Type::Text(project),
                    D1Type::Text(&database),
                    D1Type::Text(transaction),
                    D1Type::Text(token),
                    D1Type::Text(&collection),
                    D1Type::Text(&record),
                    D1Type::Text(&path),
                    D1Type::Text(&ids),
                    D1Type::Integer(index as i32),
                    owner.as_deref().map_or(D1Type::Null, D1Type::Text),
                ];
                let gate = format!("{COMMITTED} AND {}", effective(9));
                // A kept list only gains links, so only a supplied row that does not name the
                // owner yet changes it.
                let left_out = if keep {
                    "0"
                } else {
                    "EXISTS(SELECT 1 FROM platform_data_records related
                                 WHERE related.project_id=?1 AND related.database_id=?2 AND related.collection_id=?5
                                   AND json_extract(related.response,?7)=?6
                                   AND related.id NOT IN (SELECT CAST(value AS TEXT) FROM json_each(?8)))"
                };
                if owner.is_some() {
                    // Before the reconcile below: the owner changes when a related row names it
                    // and is left out, or a supplied row does not name it yet.
                    let touch = format!(
                        "UPDATE platform_data_records
                         SET response=json_set(response,'$.\"$updatedAt\"',strftime('%Y-%m-%dT%H:%M:%fZ','now'))
                         WHERE project_id=?1 AND database_id=?2 AND collection_id=?10 AND id=?6 AND {gate}
                           AND ({left_out}
                             OR EXISTS(SELECT 1 FROM json_each(?8) wanted
                                 WHERE NOT EXISTS(SELECT 1 FROM platform_data_records related
                                   WHERE related.project_id=?1 AND related.database_id=?2 AND related.collection_id=?5
                                     AND related.id=CAST(wanted.value AS TEXT)
                                     AND json_extract(related.response,?7)=?6)))"
                    );
                    list.push(db.prepare(touch).bind_refs(bindings.iter())?);
                }
                let unset = format!(
                    "UPDATE platform_data_records
                     SET response=json_set(response,?7,json('null'),'$.\"$updatedAt\"',strftime('%Y-%m-%dT%H:%M:%fZ','now'))
                     WHERE project_id=?1 AND database_id=?2 AND collection_id=?5
                       AND json_extract(response,?7)=?6
                       AND id NOT IN (SELECT CAST(value AS TEXT) FROM json_each(?8))
                       AND {gate}"
                );
                let set = format!(
                    "UPDATE platform_data_records
                     SET response=json_set(response,?7,?6,'$.\"$updatedAt\"',strftime('%Y-%m-%dT%H:%M:%fZ','now'))
                     WHERE project_id=?1 AND database_id=?2 AND collection_id=?5
                       AND json_extract(response,?7) IS NOT ?6
                       AND id IN (SELECT CAST(value AS TEXT) FROM json_each(?8))
                       AND {gate}"
                );
                if !keep {
                    list.push(db.prepare(unset).bind_refs(bindings[..9].iter())?);
                }
                list.push(db.prepare(set).bind_refs(bindings[..9].iter())?);
            }
            Action::Junction {
                database,
                collection,
                key,
                record,
                self_is_parent,
                related_collection,
                related_key,
                ids,
                keep,
            } => {
                let ids = serde_json::to_string(&ids)?;
                let bindings = [
                    D1Type::Text(project),
                    D1Type::Text(&database),
                    D1Type::Text(transaction),
                    D1Type::Text(token),
                    D1Type::Text(&collection),
                    D1Type::Text(&key),
                    D1Type::Text(&record),
                    D1Type::Text(&related_collection),
                    D1Type::Text(&related_key),
                    D1Type::Text(&ids),
                    D1Type::Integer(index as i32),
                ];
                let gate = format!("{COMMITTED} AND {}", effective(11));
                let (delete, insert) = if self_is_parent {
                    (
                        format!(
                            "DELETE FROM platform_record_relations
                             WHERE project_id=?1 AND database_id=?2
                               AND parent_collection_id=?5 AND parent_key=?6 AND parent_id=?7
                               AND child_collection_id=?8 AND child_key=?9
                               AND child_id NOT IN (SELECT CAST(value AS TEXT) FROM json_each(?10))
                               AND {gate}"
                        ),
                        format!(
                            "INSERT INTO platform_record_relations
                               (project_id,database_id,parent_collection_id,parent_key,parent_id,
                                child_collection_id,child_key,child_id,created_at)
                             SELECT ?1,?2,?5,?6,?7,?8,?9,CAST(value AS TEXT),
                                    strftime('%Y-%m-%dT%H:%M:%fZ','now')
                             FROM json_each(?10) WHERE {gate}
                             ON CONFLICT DO NOTHING"
                        ),
                    )
                } else {
                    (
                        format!(
                            "DELETE FROM platform_record_relations
                             WHERE project_id=?1 AND database_id=?2
                               AND child_collection_id=?5 AND child_key=?6 AND child_id=?7
                               AND parent_collection_id=?8 AND parent_key=?9
                               AND parent_id NOT IN (SELECT CAST(value AS TEXT) FROM json_each(?10))
                               AND {gate}"
                        ),
                        format!(
                            "INSERT INTO platform_record_relations
                               (project_id,database_id,parent_collection_id,parent_key,parent_id,
                                child_collection_id,child_key,child_id,created_at)
                             SELECT ?1,?2,?8,?9,CAST(value AS TEXT),?5,?6,?7,
                                    strftime('%Y-%m-%dT%H:%M:%fZ','now')
                             FROM json_each(?10) WHERE {gate}
                             ON CONFLICT DO NOTHING"
                        ),
                    )
                };
                // Before the reconcile: the record changes when its junction rows and the
                // supplied ids differ, as the reference's replayed `updateDocument()` compares.
                // A kept list only gains links, so only a supplied id it lacks changes it.
                let (own, other) = if self_is_parent { ("parent", "child") } else { ("child", "parent") };
                let left_out = if keep {
                    "0".to_owned()
                } else {
                    format!(
                        "EXISTS(SELECT 1 FROM platform_record_relations edge
                             WHERE edge.project_id=?1 AND edge.database_id=?2
                               AND edge.{own}_collection_id=?5 AND edge.{own}_key=?6 AND edge.{own}_id=?7
                               AND edge.{other}_collection_id=?8 AND edge.{other}_key=?9
                               AND edge.{other}_id NOT IN (SELECT CAST(value AS TEXT) FROM json_each(?10)))"
                    )
                };
                let touch = format!(
                    "UPDATE platform_data_records
                     SET response=json_set(response,'$.\"$updatedAt\"',strftime('%Y-%m-%dT%H:%M:%fZ','now'))
                     WHERE project_id=?1 AND database_id=?2 AND collection_id=?5 AND id=?7 AND {gate}
                       AND ({left_out}
                         OR EXISTS(SELECT 1 FROM json_each(?10) wanted
                             WHERE NOT EXISTS(SELECT 1 FROM platform_record_relations edge
                               WHERE edge.project_id=?1 AND edge.database_id=?2
                                 AND edge.{own}_collection_id=?5 AND edge.{own}_key=?6 AND edge.{own}_id=?7
                                 AND edge.{other}_collection_id=?8 AND edge.{other}_key=?9
                                 AND edge.{other}_id=CAST(wanted.value AS TEXT))))"
                );
                list.push(db.prepare(touch).bind_refs(bindings.iter())?);
                if !keep {
                    list.push(db.prepare(delete).bind_refs(bindings.iter())?);
                }
                list.push(db.prepare(insert).bind_refs(bindings.iter())?);
            }
        }
    }
    Ok(statements)
}

#[derive(Deserialize)]
struct Definition {
    operation_index: i64,
    definition: String,
}
