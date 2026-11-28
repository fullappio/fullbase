//! Cascade closure stored in `platform_record_delete_plan`.
//!
//! Immediate statements use the delete bindings: `?1` project, `?2` database,
//! `?3` collection, `?4` delete permissions, `?5` proof, `?6` id, `?7` guards,
//! `?8` schema revision. The scope id is `?3||'/'||?6` and the operation index is 0.
//!
//! Commit statements use `?1` project, `?2` proof, `?3` transaction, `?4` token,
//! `?5` grants, and `?6` the operation index on per-operation replay deletes.
//! The scope id is the transaction id. Depth 0 is the explicit delete. Depths
//! above 0 are the closure and publish no outbox row.

/// How many parent depths to expand. Depth 0 is the explicit row, so the closure reaches depth 16.
pub(crate) const CLOSURE_STEPS: u32 = 16;

const INVERSE_STORES_KEY: &str = "(CASE coalesce(json_extract(a.definition,'$.relationType'),'oneToOne')
    WHEN 'oneToOne' THEN CASE WHEN json_extract(a.definition,'$.side')='parent'
        THEN coalesce(json_extract(a.definition,'$.twoWay'),0)+0=1 ELSE 1 END
    WHEN 'oneToMany' THEN json_extract(a.definition,'$.side')='parent'
    WHEN 'manyToOne' THEN coalesce(json_extract(a.definition,'$.side'),'')<>'parent'
    ELSE 1 END)";

const RELATION_ATTRIBUTE: &str = "a.project_id=src.project_id AND a.database_id=src.database_id
    AND a.collection_id=src.collection_id AND a.kind='attribute'
    AND json_extract(a.definition,'$.type')='relationship'
    AND coalesce(json_extract(a.definition,'$.status'),'available')='available'";

/// The same attribute test for a one-way relationship declared on a peer and
/// pointing at the deleted row's collection. `twoWay=false` means the declaring
/// row owns the reference and the deleted collection has no inverse attribute to
/// read, so the deleted collection's own schema cannot find the peer. A
/// self-relation reuses the same collection and follows the same rule.
const PEER_ATTRIBUTE: &str = "a.project_id=src.project_id AND a.database_id=src.database_id
    AND a.kind='attribute'
    AND json_extract(a.definition,'$.type')='relationship'
    AND coalesce(json_extract(a.definition,'$.status'),'available')='available'
    AND coalesce(json_extract(a.definition,'$.twoWay'),0)=0
    AND json_extract(a.definition,'$.relatedCollection')=src.collection_id
    AND coalesce(json_extract(a.definition,'$.onDelete'),'restrict')='cascade'";

pub(crate) fn immediate_scope() -> &'static str {
    "src.project_id=?1 AND src.database_id=?2 AND src.scope_id=?3||'/'||?6 AND src.operation_index=0"
}

pub(crate) fn immediate_scope_at(depth: u32) -> String {
    format!("{scope} AND src.depth={depth}", scope = immediate_scope())
}

pub(crate) fn immediate_match() -> &'static str {
    "p.scope_id=?3||'/'||?6 AND p.operation_index=0"
}

pub(crate) fn commit_scope() -> &'static str {
    "src.project_id=?1 AND src.scope_id=?3"
}

pub(crate) fn commit_scope_at(depth: u32) -> String {
    format!("{scope} AND src.depth={depth}", scope = commit_scope())
}

pub(crate) fn commit_match() -> &'static str {
    "p.scope_id=?3 AND p.operation_index=?5"
}

pub(crate) fn immediate_root(guard: &str, authorized: &str, restricted: &str, schema_current: &str) -> String {
    format!(
        r#"WITH {guard}
           INSERT OR IGNORE INTO platform_record_delete_plan
               (project_id, database_id, scope_id, operation_index, collection_id, record_id, depth)
           SELECT ?1, ?2, ?3||'/'||?6, 0, ?3, ?6, 0
           WHERE EXISTS (SELECT 1 FROM platform_data_records
                         WHERE project_id=?1 AND database_id=?2 AND collection_id=?3 AND id=?6)
             AND EXISTS ({authorized}) AND NOT ({restricted}) AND EXISTS ({schema_current})"#
    )
}

