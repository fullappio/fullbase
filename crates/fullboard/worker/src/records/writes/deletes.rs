use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use worker::{
    Date, Response, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
    js_sys::Date as JsDate,
};

use super::{
    Schema, Target, cascade, records,
    relations::{COMMITTED, PeerUpdate, peer_update},
    same_schema, schema,
};
use crate::{
    access::Denial, collections::collection_missing, databases::Family, http, records::record_event_namespace,
};

/// What deleting a row does to one relationship attribute.
///
/// The classification is derived from the deleted collection's schema, the same way
/// `relations::plan` derives staged relation actions. Both the immediate and the
/// deferred delete paths use it, so a row deleted inside a transaction cleans up
/// exactly what an immediate delete would.
enum Effect {
    /// `setNull` on a stored scalar key: clear the peer's inverse key.
    DetachScalar { related: String, key: String },
    /// A junction row: remove the link on either side of a `manyToMany`.
    DetachJunction { parent: String, parent_key: String, child: String, child_key: String, self_is_parent: bool },
    /// `restrict`: a peer exists, refuse the deletion.
    Restrict(Pair),
    /// `cascade`: descendants are removed from the delete plan, not from this value.
    Cascade,
}

/// A peer that makes `restrict`/`cascade` apply. The deleted row is always the
/// parent when a junction pair exists: deleting the child side only unlinks it.
enum Pair {
    Scalar { related: String, path: String },
    Junction { parent_key: String, child: String, child_key: String },
}

#[derive(Serialize)]
struct Guard {
    database: String,
    collection: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    operation_index: Option<u32>,
    kind: &'static str,
    block: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    related: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    child: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    child_key: Option<String>,
}

fn effect(collection: &str, attribute: &schema::Attribute) -> Option<Effect> {
    if attribute.kind != "relationship" {
        return None;
    }
    let related = attribute.related_collection.as_ref()?;
    if attribute.relation_type.as_deref() == Some("manyToMany") {
        let two_way_key = attribute.two_way_key.as_ref()?;
        return Some(if attribute.side.as_deref() == Some("parent") {
            match attribute.on_delete() {
                "setNull" => Effect::DetachJunction {
                    parent: collection.to_owned(),
                    parent_key: attribute.key.clone(),
                    child: related.clone(),
                    child_key: two_way_key.clone(),
                    self_is_parent: true,
                },
                "cascade" => Effect::Cascade,
                _ => Effect::Restrict(Pair::Junction {
                    parent_key: attribute.key.clone(),
                    child: related.clone(),
                    child_key: two_way_key.clone(),
                }),
            }
        } else {
            // Deleting the child side of a junction always unlinks it, whatever
            // the constraint says. A cascade never walks from child to parent.
            Effect::DetachJunction {
                parent: related.clone(),
                parent_key: two_way_key.clone(),
                child: collection.to_owned(),
                child_key: attribute.key.clone(),
                self_is_parent: false,
            }
        });
    }
    let inverse_side = if attribute.side.as_deref() == Some("parent") { "child" } else { "parent" };
    if !schema::relationship_stores_key(
        attribute.relation_type.as_deref().unwrap_or("oneToOne"),
        inverse_side,
        attribute.two_way,
    ) {
        // This row stores the outgoing key; no peer points back at it through
        // this attribute.
        return None;
    }
    let key = attribute.two_way_key.as_ref()?;
    let path = format!("$.{}", serde_json::json!(key));
    Some(match attribute.on_delete() {
        "setNull" => Effect::DetachScalar { related: related.clone(), key: key.clone() },
        "cascade" => Effect::Cascade,
        _ => Effect::Restrict(Pair::Scalar { related: related.clone(), path }),
    })
}

fn effects(collection: &str, schema: &Schema) -> Vec<Effect> {
    schema.attributes.iter().filter_map(|attribute| effect(collection, attribute)).collect()
}

/// An attribute declared on another collection and pointing at the deleted
/// collection. A one-way scalar stores the key under its own key, and no inverse
/// attribute exists there: `twoWayKey` names nothing, so it is never a JSON path.
/// A one-way `manyToMany` is the mirror case: the peer owns the attribute and the
/// deleted row is its child, so the junction is removed from that side.
fn peer_effect(peer: &str, deleted: &str, attribute: &schema::Attribute) -> Option<Effect> {
    if attribute.kind != "relationship" || attribute.two_way {
        return None;
    }
    if attribute.related_collection.as_deref() != Some(deleted) {
        return None;
    }
    if attribute.relation_type.as_deref() == Some("manyToMany") {
        let two_way_key = attribute.two_way_key.as_ref()?;
        let (parent, parent_key, child, child_key, self_is_parent) = if attribute.side.as_deref() == Some("parent") {
            (peer.to_owned(), attribute.key.clone(), deleted.to_owned(), two_way_key.clone(), false)
        } else {
            (deleted.to_owned(), two_way_key.clone(), peer.to_owned(), attribute.key.clone(), true)
        };
        return Some(Effect::DetachJunction { parent, parent_key, child, child_key, self_is_parent });
    }
    if !schema::relationship_stores_key(attribute.relation_type.as_deref().unwrap_or("oneToOne"), "parent", false) {
        return None;
    }
    let path = format!("$.{}", serde_json::json!(attribute.key));
    Some(match attribute.on_delete() {
        "setNull" => Effect::DetachScalar { related: peer.to_owned(), key: attribute.key.clone() },
        // The cascade closure itself is planned by `cascade.rs`; this effect keeps the
        // target deletable instead of turning the peer into a `restrict`.
        "cascade" => Effect::Cascade,
        _ => Effect::Restrict(Pair::Scalar { related: peer.to_owned(), path }),
    })
}

