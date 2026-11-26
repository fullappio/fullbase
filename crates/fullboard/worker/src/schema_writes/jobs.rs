use serde::Deserialize;
use serde_json::{Map, Value};
use worker::{
    Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

#[derive(Deserialize)]
struct Job {
    project_id: String,
    database_id: String,
    collection_id: String,
    kind: String,
    key: String,
    action: String,
    tables: u8,
    definition: Option<String>,
}

#[derive(Deserialize)]
struct Pending {
    pending: u8,
}

const SOURCE: &str = "SELECT 1 FROM platform_schema_jobs j
    JOIN platform_collection_schema s ON s.project_id = j.project_id AND s.database_id = j.database_id
        AND s.collection_id = j.collection_id AND s.kind = j.kind AND s.key = j.key
    WHERE j.id = ?1 AND j.project_id = ?2 AND j.database_id = ?3 AND j.collection_id = ?4
      AND j.kind = ?5 AND j.key = ?6 AND s.mutation_token = j.id";
const ADDRESS: &str = "project_id = ?2 AND database_id = ?3 AND collection_id = ?4";
const ENTRY: &str = "project_id = ?2 AND database_id = ?3 AND collection_id = ?4 AND kind = ?5 AND key = ?6";

// The fingerprint uses the index's ordered components. Rows with any null
// component are distinct. Integer-valued doubles compare as integers.
const DUPLICATE: &str = "
    SELECT 1 FROM (
        SELECT (
            SELECT json_group_array(
                CASE WHEN p.prefix > 0 AND typeof(p.component) = 'text' THEN substr(p.component, 1, p.prefix)
                     WHEN typeof(p.component) = 'real' AND p.component = CAST(p.component AS INTEGER)
                          THEN CAST(p.component AS INTEGER)
                     ELSE p.component END)
            FROM (
                SELECT json_extract(r.response, '$.' || json_quote(a.value)) AS component,
                       json_extract(s.definition, '$.lengths[' || a.key || ']') AS prefix
                FROM json_each(s.definition, '$.attributes') a
            ) p
        ) AS fingerprint
        FROM platform_data_records r
        WHERE r.project_id = ?2 AND r.database_id = ?3 AND r.collection_id = ?4
          AND NOT EXISTS (SELECT 1 FROM json_each(s.definition, '$.attributes') a
                          WHERE json_extract(r.response, '$.' || json_quote(a.value)) IS NULL)
        GROUP BY fingerprint HAVING count(*) > 1 LIMIT 1
    )";

struct Relationship {
    related: String,
    two_way: bool,
    two_way_key: String,
    side: String,
    many_to_many: bool,
}

pub(super) async fn apply(db: &D1Database, id: &str) -> Result<bool> {
    let id_value = D1Type::Text(id);
    let job = db
        .prepare(
            "SELECT j.project_id, j.database_id, j.collection_id, j.kind, j.key, j.action, j.tables,
                s.definition
         FROM platform_schema_jobs j
         LEFT JOIN platform_collection_schema s
           ON s.project_id = j.project_id AND s.database_id = j.database_id
          AND s.collection_id = j.collection_id AND s.kind = j.kind AND s.key = j.key
         WHERE j.id = ?1",
        )
        .bind_refs([&id_value])?
        .first::<Job>(None)
        .await?;
    let Some(job) = job else {
        return Ok(false);
    };
    let is_fulltext = job.kind == "index" && fulltext_definition(&job.definition);
    if job.action == "delete" && job.kind == "attribute" {
        let definition = job.definition.as_deref().map(relationship).transpose()?.flatten();
        if let Some(definition) = definition {
            return apply_relationship(db, id, &job, &definition).await;
        }
    }
    let path = super::json_path(&job.key);
    let args =
        [id, &job.project_id, &job.database_id, &job.collection_id, &job.kind, &job.key, &path].map(D1Type::Text);
    let deleting = job.action == "delete";
    let mut statements = Vec::new();
    let remaining = if deleting { "json_type(response, ?7) IS NOT NULL" } else { "json_type(response, ?7) IS NULL" };
    let settled = if job.kind == "attribute" {
        format!("NOT EXISTS (SELECT 1 FROM platform_data_records WHERE {ADDRESS} AND {remaining})")
    } else if is_fulltext && !deleting {
        format!(
            "?7 IS NOT NULL AND NOT EXISTS ({}) AND NOT EXISTS (
               SELECT 1 FROM platform_record_search_index
               WHERE project_id=?2 AND database_id=?3 AND collection_id=?4 AND indexed=0 LIMIT 1)",
            fulltext_missing()
        )
    } else {
        "?7 IS NOT NULL".to_owned()
    };
    if job.kind == "attribute" {
        let update = if deleting {
            "json_remove(response, ?7)".to_owned()
        } else {
            format!(
                "json_set(response, ?7, json(coalesce((
                SELECT definition -> '$.default' FROM platform_collection_schema WHERE {ENTRY}
            ), 'null')))"
            )
        };
        statements.push(
            db.prepare(format!(
                "UPDATE platform_data_records SET response = {update}
             WHERE rowid IN (SELECT rowid FROM platform_data_records
                              WHERE {ADDRESS} AND {remaining} ORDER BY rowid LIMIT 256)
               AND EXISTS ({SOURCE})",
            ))
            .bind_refs(args.iter())?,
        );
    }
    if is_fulltext && !deleting {
        // Bounded backfill: at most 500 (record, attribute) rows per job run.
        // The job stays queued until the missing-row and pending-index checks
        // are empty, so a large collection is filled across several Cron ticks.
        statements.push(db.prepare(fulltext_insert()).bind_refs(args[..6].iter())?);
        statements.push(db.prepare(fulltext_index()).bind_refs(args[..4].iter())?);
        statements.push(db.prepare(fulltext_mark()).bind_refs(args[..4].iter())?);
    }
    if deleting {
        if job.kind == "attribute" {
            statements.extend(prune_indexes(db, &args, &settled)?);
        }
        statements.push(
            db.prepare(format!(
                "DELETE FROM platform_collection_schema
                 WHERE {ENTRY} AND mutation_token = ?1 AND EXISTS ({SOURCE}) AND ({settled})",
            ))
            .bind_refs(args.iter())?,
        );
    } else {
        let failure = if job.kind == "index" {
            format!("json_extract(s.definition, '$.type') = 'unique' AND EXISTS ({DUPLICATE})")
        } else {
            "0".to_owned()
        };
        statements.push(db.prepare(format!(
            r#"WITH outcome AS MATERIALIZED (
                 SELECT CASE WHEN {failure} THEN 'failed' ELSE 'available' END AS status
                 FROM platform_collection_schema s
                 WHERE s.project_id = ?2 AND s.database_id = ?3 AND s.collection_id = ?4 AND s.kind = ?5 AND s.key = ?6
                   AND s.mutation_token = ?1 AND EXISTS ({SOURCE}) AND ({settled})
             )
             UPDATE platform_collection_schema SET
                definition = json_set(definition, '$.status', (SELECT status FROM outcome),
                    '$."$updatedAt"', strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
                    '$.error', CASE WHEN (SELECT status FROM outcome) = 'failed' THEN 'Duplicate values violate the unique index.' ELSE '' END),
                validation = CASE WHEN validation IS NOT NULL THEN json_set(validation, '$.status', (SELECT status FROM outcome)) END
             WHERE {ENTRY} AND mutation_token = ?1 AND EXISTS (SELECT 1 FROM outcome)"#,
        )).bind_refs(args.iter())?);
        let (collection_group, group, item) = match (job.tables != 0, job.kind.as_str()) {
            (true, "attribute") => ("tables", "columns", "column"),
            (false, "attribute") => ("collections", "attributes", "attribute"),
            (true, _) => ("tables", "indexes", "index"),
            (false, _) => ("collections", "indexes", "index"),
        };
        let event = format!(
            "databases.{}.{collection_group}.{}.{group}.{}.update",
            job.database_id, job.collection_id, job.key
        );
        let resource = format!(
            "database/{}/{}/{}/{item}/{}",
            job.database_id,
            if job.tables != 0 { "table" } else { "collection" },
            job.collection_id,
            job.key
        );
        let payload = if job.tables != 0 && job.kind == "index" {
            "json_set(json_remove(definition, '$.attributes'), '$.columns', json(definition -> '$.attributes'))"
        } else {
            "definition"
        };
        statements.push(
            db.prepare(format!(
            "INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
             SELECT ?2, '', ?8, '', ?9, {payload}, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             FROM platform_collection_schema
             WHERE {ENTRY} AND mutation_token = ?1 AND EXISTS ({SOURCE}) AND ({settled})",
        ))
            .bind_refs(args.iter().chain([&D1Type::Text(&event), &D1Type::Text(&resource)]))?,
        );
    }
    statements.push(
        db.prepare(format!(
            "DELETE FROM platform_schema_jobs WHERE id = ?1 AND (NOT EXISTS ({SOURCE}) OR ({settled}))"
        ))
        .bind_refs(args.iter())?,
    );
    statements.push(
        db.prepare("SELECT EXISTS (SELECT 1 FROM platform_schema_jobs WHERE id = ?1) AS pending")
            .bind_refs([&id_value])?,
    );
    let results = db.batch(statements).await?;
    let pending = results
        .last()
        .ok_or_else(super::missing_result)?
        .results::<Pending>()?
        .pop()
        .ok_or_else(super::missing_result)?;
    Ok(pending.pending != 0)
}

