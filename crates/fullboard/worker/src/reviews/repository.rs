//! Review repositories and installations.

use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use worker::{
    Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{
    Grant, collection, document, installation, installation_model, invalid_parameter, no_content, optional_string,
    project_body, project_query, query, require_id, required, reviews_enabled, string_param,
};
use crate::{http, identifiers};

const REPOSITORY_FIELDS: &[query::Field] = &[
    query::Field { name: "installationId", sql: "installation_id", kind: query::Kind::Text },
    query::Field { name: "providerRepositoryId", sql: "provider_repository_id", kind: query::Kind::Text },
];

const REPOSITORIES: query::Source =
    query::Source { view: "platform_review_repository_catalog", entity: "Repository", fields: REPOSITORY_FIELDS };

pub(crate) const STRENGTHS: &[&str] = &["basic", "normal", "expert"];

#[derive(Deserialize)]
pub(crate) struct Repository {
    pub id: String,
    pub sequence: i64,
    pub installation_id: String,
    pub provider_repository_id: String,
    pub strength: String,
    pub created_at: String,
    pub updated_at: String,
}

impl Repository {
    fn model(&self) -> Value {
        json!({
            "$id": self.id,
            "$createdAt": self.created_at,
            "$updatedAt": self.updated_at,
            "installationId": self.installation_id,
            "providerRepositoryId": self.provider_repository_id,
            "strength": self.strength,
        })
    }
}

pub(crate) async fn get(db: &D1Database, project: &str, id: &str) -> Result<Option<Repository>> {
    db.prepare(
        "SELECT id, sequence, installation_id, provider_repository_id, strength, created_at, updated_at
         FROM platform_review_repositories WHERE project_id=?1 AND id=?2",
    )
    .bind_refs([&D1Type::Text(project), &D1Type::Text(id)])?
    .first(None)
    .await
}

pub(crate) fn missing() -> Result<Response> {
    http::error(
        404,
        "repository_not_found",
        "Repository with the requested ID could not be found. Check to see if the ID is correct, or create the repository.",
    )
}

pub(crate) async fn list(request: &mut Request, env: &Env, grant: &Grant) -> Result<Response> {
    let db = env.d1("PLATFORM")?;
    let page = match query::page(
        request,
        &db,
        &REPOSITORIES,
        "project_id = ?1",
        &[D1Type::Text(&grant.project)],
        ("$sequence", false),
    )
    .await?
    {
        Ok(page) => page,
        Err(response) => return Ok(response),
    };
    collection("repositories", page)
}

pub(crate) async fn create(request: &mut Request, env: &Env, grant: &Grant) -> Result<Response> {
    if !reviews_enabled(env) {
        return http::error(
            403,
            "general_service_disabled",
            "Reviews are disabled on this instance. Set _APP_REVIEWS_SECRET and run the review service to enable them.",
        );
    }
    let body = match super::json_body(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    let installation_id = match string_param(request, &body, "installationId")? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let installation_id = match require_id("installationId", &installation_id)? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let provider_repository_id = match string_param(request, &body, "providerRepositoryId")? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    // GitHub repository ids are numeric, and this one becomes part of the row's id.
    if provider_repository_id.is_empty()
        || provider_repository_id.len() > 20
        || !provider_repository_id.bytes().all(|byte| byte.is_ascii_digit())
    {
        return invalid_parameter("providerRepositoryId", "Value must be a numeric GitHub repository ID");
    }
    let strength = match optional_string(&body, "strength")? {
        Ok(Some(strength)) => strength,
        Ok(None) => "normal".to_owned(),
        Err(response) => return Ok(response),
    };
    if !STRENGTHS.contains(&strength.as_str()) {
        return invalid_parameter("strength", "Value must be one of: basic, normal, expert");
    }

    let db = env.d1("PLATFORM")?;
    let Some(installation) = installation(&db, &grant.project, &installation_id).await? else {
        return http::error(
            404,
            "installation_not_found",
            "Installation with the requested ID could not be found. Check to see if the ID is correct, or create the installation.",
        );
    };
    if installation.provider != "github" {
        return invalid_parameter("installationId", "Code review supports GitHub repositories only.");
    }
    // A repository's installation row lives in the reviews table; a VCS-only installation is
    // mirrored there first.
    super::mirror_installation(&db, &grant.project, &installation).await?;
    let existing = db
        .prepare(
            "SELECT 1 AS present FROM platform_review_repositories
             WHERE project_id=?1 AND provider_repository_id=?2",
        )
        .bind_refs([&D1Type::Text(&grant.project), &D1Type::Text(&provider_repository_id)])?
        .first::<u8>(Some("present"))
        .await?
        .is_some();
    if existing {
        return already_exists();
    }

    let sequence = project_sequence(&db, &grant.project).await?;
    let derived = format!("reviews-{sequence}-{provider_repository_id}");
    // A derived id longer than a UID cannot be addressed back; the reference relies on the same
    // id, which only stays short while project sequences and repository ids are small.
    let id = if crate::databases::valid_id(&derived) {
        derived
    } else {
        let digest = format!("{:x}", Sha256::digest(format!("{}:{provider_repository_id}", grant.project).as_bytes()));
        format!("reviews-{}", &digest[..16])
    };
    let now = query::now()?;
    let inserted = db
        .prepare(
            "INSERT INTO platform_review_repositories
                (project_id, id, installation_id, provider_repository_id, strength, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)
             RETURNING id",
        )
        .bind_refs([
            &D1Type::Text(&grant.project),
            &D1Type::Text(&id),
            &D1Type::Text(&installation.id),
            &D1Type::Text(&provider_repository_id),
            &D1Type::Text(&strength),
            &D1Type::Text(&now),
        ])?
        .first::<String>(Some("id"))
        .await;
    match inserted {
        Ok(Some(_)) => (),
        Ok(None) => return already_exists(),
        Err(error) if error.to_string().contains("UNIQUE") => return already_exists(),
        Err(error) => return Err(error),
    }
    document_with_status(
        &json!({
            "$id": id,
            "$createdAt": now,
            "$updatedAt": now,
            "installationId": installation.id,
            "providerRepositoryId": provider_repository_id,
            "strength": strength,
        }),
        201,
    )
}

fn document_with_status(value: &Value, status: u16) -> Result<Response> {
    let mut response = document(value)?.with_status(status);
    response.headers_mut().set("Cache-Control", "private, no-store")?;
    Ok(response)
}

fn already_exists() -> Result<Response> {
    http::error(
        409,
        "review_repository_already_exists",
        "Code review is already on for this repository in this project.",
    )
}

async fn project_sequence(db: &D1Database, project: &str) -> Result<i64> {
    db.prepare(
        "SELECT coalesce(CAST(json_extract(project_metadata, '$.sourceSequence') AS INTEGER), rowid) AS sequence
         FROM platform_projects WHERE id=?1",
    )
    .bind_refs([&D1Type::Text(project)])?
    .first::<i64>(Some("sequence"))
    .await?
    .ok_or_else(|| worker::Error::RustError("project disappeared".to_owned()))
}

pub(crate) async fn update_strength(request: &mut Request, env: &Env, grant: &Grant, raw: &str) -> Result<Response> {
    let id = match require_id("repositoryId", raw)? {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let body = match super::json_body(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    let strength = match optional_string(&body, "strength")? {
        Ok(Some(strength)) => strength,
        Ok(None) => return required("strength"),
        Err(response) => return Ok(response),
    };
    if !STRENGTHS.contains(&strength.as_str()) {
        return invalid_parameter("strength", "Value must be one of: basic, normal, expert");
    }
    let db = env.d1("PLATFORM")?;
    let now = query::now()?;
    let changed = db
        .prepare(
            "UPDATE platform_review_repositories SET strength=?3, updated_at=?4
             WHERE project_id=?1 AND id=?2 RETURNING id",
        )
        .bind_refs([&D1Type::Text(&grant.project), &D1Type::Text(&id), &D1Type::Text(&strength), &D1Type::Text(&now)])?
        .first::<String>(Some("id"))
        .await?;
    if changed.is_none() {
        return missing();
    }
    let Some(repository) = get(&db, &grant.project, &id).await? else {
        return missing();
    };
    document(repository.model())
}

pub(crate) async fn delete(env: &Env, grant: &Grant, raw: &str) -> Result<Response> {
    let id = match require_id("repositoryId", raw)? {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let db = env.d1("PLATFORM")?;
    let removed = db
        .prepare("DELETE FROM platform_review_repositories WHERE project_id=?1 AND id=?2 RETURNING id")
        .bind_refs([&D1Type::Text(&grant.project), &D1Type::Text(&id)])?
        .first::<String>(Some("id"))
        .await?;
    if removed.is_none() {
        return missing();
    }
    no_content()
}

pub(crate) async fn update_installation(
    request: &mut Request,
    env: &Env,
    grant: &Grant,
    raw: &str,
) -> Result<Response> {
    if !reviews_enabled(env) {
        return http::error(
            403,
            "general_service_disabled",
            "Reviews are disabled on this instance. Set _APP_REVIEWS_SECRET and run the review service to enable them.",
        );
    }
    let id = match require_id("installationId", raw)? {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let body = match super::json_body(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    let new_repositories = match super::body_bool(&body, "newRepositories", false)? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let db = env.d1("PLATFORM")?;
    let Some(found) = installation(&db, &grant.project, &id).await? else {
        return http::error(
            404,
            "installation_not_found",
            "Installation with the requested ID could not be found. Check to see if the ID is correct, or create the installation.",
        );
    };
    if found.provider != "github" {
        return invalid_parameter("installationId", "Code review supports GitHub repositories only.");
    }
    let now = query::now()?;
    // The reference has one installations collection; both tables here carry the same flag so
    // VCS and reviews agree whichever one a consumer reads.
    let mut statements = Vec::with_capacity(2);
    for table in ["platform_review_installations", "platform_vcs_installations"] {
        statements.push(
            db.prepare(format!(
                "UPDATE {table} SET review_new_repositories=?3, updated_at=?4 WHERE project_id=?1 AND id=?2"
            ))
            .bind_refs([
                &D1Type::Text(&grant.project),
                &D1Type::Text(&id),
                &D1Type::Integer(i32::from(new_repositories)),
                &D1Type::Text(&now),
            ])?,
        );
    }
    db.batch(statements).await?;
    let Some(updated) = installation(&db, &grant.project, &id).await? else {
        return http::error(404, "installation_not_found", "Installation with the requested ID could not be found.");
    };
    document(installation_model(&updated))
}

pub(crate) async fn token(request: &mut Request, env: &Env, raw: &str) -> Result<Response> {
    let id = match require_id("repositoryId", raw)? {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let (project, db, _) = match project_body(request, env).await? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let Some(repository) = get(&db, &project, &id).await? else {
        return missing();
    };
    let Some(installation) = installation(&db, &project, &repository.installation_id).await? else {
        return missing();
    };
    if installation.provider != "github" {
        return invalid_parameter("repositoryId", "Code review supports GitHub repositories only.");
    }
    // Appwrite holds the GitHub App's private key and signs installation tokens with it. The
    // VCS client is not ported to this deployment, so no token can be minted here.
    http::error(
        501,
        "general_service_unsupported",
        "Repository tokens need the GitHub App client, which is not available in this deployment.",
    )
}

pub(crate) async fn usage(request: &mut Request, env: &Env, raw: &str) -> Result<Response> {
    let id = match require_id("repositoryId", raw)? {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let (project, db, body) = match project_body(request, env).await? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    if let Err(response) = super::pull_number_param(&body)? {
        return Ok(response);
    }
    if let Err(response) = super::positive_param(&body, "commentId")? {
        return Ok(response);
    }
    let Some(_repository) = get(&db, &project, &id).await? else {
        return missing();
    };
    // Usage is keyed on the chat row a comment queued. Comments are queued by the VCS webhook,
    // which is not ported, so no chat exists for any comment.
    http::error(
        404,
        "review_chat_not_found",
        "No answer was queued for the requested comment on this repository and pull request.",
    )
}

pub(crate) async fn pull_reviews(request: &mut Request, env: &Env, raw: &str, pull: &str) -> Result<Response> {
    let id = match require_id("repositoryId", raw)? {
        Ok(id) => id,
        Err(response) => return Ok(response),
    };
    let pull = match super::pull_number(pull)? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let (project, db) = match project_query(request, env).await? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    let Some(repository) = get(&db, &project, &id).await? else {
        return missing();
    };
    let records = super::review::pull_records(&db, &project, repository.sequence, pull).await?;
    document(json!({ "reviews": records }))
}

pub(crate) fn validate_usage(usage: &[Map<String, Value>]) -> Result<std::result::Result<Vec<Usage>, Response>> {
    let mut documents = Vec::with_capacity(usage.len());
    for (index, call) in usage.iter().enumerate() {
        let string = |name: &str, max: usize| {
            call.get(name)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty() && value.len() <= max)
                .map(str::to_owned)
        };
        let count = |name: &str| call.get(name).and_then(Value::as_i64).filter(|value| *value >= 0);
        let (Some(role), Some(provider), Some(model)) =
            (string("role", 32), string("provider", 64), string("model", 128))
        else {
            return invalid_usage(index);
        };
        let (Some(input), Some(output), Some(duration)) =
            (count("inputTokens"), count("outputTokens"), count("durationMs"))
        else {
            return invalid_usage(index);
        };
        let cached = match call.get("cachedInputTokens").filter(|value| !value.is_null()) {
            None => 0,
            Some(value) => match value.as_i64().filter(|value| *value >= 0) {
                Some(value) => value,
                None => return invalid_usage(index),
            },
        };
        let reasoning = match call.get("reasoningTokens").filter(|value| !value.is_null()) {
            None => 0,
            Some(value) => match value.as_i64().filter(|value| *value >= 0) {
                Some(value) => value,
                None => return invalid_usage(index),
            },
        };
        documents.push(Usage { role, provider, model, input, output, cached, reasoning, duration });
    }
    Ok(Ok(documents))
}

fn invalid_usage(index: usize) -> Result<std::result::Result<Vec<Usage>, Response>> {
    Ok(Err(http::error(
        400,
        "general_argument_invalid",
        &format!(
            "Usage {index} is invalid: it needs role, provider, model, inputTokens, outputTokens and durationMs, with counts as non-negative integers."
        ),
    )?))
}

pub(crate) struct Usage {
    pub role: String,
    pub provider: String,
    pub model: String,
    pub input: i64,
    pub output: i64,
    pub cached: i64,
    pub reasoning: i64,
    pub duration: i64,
}

impl Usage {
    /// One `reviewUsage` row for a resource (`reviews` or `reviewChats`).
    pub fn insert(
        &self,
        db: &D1Database,
        project: &str,
        resource_type: &str,
        resource_id: &str,
        resource_sequence: i64,
        now: &str,
    ) -> Result<worker::d1::D1PreparedStatement> {
        db.prepare(
            "INSERT INTO platform_review_usage
                (project_id, id, resource_type, resource_id, resource_sequence, role, provider, model,
                 input_tokens, output_tokens, cached_input_tokens, reasoning_tokens, duration, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        )
        .bind_refs([
            &D1Type::Text(project),
            &D1Type::Text(&identifiers::unique()?),
            &D1Type::Text(resource_type),
            &D1Type::Text(resource_id),
            &D1Type::Real(resource_sequence as f64),
            &D1Type::Text(&self.role),
            &D1Type::Text(&self.provider),
            &D1Type::Text(&self.model),
            &D1Type::Real(self.input as f64),
            &D1Type::Real(self.output as f64),
            &D1Type::Real(self.cached as f64),
            &D1Type::Real(self.reasoning as f64),
            &D1Type::Real(self.duration as f64),
            &D1Type::Text(now),
        ])
    }
}