#[derive(Deserialize)]
struct PeerRow {
    collection_id: String,
    definition: String,
}

/// Peers of a collection this row is about to disappear from. Two-way relations are
/// already reflected on the deleted collection's own schema; only the one-way
/// declarations elsewhere have no inverse attribute to read.
async fn peer_effects(db: &D1Database, project: &str, database: &str, collection: &str) -> Result<Vec<Effect>> {
    let rows = db
        .prepare(
            "SELECT s.collection_id, coalesce(s.validation, s.definition) AS definition
             FROM platform_collection_schema s
             WHERE s.project_id=?1 AND s.database_id=?2 AND s.kind='attribute'
               AND json_extract(s.definition,'$.type')='relationship'
               AND json_extract(s.definition,'$.relatedCollection')=?3
               AND s.collection_id<>?3
               AND coalesce(json_extract(s.definition,'$.twoWay'),0)=0
               AND coalesce(json_extract(s.definition,'$.status'),'available')='available'
             ORDER BY s.collection_id, s.position",
        )
        .bind_refs([project, database, collection].map(D1Type::Text).iter())?
        .all()
        .await?
        .results::<PeerRow>()?;
    let mut effects = Vec::new();
    for row in rows {
        let attribute: schema::Attribute = serde_json::from_str(&row.definition)?;
        effects.extend(peer_effect(&row.collection_id, collection, &attribute));
    }
    Ok(effects)
}

fn guard(database: &str, collection: &str, effect: &Effect, index: Option<u32>) -> Option<Guard> {
    let pair = match effect {
        Effect::Restrict(pair) => pair,
        Effect::Cascade | Effect::DetachScalar { .. } | Effect::DetachJunction { .. } => return None,
    };
    let block = "restrict";
    Some(match pair {
        Pair::Scalar { related, path } => Guard {
            database: database.to_owned(),
            collection: collection.to_owned(),
            operation_index: index,
            kind: "scalar",
            block,
            related: Some(related.clone()),
            path: Some(path.clone()),
            parent_key: None,
            child: None,
            child_key: None,
        },
        Pair::Junction { parent_key, child, child_key } => Guard {
            database: database.to_owned(),
            collection: collection.to_owned(),
            operation_index: index,
            kind: "junction",
            block,
            related: None,
            path: None,
            parent_key: Some(parent_key.clone()),
            child: Some(child.clone()),
            child_key: Some(child_key.clone()),
        },
    })
}

fn guards(database: &str, collection: &str, effects: &[Effect]) -> Result<String> {
    let guards: Vec<_> = effects.iter().filter_map(|effect| guard(database, collection, effect, None)).collect();
    Ok(serde_json::to_string(&guards)?)
}

/// What a query delete does to the relationships other collections declare against it.
///
/// The bulk path has no single row to inspect, so it derives the same `setNull`/`restrict`/
/// `cascade` outcomes `effect` derives from a deleted collection's own schema, using the
/// one-way peer scan the immediate delete already uses. The closure itself is stored in
/// `platform_record_delete_plan`, one depth-0 entry per captured row, so a bulk delete
/// cascades exactly like a single delete and cleans the same rows.
pub(crate) struct FilteredDelete {
    /// At least one relationship attribute points at the deleted collection.
    pub(crate) active: bool,
    /// JSON guards read by [`batch_guard`].
    pub(crate) guards: String,
    /// `(related collection, inverse key)` scalar pairs whose key a deleted root clears.
    pub(crate) detaches: Vec<(String, String)>,
    /// A peer outcome the batch guard cannot express; the caller keeps the 501.
    pub(crate) unsupported: bool,
}

pub(crate) async fn filtered_delete(
    db: &D1Database,
    project: &str,
    database: &str,
    collection: &str,
) -> Result<FilteredDelete> {
    let effects = peer_effects(db, project, database, collection).await?;
    let mut detaches = Vec::new();
    let mut unsupported = false;
    for effect in &effects {
        match effect {
            Effect::DetachScalar { related, key } => detaches.push((related.clone(), key.clone())),
            // `peer_effects` never restricts a junction (deleting the child side unlinks it),
            // but a guard this shape cannot read must not be silently dropped.
            Effect::Restrict(Pair::Junction { .. }) => unsupported = true,
            Effect::Restrict(_) | Effect::DetachJunction { .. } | Effect::Cascade => {}
        }
    }
    Ok(FilteredDelete {
        active: !effects.is_empty(),
        guards: guards(database, collection, &effects)?,
        detaches,
        unsupported,
    })
}

