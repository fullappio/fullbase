//! Reviews, their events and usage, and the project-wide author/category reports.

use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{
    Grant, collection, created, document, engine, invalid_parameter, no_content, object_array, optional_string,
    project_body, query, repository, require_id, required, string_param,
};
use crate::{http, identifiers};

const REVIEW_FIELDS: &[query::Field] = &[
    query::Field { name: "repositoryId", sql: "repository_id", kind: query::Kind::Text },
    query::Field { name: "providerPullRequestId", sql: "provider_pull_request_id", kind: query::Kind::Text },
    query::Field { name: "providerPullRequestAuthor", sql: "provider_pull_request_author", kind: query::Kind::Text },
    query::Field { name: "providerCommitHash", sql: "provider_commit_hash", kind: query::Kind::Text },
    query::Field { name: "trigger", sql: "trigger", kind: query::Kind::Text },
    query::Field { name: "status", sql: "status", kind: query::Kind::Text },
    query::Field { name: "verdict", sql: "verdict", kind: query::Kind::Text },
    query::Field { name: "tier", sql: "tier", kind: query::Kind::Text },
];

const REVIEWS: query::Source =
    query::Source { view: "platform_review_catalog", entity: "Review", fields: REVIEW_FIELDS };

const EVENT_FIELDS: &[query::Field] = &[
    query::Field { name: "type", sql: "type", kind: query::Kind::Text },
    query::Field { name: "time", sql: "time", kind: query::Kind::Text },
];

const EVENTS: query::Source =
    query::Source { view: "platform_review_event_catalog", entity: "Event", fields: EVENT_FIELDS };

const STATUSES: &[&str] = &["queued", "processing", "completed", "skipped", "failed", "superseded"];
const TRIGGERS: &[&str] = &["opened", "synchronize", "retry", "mention", "manual"];
const OPEN_STATUSES: &str = "('queued', 'processing')";
const SEVERITIES: &[&str] = &["info", "minor", "major", "critical"];
const VERDICTS: &[&str] = &["approve", "request_changes", "comment"];
const TIERS: &[&str] = &["S", "A", "B", "C", "D", "F"];
const RANGES: &[(&str, i64)] = &[("7d", 7), ("30d", 30), ("90d", 90)];

#[derive(Deserialize)]
pub(crate) struct Review {
    pub id: String,
    pub sequence: i64,
    pub repository_id: String,
    pub repository_sequence: i64,
    pub provider_repository_id: String,
    pub provider_repository_owner: String,
    pub provider_repository_name: String,
    pub provider_pull_request_id: String,
    pub provider_pull_request_author: String,
    pub provider_commit_hash: String,
    pub provider_base_commit_hash: String,
    pub trigger: String,
    pub provider_comment_id: String,
    pub status: String,
    pub verdict: String,
    pub tier: String,
    pub tier_reason: String,
    pub summary: String,
    pub walkthrough: String,
    pub reason: String,
    pub provider_review_id: String,
    pub strength: String,
    pub started_at: String,
    pub completed_at: String,
    pub created_at: String,
    pub updated_at: String,
}

impl Review {
    fn model(&self) -> Result<Value> {
        Ok(json!({
            "$id": self.id,
            "$createdAt": self.created_at,
            "$updatedAt": self.updated_at,
            "repositoryId": self.repository_id,
            "providerRepositoryId": self.provider_repository_id,
            "providerRepositoryOwner": self.provider_repository_owner,
            "providerRepositoryName": self.provider_repository_name,
            "providerPullRequestId": self.provider_pull_request_id,
            "providerPullRequestAuthor": self.provider_pull_request_author,
            "providerCommitHash": self.provider_commit_hash,
            "providerBaseCommitHash": self.provider_base_commit_hash,
            "trigger": self.trigger,
            "status": self.status,
            "strength": self.strength,
            "verdict": self.verdict,
            "tier": self.tier,
            "tierReason": self.tier_reason,
            "summary": self.summary,
            "walkthrough": serde_json::from_str::<Value>(&self.walkthrough)?,
            "reason": self.reason,
            "providerReviewId": self.provider_review_id,
            "startedAt": self.started_at,
            "completedAt": self.completed_at,
        }))
    }
}

pub(crate) async fn get_by_id(db: &D1Database, project: &str, id: &str) -> Result<Option<Review>> {
    db.prepare(
        "SELECT id, sequence, repository_id, repository_sequence, provider_repository_id,
                provider_repository_owner, provider_repository_name, provider_pull_request_id,
                provider_pull_request_author, provider_commit_hash, provider_base_commit_hash,
                trigger, provider_comment_id, status, verdict, tier, tier_reason, summary,
                walkthrough, reason, provider_review_id, strength, started_at, completed_at,
                created_at, updated_at
         FROM platform_review_reviews WHERE project_id=?1 AND id=?2",
    )
    .bind_refs([&D1Type::Text(project), &D1Type::Text(id)])?
    .first(None)
    .await
}

pub(crate) fn missing() -> Result<Response> {
    http::error(404, "review_not_found", "Review with the requested ID could not be found.")
}

async fn require_review(db: &D1Database, project: &str, id: &str) -> Result<std::result::Result<Review, Response>> {
    match get_by_id(db, project, id).await? {
        Some(review) => Ok(Ok(review)),
        None => Ok(Err(missing()?)),
    }
}

pub(crate) async fn list(request: &mut Request, env: &Env, grant: &Grant) -> Result<Response> {
    let db = env.d1("PLATFORM")?;
    let page = match query::page(
        request,
        &db,
        &REVIEWS,
        "project_id = ?1",
        &[D1Type::Text(&grant.project)],
        ("$sequence", false),
    )
    .await?
    {
        Ok(page) => page,
        Err(response) => return Ok(response),
    };
    collection("reviews", page)
}

