//! Advisor reports and their insights.
//!
//! Reports are written by an import (or a future analyzer); the API lists, reads and deletes
//! them, and reads their insights. Nothing here produces an analysis.

use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{Grant, collection, document, no_content, query, require_id};
use crate::http;

const REPORT_FIELDS: &[query::Field] = &[
    query::Field { name: "appId", sql: "app_id", kind: query::Kind::Text },
    query::Field { name: "type", sql: "type", kind: query::Kind::Text },
    query::Field { name: "targetType", sql: "target_type", kind: query::Kind::Text },
    query::Field { name: "target", sql: "target", kind: query::Kind::Text },
    query::Field { name: "analyzedAt", sql: "analyzed_at", kind: query::Kind::Text },
];

const REPORTS: query::Source =
    query::Source { view: "platform_report_catalog", entity: "Report", fields: REPORT_FIELDS };

const INSIGHT_FIELDS: &[query::Field] = &[
    query::Field { name: "type", sql: "type", kind: query::Kind::Text },
    query::Field { name: "severity", sql: "severity", kind: query::Kind::Text },
    query::Field { name: "status", sql: "status", kind: query::Kind::Text },
    query::Field { name: "resourceType", sql: "resource_type", kind: query::Kind::Text },
    query::Field { name: "resourceId", sql: "resource_id", kind: query::Kind::Text },
    query::Field { name: "parentResourceType", sql: "parent_resource_type", kind: query::Kind::Text },
    query::Field { name: "parentResourceId", sql: "parent_resource_id", kind: query::Kind::Text },
    query::Field { name: "analyzedAt", sql: "analyzed_at", kind: query::Kind::Text },
    query::Field { name: "dismissedAt", sql: "dismissed_at", kind: query::Kind::Text },
    query::Field { name: "dismissedBy", sql: "dismissed_by", kind: query::Kind::Text },
];

const INSIGHTS: query::Source =
    query::Source { view: "platform_insight_catalog", entity: "Insight", fields: INSIGHT_FIELDS };

#[derive(Deserialize)]
struct ReportRow {
    id: String,
    sequence: i64,
    response: String,
}

async fn find(db: &D1Database, project: &str, id: &str) -> Result<Option<ReportRow>> {
    db.prepare(
        "SELECT cursor_key AS id, sequence, response FROM platform_report_catalog
         WHERE project_id=?1 AND cursor_key=?2",
    )
    .bind_refs([&D1Type::Text(project), &D1Type::Text(id)])?
    .first(None)
    .await
}

pub(crate) fn report_missing() -> Result<Response> {
    http::error(404, "report_not_found", "Report with the requested ID could not be found.")
}

pub(crate) async fn list(request: &mut Request, env: &Env, grant: &Grant) -> Result<Response> {
    let db = env.d1("PLATFORM")?;
    let page = match query::page(
        request,
        &db,
        &REPORTS,
        "project_id = ?1",
        &[D1Type::Text(&grant.project)],
        ("$sequence", false),
    )
    .await?
    {
        Ok(page) => page,
        Err(response) => return Ok(response),
    };
    let grouped = insights_for(&db, &grant.project, &page.sequences).await?;
    let reports: Vec<Value> = page
        .documents
        .into_iter()
        .zip(page.sequences)
        .map(|(mut report, sequence)| {
            report.insert("insights".to_owned(), Value::Array(grouped.get(&sequence).cloned().unwrap_or_default()));
            Value::Object(report)
        })
        .collect();
    document(json!({ "reports": reports, "total": page.total }))
}

