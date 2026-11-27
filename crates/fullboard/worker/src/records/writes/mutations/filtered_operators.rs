use serde::Deserialize;
use serde_json::{Map, Value};
use worker::{
    Response, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use super::{FilteredWrite, Selection};
use crate::{
    http,
    records::writes::{Target, schema},
};

const NOW_MS: &str = "CAST(unixepoch('subsec')*1000 AS INTEGER)";

// Capture and verification use the same ordered selection, including authorization.
const LIVE_ROWS: &str = "
    SELECT chosen.position,chosen.id,chosen.response,r.mutation_token
    FROM chosen JOIN platform_data_records r
      ON (r.project_id,r.database_id,r.collection_id,r.id)=(?1,?2,?3,chosen.id)";

#[derive(Deserialize)]
struct OperatorRow {
    position: u64,
    id: String,
    response: String,
}

impl Target<'_> {
    pub(super) async fn prepare_operator_run(
        &self,
        selection: &Selection<'_>,
        write: &FilteredWrite<'_, '_>,
        token: &str,
    ) -> Result<Option<Response>> {
        let result = self.capture_and_resolve_operators(selection, write, token).await;
        if !matches!(result, Ok(None)) {
            forget(self.db, self.args[0], token).await;
        }
        result
    }

    async fn capture_and_resolve_operators(
        &self,
        selection: &Selection<'_>,
        write: &FilteredWrite<'_, '_>,
        token: &str,
    ) -> Result<Option<Response>> {
        let project = self.args[0];
        let register = self.db.prepare(format!(
            "INSERT INTO platform_record_operator_runs(token,project_id,expires_at_ms) VALUES(?1,?2,{NOW_MS}+600000)",
        )).bind_refs([token,project].map(D1Type::Text).iter())?;
        let capture = self
            .db
            .prepare(format!(
                "WITH chosen AS MATERIALIZED ({})
             INSERT INTO platform_record_operator_rows(token,phase,position,id,response,mutation_token)
             SELECT ?6,0,position,id,response,mutation_token FROM ({LIVE_ROWS})",
                selection.sql
            ))
            .bind_refs(selection.args.iter())?;
        self.db.batch(vec![register, capture]).await?;

        let page = self.db.prepare(
            "WITH page AS MATERIALIZED (
                SELECT position,id,response FROM platform_record_operator_rows
                WHERE token=?1 AND phase=0 AND position>=?2 ORDER BY position LIMIT 128
             ), sizes AS (
                SELECT *,sum(length(CAST(response AS BLOB))) OVER(ORDER BY position) AS bytes FROM page
             )
             SELECT position,id,response FROM sizes WHERE bytes<=4000000 ORDER BY position",
        );
        let stage = self.db.prepare(
            "INSERT INTO platform_record_operator_rows(token,phase,position,id,response)
             SELECT token,1,position,id,?4 FROM platform_record_operator_rows
             WHERE token=?1 AND phase=0 AND position=?2
               AND EXISTS(SELECT 1 FROM platform_record_operator_runs WHERE token=?1 AND project_id=?3)",
        );
        let mut next = 0;
        loop {
            let rows = page
                .bind_refs([D1Type::Text(token), D1Type::Real(next as f64)].iter())?
                .all()
                .await?
                .results::<OperatorRow>()?;
            if rows.is_empty() {
                return Ok(None);
            }
            let mut statements = Vec::with_capacity(rows.len());
            let mut bytes = 0;
            for row in rows {
                next = row.position + 1;
                let mut document: Map<String, Value> = serde_json::from_str(&row.response)?;
                let mut patch = write.updates.clone();
                if let Err(problem) = schema::apply_bulk_operators(
                    self.family,
                    &write.schema.attributes,
                    &mut patch,
                    &document,
                    write.now,
                ) {
                    return problem.response(self.item()).map(Some);
                }
                let permissions = patch.remove("$permissions");
                if let Err(problem) =
                    schema::validate_fields(self.family, &write.schema.attributes, &mut patch, Some(&document), true)
                {
                    return problem.response(self.item()).map(Some);
                }
                if let Some(permissions) = permissions {
                    patch.insert("$permissions".to_owned(), permissions);
                }
                document.extend(patch);
                let response = serde_json::to_string(&document)?;
                if response.len() + project.len() + row.id.len() + token.len() + 512 > 2_000_000 {
                    return http::error(413, "general_payload_too_large", "Record exceeds D1's row size limit.")
                        .map(Some);
                }
                if bytes + response.len() > 4_000_000 && !statements.is_empty() {
                    self.db.batch(std::mem::take(&mut statements)).await?;
                    bytes = 0;
                }
                bytes += response.len();
                statements.push(
                    stage.bind_refs(
                        [
                            D1Type::Text(token),
                            D1Type::Real(row.position as f64),
                            D1Type::Text(project),
                            D1Type::Text(&response),
                        ]
                        .iter(),
                    )?,
                );
            }
            self.db.batch(statements).await?;
        }
    }
}