pub(crate) fn commit_roots() -> &'static str {
    r#"INSERT OR IGNORE INTO platform_record_delete_plan
           (project_id, database_id, scope_id, operation_index, collection_id, record_id, depth)
       SELECT o.project_id, o.database_id, o.transaction_id, coalesce(o.operation_index,o.position),
              o.collection_id, o.record_id, 0
       FROM platform_transaction_operations o
       WHERE o.project_id=?1 AND o.transaction_id=?3 AND o.action='delete' AND o.skip_write=0 AND o.resolution<>1
         AND NOT EXISTS (SELECT 1 FROM platform_transaction_operations replacement
             WHERE replacement.project_id=o.project_id AND replacement.transaction_id=o.transaction_id
               AND replacement.replaces_position=o.position)
         AND EXISTS (SELECT 1 FROM platform_data_records r
             WHERE r.project_id=o.project_id AND r.database_id=o.database_id
               AND r.collection_id=o.collection_id AND r.id=o.record_id)"#
}

/// Insert the next depth of cascade peers: a scalar inverse that stores the
/// reference, a `manyToMany` junction whose parent is the deleted row, and the
/// same two shapes for a one-way attribute declared on the peer itself. The
/// one-way arms mirror `deletes::peer_effect`: the peer stores the reference
/// under its own key, and a junction cascades only when the peer declares the
/// child side, making the deleted row the parent. The scalar arm keeps exactly
/// the relation types for which `relationship_stores_key(type,"parent",false)`
/// is true, so the virtual `oneToMany` side stays out.
pub(crate) fn expand(scope_and_depth: &str) -> String {
    format!(
        r#"INSERT OR IGNORE INTO platform_record_delete_plan
               (project_id, database_id, scope_id, operation_index, collection_id, record_id, depth)
           SELECT src.project_id, src.database_id, src.scope_id, src.operation_index,
                  peer.collection_id, peer.id, src.depth+1
           FROM platform_record_delete_plan src
           JOIN platform_collection_schema a ON {RELATION_ATTRIBUTE}
            AND coalesce(json_extract(a.definition,'$.onDelete'),'restrict')='cascade'
            AND coalesce(json_extract(a.definition,'$.relationType'),'oneToOne')<>'manyToMany'
            AND json_extract(a.definition,'$.twoWayKey') IS NOT NULL
            AND json_extract(a.definition,'$.relatedCollection') IS NOT NULL
            AND {INVERSE_STORES_KEY}
           JOIN platform_data_records peer
             ON peer.project_id=src.project_id AND peer.database_id=src.database_id
            AND peer.collection_id=json_extract(a.definition,'$.relatedCollection')
            AND peer.id<>src.record_id
            AND json_extract(peer.response, '$."' || json_extract(a.definition,'$.twoWayKey') || '"')=src.record_id
           WHERE {scope_and_depth} AND {not_scalar}
           UNION ALL
           SELECT src.project_id, src.database_id, src.scope_id, src.operation_index,
                  rel.child_collection_id, rel.child_id, src.depth+1
           FROM platform_record_delete_plan src
           JOIN platform_collection_schema a ON {RELATION_ATTRIBUTE}
            AND coalesce(json_extract(a.definition,'$.onDelete'),'restrict')='cascade'
            AND json_extract(a.definition,'$.relationType')='manyToMany'
            AND json_extract(a.definition,'$.side')='parent'
           JOIN platform_record_relations rel
             ON rel.project_id=src.project_id AND rel.database_id=src.database_id
            AND rel.parent_collection_id=src.collection_id
            AND rel.parent_key=json_extract(a.definition,'$.key')
            AND rel.parent_id=src.record_id
            AND rel.child_collection_id=json_extract(a.definition,'$.relatedCollection')
            AND rel.child_key=json_extract(a.definition,'$.twoWayKey')
           WHERE {scope_and_depth} AND {not_junction}
             AND EXISTS (SELECT 1 FROM platform_data_records child
                 WHERE child.project_id=rel.project_id AND child.database_id=rel.database_id
                   AND child.collection_id=rel.child_collection_id AND child.id=rel.child_id)
           UNION ALL
           SELECT src.project_id, src.database_id, src.scope_id, src.operation_index,
                  peer.collection_id, peer.id, src.depth+1
           FROM platform_record_delete_plan src
           JOIN platform_collection_schema a ON {PEER_ATTRIBUTE}
            AND coalesce(json_extract(a.definition,'$.relationType'),'oneToOne') NOT IN ('oneToMany','manyToMany')
            AND json_extract(a.definition,'$.key') IS NOT NULL
           JOIN platform_data_records peer
             ON peer.project_id=src.project_id AND peer.database_id=src.database_id
            AND peer.collection_id=a.collection_id
            AND json_extract(peer.response, '$."' || json_extract(a.definition,'$.key') || '"')=src.record_id
           WHERE {scope_and_depth} AND {not_scalar}
           UNION ALL
           SELECT src.project_id, src.database_id, src.scope_id, src.operation_index,
                  rel.child_collection_id, rel.child_id, src.depth+1
           FROM platform_record_delete_plan src
           JOIN platform_collection_schema a ON {PEER_ATTRIBUTE}
            AND json_extract(a.definition,'$.relationType')='manyToMany'
            AND coalesce(json_extract(a.definition,'$.side'),'')<>'parent'
            AND json_extract(a.definition,'$.twoWayKey') IS NOT NULL
           JOIN platform_record_relations rel
             ON rel.project_id=src.project_id AND rel.database_id=src.database_id
            AND rel.parent_collection_id=src.collection_id
            AND rel.parent_key=json_extract(a.definition,'$.twoWayKey')
            AND rel.parent_id=src.record_id
            AND rel.child_collection_id=a.collection_id
            AND rel.child_key=json_extract(a.definition,'$.key')
           WHERE {scope_and_depth} AND {not_junction}
             AND EXISTS (SELECT 1 FROM platform_data_records child
                 WHERE child.project_id=rel.project_id AND child.database_id=rel.database_id
                   AND child.collection_id=rel.child_collection_id AND child.id=rel.child_id)"#,
        not_scalar = not_planned("peer.collection_id", "peer.id"),
        not_junction = not_planned("rel.child_collection_id", "rel.child_id"),
    )
}

