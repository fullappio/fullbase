//! Code review API (`/v1/reviews`) and advisor reports (`/v1/reports`).
//!
//! The surface follows `src/Appwrite/Platform/Modules/Reviews` and `Advisor`. Console routes
//! answer a console admin or a project key holding the resource scope; the internal routes the
//! review service (appwrite/hansi) reports through prove themselves with `_APP_REVIEWS_SECRET`
//! and name the project in the call.
//!
//! A local, deterministic analysis engine (`reviews/engine.rs`) reads the project's collections,
//! attributes, indexes and permissions. `POST /v1/reviews` turns its findings into a completed
//! review, and `POST /v1/reports` turns the same findings into a `databaseAnalyzer` report with
//! Advisor insights and index CTAs. The review service routes still accept an external service's
//! reports through `_APP_REVIEWS_SECRET`; code-repository tokens and pull-request analysis remain
//! explicit 501s because no GitHub App client is deployed.

mod engine;
mod learning;
mod query;
mod report;
mod repository;
mod review;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{
    access::{self, Access, Denial, Scope},
    account::{input_with_limit, invalid_parameter},
    collections::decode_id,
    databases::valid_id,
    http, origin, project,
};

pub(crate) const REVIEWS_READ: &[&str] = &["reviews.read"];
pub(crate) const REVIEWS_WRITE: &[&str] = &["reviews.write"];
pub(crate) const REPORTS_READ: &[&str] = &["reports.read"];
pub(crate) const REPORTS_WRITE: &[&str] = &["reports.write"];
pub(crate) const INSIGHTS_READ: &[&str] = &["insights.read"];
pub(crate) const INSIGHTS_WRITE: &[&str] = &["insights.write"];

const MAX_BODY: usize = 1_048_576;

pub fn matches(path: &str) -> bool {
    path == "/v1/reviews"
        || path.starts_with("/v1/reviews/")
        || path == "/v1/reports"
        || path.starts_with("/v1/reports/")
}

pub async fn respond(request: &mut Request, env: &Env) -> Result<Response> {
    let path = request.path();
    let Some(route) = Route::lookup(request.method(), path.as_str()) else {
        return http::route_not_found();
    };
    route.respond(request, env).await
}