// When a deleted attribute settles, the reference worker (`Workers/Databases::deleteAttribute`)
// splices it out of every index of the collection, with the length and order at its position.
// An index left without attributes is deleted; one left identical (attributes and orders) to
// another index of the collection is deleted too. An earlier index (by position) that this
// deletion also reshaped counts with its new shape, a later one with its old shape, as in the
// reference's in-place loop.
fn prune_indexes(db: &D1Database, args: &[D1Type<'_>; 7], settled: &str) -> Result<Vec<D1PreparedStatement>> {
    let pruned = |alias: &str| {
        format!(
            "CASE WHEN EXISTS (SELECT 1 FROM json_each({alias}.definition, '$.attributes') a WHERE a.value = ?6)
             THEN (SELECT json_remove({alias}.definition, '$.attributes[' || p.at || ']', '$.lengths[' || p.at || ']',
                       '$.orders[' || p.at || ']')
                   FROM (SELECT min(CAST(a.key AS INTEGER)) AS at FROM json_each({alias}.definition, '$.attributes') a
                         WHERE a.value = ?6) p)
             ELSE {alias}.definition END"
        )
    };
    let (mine, theirs) = (pruned("i"), pruned("other"));
    let guard = format!("EXISTS ({SOURCE}) AND ({settled})");
    let affected =
        "kind = 'index' AND EXISTS (SELECT 1 FROM json_each(definition, '$.attributes') a WHERE a.value = ?6)";
    Ok(vec![
        db.prepare(format!(
            "DELETE FROM platform_collection_schema WHERE rowid IN (
               SELECT i.rowid FROM platform_collection_schema i
               WHERE i.project_id = ?2 AND i.database_id = ?3 AND i.collection_id = ?4 AND i.kind = 'index'
                 AND EXISTS (SELECT 1 FROM json_each(i.definition, '$.attributes') a WHERE a.value = ?6)
                 AND json_array_length(i.definition, '$.attributes') > 1
                 AND EXISTS (
                   SELECT 1 FROM platform_collection_schema other
                   WHERE other.project_id = ?2 AND other.database_id = ?3 AND other.collection_id = ?4
                     AND other.kind = 'index' AND other.key <> i.key
                     AND (other.position < i.position
                          OR NOT EXISTS (SELECT 1 FROM json_each(other.definition, '$.attributes') a WHERE a.value = ?6))
                     AND ({theirs}) -> '$.attributes' = ({mine}) -> '$.attributes'
                     AND coalesce(({theirs}) -> '$.orders', '[]') = coalesce(({mine}) -> '$.orders', '[]')))
             AND {guard}"
        ))
        .bind_refs(args.iter())?,
        db.prepare(format!(
            "UPDATE platform_collection_schema AS i SET definition = {mine}
             WHERE {ADDRESS} AND {affected} AND {guard}"
        ))
        .bind_refs(args.iter())?,
        db.prepare(format!(
            "DELETE FROM platform_collection_schema
             WHERE {ADDRESS} AND kind = 'index' AND json_array_length(definition, '$.attributes') = 0 AND {guard}"
        ))
        .bind_refs(args.iter())?,
    ])
}