pub(crate) fn immediate_descendant_unauthorized(types: &str, privileged: &str) -> String {
    format!(
        r#"EXISTS (
            SELECT 1 FROM platform_record_delete_plan src
            JOIN platform_data_records r
              ON r.project_id=src.project_id AND r.database_id=src.database_id
             AND r.collection_id=src.collection_id AND r.id=src.record_id
            JOIN platform_collection_catalog c
              ON c.project_id=r.project_id AND c.database_id=r.database_id AND c.id=r.collection_id
            JOIN platform_database_catalog d ON d.project_id=r.project_id AND d.id=r.database_id
            WHERE {scope} AND src.depth>0 AND NOT (
                d.type IN {types} AND ({privileged} OR (json_extract(?5,'$.scopes') IS NULL
                    AND json_extract(d.response,'$.enabled') AND json_extract(c.response,'$.enabled') AND (
                    EXISTS (SELECT 1 FROM json_each(c.response,'$."$permissions"') p JOIN json_each(?4) a ON a.value=p.value)
                    OR (json_extract(c.response,'$.documentSecurity') AND EXISTS (
                        SELECT 1 FROM json_each(r.response,'$."$permissions"') p JOIN json_each(?4) a ON a.value=p.value))
                )))
            ))"#,
        scope = immediate_scope(),
    )
}

pub(crate) fn commit_descendant_unauthorized(privileged: &str) -> String {
    format!(
        r#"EXISTS (
            SELECT 1 FROM platform_record_delete_plan src
            JOIN platform_data_records stored
              ON stored.project_id=src.project_id AND stored.database_id=src.database_id
             AND stored.collection_id=src.collection_id AND stored.id=src.record_id
            JOIN platform_collection_catalog c
              ON c.project_id=stored.project_id AND c.database_id=stored.database_id AND c.id=stored.collection_id
            JOIN platform_database_catalog d ON d.project_id=stored.project_id AND d.id=stored.database_id
            WHERE {scope} AND src.depth>0 AND NOT {privileged} AND (
                coalesce(json_extract(d.response,'$.enabled'),0)=0
                OR coalesce(json_extract(c.response,'$.enabled'),0)=0
                OR NOT (
                    EXISTS (SELECT 1 FROM json_each(c.response,'$."$permissions"') p JOIN json_each(?5) a ON a.value=p.value
                            WHERE substr(p.value,1,7)='delete(')
                    OR (json_extract(c.response,'$.documentSecurity')=1 AND EXISTS (
                        SELECT 1 FROM json_each(stored.response,'$."$permissions"') p JOIN json_each(?5) a ON a.value=p.value
                        WHERE substr(p.value,1,7)='delete('))
                )
            ))"#,
        scope = commit_scope(),
    )
}

pub(crate) fn descendant_restrict_exists(scope: &str) -> String {
    format!("EXISTS ({body})", body = restrict_body(scope))
}

/// Scalar subquery yielding `restrict:<id>` for the first blocking peer's source row.
pub(crate) fn descendant_restrict_reason(scope: &str) -> String {
    format!(
        "(SELECT 'restrict:' || record_id FROM ({body}) ORDER BY operation_index, depth, record_id LIMIT 1)",
        body = restrict_body(scope)
    )
}

/// The plan's descendants, by primary key. A correlated `EXISTS` over the plan
/// made SQLite visit every record of every collection for each deletion, with
/// or without descendants; the plan is small, so it drives the lookup instead.
pub(crate) fn delete_descendants(cte: &str, match_plan: &str, gate: &str) -> String {
    format!(
        r#"{cte}
           DELETE FROM platform_data_records
           WHERE (project_id, database_id, collection_id, id) IN (
               SELECT p.project_id, p.database_id, p.collection_id, p.record_id
               FROM platform_record_delete_plan p
               WHERE p.depth>0 AND {match_plan})
             AND {gate}"#
    )
}