pub(crate) async fn get(env: &Env, grant: &Grant, raw: &str) -> Result<Response> {
    let id = match require_id("reviewId", raw)? {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let db = env.d1("PLATFORM")?;
    let Some(review) = get_by_id(&db, &grant.project, &id).await? else {
        return missing();
    };
    document(model_with_findings(&db, &grant.project, &review).await?)
}

async fn model_with_findings(db: &D1Database, project: &str, review: &Review) -> Result<Value> {
    let mut model = review.model()?;
    let findings = super::learning::for_review(db, project, review.sequence).await?;
    model["findings"] = Value::Array(findings);
    Ok(model)
}

/// Creates a review from the project's schema (the local deterministic engine) and moves it
/// through the reference lifecycle (`queued` -> `processing` -> `completed`) in one call.
///
/// The request mirrors the attributes a review is queued with: `repositoryId` optionally ties it
/// to a review repository, `providerPullRequestId`/`providerCommitHash` record the pull request
/// it belongs to, `trigger` defaults to `manual`, and `strength` defaults to the repository's or
/// `normal`. The analysis always covers the project schema, never the pull request's code.
pub(crate) async fn create(request: &mut Request, env: &Env, grant: &Grant) -> Result<Response> {
    let body = match super::json_body(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    let db = env.d1("PLATFORM")?;

    let repository = match optional_string(&body, "repositoryId")? {
        Ok(Some(raw)) if !raw.is_empty() => {
            let id = match require_id("repositoryId", &raw)? {
                Ok(id) => id,
                Err(response) => return Ok(response),
            };
            match repository::get(&db, &grant.project, &id).await? {
                Some(repository) => Some(repository),
                None => return repository::missing(),
            }
        }
        Ok(_) => None,
        Err(response) => return Ok(response),
    };

    let provider_pull_request_id = match bounded(&body, "providerPullRequestId", 20)? {
        Ok(value) => value.unwrap_or_default(),
        Err(response) => return Ok(response),
    };
    if !provider_pull_request_id.is_empty() && !provider_pull_request_id.bytes().all(|byte| byte.is_ascii_digit()) {
        return invalid_parameter("providerPullRequestId", "Value must be a numeric pull request number");
    }
    let provider_pull_request_author = match bounded(&body, "providerPullRequestAuthor", 255)? {
        Ok(value) => value.unwrap_or_default(),
        Err(response) => return Ok(response),
    };
    let provider_commit_hash = match bounded(&body, "providerCommitHash", 64)? {
        Ok(value) => value.unwrap_or_default(),
        Err(response) => return Ok(response),
    };
    let provider_base_commit_hash = match bounded(&body, "providerBaseCommitHash", 64)? {
        Ok(value) => value.unwrap_or_default(),
        Err(response) => return Ok(response),
    };
    let provider_repository_owner = match bounded(&body, "providerRepositoryOwner", 255)? {
        Ok(value) => value.unwrap_or_default(),
        Err(response) => return Ok(response),
    };
    let provider_repository_name = match bounded(&body, "providerRepositoryName", 255)? {
        Ok(value) => value.unwrap_or_default(),
        Err(response) => return Ok(response),
    };
    let trigger = match optional_string(&body, "trigger")? {
        Ok(Some(trigger)) => trigger,
        Ok(None) => "manual".to_owned(),
        Err(response) => return Ok(response),
    };
    if !TRIGGERS.contains(&trigger.as_str()) {
        return invalid_parameter("trigger", "Value must be one of: opened, synchronize, retry, mention, manual");
    }
    let strength = match optional_string(&body, "strength")? {
        Ok(Some(strength)) => strength,
        Ok(None) => repository.as_ref().map(|repository| repository.strength.clone()).unwrap_or_else(|| "normal".to_owned()),
        Err(response) => return Ok(response),
    };
    if !super::repository::STRENGTHS.contains(&strength.as_str()) {
        return invalid_parameter("strength", "Value must be one of: basic, normal, expert");
    }

    let provider_repository_id = match &repository {
        Some(repository) => repository.provider_repository_id.clone(),
        None => match bounded(&body, "providerRepositoryId", 255)? {
            Ok(value) => value.unwrap_or_default(),
            Err(response) => return Ok(response),
        },
    };
    let (repository_id, repository_sequence) = match &repository {
        Some(repository) => (repository.id.clone(), repository.sequence),
        None => (String::new(), 0),
    };

    // The engine reads only local schema, so the analysis is deterministic and needs no service.
    let analysis = engine::analyze(&db, &grant.project).await?;
    let now = query::now()?;
    let id = identifiers::unique()?;
    let walkthrough = serde_json::to_string(&analysis.walkthrough)?;

    db.prepare(
        "INSERT INTO platform_review_reviews
            (project_id, id, repository_id, repository_sequence, provider_repository_id,
             provider_repository_owner, provider_repository_name, provider_pull_request_id,
             provider_pull_request_author, provider_commit_hash, provider_base_commit_hash,
             trigger, status, strength, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'queued', ?13, ?14, ?14)",
    )
    .bind_refs([
        &D1Type::Text(&grant.project),
        &D1Type::Text(&id),
        &D1Type::Text(&repository_id),
        &D1Type::Real(repository_sequence as f64),
        &D1Type::Text(&provider_repository_id),
        &D1Type::Text(&provider_repository_owner),
        &D1Type::Text(&provider_repository_name),
        &D1Type::Text(&provider_pull_request_id),
        &D1Type::Text(&provider_pull_request_author),
        &D1Type::Text(&provider_commit_hash),
        &D1Type::Text(&provider_base_commit_hash),
        &D1Type::Text(&trigger),
        &D1Type::Text(&strength),
        &D1Type::Text(&now),
    ])?
    .run()
    .await?;

    let sequence = db
        .prepare("SELECT sequence FROM platform_review_reviews WHERE project_id=?1 AND id=?2")
        .bind_refs([&D1Type::Text(&grant.project), &D1Type::Text(&id)])?
        .first::<i64>(Some("sequence"))
        .await?
        .ok_or_else(|| worker::Error::RustError("review disappeared after insert".to_owned()))?;

    let mut statements = Vec::new();
    for kind in ["review.queued", "review.processing"] {
        statements.push(event_statement(&db, &grant.project, &id, sequence, kind, "{}", &now)?);
    }
    for finding in &analysis.findings {
        statements.push(
            db.prepare(
                "INSERT INTO platform_review_findings
                    (project_id, id, review_id, review_sequence, path, start_line, end_line,
                     severity, category, title, body, suggestion, status, drop_reason,
                     provider_comment_id, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'posted', '', '', ?13)",
            )
            .bind_refs([
                &D1Type::Text(&grant.project),
                &D1Type::Text(&identifiers::unique()?),
                &D1Type::Text(&id),
                &D1Type::Real(sequence as f64),
                &D1Type::Text(&finding.path),
                &D1Type::Real(finding.line as f64),
                &D1Type::Real(finding.line as f64),
                &D1Type::Text(finding.severity),
                &D1Type::Text(finding.category),
                &D1Type::Text(&finding.title),
                &D1Type::Text(&finding.body),
                &D1Type::Text(&finding.suggestion),
                &D1Type::Text(&now),
            ])?,
        );
    }
    statements.push(
        db.prepare(
            "UPDATE platform_review_reviews
             SET status='completed', verdict=?3, tier=?4, tier_reason=?5, summary=?6,
                 walkthrough=?7, started_at=?8, completed_at=?8, updated_at=?8
             WHERE project_id=?1 AND id=?2",
        )
        .bind_refs([
            &D1Type::Text(&grant.project),
            &D1Type::Text(&id),
            &D1Type::Text(analysis.verdict),
            &D1Type::Text(analysis.tier),
            &D1Type::Text(&analysis.tier_reason),
            &D1Type::Text(&analysis.summary),
            &D1Type::Text(&walkthrough),
            &D1Type::Text(&now),
        ])?,
    );
    let completed = json!({
        "verdict": analysis.verdict,
        "tier": analysis.tier,
        "findings": analysis.findings.len(),
    })
    .to_string();
    statements.push(event_statement(&db, &grant.project, &id, sequence, "review.completed", &completed, &now)?);
    db.batch(statements).await?;

    let Some(review) = get_by_id(&db, &grant.project, &id).await? else {
        return missing();
    };
    created(model_with_findings(&db, &grant.project, &review).await?)
}

fn event_statement(
    db: &D1Database,
    project: &str,
    review_id: &str,
    sequence: i64,
    kind: &str,
    data: &str,
    now: &str,
) -> Result<worker::d1::D1PreparedStatement> {
    db.prepare(
        "INSERT INTO platform_review_events
            (project_id, id, review_id, review_sequence, type, time, data, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?6)",
    )
    .bind_refs([
        &D1Type::Text(project),
        &D1Type::Text(&identifiers::unique()?),
        &D1Type::Text(review_id),
        &D1Type::Real(sequence as f64),
        &D1Type::Text(kind),
        &D1Type::Text(now),
        &D1Type::Text(data),
    ])
}

fn bounded(
    body: &Map<String, Value>,
    name: &str,
    max: usize,
) -> Result<std::result::Result<Option<String>, Response>> {
    match optional_string(body, name)? {
        Ok(Some(value)) if value.len() > max => {
            Ok(Err(invalid_parameter(name, &format!("Value must be at most {max} characters"))?))
        }
        Ok(value) => Ok(Ok(value)),
        Err(response) => Ok(Err(response)),
    }
}

/// Updates the presentation fields of a review. Status transitions keep their reference path,
/// `PATCH /v1/reviews/:reviewId/status`, so a console edit cannot reopen or end a review.
pub(crate) async fn update(request: &mut Request, env: &Env, grant: &Grant, raw: &str) -> Result<Response> {
    let id = match require_id("reviewId", raw)? {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let body = match super::json_body(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    let db = env.d1("PLATFORM")?;
    let review = match require_review(&db, &grant.project, &id).await? {
        Ok(review) => review,
        Err(response) => return Ok(response),
    };
    if super::body_field(&body, "status").is_some() {
        return invalid_parameter(
            "status",
            "A status transition goes through PATCH /v1/reviews/:reviewId/status",
        );
    }
    let summary = match optional_string(&body, "summary")? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let verdict = match optional_string(&body, "verdict")? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let tier = match optional_string(&body, "tier")? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let tier_reason = match optional_string(&body, "tierReason")? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let reason = match optional_string(&body, "reason")? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let walkthrough = if super::body_field(&body, "walkthrough").is_some() {
        match walkthrough(&body)? {
            Ok(value) => Some(value),
            Err(response) => return Ok(response),
        }
    } else {
        None
    };
    if let Some(summary) = &summary {
        if summary.len() > 65_535 {
            return invalid_parameter("summary", "Value must be at most 65535 characters");
        }
    }
    if let Some(verdict) = &verdict {
        if !VERDICTS.contains(&verdict.as_str()) {
            return invalid_parameter("verdict", "Value must be one of: approve, request_changes, comment");
        }
        if verdict.len() > 32 {
            return invalid_parameter("verdict", "Value must be at most 32 characters");
        }
    }
    if let Some(tier) = &tier {
        if !TIERS.contains(&tier.as_str()) {
            return invalid_parameter("tier", "Value must be one of: S, A, B, C, D, F");
        }
    }
    if let Some(tier_reason) = &tier_reason {
        if tier_reason.len() > 2048 {
            return invalid_parameter("tierReason", "Value must be at most 2048 characters");
        }
    }
    if let Some(reason) = &reason {
        if reason.len() > 2048 {
            return invalid_parameter("reason", "Value must be at most 2048 characters");
        }
    }
    let presentation = summary.is_some()
        || verdict.is_some()
        || tier.is_some()
        || tier_reason.is_some()
        || walkthrough.is_some();
    if presentation && review.status != "completed" {
        return http::error(
            409,
            "review_status_invalid",
            &format!("Review is {}, only a completed review has a verdict, tier or summary.", review.status),
        );
    }
    if !presentation && reason.is_none() {
        return http::error(
            400,
            "general_argument_invalid",
            "Provide at least one of summary, verdict, tier, tierReason, walkthrough or reason.",
        );
    }

    let now = query::now()?;
    let mut assignments = Vec::new();
    let mut args: Vec<D1Type<'_>> = vec![D1Type::Text(&grant.project), D1Type::Text(&review.id)];
    if let Some(value) = &summary {
        assignments.push(format!("summary=?{}", args.len() + 1));
        args.push(D1Type::Text(value));
    }
    if let Some(value) = &verdict {
        assignments.push(format!("verdict=?{}", args.len() + 1));
        args.push(D1Type::Text(value));
    }
    if let Some(value) = &tier {
        assignments.push(format!("tier=?{}", args.len() + 1));
        args.push(D1Type::Text(value));
    }
    if let Some(value) = &tier_reason {
        assignments.push(format!("tier_reason=?{}", args.len() + 1));
        args.push(D1Type::Text(value));
    }
    if let Some(value) = &walkthrough {
        assignments.push(format!("walkthrough=?{}", args.len() + 1));
        args.push(D1Type::Text(value));
    }
    if let Some(value) = &reason {
        assignments.push(format!("reason=?{}", args.len() + 1));
        args.push(D1Type::Text(value));
    }
    assignments.push(format!("updated_at=?{}", args.len() + 1));
    args.push(D1Type::Text(&now));

    db.prepare(format!(
        "UPDATE platform_review_reviews SET {} WHERE project_id=?1 AND id=?2 RETURNING id",
        assignments.join(", ")
    ))
    .bind_refs(args.iter())?
    .first::<String>(Some("id"))
    .await?;

    let Some(review) = get_by_id(&db, &grant.project, &id).await? else {
        return missing();
    };
    document(model_with_findings(&db, &grant.project, &review).await?)
}

pub(crate) async fn delete(env: &Env, grant: &Grant, raw: &str) -> Result<Response> {
    let id = match require_id("reviewId", raw)? {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let db = env.d1("PLATFORM")?;
    let removed = db
        .prepare("DELETE FROM platform_review_reviews WHERE project_id=?1 AND id=?2 RETURNING id")
        .bind_refs([&D1Type::Text(&grant.project), &D1Type::Text(&id)])?
        .first::<String>(Some("id"))
        .await?;
    if removed.is_none() {
        return missing();
    }
    no_content()
}

pub(crate) async fn list_events(request: &mut Request, env: &Env, grant: &Grant, raw: &str) -> Result<Response> {
    let id = match require_id("reviewId", raw)? {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let db = env.d1("PLATFORM")?;
    let Some(review) = get_by_id(&db, &grant.project, &id).await? else {
        return missing();
    };
    let page = match query::page(
        request,
        &db,
        &EVENTS,
        "project_id = ?1 AND review_sequence = ?2",
        &[D1Type::Text(&grant.project), D1Type::Real(review.sequence as f64)],
        ("time", false),
    )
    .await?
    {
        Ok(page) => page,
        Err(response) => return Ok(response),
    };
    collection("events", page)
}

pub(crate) async fn create_events(request: &mut Request, env: &Env, raw: &str) -> Result<Response> {
    let id = match require_id("reviewId", raw)? {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let (project, db, body) = match project_body(request, env).await? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let review = match require_review(&db, &project, &id).await? {
        Ok(review) => review,
        Err(response) => return Ok(response),
    };
    let events = match object_array(&body, "events")? {
        Ok(events) => events,
        Err(response) => return Ok(response),
    };
    let now = query::now()?;
    let mut statements = Vec::with_capacity(events.len());
    for (index, event) in events.iter().enumerate() {
        let Some(Value::String(kind)) = event.get("type") else {
            return invalid_event(index);
        };
        if kind.is_empty() || kind.len() > 64 {
            return invalid_event(index);
        }
        let Some(Value::String(at)) = event.get("at") else {
            return invalid_event(index);
        };
        let Ok(at) = chrono::DateTime::parse_from_rfc3339(at) else {
            return invalid_event(index);
        };
        let data = match event.get("data") {
            None | Some(Value::Null) => json!({}),
            Some(value @ Value::Object(_)) | Some(value @ Value::Array(_)) => value.clone(),
            Some(_) => return invalid_event(index),
        };
        statements.push(
            db.prepare(
                "INSERT INTO platform_review_events
                    (project_id, id, review_id, review_sequence, type, time, data, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )
            .bind_refs([
                &D1Type::Text(&project),
                &D1Type::Text(&identifiers::unique()?),
                &D1Type::Text(&review.id),
                &D1Type::Real(review.sequence as f64),
                &D1Type::Text(kind),
                &D1Type::Text(&crate::account::iso(at.timestamp_millis())?),
                &D1Type::Text(&data.to_string()),
                &D1Type::Text(&now),
            ])?,
        );
    }
    if !statements.is_empty() {
        db.batch(statements).await?;
    }
    no_content()
}

fn invalid_event(index: usize) -> Result<Response> {
    http::error(
        400,
        "general_argument_invalid",
        &format!("Event {index} is invalid: it needs type, at (ISO 8601) and an object as data."),
    )
}

pub(crate) async fn create_usage(request: &mut Request, env: &Env, raw: &str) -> Result<Response> {
    let id = match require_id("reviewId", raw)? {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let (project, db, body) = match project_body(request, env).await? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let review = match require_review(&db, &project, &id).await? {
        Ok(review) => review,
        Err(response) => return Ok(response),
    };
    let usage = match object_array(&body, "usage")? {
        Ok(usage) => usage,
        Err(response) => return Ok(response),
    };
    let usage = match super::repository::validate_usage(&usage)? {
        Ok(usage) => usage,
        Err(response) => return Ok(response),
    };
    if usage.is_empty() {
        return no_content();
    }
    let now = query::now()?;
    let mut statements = Vec::with_capacity(usage.len());
    for call in &usage {
        statements.push(call.insert(&db, &project, "reviews", &review.id, review.sequence, &now)?);
    }
    db.batch(statements).await?;
    no_content()
}

pub(crate) async fn update_status(request: &mut Request, env: &Env, raw: &str) -> Result<Response> {
    let id = match require_id("reviewId", raw)? {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let (project, db, body) = match project_body(request, env).await? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let review = match require_review(&db, &project, &id).await? {
        Ok(review) => review,
        Err(response) => return Ok(response),
    };
    if !matches!(review.status.as_str(), "queued" | "processing") {
        return http::error(409, "review_status_invalid", &format!("Review is already {}.", review.status));
    }
    let status = match string_param(request, &body, "status")? {
        Ok(status) => status,
        Err(response) => return Ok(response),
    };
    if !matches!(status.as_str(), "processing" | "completed" | "skipped" | "failed") {
        return invalid_parameter("status", "Value must be one of: processing, completed, skipped, failed");
    }
    let head = match optional_string(&body, "headSha")? {
        Ok(value) => value.unwrap_or_default(),
        Err(response) => return Ok(response),
    };
    let base = match optional_string(&body, "baseSha")? {
        Ok(value) => value.unwrap_or_default(),
        Err(response) => return Ok(response),
    };
    let reason = match optional_string(&body, "reason")? {
        Ok(value) => value.unwrap_or_default(),
        Err(response) => return Ok(response),
    };
    if head.len() > 64 || base.len() > 64 {
        return invalid_parameter("headSha", "Value must be at most 64 characters");
    }
    if reason.len() > 2048 {
        return invalid_parameter("reason", "Value must be at most 2048 characters");
    }
    let now = query::now()?;
    let mut statements = Vec::new();
    match status.as_str() {
        "processing" => {
            if head.is_empty() || base.is_empty() {
                return invalid_parameter(
                    "headSha",
                    "Params \"headSha\" and \"baseSha\" are required when the status is processing",
                );
            }
            statements.push(update_review(
                &db,
                &project,
                &review,
                "status=?3, provider_commit_hash=?4, provider_base_commit_hash=?5, started_at=?6, updated_at=?6",
                &[D1Type::Text(&status), D1Type::Text(&head), D1Type::Text(&base), D1Type::Text(&now)],
            )?);
        }
        "completed" => {
            let verdict = match optional_string(&body, "verdict")? {
                Ok(Some(verdict)) => verdict,
                Ok(None) => return required("verdict"),
                Err(response) => return Ok(response),
            };
            let tier = match optional_string(&body, "tier")? {
                Ok(Some(tier)) => tier,
                Ok(None) => return required("tier"),
                Err(response) => return Ok(response),
            };
            if !VERDICTS.contains(&verdict.as_str()) {
                return invalid_parameter("verdict", "Value must be one of: approve, request_changes, comment");
            }
            if verdict.len() > 32 {
                return invalid_parameter("verdict", "Value must be at most 32 characters");
            }
            if !TIERS.contains(&tier.as_str()) {
                return invalid_parameter("tier", "Value must be one of: S, A, B, C, D, F");
            }
            let tier_reason = match optional_string(&body, "tierReason")? {
                Ok(value) => value.unwrap_or_default(),
                Err(response) => return Ok(response),
            };
            if tier_reason.len() > 2048 {
                return invalid_parameter("tierReason", "Value must be at most 2048 characters");
            }
            let summary = match optional_string(&body, "summary")? {
                Ok(value) => value.unwrap_or_default(),
                Err(response) => return Ok(response),
            };
            if summary.len() > 65535 {
                return invalid_parameter("summary", "Value must be at most 65535 characters");
            }
            let walkthrough = match walkthrough(&body)? {
                Ok(walkthrough) => walkthrough,
                Err(response) => return Ok(response),
            };
            let provider_review_id = match super::non_negative_param(request, &body, "providerReviewId")? {
                Ok(Some(value)) => value.to_string(),
                Ok(None) => String::new(),
                Err(response) => return Ok(response),
            };
            let findings = match findings(&body)? {
                Ok(findings) => findings,
                Err(response) => return Ok(response),
            };
            // One transaction: findings are only written while the review is still open, and a
            // concurrent report that ended it first leaves both the update and the findings out.
            let insert = format!(
                "INSERT INTO platform_review_findings
                     (project_id, id, review_id, review_sequence, path, start_line, end_line,
                      severity, category, title, body, suggestion, status, drop_reason,
                      provider_comment_id, created_at)
                 SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16
                 WHERE EXISTS (
                     SELECT 1 FROM platform_review_reviews
                     WHERE project_id=?1 AND id=?3 AND status IN {OPEN_STATUSES}
                 )"
            );
            for finding in findings {
                statements.push(db.prepare(insert.clone()).bind_refs([
                    &D1Type::Text(&project),
                    &D1Type::Text(&identifiers::unique()?),
                    &D1Type::Text(&review.id),
                    &D1Type::Real(review.sequence as f64),
                    &D1Type::Text(&finding.path),
                    &D1Type::Real(finding.start_line as f64),
                    &D1Type::Real(finding.end_line as f64),
                    &D1Type::Text(&finding.severity),
                    &D1Type::Text(&finding.category),
                    &D1Type::Text(&finding.title),
                    &D1Type::Text(&finding.body),
                    &D1Type::Text(&finding.suggestion),
                    &D1Type::Text(&finding.status),
                    &D1Type::Text(&finding.drop_reason),
                    &D1Type::Text(&finding.provider_comment_id),
                    &D1Type::Text(&now),
                ])?);
            }
            statements.push(update_review(
                &db,
                &project,
                &review,
                "status=?3, verdict=?4, tier=?5, tier_reason=?6, summary=?7, walkthrough=?8, \
                 provider_review_id=?9, completed_at=?10, updated_at=?10",
                &[
                    D1Type::Text(&status),
                    D1Type::Text(&verdict),
                    D1Type::Text(&tier),
                    D1Type::Text(&tier_reason),
                    D1Type::Text(&summary),
                    D1Type::Text(&walkthrough),
                    D1Type::Text(&provider_review_id),
                    D1Type::Text(&now),
                ],
            )?);
        }
        "skipped" => {
            statements.push(update_review(
                &db,
                &project,
                &review,
                "status=?3, reason=?4, provider_commit_hash=?5, completed_at=?6, updated_at=?6",
                &[D1Type::Text(&status), D1Type::Text(&reason), D1Type::Text(&head), D1Type::Text(&now)],
            )?);
        }
        _ => {
            statements.push(update_review(
                &db,
                &project,
                &review,
                "status=?3, reason=?4, completed_at=?5, updated_at=?5",
                &[D1Type::Text(&status), D1Type::Text(&reason), D1Type::Text(&now)],
            )?);
        }
    }
    let result = db.batch(statements).await?;
    let changed = result.last().map_or(false, |rows| !rows.results::<Value>().unwrap_or_default().is_empty());
    if !changed {
        return http::error(
            409,
            "review_status_invalid",
            "The review has already ended and its status can no longer change.",
        );
    }
    no_content()
}

/// The update half of a status report, conditional on the review still being open.
fn update_review(
    db: &D1Database,
    project: &str,
    review: &Review,
    assignment: &str,
    values: &[D1Type<'_>],
) -> Result<worker::d1::D1PreparedStatement> {
    let sql = format!(
        "UPDATE platform_review_reviews SET {assignment}
         WHERE project_id=?1 AND id=?2 AND status IN {OPEN_STATUSES} RETURNING id"
    );
    let mut args = vec![D1Type::Text(project), D1Type::Text(&review.id)];
    args.extend(values.iter().map(rebind));
    db.prepare(sql).bind_refs(args.iter())
}

fn rebind<'a>(value: &D1Type<'a>) -> D1Type<'a> {
    match value {
        D1Type::Null => D1Type::Null,
        D1Type::Real(value) => D1Type::Real(*value),
        D1Type::Integer(value) => D1Type::Integer(*value),
        D1Type::Text(value) => D1Type::Text(value),
        D1Type::Boolean(value) => D1Type::Boolean(*value),
        D1Type::Blob(value) => D1Type::Blob(value),
    }
}

#[derive(Deserialize, serde::Serialize)]
struct Walkthrough {
    path: String,
    change: String,
}

fn walkthrough(body: &Map<String, Value>) -> Result<std::result::Result<String, Response>> {
    let entries = match super::object_array(body, "walkthrough")? {
        Ok(entries) => entries,
        Err(response) => return Ok(Err(response)),
    };
    let mut paths = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let path = entry.get("path").and_then(Value::as_str).filter(|value| !value.is_empty());
        let change = entry.get("change").and_then(Value::as_str);
        let (Some(path), Some(change)) = (path, change) else {
            return Ok(Err(http::error(
                400,
                "general_argument_invalid",
                &format!("Walkthrough entry {index} is invalid: it needs path and change."),
            )?));
        };
        paths.push(Walkthrough { path: path.to_owned(), change: change.to_owned() });
    }
    Ok(Ok(serde_json::to_string(&paths)?))
}

struct Finding {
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
}

fn findings(body: &Map<String, Value>) -> Result<std::result::Result<Vec<Finding>, Response>> {
    let entries = match super::object_array(body, "findings")? {
        Ok(entries) => entries,
        Err(response) => return Ok(Err(response)),
    };
    let mut findings = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let text = |name: &str, max: usize| {
            entry.get(name).and_then(Value::as_str).filter(|value| value.len() <= max).map(str::to_owned)
        };
        let Some(path) = text("path", 2048).filter(|value| !value.is_empty()) else {
            return invalid_finding(index);
        };
        let start_line = entry.get("startLine").and_then(Value::as_i64).filter(|value| *value > 0);
        let end_line = entry.get("endLine").and_then(Value::as_i64);
        let (Some(start_line), Some(end_line)) = (start_line, end_line) else {
            return invalid_finding(index);
        };
        if end_line < start_line {
            return invalid_finding(index);
        }
        let Some(severity) = text("severity", 16).filter(|value| SEVERITIES.contains(&value.as_str())) else {
            return invalid_finding(index);
        };
        let Some(category) = text("category", 64).filter(|value| !value.is_empty()) else {
            return invalid_finding(index);
        };
        let Some(title) = text("title", 1024).filter(|value| !value.is_empty()) else {
            return invalid_finding(index);
        };
        let Some(body) = text("body", 65_535) else {
            return invalid_finding(index);
        };
        let suggestion = match entry.get("suggestion") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(value)) if value.len() <= 65_535 => value.clone(),
            Some(_) => return invalid_finding(index),
        };
        let status = match entry.get("status") {
            None | Some(Value::Null) => "posted".to_owned(),
            Some(Value::String(status)) if matches!(status.as_str(), "posted" | "dropped") => status.clone(),
            Some(_) => return invalid_finding(index),
        };
        let drop_reason = match entry.get("dropReason") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(value)) if value.len() <= 2048 => value.clone(),
            Some(_) => return invalid_finding(index),
        };
        let provider_comment_id = match entry.get("providerCommentId") {
            None | Some(Value::Null) => String::new(),
            Some(Value::Number(value)) => match value.as_i64() {
                Some(value) => value.to_string(),
                None => return invalid_finding(index),
            },
            Some(_) => return invalid_finding(index),
        };
        findings.push(Finding {
            path,
            start_line,
            end_line,
            severity,
            category,
            title,
            body,
            suggestion,
            status,
            drop_reason,
            provider_comment_id,
        });
    }
    Ok(Ok(findings))
}

fn invalid_finding(index: usize) -> Result<std::result::Result<Vec<Finding>, Response>> {
    Ok(Err(http::error(
        400,
        "general_argument_invalid",
        &format!(
            "Finding {index} is invalid: it needs path, startLine, endLine (from startLine), severity ({}), category, title and body, with an optional suggestion, status (posted or dropped), dropReason and numeric providerCommentId.",
            SEVERITIES.join(", ")
        ),
    )?))
}

pub(crate) async fn update_tier(request: &mut Request, env: &Env, raw: &str) -> Result<Response> {
    let id = match require_id("reviewId", raw)? {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let (project, db, body) = match project_body(request, env).await? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let review = match require_review(&db, &project, &id).await? {
        Ok(review) => review,
        Err(response) => return Ok(response),
    };
    if review.status != "completed" {
        return http::error(
            409,
            "review_status_invalid",
            &format!("Review is {}, only a completed review has a tier.", review.status),
        );
    }
    let tier = match string_param(request, &body, "tier")? {
        Ok(tier) => tier,
        Err(response) => return Ok(response),
    };
    if !TIERS.contains(&tier.as_str()) {
        return invalid_parameter("tier", "Value must be one of: S, A, B, C, D, F");
    }
    let tier_reason = match optional_string(&body, "tierReason")? {
        Ok(value) => value.unwrap_or_default(),
        Err(response) => return Ok(response),
    };
    if tier_reason.len() > 2048 {
        return invalid_parameter("tierReason", "Value must be at most 2048 characters");
    }
    let now = query::now()?;
    let changed = db
        .prepare(
            "UPDATE platform_review_reviews SET tier=?3, tier_reason=?4, updated_at=?5
             WHERE project_id=?1 AND id=?2 AND status='completed' RETURNING id",
        )
        .bind_refs([
            &D1Type::Text(&project),
            &D1Type::Text(&review.id),
            &D1Type::Text(&tier),
            &D1Type::Text(&tier_reason),
            &D1Type::Text(&now),
        ])?
        .first::<String>(Some("id"))
        .await?;
    if changed.is_none() {
        return http::error(
            409,
            "review_status_invalid",
            "The review has already ended and its status can no longer change.",
        );
    }
    no_content()
}

#[derive(Deserialize)]
struct AuthorRow {
    sequence: i64,
    created_at: String,
    repository_sequence: i64,
    provider_pull_request_id: String,
    provider_pull_request_author: String,
    verdict: String,
    tier: String,
}

#[derive(Deserialize)]
struct CountRow {
    review_sequence: i64,
    severity: String,
    status: String,
    category: String,
}

struct Author {
    author: String,
    pulls: i64,
    reviews: i64,
    approved: i64,
    approved_first: i64,
    findings: i64,
    critical: i64,
    major: i64,
    resolved: i64,
    dismissed: i64,
    tiers: Vec<usize>,
    last_review_at: String,
}

fn range(request: &Request) -> Result<std::result::Result<(&'static str, i64, Option<String>), Response>> {
    let value = super::query_param(request, "range")?.unwrap_or_else(|| "30d".to_owned());
    let Some((name, days)) = RANGES.iter().find(|(name, _)| *name == value.as_str()) else {
        return Ok(Err(invalid_parameter("range", "Value must be one of: 7d, 30d, 90d")?));
    };
    let repository = match super::query_param(request, "repositoryId")? {
        Some(value) if !value.is_empty() => match require_id("repositoryId", &value)? {
            Ok(value) => Some(value),
            Err(response) => return Ok(Err(response)),
        },
        _ => None,
    };
    Ok(Ok((*name, *days, repository)))
}

async fn completed_reviews(
    db: &D1Database,
    project: &str,
    since: &str,
    repository: Option<&str>,
) -> Result<Vec<AuthorRow>> {
    let mut sql = String::from(
        "SELECT sequence, created_at, repository_sequence, provider_pull_request_id,
                provider_pull_request_author, verdict, tier
         FROM platform_review_reviews
         WHERE project_id=?1 AND status='completed' AND created_at>=?2",
    );
    let mut args = vec![D1Type::Text(project), D1Type::Text(since)];
    if let Some(repository) = repository {
        sql.push_str(" AND repository_id=?3");
        args.push(D1Type::Text(repository));
    }
    sql.push_str(" ORDER BY created_at DESC, sequence DESC LIMIT 5000");
    query::rows(db, &sql, &args).await
}

async fn findings_for(db: &D1Database, project: &str, sequences: &[i64]) -> Result<Vec<CountRow>> {
    let mut rows = Vec::new();
    for chunk in sequences.chunks(50) {
        let mut sql = String::from(
            "SELECT review_sequence, severity, status, category FROM platform_review_findings
             WHERE project_id=?1 AND status<>'dropped' AND review_sequence IN (",
        );
        let mut args = vec![D1Type::Text(project)];
        for (index, sequence) in chunk.iter().enumerate() {
            if index > 0 {
                sql.push(',');
            }
            sql.push_str(&format!("?{}", index + 2));
            args.push(D1Type::Real(*sequence as f64));
        }
        sql.push(')');
        rows.extend(query::rows::<CountRow>(db, &sql, &args).await?);
    }
    Ok(rows)
}

pub(crate) async fn authors(request: &mut Request, env: &Env, grant: &Grant) -> Result<Response> {
    let (_, days, repository) = match range(request)? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let since = crate::account::iso(worker::Date::now().as_millis() as i64 - days * 86_400_000)?;
    let db = env.d1("PLATFORM")?;
    let reviews = completed_reviews(&db, &grant.project, &since, repository.as_deref()).await?;
    let sequences: Vec<i64> = reviews.iter().map(|review| review.sequence).collect();
    let mut counts: std::collections::HashMap<i64, [i64; 5]> = std::collections::HashMap::new();
    for finding in findings_for(&db, &grant.project, &sequences).await? {
        let count = counts.entry(finding.review_sequence).or_insert([0i64; 5]);
        count[0] += 1;
        if finding.severity == "critical" {
            count[1] += 1;
        }
        if finding.severity == "major" {
            count[2] += 1;
        }
        if finding.status == "resolved" {
            count[3] += 1;
        }
        if finding.status == "dismissed" {
            count[4] += 1;
        }
    }

    // Pull requests by repository and number, each with its reviews oldest first.
    let mut pulls: Vec<Vec<&AuthorRow>> = Vec::new();
    let mut index: std::collections::HashMap<(i64, &str), usize> = std::collections::HashMap::new();
    for review in reviews.iter().rev() {
        let key = (review.repository_sequence, review.provider_pull_request_id.as_str());
        match index.get(&key) {
            Some(position) => pulls[*position].push(review),
            None => {
                index.insert(key, pulls.len());
                pulls.push(vec![review]);
            }
        }
    }

    let mut authors: Vec<Author> = Vec::new();
    let mut positions: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for pull in pulls {
        let first = pull[0];
        let latest = pull[pull.len() - 1];
        let mut name = String::new();
        for review in &pull {
            if !review.provider_pull_request_author.is_empty() {
                name = review.provider_pull_request_author.clone();
            }
        }
        let position = match positions.get(&name) {
            Some(position) => *position,
            None => {
                positions.insert(name.clone(), authors.len());
                authors.push(Author {
                    author: name.clone(),
                    pulls: 0,
                    reviews: 0,
                    approved: 0,
                    approved_first: 0,
                    findings: 0,
                    critical: 0,
                    major: 0,
                    resolved: 0,
                    dismissed: 0,
                    tiers: Vec::new(),
                    last_review_at: String::new(),
                });
                authors.len() - 1
            }
        };
        let author = &mut authors[position];
        author.pulls += 1;
        author.reviews += pull.len() as i64;
        if latest.verdict == "approve" {
            author.approved += 1;
        }
        if first.verdict == "approve" {
            author.approved_first += 1;
        }
        if let Some(tier) = TIERS.iter().position(|tier| *tier == latest.tier) {
            author.tiers.push(tier);
        }
        for review in &pull {
            if let Some(count) = counts.get(&review.sequence) {
                author.findings += count[0];
                author.critical += count[1];
                author.major += count[2];
                author.resolved += count[3];
                author.dismissed += count[4];
            }
        }
        if latest.created_at > author.last_review_at {
            author.last_review_at = latest.created_at.clone();
        }
    }

    let mut documents: Vec<Value> = authors
        .into_iter()
        .map(|author| {
            let tier = if author.tiers.is_empty() {
                String::new()
            } else {
                let sum: usize = author.tiers.iter().sum();
                let average = (sum as f64 / author.tiers.len() as f64).round() as usize;
                TIERS[average.min(TIERS.len() - 1)].to_owned()
            };
            json!({
                "author": author.author,
                "pulls": author.pulls,
                "reviews": author.reviews,
                "approved": author.approved,
                "approvedFirst": author.approved_first,
                "findings": author.findings,
                "critical": author.critical,
                "major": author.major,
                "resolved": author.resolved,
                "dismissed": author.dismissed,
                "tier": tier,
                "lastReviewAt": author.last_review_at,
            })
        })
        .collect();
    documents.sort_by(|a, b| {
        let key = |value: &Value| (value["pulls"].as_i64().unwrap_or(0), value["reviews"].as_i64().unwrap_or(0));
        key(b).cmp(&key(a))
    });
    let total = documents.len();
    document(json!({ "authors": documents, "total": total }))
}

#[derive(Deserialize)]
struct CategoryRow {
    category: String,
    status: String,
}

pub(crate) async fn categories(request: &mut Request, env: &Env, grant: &Grant) -> Result<Response> {
    let (_, days, repository) = match range(request)? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let since = crate::account::iso(worker::Date::now().as_millis() as i64 - days * 86_400_000)?;
    let db = env.d1("PLATFORM")?;
    let reviews = completed_reviews(&db, &grant.project, &since, repository.as_deref()).await?;
    let sequences: Vec<i64> = reviews.iter().map(|review| review.sequence).collect();

    let mut grouped: Vec<(String, i64, i64, i64)> = Vec::new();
    let mut positions: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for chunk in sequences.chunks(50) {
        let mut sql = String::from(
            "SELECT review_sequence, category, status FROM platform_review_findings
             WHERE project_id=?1 AND status<>'dropped' AND review_sequence IN (",
        );
        let mut args = vec![D1Type::Text(&grant.project)];
        for (index, sequence) in chunk.iter().enumerate() {
            if index > 0 {
                sql.push(',');
            }
            sql.push_str(&format!("?{}", index + 2));
            args.push(D1Type::Real(*sequence as f64));
        }
        sql.push(')');
        for finding in query::rows::<CategoryRow>(&db, &sql, &args).await? {
            let position = match positions.get(&finding.category) {
                Some(position) => *position,
                None => {
                    positions.insert(finding.category.clone(), grouped.len());
                    grouped.push((finding.category.clone(), 0, 0, 0));
                    grouped.len() - 1
                }
            };
            let entry = &mut grouped[position];
            entry.1 += 1;
            if finding.status == "resolved" {
                entry.2 += 1;
            }
            if finding.status == "dismissed" {
                entry.3 += 1;
            }
        }
    }
    let mut documents: Vec<Value> = grouped
        .into_iter()
        .map(|(category, findings, resolved, dismissed)| {
            json!({
                "category": category,
                "findings": findings,
                "resolved": resolved,
                "dismissed": dismissed,
            })
        })
        .collect();
    documents.sort_by(|a, b| {
        let key = |value: &Value| (value["dismissed"].as_i64().unwrap_or(0), value["findings"].as_i64().unwrap_or(0));
        key(b).cmp(&key(a))
    });
    let total = documents.len();
    document(json!({ "categories": documents, "total": total }))
}

/// Reviews of one pull request as the review service reads them back, newest first.
pub(crate) async fn pull_records(
    db: &D1Database,
    project: &str,
    repository_sequence: i64,
    pull: i64,
) -> Result<Vec<Value>> {
    let rows = query::rows::<Review>(
        db,
        "SELECT id, sequence, repository_id, repository_sequence, provider_repository_id,
                provider_repository_owner, provider_repository_name, provider_pull_request_id,
                provider_pull_request_author, provider_commit_hash, provider_base_commit_hash,
                trigger, provider_comment_id, status, verdict, tier, tier_reason, summary,
                walkthrough, reason, provider_review_id, strength, started_at, completed_at,
                created_at, updated_at
         FROM platform_review_reviews
         WHERE project_id=?1 AND repository_sequence=?2 AND provider_pull_request_id=?3
         ORDER BY sequence DESC LIMIT 100",
        &[D1Type::Text(project), D1Type::Real(repository_sequence as f64), D1Type::Text(&pull.to_string())],
    )
    .await?;
    rows.iter().map(record).collect()
}

fn record(review: &Review) -> Result<Value> {
    let mut record = json!({
        "id": review.id,
        "status": review.status,
        "trigger": review.trigger,
        "headSha": review.provider_commit_hash,
        "summary": review.summary,
        "tierReason": review.tier_reason,
        "walkthrough": serde_json::from_str::<Value>(&review.walkthrough)?,
    });
    for (key, value) in [("verdict", &review.verdict), ("tier", &review.tier), ("completedAt", &review.completed_at)] {
        if !value.is_empty() {
            record[key] = Value::String(value.clone());
        }
    }
    Ok(record)
}