pub(crate) enum Route<'a> {
    ListRepositories,
    CreateRepository,
    UpdateRepositoryStrength(&'a str),
    DeleteRepository(&'a str),
    UpdateInstallation(&'a str),
    ListReviews,
    CreateReview,
    UpdateReview(&'a str),
    DeleteReview(&'a str),
    GetReview(&'a str),
    ListReviewEvents(&'a str),
    ListAuthors,
    ListCategories,
    ListLearnings,
    DeleteLearning(&'a str),
    ListReports,
    CreateReport,
    GetReport(&'a str),
    DeleteReport(&'a str),
    ListInsights(&'a str),
    GetInsight(&'a str, &'a str),
    UpdateInsightStatus(&'a str, &'a str),
    UpdateReviewStatus(&'a str),
    UpdateReviewTier(&'a str),
    CreateReviewEvents(&'a str),
    CreateReviewUsage(&'a str),
    CreateRepositoryToken(&'a str),
    CreateRepositoryUsage(&'a str),
    ListPullReviews(&'a str, &'a str),
    ListPullFindings(&'a str, &'a str),
    UpdatePullFindingsStatus(&'a str, &'a str),
    ListRepositoryLearnings(&'a str),
    CreateRepositoryLearning(&'a str),
}

impl<'a> Route<'a> {
    pub fn lookup(method: Method, path: &'a str) -> Option<Self> {
        if let Some(rest) = path.strip_prefix("/v1/reviews").filter(|rest| rest.is_empty() || rest.starts_with('/')) {
            return Self::reviews(method, rest);
        }
        let rest = path.strip_prefix("/v1/reports").filter(|rest| rest.is_empty() || rest.starts_with('/'))?;
        Self::reports(method, rest)
    }

    fn reviews(method: Method, rest: &'a str) -> Option<Self> {
        let segments: Vec<&str> =
            rest.strip_prefix('/').unwrap_or_default().split('/').filter(|s| !s.is_empty()).collect();
        Some(match (method, segments.as_slice()) {
            (Method::Get, []) => Self::ListReviews,
            (Method::Post, []) => Self::CreateReview,
            (Method::Get, ["authors"]) => Self::ListAuthors,
            (Method::Get, ["categories"]) => Self::ListCategories,
            (Method::Get, ["learnings"]) => Self::ListLearnings,
            (Method::Delete, ["learnings", id]) => Self::DeleteLearning(id),
            (Method::Get, ["repositories"]) => Self::ListRepositories,
            (Method::Post, ["repositories"]) => Self::CreateRepository,
            (Method::Delete, ["repositories", id]) => Self::DeleteRepository(id),
            (Method::Patch, ["repositories", id, "strength"]) => Self::UpdateRepositoryStrength(id),
            (Method::Post, ["repositories", id, "tokens"]) => Self::CreateRepositoryToken(id),
            (Method::Post, ["repositories", id, "usage"]) => Self::CreateRepositoryUsage(id),
            (Method::Get, ["repositories", id, "learnings"]) => Self::ListRepositoryLearnings(id),
            (Method::Post, ["repositories", id, "learnings"]) => Self::CreateRepositoryLearning(id),
            (Method::Get, ["repositories", id, "pulls", pull, "reviews"]) => Self::ListPullReviews(id, pull),
            (Method::Get, ["repositories", id, "pulls", pull, "findings"]) => Self::ListPullFindings(id, pull),
            (Method::Patch, ["repositories", id, "pulls", pull, "findings", "status"]) => {
                Self::UpdatePullFindingsStatus(id, pull)
            }
            (Method::Patch, ["installations", id]) => Self::UpdateInstallation(id),
            (Method::Get, [id]) => Self::GetReview(id),
            (Method::Patch, [id]) => Self::UpdateReview(id),
            (Method::Delete, [id]) => Self::DeleteReview(id),
            (Method::Get, [id, "events"]) => Self::ListReviewEvents(id),
            (Method::Post, [id, "events"]) => Self::CreateReviewEvents(id),
            (Method::Patch, [id, "status"]) => Self::UpdateReviewStatus(id),
            (Method::Patch, [id, "tier"]) => Self::UpdateReviewTier(id),
            (Method::Post, [id, "usage"]) => Self::CreateReviewUsage(id),
            _ => return None,
        })
    }

    fn reports(method: Method, rest: &'a str) -> Option<Self> {
        let segments: Vec<&str> =
            rest.strip_prefix('/').unwrap_or_default().split('/').filter(|s| !s.is_empty()).collect();
        Some(match (method, segments.as_slice()) {
            (Method::Get, []) => Self::ListReports,
            (Method::Post, []) => Self::CreateReport,
            (Method::Get, [id]) => Self::GetReport(id),
            (Method::Delete, [id]) => Self::DeleteReport(id),
            (Method::Get, [id, "insights"]) => Self::ListInsights(id),
            (Method::Get, [id, "insights", insight]) => Self::GetInsight(id, insight),
            (Method::Patch, [id, "insights", insight, "status"]) => Self::UpdateInsightStatus(id, insight),
            _ => return None,
        })
    }

    /// Scope an admin route needs, or `None` for a route the review service calls.
    fn scopes(&self) -> Option<&'static [&'static str]> {
        Some(match self {
            Self::ListRepositories
            | Self::ListReviews
            | Self::GetReview(_)
            | Self::ListReviewEvents(_)
            | Self::ListAuthors
            | Self::ListCategories
            | Self::ListLearnings => REVIEWS_READ,
            Self::CreateRepository
            | Self::UpdateRepositoryStrength(_)
            | Self::DeleteRepository(_)
            | Self::UpdateInstallation(_)
            | Self::DeleteLearning(_)
            | Self::CreateReview
            | Self::UpdateReview(_)
            | Self::DeleteReview(_) => REVIEWS_WRITE,
            Self::ListReports | Self::GetReport(_) => REPORTS_READ,
            Self::CreateReport | Self::DeleteReport(_) => REPORTS_WRITE,
            Self::ListInsights(_) | Self::GetInsight(_, _) => INSIGHTS_READ,
            Self::UpdateInsightStatus(_, _) => INSIGHTS_WRITE,
            Self::UpdateReviewStatus(_)
            | Self::UpdateReviewTier(_)
            | Self::CreateReviewEvents(_)
            | Self::CreateReviewUsage(_)
            | Self::CreateRepositoryToken(_)
            | Self::CreateRepositoryUsage(_)
            | Self::ListPullReviews(_, _)
            | Self::ListPullFindings(_, _)
            | Self::UpdatePullFindingsStatus(_, _)
            | Self::ListRepositoryLearnings(_)
            | Self::CreateRepositoryLearning(_) => return None,
        })
    }

    async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        if let Some(scopes) = self.scopes() {
            let grant = match admin(request, env, scopes).await? {
                Ok(grant) => grant,
                Err(response) => return Ok(response),
            };
            return self.admin(request, env, &grant).await;
        }
        if let Err(response) = service(request, env).await? {
            return Ok(response);
        }
        self.authenticated(request, env).await
    }

    async fn admin(self, request: &mut Request, env: &Env, grant: &Grant) -> Result<Response> {
        match self {
            Self::ListRepositories => repository::list(request, env, grant).await,
            Self::CreateRepository => repository::create(request, env, grant).await,
            Self::UpdateRepositoryStrength(id) => repository::update_strength(request, env, grant, id).await,
            Self::DeleteRepository(id) => repository::delete(env, grant, id).await,
            Self::UpdateInstallation(id) => repository::update_installation(request, env, grant, id).await,
            Self::ListReviews => review::list(request, env, grant).await,
            Self::CreateReview => review::create(request, env, grant).await,
            Self::UpdateReview(id) => review::update(request, env, grant, id).await,
            Self::DeleteReview(id) => review::delete(env, grant, id).await,
            Self::GetReview(id) => review::get(env, grant, id).await,
            Self::ListReviewEvents(id) => review::list_events(request, env, grant, id).await,
            Self::ListAuthors => review::authors(request, env, grant).await,
            Self::ListCategories => review::categories(request, env, grant).await,
            Self::ListLearnings => learning::list(request, env, grant).await,
            Self::DeleteLearning(id) => learning::delete(env, grant, id).await,
            Self::ListReports => report::list(request, env, grant).await,
            Self::CreateReport => report::create(request, env, grant).await,
            Self::GetReport(id) => report::get(env, grant, id).await,
            Self::DeleteReport(id) => report::delete(env, grant, id).await,
            Self::ListInsights(id) => report::list_insights(request, env, grant, id).await,
            Self::GetInsight(id, insight) => report::get_insight(env, grant, id, insight).await,
            Self::UpdateInsightStatus(id, insight) => {
                report::update_insight_status(request, env, grant, id, insight).await
            }
            _ => unreachable!("service routes are dispatched elsewhere"),
        }
    }

    async fn authenticated(self, request: &mut Request, env: &Env) -> Result<Response> {
        match self {
            Self::UpdateReviewStatus(id) => review::update_status(request, env, id).await,
            Self::UpdateReviewTier(id) => review::update_tier(request, env, id).await,
            Self::CreateReviewEvents(id) => review::create_events(request, env, id).await,
            Self::CreateReviewUsage(id) => review::create_usage(request, env, id).await,
            Self::CreateRepositoryToken(id) => repository::token(request, env, id).await,
            Self::CreateRepositoryUsage(id) => repository::usage(request, env, id).await,
            Self::ListPullReviews(id, pull) => repository::pull_reviews(request, env, id, pull).await,
            Self::ListPullFindings(id, pull) => learning::pull_findings(request, env, id, pull).await,
            Self::UpdatePullFindingsStatus(id, pull) => learning::update_findings_status(request, env, id, pull).await,
            Self::ListRepositoryLearnings(id) => learning::repository_list(request, env, id).await,
            Self::CreateRepositoryLearning(id) => learning::repository_create(request, env, id).await,
            _ => unreachable!("admin routes are dispatched elsewhere"),
        }
    }
}

/// The console admin or scoped project key a `/v1/reviews` and `/v1/reports` route answers.
pub(crate) struct Grant {
    pub project: String,
    pub actor: String,
    pub key: bool,
}

async fn admin(
    request: &Request,
    env: &Env,
    scopes: &'static [&'static str],
) -> Result<std::result::Result<Grant, Response>> {
    let project = access::request_project(request)?;
    let db = env.d1("PLATFORM")?;
    // Project existence, REST state and session validity first, so a missing project answers
    // project_not_found rather than a scope error.
    if let Access::Denied(denial) = access::require_project(request, env, Scope::Public, &project).await? {
        return Ok(Err(denial.response()?));
    }
    let key = request.headers().get("x-appwrite-key")?.filter(|value| !value.is_empty());
    if key.is_some() {
        let (_, granted) = match access::resolve_standard_key(env, &db, request, &project).await? {
            Ok(key) => key,
            Err(denial) => return Ok(Err(key_denial(denial)?)),
        };
        if !granted.iter().any(|scope| scopes.contains(&scope.as_str())) {
            return Ok(Err(Denial::Scope { names: scopes, role: "applications" }.response()?));
        }
        return Ok(Ok(Grant { project, actor: String::new(), key: true }));
    }
    let (proof, actor) = match project::console_proof(request, &db).await? {
        Ok(proof) => proof,
        Err(denial) => return Ok(Err(denial.response()?)),
    };
    let sql = format!("SELECT 1 AS granted FROM platform_projects WHERE id=?1 AND {}", project::GRANTED);
    let granted = db
        .prepare(sql)
        .bind_refs([&D1Type::Text(&project), &D1Type::Text(&proof), &D1Type::Text(&serde_json::to_string(scopes)?)])?
        .first::<u8>(Some("granted"))
        .await?
        .is_some();
    if !granted {
        return Ok(Err(Denial::Unauthorized.response()?));
    }
    Ok(Ok(Grant { project, actor, key: false }))
}

fn key_denial(denial: Denial) -> Result<Response> {
    match denial {
        Denial::KeyExpired => http::error(
            401,
            "project_key_expired",
            "The project key has expired. Please generate a new key using the Appwrite console.",
        ),
        Denial::ProjectHeaderRequired => http::error(
            403,
            "project_id_missing",
            "When using project API key, make sure to pass x-appwrite-project header with your project ID.",
        ),
        denial => denial.response(),
    }
}

/// Checks the shared secret the review service reports with. An unset secret refuses every
/// call instead of accepting an empty header.
async fn service(request: &Request, env: &Env) -> Result<std::result::Result<(), Response>> {
    let secret = origin::variable(env, "_APP_REVIEWS_SECRET").unwrap_or_default();
    let provided = request.headers().get("x-appwrite-reviews-secret")?.unwrap_or_default();
    if secret.is_empty() || !constant_time_eq(secret.as_bytes(), provided.as_bytes()) {
        return Ok(Err(http::error(401, "user_unauthorized", "Invalid reviews secret.")?));
    }
    Ok(Ok(()))
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len() && left.iter().zip(right).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

pub(crate) fn reviews_enabled(env: &Env) -> bool {
    origin::variable(env, "_APP_REVIEWS_SECRET").is_some_and(|secret| !secret.is_empty())
}

/// A path or body ID, decoded the way the reference `UID` validator reads it.
pub(crate) fn require_id(field: &str, raw: &str) -> Result<std::result::Result<String, Response>> {
    match decode_id(raw) {
        Some(id) => Ok(Ok(id.into_owned())),
        None => Ok(Err(invalid_parameter(field, "Value must be a valid UID")?)),
    }
}

pub(crate) fn pull_number(raw: &str) -> Result<std::result::Result<i64, Response>> {
    match raw.parse::<i64>() {
        Ok(value) if value >= 1 => Ok(Ok(value)),
        _ => Ok(Err(invalid_parameter("pullNumber", "Value must be between 1 and 9223372036854775807")?)),
    }
}

fn positive(value: Option<&Value>, name: &str) -> Result<std::result::Result<i64, Response>> {
    let parsed = match value {
        Some(Value::Number(value)) => value.as_i64(),
        Some(Value::String(value)) => value.parse::<i64>().ok(),
        _ => None,
    };
    match parsed.filter(|value| *value >= 1) {
        Some(value) => Ok(Ok(value)),
        None => Ok(Err(invalid_parameter(name, "Value must be between 1 and 9223372036854775807")?)),
    }
}

/// Required positive integer body parameter, such as a pull request number.
pub(crate) fn positive_param(body: &Map<String, Value>, name: &str) -> Result<std::result::Result<i64, Response>> {
    positive(body_field(body, name), name)
}

/// Required pull request number of a body parameter named `pullNumber`.
pub(crate) fn pull_number_param(body: &Map<String, Value>) -> Result<std::result::Result<i64, Response>> {
    positive(body_field(body, "pullNumber"), "pullNumber")
}

/// Optional non-negative integer parameter, from the body or the query string.
pub(crate) fn non_negative_param(
    request: &Request,
    body: &Map<String, Value>,
    name: &str,
) -> Result<std::result::Result<Option<i64>, Response>> {
    let raw = match body_field(body, name).cloned() {
        Some(value) => Some(value),
        None => query_param(request, name)?.map(Value::String),
    };
    let parsed = match raw {
        None => return Ok(Ok(None)),
        Some(Value::Number(value)) => value.as_i64(),
        Some(Value::String(value)) => value.parse::<i64>().ok(),
        Some(_) => None,
    };
    match parsed.filter(|value| *value >= 0) {
        Some(value) => Ok(Ok(Some(value))),
        None => Ok(Err(invalid_parameter(name, "Value must be a non-negative integer")?)),
    }
}

pub(crate) fn required(name: &str) -> Result<Response> {
    http::error(400, "general_argument_invalid", &format!("Param \"{name}\" is not optional."))
}

pub(crate) fn document(value: impl serde::Serialize) -> Result<Response> {
    http::json_response(&value)
}

pub(crate) fn collection(key: &str, page: query::Page) -> Result<Response> {
    http::json_response(&json!({ key: page.documents, "total": page.total }))
}

pub(crate) fn no_content() -> Result<Response> {
    Ok(Response::empty()?.with_status(204))
}

pub(crate) fn created(value: impl serde::Serialize) -> Result<Response> {
    let mut response = document(value)?.with_status(201);
    response.headers_mut().set("Cache-Control", "private, no-store")?;
    Ok(response)
}

pub(crate) async fn project_body(
    request: &mut Request,
    env: &Env,
) -> Result<std::result::Result<(String, D1Database, Map<String, Value>), Response>> {
    let body = match json_body(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(Err(response)),
    };
    let project = match string_param(request, &body, "projectId")? {
        Ok(project) => project,
        Err(response) => return Ok(Err(response)),
    };
    let db = env.d1("PLATFORM")?;
    if !project_exists(&db, &project).await? {
        return Ok(Err(project_missing()?));
    }
    Ok(Ok((project, db, body)))
}

pub(crate) async fn project_query(
    request: &mut Request,
    env: &Env,
) -> Result<std::result::Result<(String, D1Database), Response>> {
    let project = match query_param(request, "projectId")? {
        Some(project) => project,
        None => return Ok(Err(required("projectId")?)),
    };
    if !valid_id(&project) {
        return Ok(Err(invalid_parameter("projectId", "Value must be a valid UID")?));
    }
    let db = env.d1("PLATFORM")?;
    if !project_exists(&db, &project).await? {
        return Ok(Err(project_missing()?));
    }
    Ok(Ok((project, db)))
}

pub(crate) fn project_missing() -> Result<Response> {
    http::error(
        404,
        "project_not_found",
        "Project with the requested ID could not be found. Please check the value of the X-Appwrite-Project header to ensure the correct project ID is being used.",
    )
}

pub(crate) async fn project_exists(db: &D1Database, project: &str) -> Result<bool> {
    Ok(db
        .prepare("SELECT 1 AS present FROM platform_projects WHERE id=?1")
        .bind_refs([&D1Type::Text(project)])?
        .first::<u8>(Some("present"))
        .await?
        .is_some())
}

pub(crate) async fn json_body(request: &mut Request) -> Result<std::result::Result<Map<String, Value>, Response>> {
    if request.inner().body().is_none() || request.headers().get("content-length")?.as_deref() == Some("0") {
        return Ok(Ok(Map::new()));
    }
    match input_with_limit::<Value>(request, MAX_BODY).await? {
        Ok(Value::Object(fields)) => Ok(Ok(fields)),
        Ok(Value::Array(items)) if items.is_empty() => Ok(Ok(Map::new())),
        Ok(_) => Ok(Err(http::error(400, "general_argument_invalid", "Invalid JSON object")?)),
        Err(response) => Ok(Err(response)),
    }
}

pub(crate) fn query_param(request: &Request, name: &str) -> Result<Option<String>> {
    let url = request.url()?;
    Ok(url.query_pairs().filter(|(key, _)| key == name).last().map(|(_, value)| value.into_owned()))
}

pub(crate) fn body_field<'a>(body: &'a Map<String, Value>, name: &str) -> Option<&'a Value> {
    body.get(name).filter(|value| !value.is_null())
}

pub(crate) fn string_param(
    request: &Request,
    body: &Map<String, Value>,
    name: &str,
) -> Result<std::result::Result<String, Response>> {
    let value = match body_field(body, name) {
        Some(Value::String(value)) => Some(value.clone()),
        Some(_) => return Ok(Err(invalid_parameter(name, "Value must be a string")?)),
        None => query_param(request, name)?,
    };
    match value {
        Some(value) => Ok(Ok(value)),
        None => Ok(Err(required(name)?)),
    }
}

pub(crate) fn optional_string(
    body: &Map<String, Value>,
    name: &str,
) -> Result<std::result::Result<Option<String>, Response>> {
    match body_field(body, name) {
        None => Ok(Ok(None)),
        Some(Value::String(value)) => Ok(Ok(Some(value.clone()))),
        Some(_) => Ok(Err(invalid_parameter(name, "Value must be a string")?)),
    }
}

pub(crate) fn body_bool(
    body: &Map<String, Value>,
    name: &str,
    default: bool,
) -> Result<std::result::Result<bool, Response>> {
    match body_field(body, name) {
        None => Ok(Ok(default)),
        Some(Value::Bool(value)) => Ok(Ok(*value)),
        Some(_) => Ok(Err(invalid_parameter(name, "Value must be a boolean")?)),
    }
}

/// Moves a submitted array of objects into owned maps, refusing anything else.
pub(crate) fn object_array(
    body: &Map<String, Value>,
    name: &str,
) -> Result<std::result::Result<Vec<Map<String, Value>>, Response>> {
    match body_field(body, name) {
        None => Ok(Ok(Vec::new())),
        Some(Value::Array(items)) if items.len() <= 100 => {
            let mut entries = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Value::Object(fields) => entries.push(fields.clone()),
                    _ => return Ok(Err(invalid_parameter(name, "Value must be an array of objects")?)),
                }
            }
            Ok(Ok(entries))
        }
        Some(Value::Array(_)) => Ok(Err(invalid_parameter(name, "Too many values")?)),
        Some(_) => Ok(Err(invalid_parameter(name, "Value must be an array of objects")?)),
    }
}

/// The installation row a review repository is connected through. The reference shares one
/// installations collection between VCS and reviews; this port has a VCS table and a reviews
/// table, so both are read and a VCS-only row is mirrored when a repository is enrolled.
#[derive(Deserialize, Clone)]
pub(crate) struct Installation {
    pub id: String,
    pub provider: String,
    pub provider_installation_id: String,
    pub organization: String,
    pub review_new_repositories: u8,
    pub created_at: String,
    pub updated_at: String,
}

const INSTALLATION_COLUMNS: &str =
    "id, provider, provider_installation_id, organization, review_new_repositories, created_at, updated_at";

pub(crate) async fn installation(db: &D1Database, project: &str, id: &str) -> Result<Option<Installation>> {
    if let Some(installation) = installation_from(db, "platform_review_installations", project, id).await? {
        return Ok(Some(installation));
    }
    installation_from(db, "platform_vcs_installations", project, id).await
}

async fn installation_from(db: &D1Database, table: &str, project: &str, id: &str) -> Result<Option<Installation>> {
    db.prepare(format!("SELECT {INSTALLATION_COLUMNS} FROM {table} WHERE project_id=?1 AND id=?2"))
        .bind_refs([&D1Type::Text(project), &D1Type::Text(id)])?
        .first(None)
        .await
}

/// Copies a VCS-only installation into the reviews table so the repository row's foreign key
/// holds and both consumers see the same installation.
pub(crate) async fn mirror_installation(db: &D1Database, project: &str, installation: &Installation) -> Result<()> {
    db.prepare(
        "INSERT INTO platform_review_installations
            (project_id, id, provider, provider_installation_id, organization, personal,
             review_new_repositories, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?7, ?8)
         ON CONFLICT (project_id, id) DO NOTHING",
    )
    .bind_refs([
        &D1Type::Text(project),
        &D1Type::Text(&installation.id),
        &D1Type::Text(&installation.provider),
        &D1Type::Text(&installation.provider_installation_id),
        &D1Type::Text(&installation.organization),
        &D1Type::Integer(i32::from(installation.review_new_repositories != 0)),
        &D1Type::Text(&installation.created_at),
        &D1Type::Text(&installation.updated_at),
    ])?
    .run()
    .await?;
    Ok(())
}

pub(crate) fn installation_model(installation: &Installation) -> Value {
    json!({
        "$id": installation.id,
        "$createdAt": installation.created_at,
        "$updatedAt": installation.updated_at,
        "provider": installation.provider,
        "organization": installation.organization,
        "providerInstallationId": installation.provider_installation_id,
        // The reference fills this from the provider's browser URL only on the VCS endpoints;
        // the Reviews installation update returns the stored document, where it is empty.
        "organizationUrl": "",
        "reviewNewRepositories": installation.review_new_repositories != 0,
    })
}
