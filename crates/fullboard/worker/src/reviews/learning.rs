//! Repository learnings and pull-request findings.

use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{
    Grant, collection, document, invalid_parameter, no_content, optional_string, project_body, project_query, query,
    repository, require_id, string_param,
};
use crate::{http, identifiers};

const LEARNING_FIELDS: &[query::Field] = &[
    query::Field { name: "repositoryId", sql: "repository_id", kind: query::Kind::Text },
    query::Field { name: "author", sql: "author", kind: query::Kind::Text },
];

const LEARNINGS: query::Source =
    query::Source { view: "platform_review_learning_catalog", entity: "Learning", fields: LEARNING_FIELDS };

const FINDING_STATUSES: &[&str] = &["posted", "dropped", "resolved", "dismissed"];

pub(crate) async fn list(request: &mut Request, env: &Env, grant: &Grant) -> Result<Response> {
    let db = env.d1("PLATFORM")?;
    let page = match query::page(
        request,
        &db,
        &LEARNINGS,
        "project_id = ?1",
        &[D1Type::Text(&grant.project)],
        ("$sequence", false),
    )
    .await?
    {
        Ok(page) => page,
        Err(response) => return Ok(response),
    };
    collection("learnings", page)
}

pub(crate) async fn delete(env: &Env, grant: &Grant, raw: &str) -> Result<Response> {
    let id = match require_id("learningId", raw)? {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let db = env.d1("PLATFORM")?;
    let removed = db
        .prepare("DELETE FROM platform_review_learnings WHERE project_id=?1 AND id=?2 RETURNING id")
        .bind_refs([&D1Type::Text(&grant.project), &D1Type::Text(&id)])?
        .first::<String>(Some("id"))
        .await?;
    if removed.is_none() {
        return http::error(404, "review_learning_not_found", "Learning with the requested ID could not be found.");
    }
    no_content()
}

pub(crate) async fn repository_list(request: &mut Request, env: &Env, raw: &str) -> Result<Response> {
    let id = match require_id("repositoryId", raw)? {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let (project, db) = match project_query(request, env).await? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let Some(repo) = repository::get(&db, &project, &id).await? else {
        return repository::missing();
    };
    let bodies = query::rows::<Learning>(
        &db,
        "SELECT body FROM platform_review_learnings
         WHERE project_id=?1 AND repository_sequence=?2 ORDER BY sequence ASC LIMIT 100",
        &[D1Type::Text(&project), D1Type::Real(repo.sequence as f64)],
    )
    .await?;
    document(json!({ "learnings": bodies.into_iter().map(|learning| learning.body).collect::<Vec<_>>() }))
}

#[derive(Deserialize)]
struct Learning {
    body: String,
}

pub(crate) async fn repository_create(request: &mut Request, env: &Env, raw: &str) -> Result<Response> {
    let id = match require_id("repositoryId", raw)? {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let (project, db, body) = match project_body(request, env).await? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let Some(repo) = repository::get(&db, &project, &id).await? else {
        return repository::missing();
    };
    let body_text = match required_string(&body, "body", 65_535)? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let author = match required_string(&body, "author", 255)? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let mut source_url = match optional_string(&body, "sourceUrl")? {
        Ok(value) => value.unwrap_or_default(),
        Err(response) => return Ok(response),
    };
    if !source_url.is_empty() && !public_url(&source_url) {
        return invalid_parameter("sourceUrl", "Value must be a public http(s) URL");
    }
    // A learning is kept whatever its link; one longer than the column is stored without it.
    if source_url.len() > 2048 {
        source_url = String::new();
    }
    let now = query::now()?;
    db.prepare(
        "INSERT INTO platform_review_learnings
            (project_id, id, repository_id, repository_sequence, body, author, source_url, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )
    .bind_refs([
        &D1Type::Text(&project),
        &D1Type::Text(&identifiers::unique()?),
        &D1Type::Text(&repo.id),
        &D1Type::Real(repo.sequence as f64),
        &D1Type::Text(&body_text),
        &D1Type::Text(&author),
        &D1Type::Text(&source_url),
        &D1Type::Text(&now),
    ])?
    .run()
    .await?;
    no_content()
}

fn required_string(body: &Map<String, Value>, name: &str, max: usize) -> Result<std::result::Result<String, Response>> {
    match body.get(name).filter(|value| !value.is_null()) {
        Some(Value::String(value)) if value.len() <= max => Ok(Ok(value.clone())),
        Some(_) => Ok(Err(invalid_parameter(name, &format!("Value must be a string of at most {max} bytes"))?)),
        None => Ok(Err(super::required(name)?)),
    }
}

fn public_url(value: &str) -> bool {
    let Ok(url) = worker::Url::parse(value) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || value.len() > 8192
        || value.chars().any(char::is_control)
    {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    public_host(host)
}

/// Whether the host is one a public link may name. The reference asks the domain registry and
/// the DNS resolver; offline this rejects the names that never resolve publicly instead.
fn public_host(host: &str) -> bool {
    let host = host.trim_matches(['[', ']']).to_ascii_lowercase();
    if host.is_empty() || host == "localhost" || host.ends_with(".localhost") || host.ends_with(".local") {
        return false;
    }
    if let Ok(address) = host.parse::<std::net::IpAddr>() {
        return match address {
            std::net::IpAddr::V4(address) => {
                !(address.is_private()
                    || address.is_loopback()
                    || address.is_link_local()
                    || address.is_broadcast()
                    || address.is_documentation()
                    || address.is_unspecified())
            }
            std::net::IpAddr::V6(address) => {
                !(address.is_loopback() || address.is_unspecified())
                    && !(address.segments()[0] & 0xfe00 == 0xfc00)
                    && !(address.segments()[0] & 0xffc0 == 0xfe80)
            }
        };
    }
    host.contains('.')
}

/// The findings of one review, as the review model returns them.
pub(crate) async fn for_review(db: &D1Database, project: &str, review_sequence: i64) -> Result<Vec<Value>> {
    let rows = query::rows::<Finding>(
        db,
        "SELECT id, review_id, path, start_line, end_line, severity, category, title, body,
                suggestion, status, drop_reason, provider_comment_id, created_at
         FROM platform_review_findings
         WHERE project_id=?1 AND review_sequence=?2 ORDER BY sequence ASC LIMIT 1000",
        &[D1Type::Text(project), D1Type::Real(review_sequence as f64)],
    )
    .await?;
    Ok(rows.into_iter().map(Finding::model).collect())
}

#[derive(Deserialize)]
struct Finding {
    id: String,
    review_id: String,
    path: String,
    start_line: i64,
    end_line: i64,
    severity: String,
    category: String,
    title: String,
    body: String,
    suggestion: String,
    status: String,
    drop_reason: String,
    provider_comment_id: String,
    created_at: String,
}

impl Finding {
    fn model(self) -> Value {
        json!({
            "$id": self.id,
            "$createdAt": self.created_at,
            "path": self.path,
            "startLine": self.start_line,
            "endLine": self.end_line,
            "severity": self.severity,
            "category": self.category,
            "title": self.title,
            "body": self.body,
            "suggestion": self.suggestion,
            "status": self.status,
            "dropReason": self.drop_reason,
            "providerCommentId": self.provider_comment_id,
        })
    }

    fn record(&self) -> Value {
        json!({
            "id": self.id,
            "reviewId": self.review_id,
            "path": self.path,
            "startLine": self.start_line,
            "endLine": self.end_line,
            "severity": self.severity,
            "category": self.category,
            "title": self.title,
            "body": self.body,
            "suggestion": (!self.suggestion.is_empty()).then_some(self.suggestion.clone()),
            "status": self.status,
            "dropReason": (!self.drop_reason.is_empty()).then_some(self.drop_reason.clone()),
            "providerCommentId": self.provider_comment_id.parse::<i64>().ok(),
            "createdAt": self.created_at,
        })
    }
}

pub(crate) async fn pull_findings(request: &mut Request, env: &Env, raw: &str, pull: &str) -> Result<Response> {
    let id = match require_id("repositoryId", raw)? {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let pull = match super::pull_number(pull)? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let limit = match super::query_param(request, "limit")? {
        Some(value) => match value.parse::<i64>() {
            Ok(limit) if (1..=1000).contains(&limit) => limit,
            _ => return invalid_parameter("limit", "Value must be between 1 and 1000"),
        },
        None => 1000,
    };
    let (project, db) = match project_query(request, env).await? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let Some(repo) = repository::get(&db, &project, &id).await? else {
        return repository::missing();
    };
    let sequences = completed_review_sequences(&db, &project, repo.sequence, pull).await?;
    if sequences.is_empty() {
        return document(json!({ "findings": [] }));
    }
    let mut sql = String::from(
        "SELECT id, review_id, path, start_line, end_line, severity, category, title, body,
                suggestion, status, drop_reason, provider_comment_id, created_at
         FROM platform_review_findings WHERE project_id=?1 AND review_sequence IN (",
    );
    let mut args = vec![D1Type::Text(&project)];
    for (index, sequence) in sequences.iter().enumerate() {
        if index > 0 {
            sql.push(',');
        }
        sql.push_str(&format!("?{}", index + 2));
        args.push(D1Type::Real(*sequence as f64));
    }
    sql.push_str(") ORDER BY sequence ASC LIMIT ?");
    sql.push_str(&(args.len() + 1).to_string());
    args.push(D1Type::Real(limit as f64));
    let findings = query::rows::<Finding>(&db, &sql, &args).await?;
    document(json!({ "findings": findings.iter().map(Finding::record).collect::<Vec<_>>() }))
}

async fn completed_review_sequences(
    db: &D1Database,
    project: &str,
    repository_sequence: i64,
    pull: i64,
) -> Result<Vec<i64>> {
    Ok(query::rows::<Sequence>(
        db,
        "SELECT sequence FROM platform_review_reviews
         WHERE project_id=?1 AND repository_sequence=?2 AND provider_pull_request_id=?3
           AND status='completed' ORDER BY sequence DESC LIMIT 100",
        &[D1Type::Text(project), D1Type::Real(repository_sequence as f64), D1Type::Text(&pull.to_string())],
    )
    .await?
    .into_iter()
    .map(|row| row.sequence)
    .collect())
}

#[derive(Deserialize)]
struct Sequence {
    sequence: i64,
}

pub(crate) async fn update_findings_status(
    request: &mut Request,
    env: &Env,
    raw: &str,
    pull: &str,
) -> Result<Response> {
    let id = match require_id("repositoryId", raw)? {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let pull = match super::pull_number(pull)? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let (project, db, body) = match project_body(request, env).await? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let Some(repo) = repository::get(&db, &project, &id).await? else {
        return repository::missing();
    };
    let status = match string_param(request, &body, "status")? {
        Ok(status) => status,
        Err(response) => return Ok(response),
    };
    if !FINDING_STATUSES.contains(&status.as_str()) {
        return invalid_parameter("status", "Value must be one of: posted, dropped, resolved, dismissed");
    }
    let reason = match optional_string(&body, "reason")? {
        Ok(value) => value.unwrap_or_default(),
        Err(response) => return Ok(response),
    };
    if reason.len() > 2048 {
        return invalid_parameter("reason", "Value must be at most 2048 characters");
    }
    let from = match optional_string(&body, "from")? {
        Ok(value) => value.unwrap_or_default(),
        Err(response) => return Ok(response),
    };
    if !from.is_empty() && !FINDING_STATUSES.contains(&from.as_str()) {
        return invalid_parameter("from", "Value must be one of: posted, dropped, resolved, dismissed");
    }
    let mut ids = Vec::new();
    for value in body.get("findingIds").and_then(Value::as_array).into_iter().flatten() {
        let Some(value) = value.as_str() else {
            return invalid_parameter("findingIds", "Value must be an array of UIDs");
        };
        match require_id("findingIds", value)? {
            Ok(id) => {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
            Err(response) => return Ok(response),
        }
    }
    if ids.len() > 100 {
        return invalid_parameter("findingIds", "Too many values");
    }
    let sequences = query::rows::<Sequence>(
        &db,
        "SELECT sequence FROM platform_review_reviews
         WHERE project_id=?1 AND repository_sequence=?2 AND provider_pull_request_id=?3
         ORDER BY sequence DESC LIMIT 100",
        &[D1Type::Text(&project), D1Type::Real(repo.sequence as f64), D1Type::Text(&pull.to_string())],
    )
    .await?;
    if ids.is_empty() || sequences.is_empty() {
        return no_content();
    }
    let mut sql = String::from("SELECT id, status FROM platform_review_findings WHERE project_id=?1 AND id IN (");
    let mut args = vec![D1Type::Text(&project)];
    for id in &ids {
        if args.len() > 1 {
            sql.push(',');
        }
        sql.push_str(&format!("?{}", args.len() + 1));
        args.push(D1Type::Text(id));
    }
    sql.push_str(") AND review_sequence IN (");
    for (index, sequence) in sequences.iter().enumerate() {
        if index > 0 {
            sql.push(',');
        }
        sql.push_str(&format!("?{}", args.len() + 1));
        args.push(D1Type::Real(sequence.sequence as f64));
    }
    sql.push(')');
    let findings = query::rows::<StatusRow>(&db, &sql, &args).await?;
    let mut statements = Vec::new();
    for finding in findings {
        if !from.is_empty() && finding.status != from {
            continue;
        }
        statements.push(
            db.prepare(
                "UPDATE platform_review_findings SET status=?3, drop_reason=?4
                 WHERE project_id=?1 AND id=?2",
            )
            .bind_refs([
                &D1Type::Text(&project),
                &D1Type::Text(&finding.id),
                &D1Type::Text(&status),
                &D1Type::Text(&reason),
            ])?,
        );
    }
    if !statements.is_empty() {
        db.batch(statements).await?;
    }
    no_content()
}

#[derive(Deserialize)]
struct StatusRow {
    id: String,
    status: String,
}