/// The captured rows of a query delete as depth-0 plan entries, one per selected row. Binds
/// `?1` project, `?2` database, `?3` collection and `?4` batch token. A rejected snapshot
/// stages no plan, so a retried batch starts from an empty closure.
pub(crate) fn batch_roots() -> &'static str {
    "INSERT OR IGNORE INTO platform_record_delete_plan
        (project_id,database_id,scope_id,operation_index,collection_id,record_id,depth)
     SELECT ?1,?2,?4,item.position,?3,item.id,0
     FROM platform_record_batch item
     WHERE item.token=?4 AND EXISTS (SELECT 1 FROM platform_record_batch decision
       WHERE decision.token=?4 AND decision.position=0 AND decision.rejection IS NULL)"
}

/// True while the batch has not been rejected; every statement of a filtered delete is gated on
/// it so a snapshot retry or a peer `restrict` publishes and deletes nothing. Binds `?4` token.
pub(crate) fn batch_ready() -> &'static str {
    "EXISTS (SELECT 1 FROM platform_record_batch decision
       WHERE decision.token=?4 AND decision.position=0 AND decision.rejection IS NULL)"
}

/// A depth-0 plan row still referenced by a peer, so the query delete cannot proceed. The guards
/// are restrict-only and scalar; [`filtered_delete`] refuses any shape this cannot read. Binds
/// `?1` guards, `?2` project and `?3` batch token.
pub(crate) fn batch_guard() -> &'static str {
    r#"EXISTS (
        SELECT 1 FROM json_each(?1) g
        JOIN platform_record_delete_plan p
          ON p.project_id=?2 AND p.scope_id=?3 AND p.depth=0
        JOIN platform_data_records peer
          ON peer.project_id=p.project_id AND peer.database_id=p.database_id
         AND peer.collection_id=json_extract(g.value,'$.related') AND peer.id<>p.record_id
         AND json_extract(peer.response, json_extract(g.value,'$.path'))=p.record_id
        WHERE json_extract(g.value,'$.block')='restrict')"#
}

/// Removes the batch closure even when a peer `restrict` refused the deletion. Binds `?1`
/// project and `?4` batch token.
pub(crate) fn batch_cleanup() -> &'static str {
    "DELETE FROM platform_record_delete_plan WHERE project_id=?1 AND scope_id=?4"
}

pub(crate) struct BatchDetach<'a> {
    pub(crate) project: &'a str,
    pub(crate) database: &'a str,
    pub(crate) collection: &'a str,
    pub(crate) token: &'a str,
    pub(crate) related: &'a str,
    pub(crate) key: &'a str,
    pub(crate) actor: &'a str,
    pub(crate) now: &'a str,
    pub(crate) family: Family,
}

/// Clears the scalar inverse key of every peer that points at a deleted root, and publishes the
/// peer `update` the immediate delete publishes. The peer event precedes its own update, exactly
/// like `relations::peer_update`; both run before the roots disappear so the event names a row
/// realtime can still resolve.
pub(crate) fn batch_detach(db: &D1Database, detach: BatchDetach<'_>) -> Result<Vec<D1PreparedStatement>> {
    let BatchDetach { project, database, collection, token, related, key, actor, now, family } = detach;
    let (parents, children, audit) = if family == Family::Tables {
        ("tables", "rows", "row.update")
    } else {
        ("collections", "documents", "document.update")
    };
    let event = format!("{}.{database}.{parents}.{related}.{children}.", record_event_namespace(family));
    let path = format!("$.{}", serde_json::json!(key));
    let payload = if family == Family::Tables {
        "json_set(json_remove(peer.response,'$.\"$collectionId\"'),'$.\"$tableId\"',?8,\
         '$.\"$updatedAt\"',?4,?5,json('null'))"
    } else {
        "json_set(peer.response,'$.\"$updatedAt\"',?4,?5,json('null'))"
    };
    let publish = db
        .prepare(format!(
            r#"INSERT INTO platform_outbox
                 (project_id,actor_id,event,audit_event,audit_resource,payload,created_at,realtime_only)
               SELECT ?1,?2,?9 || json_extract(peer.response,'$."$id"') || '.update',?10,'',
                      {payload},?4,1
               FROM platform_data_records peer
               JOIN platform_record_delete_plan p
                 ON p.project_id=?1 AND p.scope_id=?3 AND p.depth=0 AND p.collection_id=?6
               WHERE peer.project_id=?1 AND peer.database_id=?7 AND peer.collection_id=?8
                 AND json_extract(peer.response,?5)=p.record_id
                 AND EXISTS(SELECT 1 FROM platform_record_batch d
                            WHERE d.token=?3 AND d.position=0 AND d.rejection IS NULL)"#
        ))
        .bind_refs(
            [
                D1Type::Text(project),
                D1Type::Text(actor),
                D1Type::Text(token),
                D1Type::Text(now),
                D1Type::Text(&path),
                D1Type::Text(collection),
                D1Type::Text(database),
                D1Type::Text(related),
                D1Type::Text(&event),
                D1Type::Text(audit),
            ]
            .iter(),
        )?;
    let clear = db
        .prepare(
            r#"UPDATE platform_data_records AS peer
               SET response=json_set(peer.response,?4,json('null'),'$."$updatedAt"',?3)
               WHERE peer.project_id=?1 AND peer.database_id=?6 AND peer.collection_id=?7
                 AND EXISTS(SELECT 1 FROM platform_record_delete_plan p
                            WHERE p.project_id=?1 AND p.scope_id=?2 AND p.depth=0 AND p.collection_id=?5
                              AND json_extract(peer.response,?4)=p.record_id)
                 AND EXISTS(SELECT 1 FROM platform_record_batch d
                            WHERE d.token=?2 AND d.position=0 AND d.rejection IS NULL)"#,
        )
        .bind_refs(
            [
                D1Type::Text(project),
                D1Type::Text(token),
                D1Type::Text(now),
                D1Type::Text(&path),
                D1Type::Text(collection),
                D1Type::Text(database),
                D1Type::Text(related),
            ]
            .iter(),
        )?;
    Ok(vec![publish, clear])
}