/// The junction rows touching a planned record, found from the plan through the
/// parent and child record indexes rather than by visiting every junction row
/// (`CROSS JOIN` keeps the plan as the outer loop whatever the statistics).
pub(crate) fn delete_junctions(cte: &str, match_plan: &str, gate: &str) -> String {
    format!(
        r#"{cte}
           DELETE FROM platform_record_relations
           WHERE rowid IN (
               SELECT rel.rowid FROM platform_record_delete_plan p
               CROSS JOIN platform_record_relations rel
                 ON rel.project_id=p.project_id AND rel.database_id=p.database_id
                AND rel.parent_collection_id=p.collection_id AND rel.parent_id=p.record_id
               WHERE {match_plan}
               UNION
               SELECT rel.rowid FROM platform_record_delete_plan p
               CROSS JOIN platform_record_relations rel
                 ON rel.project_id=p.project_id AND rel.database_id=p.database_id
                AND rel.child_collection_id=p.collection_id AND rel.child_id=p.record_id
               WHERE {match_plan})
             AND {gate}"#
    )
}

pub(crate) fn cleanup_immediate() -> &'static str {
    "DELETE FROM platform_record_delete_plan
     WHERE project_id=?1 AND database_id=?2 AND scope_id=?3||'/'||?6 AND operation_index=0"
}

pub(crate) fn cleanup_commit() -> &'static str {
    "DELETE FROM platform_record_delete_plan WHERE project_id=?1 AND scope_id=?3"
}

pub(crate) fn cleanup_rollback() -> &'static str {
    "DELETE FROM platform_record_delete_plan WHERE project_id=?1 AND scope_id=?3 AND EXISTS (
         SELECT 1 FROM platform_transactions WHERE project_id=?1 AND id=?3 AND finalization_token=?4)"
}

fn not_planned(collection: &str, id: &str) -> String {
    format!(
        "NOT EXISTS (SELECT 1 FROM platform_record_delete_plan already
            WHERE already.project_id=src.project_id AND already.database_id=src.database_id
              AND already.scope_id=src.scope_id AND already.operation_index<=src.operation_index
              AND already.collection_id={collection} AND already.record_id={id})"
    )
}

fn restrict_body(scope: &str) -> String {
    format!(
        r#"SELECT src.operation_index AS operation_index, src.depth AS depth, src.record_id AS record_id
           FROM platform_record_delete_plan src
           JOIN platform_collection_schema a ON {RELATION_ATTRIBUTE}
            AND coalesce(json_extract(a.definition,'$.onDelete'),'restrict') NOT IN ('cascade','setNull')
            AND coalesce(json_extract(a.definition,'$.relationType'),'oneToOne')<>'manyToMany'
            AND json_extract(a.definition,'$.twoWayKey') IS NOT NULL
            AND json_extract(a.definition,'$.relatedCollection') IS NOT NULL
            AND {INVERSE_STORES_KEY}
           JOIN platform_data_records peer
             ON peer.project_id=src.project_id AND peer.database_id=src.database_id
            AND peer.collection_id=json_extract(a.definition,'$.relatedCollection')
            AND peer.id<>src.record_id
            AND json_extract(peer.response, '$."' || json_extract(a.definition,'$.twoWayKey') || '"')=src.record_id
           WHERE {scope} AND {not_scalar}
           UNION ALL
           SELECT src.operation_index, src.depth, src.record_id
           FROM platform_record_delete_plan src
           JOIN platform_collection_schema a ON {RELATION_ATTRIBUTE}
            AND coalesce(json_extract(a.definition,'$.onDelete'),'restrict') NOT IN ('cascade','setNull')
            AND json_extract(a.definition,'$.relationType')='manyToMany'
            AND json_extract(a.definition,'$.side')='parent'
           JOIN platform_record_relations rel
             ON rel.project_id=src.project_id AND rel.database_id=src.database_id
            AND rel.parent_collection_id=src.collection_id
            AND rel.parent_key=json_extract(a.definition,'$.key')
            AND rel.parent_id=src.record_id
            AND rel.child_collection_id=json_extract(a.definition,'$.relatedCollection')
            AND rel.child_key=json_extract(a.definition,'$.twoWayKey')
           WHERE {scope} AND {not_junction}"#,
        not_scalar = not_planned("peer.collection_id", "peer.id"),
        not_junction = not_planned("rel.child_collection_id", "rel.child_id"),
    )
}
