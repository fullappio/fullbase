use serde::Deserialize;
use worker::{
    Result,
    d1::{D1Database, D1Type},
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

pub(super) async fn apply(db: &D1Database, id: &str) -> Result<bool> {
    let id_value = D1Type::Text(id);
    let job = db
        .prepare(
            "SELECT project_id, database_id, collection_id, kind, key, action, tables
         FROM platform_schema_jobs WHERE id = ?1",
        )
        .bind_refs([&id_value])?
        .first::<Job>(None)
        .await?;
    let Some(job) = job else {
        return Ok(false);
    };
    let path = super::json_path(&job.key);
    let args =
        [id, &job.project_id, &job.database_id, &job.collection_id, &job.kind, &job.key, &path].map(D1Type::Text);
    let deleting = job.action == "delete";
    let mut statements = Vec::new();
    let remaining = if deleting { "json_type(response, ?7) IS NOT NULL" } else { "json_type(response, ?7) IS NULL" };
    let settled = if job.kind == "attribute" {
        format!("NOT EXISTS (SELECT 1 FROM platform_data_records WHERE {ADDRESS} AND {remaining})")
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
    if deleting {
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