// The reference controller rejects an attribute that an index of its own
// collection still references; indexes of the related collection are not
// checked, so an inverse-side index keeps dangling metadata, as in PHP.
fn relationship(definition: &str) -> Result<Option<Relationship>> {
    let definition: Map<String, Value> = serde_json::from_str(definition)?;
    if definition.get("type").and_then(Value::as_str) != Some("relationship") {
        return Ok(None);
    }
    let related = definition.get("relatedCollection").and_then(Value::as_str).unwrap_or_default();
    let two_way = definition.get("twoWay").and_then(Value::as_bool).unwrap_or(false);
    let two_way_key = definition.get("twoWayKey").and_then(Value::as_str).unwrap_or_default();
    if related.is_empty() || (two_way && two_way_key.is_empty()) {
        return Ok(None);
    }
    Ok(Some(Relationship {
        related: related.to_owned(),
        two_way,
        two_way_key: two_way_key.to_owned(),
        side: definition.get("side").and_then(Value::as_str).unwrap_or("parent").to_owned(),
        many_to_many: definition.get("relationType").and_then(Value::as_str) == Some("manyToMany"),
    }))
}

/// Remove one key from this side's rows, batch after batch, while its schema
/// row still carries the job token. Works for the requested and inverse sides.
fn remove_rows() -> String {
    format!(
        "UPDATE platform_data_records SET response = json_remove(response, ?7)
         WHERE rowid IN (SELECT rowid FROM platform_data_records
                          WHERE {ADDRESS} AND json_type(response, ?7) IS NOT NULL ORDER BY rowid LIMIT 256)
           AND EXISTS (SELECT 1 FROM platform_collection_schema s
                        WHERE s.project_id = ?2 AND s.database_id = ?3 AND s.collection_id = ?4
                          AND s.kind = ?5 AND s.key = ?6 AND s.mutation_token = ?1)"
    )
}