/// The relation guards, read from the JSON document in `?7`.
const GUARD: &str = r#"guard AS MATERIALIZED (
    SELECT json_extract(value, '$.kind') AS kind, json_extract(value, '$.block') AS block,
           json_extract(value, '$.related') AS related, json_extract(value, '$.path') AS path,
           json_extract(value, '$.parent_key') AS parent_key, json_extract(value, '$.child') AS child,
           json_extract(value, '$.child_key') AS child_key
    FROM json_each(?7))"#;

fn pair() -> &'static str {
    r#"(g.kind = 'scalar' AND EXISTS (
          SELECT 1 FROM platform_data_records peer
          WHERE peer.project_id = ?1 AND peer.database_id = ?2 AND peer.collection_id = g.related
            AND peer.id <> ?6 AND json_extract(peer.response, g.path) = ?6))
      OR (g.kind = 'junction' AND EXISTS (
          SELECT 1 FROM platform_record_relations rel
          WHERE rel.project_id = ?1 AND rel.database_id = ?2
            AND rel.parent_collection_id = ?3 AND rel.parent_key = g.parent_key AND rel.parent_id = ?6
            AND rel.child_collection_id = g.child AND rel.child_key = g.child_key))"#
}

impl Target<'_> {
    pub(in crate::records) async fn delete(&self, id: &str) -> Result<Option<Response>> {
        let [project, database, collection, permissions, proof] = self.args;
        let Some(schema) = self.schema().await? else {
            return collection_missing(self.tables(), collection).map(Some);
        };
        let mut effects = effects(collection, &schema);
        effects.extend(peer_effects(self.db, project, database, collection).await?);
        let guards = guards(database, collection, &effects)?;
        let source = records(self.family);
        let record_key = "project_id = ?1 AND database_id = ?2 AND collection_id = ?3 AND id = ?6";
        let authorized = format!("SELECT response FROM ({source}) WHERE cursor_key = ?6");
        let current = same_schema("?8");
        let pair = pair();
        let restricted = format!("EXISTS (SELECT 1 FROM guard g WHERE g.block = 'restrict' AND ({pair}))");
        let unauthorized =
            cascade::immediate_descendant_unauthorized(self.family.allowed_types(), &crate::records::privileged_gate());
        let cascade_restrict = cascade::descendant_restrict_exists(cascade::immediate_scope());
        let blocked = format!(
            "NOT EXISTS (SELECT 1 FROM guard g WHERE g.block IS NOT NULL AND ({pair})) AND NOT ({unauthorized}) AND NOT ({cascade_restrict})"
        );
        let base = [project, database, collection, permissions, proof, id].map(D1Type::Text);
        let revision = schema.revision.as_str();

        let (parents, rows, parent, row) = if self.tables() {
            ("tables", "rows", "table", "row")
        } else {
            ("collections", "documents", "collection", "document")
        };
        let event =
            format!("{}.{database}.{parents}.{collection}.{rows}.{id}.delete", record_event_namespace(self.family));
        let audit = format!("{row}.delete");
        let resource = format!("database/{database}/{parent}/{collection}/{row}/{id}");
        // The outbox reads the pre-image before the primary DELETE, and carries the
        // same guards so a refused deletion publishes nothing.
        let outbox = self
            .db
            .prepare(format!(
                r#"WITH {GUARD}
                   INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
                   SELECT ?1, ?9, ?10, ?11, ?12,
                          CASE WHEN ?13 = 'row' THEN json_set(json_remove(response, '$."$collectionId"'), '$."$tableId"', ?3)
                               ELSE response END,
                          strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                   FROM ({authorized})
                   WHERE EXISTS ({current}) AND {blocked}"#
            ))
            .bind_refs(base.iter().chain([
                &D1Type::Text(&guards),
                &D1Type::Text(revision),
                &D1Type::Text(self.actor.unwrap_or("")),
                &D1Type::Text(&event),
                &D1Type::Text(&audit),
                &D1Type::Text(&resource),
                &D1Type::Text(row),
            ]))?;

        // Peers precede the target so realtime sees the detach before the delete.
        let now = String::from(JsDate::from(Date::now()).to_iso_string());
        let mut statements = vec![
            self.db
                .prepare(cascade::immediate_root(GUARD, &authorized, &restricted, &current))
                .bind_refs(base.iter().chain([&D1Type::Text(&guards), &D1Type::Text(revision)]))?,
        ];
        for depth in 0..cascade::CLOSURE_STEPS {
            statements
                .push(self.db.prepare(cascade::expand(&cascade::immediate_scope_at(depth))).bind_refs(base.iter())?);
        }
        let state_index = statements.len();
        statements.push(
            self.db
                .prepare(format!(
                    "WITH {GUARD}
                     SELECT EXISTS (SELECT 1 FROM platform_data_records WHERE {record_key}) AS found,
                            EXISTS ({authorized}) AS granted,
                            {restricted} AS restricted,
                            {unauthorized} AS cascade_unauthorized,
                            {cascade_restrict} AS cascade_restricted,
                            EXISTS ({current}) AS schema_current"
                ))
                .bind_refs(base.iter().chain([&D1Type::Text(&guards), &D1Type::Text(revision)]))?,
        );
        for effect in &effects {
            match effect {
                Effect::DetachScalar { related, key } => {
                    let path = format!("$.{}", serde_json::json!(key));
                    let mut bindings: Vec<D1Type> =
                        [project, database, collection, permissions, proof, id].map(D1Type::Text).into_iter().collect();
                    bindings.extend([guards.as_str(), revision, path.as_str(), related.as_str()].map(D1Type::Text));
                    statements.push(peer_update(
                        self.db,
                        PeerUpdate {
                            cte: &format!("WITH {GUARD}"),
                            gate: &format!("EXISTS ({authorized}) AND EXISTS ({current}) AND {blocked}"),
                            bindings: &bindings,
                            project,
                            database,
                            related,
                            target: id,
                            path: &path,
                            actor: self.actor.unwrap_or(""),
                            now: &now,
                            family: self.family,
                            token: None,
                            position: None,
                        },
                    )?);
                    statements.push(
                        self.db
                            .prepare(format!(
                                r#"WITH {GUARD}
                                   UPDATE platform_data_records
                                   SET response = json_set(response, ?9, json('null'), '$."$updatedAt"', ?11)
                                   WHERE project_id = ?1 AND database_id = ?2 AND collection_id = ?10
                                     AND json_extract(response, ?9) = ?6
                                     AND EXISTS ({authorized}) AND EXISTS ({current}) AND {blocked}"#
                            ))
                            .bind_refs(bindings.iter().chain([&D1Type::Text(&now)]))?,
                    );
                }
                Effect::DetachJunction { parent: parent_collection, parent_key, child, child_key, self_is_parent } => {
                    let (side, first, first_key, second, second_key) = if *self_is_parent {
                        (
                            "parent_collection_id = ?9 AND parent_key = ?10 AND parent_id = ?6
                             AND child_collection_id = ?11 AND child_key = ?12",
                            parent_collection,
                            parent_key,
                            child,
                            child_key,
                        )
                    } else {
                        (
                            "child_collection_id = ?9 AND child_key = ?10 AND child_id = ?6
                             AND parent_collection_id = ?11 AND parent_key = ?12",
                            child,
                            child_key,
                            parent_collection,
                            parent_key,
                        )
                    };
                    statements.push(
                        self.db
                            .prepare(format!(
                                r#"WITH {GUARD}
                                   DELETE FROM platform_record_relations
                                   WHERE project_id = ?1 AND database_id = ?2 AND {side}
                                     AND EXISTS ({authorized}) AND EXISTS ({current}) AND {blocked}"#
                            ))
                            .bind_refs(base.iter().chain([
                                &D1Type::Text(&guards),
                                &D1Type::Text(revision),
                                &D1Type::Text(first),
                                &D1Type::Text(first_key),
                                &D1Type::Text(second),
                                &D1Type::Text(second_key),
                            ]))?,
                    );
                }
                Effect::Restrict(_) | Effect::Cascade => {}
            }
        }
        // The target's own event follows every detachment, and still precedes the DELETE.
        statements.push(outbox);
        statements.push(
            self.db
                .prepare(format!(
                    "WITH {GUARD}
                     DELETE FROM platform_data_records
                     WHERE {record_key} AND EXISTS ({authorized}) AND EXISTS ({current}) AND {blocked}"
                ))
                .bind_refs(base.iter().chain([&D1Type::Text(&guards), &D1Type::Text(revision)]))?,
        );
        statements.push(
            self.db
                .prepare(cascade::delete_descendants(&format!("WITH {GUARD}"), cascade::immediate_match(), &blocked))
                .bind_refs(base.iter().chain([&D1Type::Text(&guards)]))?,
        );
        statements.push(
            self.db
                .prepare(cascade::delete_junctions(&format!("WITH {GUARD}"), cascade::immediate_match(), &blocked))
                .bind_refs(base.iter().chain([&D1Type::Text(&guards)]))?,
        );
        statements.push(self.db.prepare(cascade::cleanup_immediate()).bind_refs(base.iter())?);
        // A failed statement aborts the batch. The outbox and every link mutation
        // share the primary delete's predicates, so either all of them run or none do.
        let results = match self.db.batch(statements).await {
            Ok(results) => results,
            Err(error) => {
                worker::console_log!("record delete batch failed: {error:?}");
                return Err(error);
            }
        };
        let state = results
            .get(state_index)
            .ok_or_else(|| worker::Error::RustError("missing record deletion result".to_owned()))?
            .results::<Deletion>()?
            .pop()
            .ok_or_else(|| worker::Error::RustError("missing record deletion result".to_owned()))?;
        if state.found == 0 {
            return Ok(None);
        }
        if state.granted == 0 {
            return Ok(Some(Denial::Unauthorized.response()?));
        }
        if state.restricted != 0 {
            return Ok(Some(self.delete_restricted()?));
        }
        if state.cascade_unauthorized != 0 {
            return Ok(Some(Denial::Unauthorized.response()?));
        }
        if state.cascade_restricted != 0 {
            return Ok(Some(self.delete_restricted()?));
        }
        if state.schema_current == 0 {
            return Ok(Some(self.update_conflict()?));
        }
        let mut response = Response::empty()?.with_status(204);
        response.headers_mut().set("X-Debug-Operations", "1")?;
        Ok(Some(response))
    }

    pub(super) fn delete_restricted(&self) -> Result<Response> {
        let entity = if self.tables() { "Row" } else { "Document" };
        http::error(
            403,
            &format!("{}_delete_restricted", self.item()),
            &format!("{entity} cannot be deleted because it is referenced by another {}.", entity.to_lowercase()),
        )
    }
}

