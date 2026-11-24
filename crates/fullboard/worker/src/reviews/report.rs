//! Advisor reports and their insights.
//!
//! Reports arrive from an import or from the local deterministic engine. `POST /v1/reports` runs
//! the engine over the project schema and stores a `databaseAnalyzer` report with its insights,
//! including the `createIndex` CTA for each index finding. The rest of the surface lists, reads
//! and deletes reports, reads insights, and moves an insight between `active` and `dismissed`.

use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{
    Grant, collection, created, document, engine, invalid_parameter, no_content, optional_string, query, require_id,
    string_param,
};
use crate::{http, identifiers};

const INSIGHT_STATUSES: &[&str] = &["active", "dismissed"];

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

/// Runs the local database analyzer and stores its report with one insight per finding.
///
/// `databaseAnalyzer` is the only analyzer this deployment runs. The external analyzers keep the
/// reference report types but answer 501, because no Lighthouse or audit service is deployed.
pub(crate) async fn create(request: &mut Request, env: &Env, grant: &Grant) -> Result<Response> {
    let body = match super::json_body(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    let kind = match optional_string(&body, "type")? {
        Ok(Some(kind)) => kind,
        Ok(None) => "databaseAnalyzer".to_owned(),
        Err(response) => return Ok(response),
    };
    match kind.as_str() {
        "databaseAnalyzer" => (),
        "lighthouse" | "audit" => {
            return http::error(
                501,
                "general_service_unsupported",
                "Lighthouse and audit reports need an external analyzer, which is not deployed here.",
            );
        }
        _ => return invalid_parameter("type", "Value must be one of: lighthouse, audit, databaseAnalyzer"),
    }
    let title = match optional_string(&body, "title")? {
        Ok(Some(title)) if !title.is_empty() && title.len() <= 512 => title,
        Ok(None) => "Database analysis".to_owned(),
        Ok(Some(_)) => return invalid_parameter("title", "Value must be between 1 and 512 characters"),
        Err(response) => return Ok(response),
    };
    let target_type = match optional_string(&body, "targetType")? {
        Ok(Some(target)) if !target.is_empty() && target.len() <= 64 => target,
        Ok(None) => "databases".to_owned(),
        Ok(Some(_)) => return invalid_parameter("targetType", "Value must be between 1 and 64 characters"),
        Err(response) => return Ok(response),
    };
    let target = match optional_string(&body, "target")? {
        Ok(Some(target)) if !target.is_empty() && target.len() <= 2048 => target,
        Ok(None) => grant.project.clone(),
        Ok(Some(_)) => return invalid_parameter("target", "Value must be between 1 and 2048 characters"),
        Err(response) => return Ok(response),
    };
    let requested_categories = match category_list(&body)? {
        Ok(categories) => categories,
        Err(response) => return Ok(response),
    };

    let db = env.d1("PLATFORM")?;
    let analysis = engine::analyze(&db, &grant.project).await?;
    let categories = requested_categories.unwrap_or_else(|| analysis.categories.clone());
    let now = query::now()?;
    let id = identifiers::unique()?;
    db.prepare(
        "INSERT INTO platform_reports
            (project_id, id, app_id, type, title, summary, target_type, target, categories,
             analyzed_at, created_at, updated_at)
         VALUES (?1, ?2, '', ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?9)",
    )
    .bind_refs([
        &D1Type::Text(&grant.project),
        &D1Type::Text(&id),
        &D1Type::Text(&kind),
        &D1Type::Text(&title),
        &D1Type::Text(&analysis.summary),
        &D1Type::Text(&target_type),
        &D1Type::Text(&target),
        &D1Type::Text(&serde_json::to_string(&categories)?),
        &D1Type::Text(&now),
    ])?
    .run()
    .await?;
    let sequence = db
        .prepare("SELECT sequence FROM platform_reports WHERE project_id=?1 AND id=?2")
        .bind_refs([&D1Type::Text(&grant.project), &D1Type::Text(&id)])?
        .first::<i64>(Some("sequence"))
        .await?
        .ok_or_else(|| worker::Error::RustError("report disappeared after insert".to_owned()))?;

    let mut insights = Vec::with_capacity(analysis.findings.len());
    let mut statements = Vec::with_capacity(analysis.findings.len());
    for finding in &analysis.findings {
        let insight_id = identifiers::unique()?;
        let ctas = finding.cta.iter().cloned().collect::<Vec<Value>>();
        statements.push(
            db.prepare(
                "INSERT INTO platform_insights
                    (project_id, id, report_id, report_sequence, type, severity, status,
                     resource_type, resource_id, parent_resource_type, parent_resource_id,
                     title, summary, ctas, analyzed_at, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'active', ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?14, ?14)",
            )
            .bind_refs([
                &D1Type::Text(&grant.project),
                &D1Type::Text(&insight_id),
                &D1Type::Text(&id),
                &D1Type::Real(sequence as f64),
                &D1Type::Text(finding.insight_type),
                &D1Type::Text(finding.insight_severity()),
                &D1Type::Text(finding.resource_type),
                &D1Type::Text(&finding.resource_id),
                &D1Type::Text(finding.parent_resource_type),
                &D1Type::Text(&finding.parent_resource_id),
                &D1Type::Text(&finding.title),
                &D1Type::Text(&finding.body),
                &D1Type::Text(&serde_json::to_string(&ctas)?),
                &D1Type::Text(&now),
            ])?,
        );
        insights.push(json!({
            "$id": insight_id,
            "$createdAt": now,
            "$updatedAt": now,
            "reportId": id,
            "type": finding.insight_type,
            "severity": finding.insight_severity(),
            "status": "active",
            "resourceType": finding.resource_type,
            "resourceId": finding.resource_id,
            "parentResourceType": finding.parent_resource_type,
            "parentResourceId": finding.parent_resource_id,
            "title": finding.title,
            "summary": finding.body,
            "ctas": ctas,
            "analyzedAt": now,
            "dismissedAt": null,
            "dismissedBy": "",
        }));
    }
    if !statements.is_empty() {
        db.batch(statements).await?;
    }

    created(json!({
        "$id": id,
        "$createdAt": now,
        "$updatedAt": now,
        "appId": "",
        "type": kind,
        "title": title,
        "summary": analysis.summary,
        "targetType": target_type,
        "target": target,
        "categories": categories,
        "insights": insights,
        "analyzedAt": now,
    }))
}

fn category_list(
    body: &Map<String, Value>,
) -> Result<std::result::Result<Option<Vec<String>>, Response>> {
    let Some(value) = body.get("categories").filter(|value| !value.is_null()) else {
        return Ok(Ok(None));
    };
    let Some(entries) = value.as_array().filter(|entries| entries.len() <= 16) else {
        return Ok(Err(invalid_parameter("categories", "Value must be an array of at most 16 strings")?));
    };
    let mut categories = Vec::with_capacity(entries.len());
    for entry in entries {
        let Some(category) = entry.as_str().filter(|category| !category.is_empty() && category.len() <= 64) else {
            return Ok(Err(invalid_parameter("categories", "Each category must be between 1 and 64 characters")?));
        };
        if !categories.iter().any(|value: &String| value == category) {
            categories.push(category.to_owned());
        }
    }
    Ok(Ok(Some(categories)))
}

/// Moves an Advisor insight between `active` and `dismissed`. Dismissing records the actor and
/// time; reactivating clears both.
pub(crate) async fn update_insight_status(
    request: &mut Request,
    env: &Env,
    grant: &Grant,
    raw_report: &str,
    raw_insight: &str,
) -> Result<Response> {
    let report_id = match require_id("reportId", raw_report)? {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let insight_id = match require_id("insightId", raw_insight)? {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let body = match super::json_body(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    let status = match string_param(request, &body, "status")? {
        Ok(status) => status,
        Err(response) => return Ok(response),
    };
    if !INSIGHT_STATUSES.contains(&status.as_str()) {
        return invalid_parameter("status", "Value must be one of: active, dismissed");
    }
    let db = env.d1("PLATFORM")?;
    let Some(report) = find(&db, &grant.project, &report_id).await? else {
        return report_missing();
    };
    let insight = db
        .prepare(
            "SELECT response FROM platform_insight_catalog
             WHERE project_id=?1 AND cursor_key=?2 AND report_sequence=?3",
        )
        .bind_refs([
            &D1Type::Text(&grant.project),
            &D1Type::Text(&insight_id),
            &D1Type::Real(report.sequence as f64),
        ])?
        .first::<String>(Some("response"))
        .await?;
    let Some(insight) = insight else {
        return http::error(404, "insight_not_found", "Insight with the requested ID could not be found.");
    };
    let now = query::now()?;
    let dismissed = status == "dismissed";
    let dismissed_at = if dismissed { D1Type::Text(&now) } else { D1Type::Null };
    let dismissed_by = if dismissed { grant.actor.as_str() } else { "" };
    db.prepare(
        "UPDATE platform_insights
         SET status=?3, dismissed_at=?4, dismissed_by=?5, updated_at=?6
         WHERE project_id=?1 AND id=?2",
    )
    .bind_refs([
        &D1Type::Text(&grant.project),
        &D1Type::Text(&insight_id),
        &D1Type::Text(&status),
        &dismissed_at,
        &D1Type::Text(dismissed_by),
        &D1Type::Text(&now),
    ])?
    .run()
    .await?;

    let mut model: Map<String, Value> = serde_json::from_str(&insight)?;
    model.insert("status".to_owned(), Value::String(status));
    model.insert("dismissedAt".to_owned(), if dismissed { Value::String(now.clone()) } else { Value::Null });
    model.insert(
        "dismissedBy".to_owned(),
        Value::String(if dismissed { grant.actor.clone() } else { String::new() }),
    );
    model.insert("$updatedAt".to_owned(), Value::String(now));
    document(model)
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