/// Delete one side's schema row once neither its key nor the other side's key
/// remains in the rows. `?8` is the other collection and `?9` its JSON path.
fn settle_schema(two_way: bool) -> String {
    let mut sql = format!(
        "DELETE FROM platform_collection_schema
         WHERE {ENTRY} AND mutation_token = ?1
           AND NOT EXISTS (SELECT 1 FROM platform_data_records r
                            WHERE r.project_id = ?2 AND r.database_id = ?3 AND r.collection_id = ?4
                              AND json_type(r.response, ?7) IS NOT NULL)"
    );
    if two_way {
        sql.push_str(
            " AND NOT EXISTS (SELECT 1 FROM platform_data_records r
                               WHERE r.project_id = ?2 AND r.database_id = ?3 AND r.collection_id = ?8
                                 AND json_type(r.response, ?9) IS NOT NULL)",
        );
    }
    sql
}

fn settle_job(two_way: bool) -> String {
    let mut settled = format!(
        "NOT EXISTS (SELECT 1 FROM platform_data_records r
                      WHERE r.project_id = ?2 AND r.database_id = ?3 AND r.collection_id = ?4
                        AND json_type(r.response, ?7) IS NOT NULL)"
    );
    if two_way {
        settled.push_str(
            " AND NOT EXISTS (SELECT 1 FROM platform_data_records r
                               WHERE r.project_id = ?2 AND r.database_id = ?3 AND r.collection_id = ?8
                                 AND json_type(r.response, ?9) IS NOT NULL)",
        );
    }
    format!("DELETE FROM platform_schema_jobs WHERE id = ?1 AND (NOT EXISTS ({SOURCE}) OR ({settled}))")
}