#[derive(serde::Deserialize)]
struct Deletion {
    found: u8,
    granted: u8,
    restricted: u8,
    cascade_unauthorized: u8,
    cascade_restricted: u8,
    schema_current: u8,
}

pub(crate) struct Published {
    pub statements: BTreeMap<u32, Vec<D1PreparedStatement>>,
    /// JSON guards for the commit's `reason` CTE. Cascade is not included: the
    /// delete plan carries that closure, and these guards are restrict-only.
    pub guards: String,
    /// Root insert and depth expansion. They run before the commit transition.
    pub plan: Vec<D1PreparedStatement>,
    /// Removes the plan rows for this transaction even when the commit fails.
    pub cleanup: D1PreparedStatement,
}

struct Detachment<'a> {
    project: &'a str,
    proof: &'a str,
    transaction: &'a str,
    token: &'a str,
    index: u32,
    database: &'a str,
    related: &'a str,
    key: &'a str,
    record: &'a str,
    actor: &'a str,
    now: &'a str,
    family: Family,
    gate: &'a str,
}

/// A `setNull` detach on a peer that stores a scalar key: the peer event precedes
/// the peer's own UPDATE, and both are gated by the delete's effective operation.
fn detach_scalar(db: &D1Database, detach: Detachment<'_>) -> Result<Vec<D1PreparedStatement>> {
    let Detachment {
        project,
        proof,
        transaction,
        token,
        index,
        database,
        related,
        key,
        record,
        actor,
        now,
        family,
        gate,
    } = detach;
    let path = format!("$.{}", serde_json::json!(key));
    let index_binding = i32::try_from(index).unwrap_or(i32::MAX);
    let bindings = [
        D1Type::Text(project),
        D1Type::Text(proof),
        D1Type::Text(transaction),
        D1Type::Text(token),
        D1Type::Integer(index_binding),
        D1Type::Text(database),
        D1Type::Text(&path),
        D1Type::Text(related),
        D1Type::Text(record),
    ];
    // The peer event precedes its UPDATE, and the target's own delete is
    // published later by `event_publication`: peers come first.
    let event = peer_update(
        db,
        PeerUpdate {
            cte: "",
            gate,
            bindings: &bindings,
            project,
            database,
            related,
            target: record,
            path: &path,
            actor,
            now,
            family,
            token: Some(token),
            position: Some(index),
        },
    )?;
    let update = db
        .prepare(format!(
            "UPDATE platform_data_records
             SET response=json_set(response,?7,json('null'),'$.\"$updatedAt\"',?10)
             WHERE project_id=?1 AND database_id=?6 AND collection_id=?8
               AND json_extract(response,?7)=?9 AND {gate}"
        ))
        .bind_refs(bindings.iter().chain([&D1Type::Text(now)]))?;
    Ok(vec![event, update])
}