pub(super) fn verify(db: &D1Database, selection: &Selection<'_>) -> Result<D1PreparedStatement> {
    db.prepare(format!(
        "WITH chosen AS MATERIALIZED ({}), live AS MATERIALIZED ({LIVE_ROWS}),
           captured AS MATERIALIZED (
             SELECT position,id,response,mutation_token FROM platform_record_operator_rows WHERE token=?6 AND phase=0
           )
         UPDATE platform_record_operator_runs SET verified=1
         WHERE token=?6 AND project_id=?1 AND expires_at_ms>={NOW_MS} AND verified=0
           AND (SELECT count(*) FROM captured)=(SELECT count(*) FROM live)
           AND (SELECT count(*) FROM captured)=(
                SELECT count(*) FROM platform_record_operator_rows WHERE token=?6 AND phase=1)
           AND NOT EXISTS(
                SELECT 1 FROM live LEFT JOIN captured snapshot USING(position)
                WHERE snapshot.position IS NULL OR snapshot.id<>live.id OR snapshot.response<>live.response
                   OR snapshot.mutation_token IS NOT live.mutation_token)
         RETURNING verified",
        selection.sql
    ))
    .bind_refs(selection.args.iter())
}

/// Publishes the resolved rows with the captured row each one replaces: the write
/// below only replaces a stored row that still holds that response and token.
pub(super) fn publish_rows(db: &D1Database, project: &str, token: &str) -> Result<D1PreparedStatement> {
    db.prepare(
        "INSERT INTO platform_record_batch(token,position,id,response,previous,previous_token)
         SELECT r.token,r.position,r.id,r.response,captured.response,captured.mutation_token
         FROM platform_record_operator_runs m
         JOIN platform_record_operator_rows r USING(token)
         JOIN platform_record_operator_rows captured
           ON captured.token=r.token AND captured.phase=0 AND captured.position=r.position
         WHERE m.token=?1 AND m.project_id=?2 AND m.verified=1 AND r.phase=1",
    )
    .bind_refs([token, project].map(D1Type::Text).iter())
}

pub(super) async fn forget(db: &D1Database, project: &str, token: &str) {
    let cleanup = async { cleanup(db, project, token)?.run().await };
    if let Err(error) = cleanup.await {
        worker::console_error!("Failed to remove a filtered operator run: {error}");
    }
}

pub(super) fn cleanup(db: &D1Database, project: &str, token: &str) -> Result<D1PreparedStatement> {
    db.prepare("DELETE FROM platform_record_operator_runs WHERE token=?1 AND project_id=?2")
        .bind_refs([token, project].map(D1Type::Text).iter())
}

pub(in crate::records) async fn prune(db: &D1Database) -> Result<()> {
    db.prepare(format!(
        "DELETE FROM platform_record_operator_runs WHERE token IN (
           SELECT token FROM platform_record_operator_runs WHERE expires_at_ms<{NOW_MS} ORDER BY expires_at_ms LIMIT 32)"
    )).run().await.map(|_| ())
}