/// Delete the `manyToMany` junction rows of the requested pair and, when
/// two-way, of the inverse pair. Each pair matches on the column its `side`
/// occupies in `platform_record_relations`.
fn junctions(job: &Job, relationship: &Relationship) -> (String, Vec<String>) {
    let requested = (job.collection_id.clone(), job.key.clone());
    let inverse = (relationship.related.clone(), relationship.two_way_key.clone());
    let (parent, child) = if relationship.side == "parent" {
        (Some(requested), relationship.two_way.then_some(inverse))
    } else {
        (relationship.two_way.then_some(inverse), Some(requested))
    };
    let mut values = vec![job.project_id.clone(), job.database_id.clone()];
    let mut clauses = Vec::new();
    for (column, pair) in [("parent", parent), ("child", child)] {
        let Some((collection, key)) = pair else {
            continue;
        };
        let collection_parameter = values.len() + 1;
        let key_parameter = values.len() + 2;
        clauses.push(format!("({column}_collection_id=?{collection_parameter} AND {column}_key=?{key_parameter})"));
        values.push(collection);
        values.push(key);
    }
    let sql = format!(
        "DELETE FROM platform_record_relations WHERE project_id=?1 AND database_id=?2 AND ({})",
        clauses.join(" OR ")
    );
    (sql, values)
}

async fn apply_relationship(db: &D1Database, id: &str, job: &Job, relationship: &Relationship) -> Result<bool> {
    let path = super::json_path(&job.key);
    let args =
        [id, &job.project_id, &job.database_id, &job.collection_id, &job.kind, &job.key, &path].map(D1Type::Text);
    let inverse_path = super::json_path(&relationship.two_way_key);
    let inverse_args = [
        id,
        &job.project_id,
        &job.database_id,
        &relationship.related,
        &job.kind,
        &relationship.two_way_key,
        &inverse_path,
    ]
    .map(D1Type::Text);
    let mut statements: Vec<D1PreparedStatement> = Vec::new();
    statements.push(db.prepare(remove_rows()).bind_refs(args.iter())?);
    if relationship.two_way {
        statements.push(db.prepare(remove_rows()).bind_refs(inverse_args.iter())?);
    }
    if relationship.many_to_many {
        let (sql, values) = junctions(job, relationship);
        let bindings = values.iter().map(|value| D1Type::Text(value.as_str())).collect::<Vec<_>>();
        statements.push(db.prepare(sql).bind_refs(bindings.iter())?);
    }
    if relationship.two_way {
        let related = D1Type::Text(&relationship.related);
        let inverse_key_path = D1Type::Text(&inverse_path);
        statements.push(db.prepare(settle_schema(true)).bind_refs(args.iter().chain([&related, &inverse_key_path]))?);
        let collection = D1Type::Text(&job.collection_id);
        let key_path = D1Type::Text(&path);
        statements
            .push(db.prepare(settle_schema(true)).bind_refs(inverse_args.iter().chain([&collection, &key_path]))?);
        statements.push(db.prepare(settle_job(true)).bind_refs(args.iter().chain([&related, &inverse_key_path]))?);
    } else {
        statements.push(db.prepare(settle_schema(false)).bind_refs(args.iter())?);
        statements.push(db.prepare(settle_job(false)).bind_refs(args.iter())?);
    }
    statements.push(
        db.prepare("SELECT EXISTS (SELECT 1 FROM platform_schema_jobs WHERE id = ?1) AS pending")
            .bind_refs([&D1Type::Text(id)])?,
    );
    let results = db.batch(statements).await?;
    let pending = results
        .last()
        .ok_or_else(super::missing_result)?
        .results::<Pending>()?
        .pop()
        .ok_or_else(super::missing_result)?;
    Ok(pending.pending != 0)
}