struct JunctionDetachment<'a> {
    project: &'a str,
    proof: &'a str,
    transaction: &'a str,
    token: &'a str,
    index: u32,
    database: &'a str,
    parent: &'a str,
    parent_key: &'a str,
    child: &'a str,
    child_key: &'a str,
    self_is_parent: bool,
    record: &'a str,
    gate: &'a str,
}

/// A `manyToMany` unlink: the deleted row is the parent when `self_is_parent`,
/// otherwise the child (`one-way` attributes declared on the other collection).
fn detach_junction(db: &D1Database, detach: JunctionDetachment<'_>) -> Result<D1PreparedStatement> {
    let JunctionDetachment {
        project,
        proof,
        transaction,
        token,
        index,
        database,
        parent,
        parent_key,
        child,
        child_key,
        self_is_parent,
        record,
        gate,
    } = detach;
    let (side, first, first_key, second, second_key) = if self_is_parent {
        (
            "parent_collection_id=?7 AND parent_key=?8 AND parent_id=?11
             AND child_collection_id=?9 AND child_key=?10",
            parent,
            parent_key,
            child,
            child_key,
        )
    } else {
        (
            "child_collection_id=?7 AND child_key=?8 AND child_id=?11
             AND parent_collection_id=?9 AND parent_key=?10",
            child,
            child_key,
            parent,
            parent_key,
        )
    };
    let index_binding = i32::try_from(index).unwrap_or(i32::MAX);
    let bindings = [
        D1Type::Text(project),
        D1Type::Text(proof),
        D1Type::Text(transaction),
        D1Type::Text(token),
        D1Type::Integer(index_binding),
        D1Type::Text(database),
        D1Type::Text(first),
        D1Type::Text(first_key),
        D1Type::Text(second),
        D1Type::Text(second_key),
        D1Type::Text(record),
    ];
    db.prepare(format!(
        "DELETE FROM platform_record_relations
         WHERE project_id=?1 AND database_id=?6 AND {side} AND {gate}"
    ))
    .bind_refs(bindings.iter())
}