pub(crate) async fn get(env: &Env, grant: &Grant, raw: &str) -> Result<Response> {
    let id = match require_id("reportId", raw)? {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let db = env.d1("PLATFORM")?;
    let Some(report) = find(&db, &grant.project, &id).await? else {
        return report_missing();
    };
    let mut model: Map<String, Value> = serde_json::from_str(&report.response)?;
    let grouped = insights_for(&db, &grant.project, &[report.sequence]).await?;
    model.insert("insights".to_owned(), Value::Array(grouped.get(&report.sequence).cloned().unwrap_or_default()));
    document(model)
}

pub(crate) async fn delete(env: &Env, grant: &Grant, raw: &str) -> Result<Response> {
    let id = match require_id("reportId", raw)? {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let db = env.d1("PLATFORM")?;
    let Some(report) = find(&db, &grant.project, &id).await? else {
        return report_missing();
    };
    let now = query::now()?;
    // Insights cascade with the report; the event lets realtime clients drop it.
    let delete = db
        .prepare("DELETE FROM platform_reports WHERE project_id=?1 AND id=?2 RETURNING id")
        .bind_refs([&D1Type::Text(&grant.project), &D1Type::Text(&report.id)])?;
    let outbox = db
        .prepare(
            "INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
             SELECT ?1, ?2, 'reports.' || ?3 || '.delete', 'report.delete', 'report/' || ?3, ?4, ?5
             WHERE EXISTS (SELECT 1 FROM platform_projects WHERE id=?1)",
        )
        .bind_refs([
            &D1Type::Text(&grant.project),
            &D1Type::Text(&grant.actor),
            &D1Type::Text(&report.id),
            &D1Type::Text(&report.response),
            &D1Type::Text(&now),
        ])?;
    let result = db.batch(vec![outbox, delete]).await?;
    let deleted = result.get(1).is_some_and(|rows| rows.results::<Value>().is_ok_and(|rows| !rows.is_empty()));
    if !deleted {
        return report_missing();
    }
    no_content()
}

pub(crate) async fn list_insights(request: &mut Request, env: &Env, grant: &Grant, raw: &str) -> Result<Response> {
    let id = match require_id("reportId", raw)? {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let db = env.d1("PLATFORM")?;
    let Some(report) = find(&db, &grant.project, &id).await? else {
        return report_missing();
    };
    let page = match query::page(
        request,
        &db,
        &INSIGHTS,
        "project_id = ?1 AND report_sequence = ?2",
        &[D1Type::Text(&grant.project), D1Type::Real(report.sequence as f64)],
        ("$sequence", false),
    )
    .await?
    {
        Ok(page) => page,
        Err(response) => return Ok(response),
    };
    collection("insights", page)
}

pub(crate) async fn get_insight(env: &Env, grant: &Grant, raw_report: &str, raw_insight: &str) -> Result<Response> {
    let report_id = match require_id("reportId", raw_report)? {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let insight_id = match require_id("insightId", raw_insight)? {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let db = env.d1("PLATFORM")?;
    let Some(report) = find(&db, &grant.project, &report_id).await? else {
        return report_missing();
    };
    let insight = db
        .prepare(
            "SELECT response FROM platform_insight_catalog
             WHERE project_id=?1 AND cursor_key=?2 AND report_sequence=?3",
        )
        .bind_refs([&D1Type::Text(&grant.project), &D1Type::Text(&insight_id), &D1Type::Real(report.sequence as f64)])?
        .first::<String>(Some("response"))
        .await?;
    let Some(insight) = insight else {
        return http::error(404, "insight_not_found", "Insight with the requested ID could not be found.");
    };
    document(serde_json::from_str::<Map<String, Value>>(&insight)?)
}

/// Insights of several reports, by report sequence, in document order.
async fn insights_for(
    db: &D1Database,
    project: &str,
    sequences: &[i64],
) -> Result<std::collections::HashMap<i64, Vec<Value>>> {
    let mut grouped: std::collections::HashMap<i64, Vec<Value>> = std::collections::HashMap::new();
    for chunk in sequences.chunks(50) {
        let mut sql = String::from(
            "SELECT sequence, report_sequence, response FROM platform_insight_catalog
             WHERE project_id=?1 AND report_sequence IN (",
        );
        let mut args = vec![D1Type::Text(project)];
        for (index, sequence) in chunk.iter().enumerate() {
            if index > 0 {
                sql.push(',');
            }
            sql.push_str(&format!("?{}", index + 2));
            args.push(D1Type::Real(*sequence as f64));
        }
        sql.push_str(") ORDER BY sequence ASC LIMIT 1000");
        for row in query::rows::<InsightRow>(db, &sql, &args).await? {
            grouped.entry(row.report_sequence).or_default().push(serde_json::from_str::<Value>(&row.response)?);
        }
    }
    Ok(grouped)
}

#[derive(Deserialize)]
struct InsightRow {
    report_sequence: i64,
    response: String,
}