fn fulltext_definition(definition: &Option<String>) -> bool {
    definition
        .as_deref()
        .and_then(|definition| serde_json::from_str::<Map<String, Value>>(definition).ok())
        .and_then(|definition| definition.get("type").and_then(Value::as_str).map(|kind| kind == "fulltext"))
        .unwrap_or(false)
}

/// The first record/attribute pair of the index that has no mapping row yet.
/// `?1` is the job mutation token, `?2..?4` the collection, `?5` kind and `?6`
/// index key, matching the job args.
fn fulltext_missing() -> &'static str {
    r#"SELECT 1 FROM platform_data_records r,
            platform_collection_schema s,
            json_each(json_extract(s.definition, '$.attributes')) attr
     WHERE s.project_id=?2 AND s.database_id=?3 AND s.collection_id=?4
       AND s.kind=?5 AND s.key=?6 AND s.mutation_token=?1
       AND r.project_id=?2 AND r.database_id=?3 AND r.collection_id=?4
       AND NOT EXISTS (
           SELECT 1 FROM platform_record_search_index m
           WHERE m.project_id=r.project_id AND m.database_id=r.database_id
             AND m.collection_id=r.collection_id AND m.record_id=r.id
             AND m.attribute=attr.value)
       AND json_type(r.response, '$."' || attr.value || '"')='text'
       AND json_extract(r.response, '$."' || attr.value || '"')<>''
     LIMIT 1"#
}

fn fulltext_insert() -> &'static str {
    r#"INSERT INTO platform_record_search_index
        (project_id, database_id, collection_id, record_id, attribute, terms, indexed)
     SELECT r.project_id, r.database_id, r.collection_id, r.id, attr.value,
            CAST(json_extract(r.response, '$."' || attr.value || '"') AS TEXT), 0
     FROM platform_data_records r,
          platform_collection_schema s,
          json_each(json_extract(s.definition, '$.attributes')) attr
     WHERE s.project_id=?2 AND s.database_id=?3 AND s.collection_id=?4
       AND s.kind=?5 AND s.key=?6 AND s.mutation_token=?1
       AND r.project_id=?2 AND r.database_id=?3 AND r.collection_id=?4
       AND NOT EXISTS (
           SELECT 1 FROM platform_record_search_index m
           WHERE m.project_id=r.project_id AND m.database_id=r.database_id
             AND m.collection_id=r.collection_id AND m.record_id=r.id
             AND m.attribute=attr.value)
       AND json_type(r.response, '$."' || attr.value || '"')='text'
       AND json_extract(r.response, '$."' || attr.value || '"')<>''
     ORDER BY r.rowid, attr.key
     LIMIT 500"#
}

fn fulltext_index() -> &'static str {
    r#"INSERT INTO platform_record_search (rowid, terms)
     SELECT search_rowid, terms FROM platform_record_search_index
     WHERE project_id=?2 AND database_id=?3 AND collection_id=?4 AND indexed=0
       AND search_rowid IN (
           SELECT search_rowid FROM platform_record_search_index
           WHERE project_id=?2 AND database_id=?3 AND collection_id=?4 AND indexed=0
           ORDER BY search_rowid LIMIT 500)"#
}

fn fulltext_mark() -> &'static str {
    r#"UPDATE platform_record_search_index SET indexed=1
     WHERE project_id=?2 AND database_id=?3 AND collection_id=?4 AND indexed=0
       AND search_rowid IN (
           SELECT search_rowid FROM platform_record_search_index
           WHERE project_id=?2 AND database_id=?3 AND collection_id=?4 AND indexed=0
           ORDER BY search_rowid LIMIT 500)"#
}