/// Effective row deletes in a transaction. The staging step records nothing but the
/// operation; the commit derives the link cleanup from the current schema, exactly
/// like the immediate path does. Every statement is gated by the transaction's
/// finalization token and by the operation still being an effective delete.
pub(crate) async fn publish(
    db: &worker::d1::D1Database,
    args: [&str; 3],
    token: &str,
    actor: &str,
    family: Family,
) -> Result<Published> {
    let [project, proof, transaction] = args;
    let rows = db
        .prepare(
            "SELECT coalesce(o.operation_index,o.position) AS operation_index,
                    o.database_id,o.collection_id,o.record_id,
                    coalesce(s.validation,s.definition) AS definition
             FROM platform_transaction_operations o
             JOIN platform_collection_schema s
               ON s.project_id=o.project_id AND s.database_id=o.database_id
              AND s.collection_id=o.collection_id AND s.kind='attribute'
             WHERE o.project_id=?1 AND o.transaction_id=?3
               AND o.action='delete' AND o.skip_write=0 AND o.resolution<>1
               AND NOT EXISTS(SELECT 1 FROM platform_transaction_operations replacement
                 WHERE replacement.project_id=o.project_id AND replacement.transaction_id=o.transaction_id
                   AND replacement.replaces_position=o.position)
               AND json_extract(s.definition,'$.type')='relationship'
               AND coalesce(json_extract(s.definition,'$.status'),'available')='available'
             ORDER BY o.position,s.position",
        )
        .bind_refs([project, proof, transaction].map(D1Type::Text).iter())?
        .all()
        .await?
        .results::<Operation>()?;
    // One-way peers are declared on other collections, so they cannot come from a join
    // on the deleted operation's own schema rows above.
    let peers = db
        .prepare(
            "SELECT coalesce(o.operation_index,o.position) AS operation_index,
                    o.database_id,o.collection_id,o.record_id,
                    s.collection_id AS peer_collection_id,
                    coalesce(s.validation,s.definition) AS definition
             FROM platform_transaction_operations o
             JOIN platform_collection_schema s
               ON s.project_id=o.project_id AND s.database_id=o.database_id AND s.kind='attribute'
             WHERE o.project_id=?1 AND o.transaction_id=?3
               AND o.action='delete' AND o.skip_write=0 AND o.resolution<>1
               AND NOT EXISTS(SELECT 1 FROM platform_transaction_operations replacement
                 WHERE replacement.project_id=o.project_id AND replacement.transaction_id=o.transaction_id
                   AND replacement.replaces_position=o.position)
               AND json_extract(s.definition,'$.type')='relationship'
               AND coalesce(json_extract(s.definition,'$.twoWay'),0)=0
               AND json_extract(s.definition,'$.relatedCollection')=o.collection_id
               AND s.collection_id<>o.collection_id
               AND coalesce(json_extract(s.definition,'$.status'),'available')='available'
             ORDER BY o.position,s.position",
        )
        .bind_refs([project, proof, transaction].map(D1Type::Text).iter())?
        .all()
        .await?
        .results::<PeerOperation>()?;
    // Every effective delete cleans the junction rows of its row, even when the
    // collection declares no relationship attribute of its own (one-way child side).
    let deletions = db
        .prepare(
            "SELECT coalesce(o.operation_index,o.position) AS operation_index
             FROM platform_transaction_operations o
             WHERE o.project_id=?1 AND o.transaction_id=?3
               AND o.action='delete' AND o.skip_write=0 AND o.resolution<>1
               AND NOT EXISTS(SELECT 1 FROM platform_transaction_operations replacement
                 WHERE replacement.project_id=o.project_id AND replacement.transaction_id=o.transaction_id
                   AND replacement.replaces_position=o.position)
             ORDER BY o.position",
        )
        .bind_refs([project, proof, transaction].map(D1Type::Text).iter())?
        .all()
        .await?
        .results::<DeletionIndex>()?;
    let mut statements: BTreeMap<u32, Vec<D1PreparedStatement>> = BTreeMap::new();
    let mut guards = Vec::new();
    let scope = [project, proof, transaction].map(D1Type::Text);
    let mut plan = vec![db.prepare(cascade::commit_roots()).bind_refs(scope.iter())?];
    for depth in 0..cascade::CLOSURE_STEPS {
        plan.push(db.prepare(cascade::expand(&cascade::commit_scope_at(depth))).bind_refs(scope.iter())?);
    }
    let cleanup = db.prepare(cascade::cleanup_commit()).bind_refs(scope.iter())?;
    for row in deletions {
        let Ok(index) = u32::try_from(row.operation_index) else { continue };
        let index_binding = i32::try_from(index).unwrap_or(i32::MAX);
        let gate = format!("{COMMITTED} AND {}", effective_delete(5));
        let closure = [
            D1Type::Text(project),
            D1Type::Text(proof),
            D1Type::Text(transaction),
            D1Type::Text(token),
            D1Type::Integer(index_binding),
        ];
        let entry = statements.entry(index).or_default();
        entry.push(
            db.prepare(cascade::delete_descendants("", cascade::commit_match(), &gate)).bind_refs(closure.iter())?,
        );
        entry
            .push(db.prepare(cascade::delete_junctions("", cascade::commit_match(), &gate)).bind_refs(closure.iter())?);
    }
    // A peer's event carries the timestamp its detach UPDATE writes, like the immediate path.
    let now = String::from(JsDate::from(Date::now()).to_iso_string());
    for row in rows {
        let attribute: schema::Attribute = serde_json::from_str(&row.definition)?;
        let Some(effect) = effect(&row.collection_id, &attribute) else { continue };
        let Ok(index) = u32::try_from(row.operation_index) else { continue };
        if let Some(guard) = guard(&row.database_id, &row.collection_id, &effect, Some(index)) {
            guards.push(guard);
        }
        let gate = format!("{COMMITTED} AND {}", effective_delete(5));
        let mut list = Vec::new();
        match effect {
            Effect::DetachScalar { related, key } => {
                list.extend(detach_scalar(
                    db,
                    Detachment {
                        project,
                        proof,
                        transaction,
                        token,
                        index,
                        database: &row.database_id,
                        related: &related,
                        key: &key,
                        record: &row.record_id,
                        actor,
                        now: &now,
                        family,
                        gate: &gate,
                    },
                )?);
            }
            Effect::DetachJunction { parent, parent_key, child, child_key, self_is_parent } => {
                list.push(detach_junction(
                    db,
                    JunctionDetachment {
                        project,
                        proof,
                        transaction,
                        token,
                        index,
                        database: &row.database_id,
                        parent: &parent,
                        parent_key: &parent_key,
                        child: &child,
                        child_key: &child_key,
                        self_is_parent,
                        record: &row.record_id,
                        gate: &gate,
                    },
                )?);
            }
            Effect::Restrict(_) | Effect::Cascade => continue,
        }
        statements.entry(index).or_default().extend(list);
    }
    for row in peers {
        let attribute: schema::Attribute = serde_json::from_str(&row.definition)?;
        let Some(effect) = peer_effect(&row.peer_collection_id, &row.collection_id, &attribute) else { continue };
        let Ok(index) = u32::try_from(row.operation_index) else { continue };
        // The guard stays attached to the deleted row: the commit's `del_guard`
        // joins guards on the operation's own collection and index.
        if let Some(guard) = guard(&row.database_id, &row.collection_id, &effect, Some(index)) {
            guards.push(guard);
        }
        let gate = format!("{COMMITTED} AND {}", effective_delete(5));
        match effect {
            Effect::DetachScalar { related, key } => {
                let list = detach_scalar(
                    db,
                    Detachment {
                        project,
                        proof,
                        transaction,
                        token,
                        index,
                        database: &row.database_id,
                        related: &related,
                        key: &key,
                        record: &row.record_id,
                        actor,
                        now: &now,
                        family,
                        gate: &gate,
                    },
                )?;
                statements.entry(index).or_default().extend(list);
            }
            Effect::DetachJunction { parent, parent_key, child, child_key, self_is_parent } => {
                statements.entry(index).or_default().push(detach_junction(
                    db,
                    JunctionDetachment {
                        project,
                        proof,
                        transaction,
                        token,
                        index,
                        database: &row.database_id,
                        parent: &parent,
                        parent_key: &parent_key,
                        child: &child,
                        child_key: &child_key,
                        self_is_parent,
                        record: &row.record_id,
                        gate: &gate,
                    },
                )?);
            }
            Effect::Restrict(_) | Effect::Cascade => {}
        }
    }
    Ok(Published { statements, guards: serde_json::to_string(&guards)?, plan, cleanup })
}

fn effective_delete(index: usize) -> String {
    format!(
        "EXISTS(SELECT 1 FROM platform_transaction_operations effective
          WHERE effective.project_id=?1 AND effective.transaction_id=?3
            AND coalesce(effective.operation_index,effective.position)=?{index}
            AND effective.action='delete' AND effective.skip_write=0 AND effective.resolution<>1
            AND NOT EXISTS(SELECT 1 FROM platform_transaction_operations replacement
              WHERE replacement.project_id=?1 AND replacement.transaction_id=?3
                AND replacement.replaces_position=effective.position))"
    )
}

#[derive(serde::Deserialize)]
struct Operation {
    operation_index: i64,
    database_id: String,
    collection_id: String,
    record_id: String,
    definition: String,
}

#[derive(Deserialize)]
struct PeerOperation {
    operation_index: i64,
    database_id: String,
    collection_id: String,
    record_id: String,
    peer_collection_id: String,
    definition: String,
}

#[derive(Deserialize)]
struct DeletionIndex {
    operation_index: i64,
}
