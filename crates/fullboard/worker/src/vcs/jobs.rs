//! Bounded consumer for `platform_vcs_jobs`.
//!
//! A webhook delivery fans out one durable row per linked resource. The
//! delivery marker (`kind='webhook'`) is only a receipt; the `build` rows are
//! the actual work. This module claims a small batch under a lease, turns a
//! build row into a deployment in the same tables the upload API uses
//! (`platform_compute_deployments`, `platform_compute_uploads`,
//! `platform_compute_build_intents`), and reconciles the row against the
//! deployment status until it settles. Provider payloads are the normalized
//! shape `fan_out` stores, so the four webhook parsers (GitHub, GitLab, Gitea,
//! Bitbucket) need no provider-specific branch here.
//!
//! The consumer is bounded on every axis: at most `BATCH` rows are claimed per
//! pass, every attempt runs under a lease, build retries stop at
//! `BUILD_MAX_ATTEMPTS` or `BUILD_TTL_MS`, and the prune pass deletes at most
//! `PRUNE_BATCH` rows per table. It runs from the VCS webhook handler (a
//! delivery is the natural wake) and from an explicit
//! `GET /v1/vcs/jobs/:id?refresh=1`, so a deployment without Cron wiring still
//! makes progress. The Cron matrix in `events.rs` does not call it yet; wiring
//! that one line is the remaining deployment step.

use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use worker::{
    Date, Env, Fetch, Headers, Method, Request, RequestInit, Result,
    d1::{D1Database, D1Type},
};

use super::Provider;
use crate::{
    account::iso,
    compute_builds::{self, BuildWake},
    compute_models, identifiers, origin,
    storage::keys,
};

const BATCH: usize = 10;
const LEASE_MS: i64 = 120_000;
const BUILD_TTL_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const TERMINAL_RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const PRUNE_BATCH: i32 = 500;
const BUILD_MAX_ATTEMPTS: u32 = 500;
const RETRY_MS: i64 = 30_000;
const RETRY_CAP_MS: i64 = 5 * 60 * 1000;
const LIST_LIMIT: i32 = 50;
const SOURCE_PART_BYTES: usize = 5 * 1024 * 1024;
const STAGING_LIFETIME_MS: i64 = 15 * 60 * 1000;
const FETCH_TIMEOUT_MS: u32 = 30_000;
const DEFAULT_SIZE_LIMIT: u64 = 30_000_000;
const ARCHIVE_HARD_LIMIT: u64 = 128 * 1024 * 1024;

/// Consume a bounded batch and prune expired rows.
pub(crate) async fn scheduled(env: &Env) -> Result<()> {
    let db = env.d1("PLATFORM")?;
    process(&db, env, None).await?;
    prune(&db, None).await
}

/// Consume the caller's project only. The status route uses this so a console
/// session cannot advance work in another tenant.
pub(crate) async fn refresh(env: &Env, project: &str) -> Result<()> {
    let db = env.d1("PLATFORM")?;
    process(&db, env, Some(project)).await?;
    prune(&db, Some(project)).await
}

/// Claim `BATCH` pending or lease-expired rows and apply each outcome.
async fn process(db: &D1Database, env: &Env, project: Option<&str>) -> Result<()> {
    let now = now_ms();
    let lease = identifiers::random_hex::<16>()?;
    let claimed = claim(db, &lease, now, project).await?;
    for job in claimed {
        let outcome = match job.kind.as_str() {
            // The delivery marker only proves the webhook was recorded.
            "webhook" | "installation" => Outcome::Done("The delivery is recorded."),
            "build" => apply_build(env, db, &job, now).await?,
            _ => Outcome::Failed("Unknown VCS job kind.".to_owned()),
        };
        settle(db, &job, &lease, outcome, now).await?;
    }
    Ok(())
}

async fn claim(db: &D1Database, lease: &str, now: i64, project: Option<&str>) -> Result<Vec<ClaimedJob>> {
    let scope = if project.is_some() { " AND project_id=?6" } else { "" };
    db.prepare(format!(
        "UPDATE platform_vcs_jobs
         SET status='processing', lease=?1, lease_until_ms=?2, attempts=attempts+1, updated_at=?3
         WHERE (project_id,id) IN (
           SELECT project_id,id FROM platform_vcs_jobs
           WHERE ((status='pending' AND available_at_ms<=?4)
              OR (status='processing' AND lease_until_ms<?4)){scope}
           ORDER BY available_at_ms, created_at_ms, project_id, id
           LIMIT ?5
         )
         RETURNING project_id,id,provider,kind,event,delivery_id,installation_id,provider_repository_id,
                   resource_type,resource_id,payload,attempts,created_at_ms"
    ))
    .bind_refs(
        [
            D1Type::Text(lease),
            D1Type::Real((now + LEASE_MS) as f64),
            D1Type::Text(&stamp()?),
            D1Type::Real(now as f64),
            D1Type::Integer(BATCH as i32),
            D1Type::Text(project.unwrap_or_default()),
        ]
        .iter(),
    )?
    .all()
    .await?
    .results::<ClaimedJob>()
}

#[derive(Deserialize)]
struct ClaimedJob {
    project_id: String,
    id: String,
    provider: String,
    kind: String,
    event: String,
    delivery_id: String,
    installation_id: String,
    provider_repository_id: String,
    resource_type: String,
    resource_id: String,
    payload: String,
    attempts: u32,
    created_at_ms: i64,
}

enum Outcome {
    Done(&'static str),
    Failed(String),
    Retry(String, i64),
}

impl Outcome {
    fn failed(message: impl Into<String>) -> Self {
        Self::Failed(message.into())
    }
}

fn retry_delay(attempts: u32) -> i64 {
    (i64::from(attempts.max(1)) * RETRY_MS).min(RETRY_CAP_MS)
}

async fn settle(db: &D1Database, job: &ClaimedJob, lease: &str, outcome: Outcome, now: i64) -> Result<()> {
    let (status, note, available, finished) = match outcome {
        Outcome::Done(note) => ("done", note.to_owned(), 0, Some(now)),
        Outcome::Failed(note) => ("failed", note, 0, Some(now)),
        Outcome::Retry(note, delay) => ("pending", note, now + delay.max(0), None),
    };
    db.prepare(
        "UPDATE platform_vcs_jobs
         SET status=?3,last_error=?4,available_at_ms=?5,finished_at_ms=?6,
             lease='',lease_until_ms=0,updated_at=?7
         WHERE project_id=?1 AND id=?2 AND lease=?8",
    )
    .bind_refs(
        [
            D1Type::Text(&job.project_id),
            D1Type::Text(&job.id),
            D1Type::Text(status),
            D1Type::Text(&note),
            D1Type::Real(available as f64),
            finished.map_or(D1Type::Null, |value| D1Type::Real(value as f64)),
            D1Type::Text(&stamp()?),
            D1Type::Text(lease),
        ]
        .iter(),
    )?
    .run()
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Build jobs
// ---------------------------------------------------------------------------

/// The normalized payload `fan_out` writes. Provider parsers already mapped
/// GitHub/GitLab/Gitea/Bitbucket fields into this shape.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct BuildPayload {
    branch: String,
    branch_url: String,
    branch_created: bool,
    branch_deleted: bool,
    repository_id: String,
    repository_name: String,
    repository_url: String,
    commit_hash: String,
    owner: String,
    author_url: String,
    head_commit_author_name: String,
    head_commit_author_email: String,
    head_commit_message: String,
    head_commit_url: String,
    external: bool,
    pull_request_number: String,
    action: String,
    affected_files: Vec<String>,
}

/// Deterministic deployment id for a job: a retried or twice-claimed job maps
/// to the same deployment, and `INSERT OR IGNORE`-style guards make creation
/// idempotent.
fn deployment_id(project: &str, job: &str) -> String {
    let digest = Sha256::digest(format!("vcs-build:{project}:{job}").as_bytes());
    format!("{digest:x}")[..20].to_owned()
}

#[derive(Deserialize)]
struct Resource {
    source_sequence: String,
    document: String,
}

#[derive(Deserialize)]
struct DeploymentRow {
    status: String,
    document: String,
}

async fn apply_build(env: &Env, db: &D1Database, job: &ClaimedJob, now: i64) -> Result<Outcome> {
    if job.attempts > BUILD_MAX_ATTEMPTS || now.saturating_sub(job.created_at_ms) > BUILD_TTL_MS {
        return Ok(Outcome::Failed("The build job expired before a deployment completed.".to_owned()));
    }
    let Some(provider) = Provider::parse(&job.provider) else {
        return Ok(Outcome::Failed("The job names an unknown VCS provider.".to_owned()));
    };
    if !matches!(provider, Provider::GitHub | Provider::GitLab | Provider::Gitea | Provider::Bitbucket) {
        return Ok(Outcome::Failed("This provider does not produce deployment builds.".to_owned()));
    }
    if job.resource_type != "function" && job.resource_type != "site" {
        return Ok(Outcome::Done("The job does not target a deployable resource."));
    }
    let payload: BuildPayload = match serde_json::from_str(&job.payload) {
        Ok(payload) => payload,
        Err(_) => return Ok(Outcome::Failed("The queued build payload is invalid.".to_owned())),
    };
    if payload.branch_deleted || payload.commit_hash.chars().all(|character| character == '0') {
        return Ok(Outcome::Done("The delivery reports a deleted branch."));
    }
    if payload.branch.is_empty() {
        return Ok(Outcome::Done("The delivery carries no branch."));
    }
    if payload.action == "closed" {
        return Ok(Outcome::Done("The pull request is closed."));
    }

    let resource = db
        .prepare(
            "SELECT source_sequence,document FROM platform_compute_resources
             WHERE project_id=?1 AND kind=?2 AND id=?3",
        )
        .bind_refs(
            [job.project_id.as_str(), job.resource_type.as_str(), job.resource_id.as_str()].map(D1Type::Text).iter(),
        )?
        .first::<Resource>(None)
        .await?;
    let Some(resource) = resource else {
        return Ok(Outcome::Done("The linked resource was removed."));
    };
    let model: Value = serde_json::from_str(&resource.document)?;
    let installation_id = model["installationId"].as_str().unwrap_or_default();
    if installation_id.is_empty() {
        return Ok(Outcome::Done("The resource is no longer connected to a repository."));
    }
    let Some(installation) = super::installation_row(db, &job.project_id, installation_id).await? else {
        return Ok(Outcome::Done("The installation that linked the resource was removed."));
    };
    if installation.provider != provider.key() {
        return Ok(Outcome::Done("The installation belongs to another provider."));
    }
    if !job.installation_id.is_empty() && installation.provider_installation_id != job.installation_id {
        return Ok(Outcome::Done("The delivery belongs to a previous installation."));
    }
    let configured_repository = model["providerRepositoryId"].as_str().unwrap_or_default();
    if !configured_repository.is_empty()
        && !job.provider_repository_id.is_empty()
        && configured_repository != job.provider_repository_id
    {
        return Ok(Outcome::Done("The delivery belongs to another repository."));
    }
    let configured_branch = model["providerBranch"].as_str().unwrap_or_default();
    if !payload.external && !configured_branch.is_empty() && configured_branch != payload.branch {
        return Ok(Outcome::Done("The delivery is not for the configured deployment branch."));
    }
    if payload.commit_hash.is_empty() {
        return Ok(Outcome::Done("The delivery carries no commit."));
    }

    let id = deployment_id(&job.project_id, &job.id);
    if let Some(existing) = deployment(db, &job.project_id, &id).await? {
        return Ok(reconcile(existing));
    }
    let token = match super::installation_access_token(env, db, &job.project_id, &installation).await? {
        Ok(token) => token,
        Err(_) => {
            return Ok(Outcome::Failed(
                "The installation token is unavailable. Reconnect the installation and push again.".to_owned(),
            ));
        }
    };
    let reference = payload.commit_hash.as_str();
    let repository = match repository_reference(env, provider, &token, job, &payload, &model).await? {
        Ok(repository) => repository,
        Err(message) => return Ok(Outcome::Failed(message)),
    };
    let url = archive_url(env, provider, job, &payload, &repository, reference)?;
    let bytes = match fetch_archive(env, provider, &token, &url).await {
        Ok(bytes) => bytes,
        Err(ArchiveFailure::Retry(message)) => return Ok(Outcome::Retry(message, retry_delay(job.attempts))),
        Err(ArchiveFailure::Terminal(message)) => return Ok(Outcome::Failed(message)),
    };
    let root = model["providerRootDirectory"].as_str().unwrap_or_default();
    let source = match compute_builds::normalize_remote_source(&bytes, root) {
        Ok(source) => source,
        Err(error) => return Ok(Outcome::Failed(error)),
    };
    let activate = !payload.external;
    let options = match build_options(job, &model, activate) {
        Ok(options) => options,
        Err(message) => return Ok(Outcome::Failed(message)),
    };
    let created =
        create_deployment(env, db, job, &payload, &model, &resource, &id, source, options, activate, now).await?;
    match created {
        Created::Stored(sequence) => {
            let wake = BuildWake {
                project_id: job.project_id.clone(),
                deployment_id: id.clone(),
                deployment_sequence: sequence,
            };
            if let Err(error) = crate::events::send_builds(env, vec![wake]).await {
                worker::console_error!(
                    "Failed to enqueue the VCS deployment build; the scheduler will recover it: {error}"
                );
            }
            Ok(Outcome::Retry(
                format!("Deployment {id} was created; waiting for its build."),
                retry_delay(job.attempts),
            ))
        }
        Created::Missing => {
            Ok(Outcome::Retry("The linked resource changed while creating the deployment.".to_owned(), RETRY_MS))
        }
        Created::Existing => match deployment(db, &job.project_id, &id).await? {
            Some(existing) => Ok(reconcile(existing)),
            None => Ok(Outcome::Retry("The deployment is not visible yet.".to_owned(), RETRY_MS)),
        },
    }
}

fn reconcile(existing: DeploymentRow) -> Outcome {
    match existing.status.as_str() {
        "ready" => Outcome::Done("The deployment build completed."),
        "failed" => Outcome::Failed("The deployment build failed.".to_owned()),
        _ => Outcome::Retry("The deployment build is still running.".to_owned(), retry_delay(2)),
    }
}

async fn deployment(db: &D1Database, project: &str, id: &str) -> Result<Option<DeploymentRow>> {
    db.prepare("SELECT status,document FROM platform_compute_deployments WHERE project_id=?1 AND id=?2")
        .bind_refs([D1Type::Text(project), D1Type::Text(id)].iter())?
        .first::<DeploymentRow>(None)
        .await
}

struct RepositoryRef {
    owner: String,
    name: String,
}

async fn repository_reference(
    env: &Env,
    provider: Provider,
    token: &str,
    job: &ClaimedJob,
    payload: &BuildPayload,
    model: &Value,
) -> Result<std::result::Result<RepositoryRef, String>> {
    let mut owner = first_non_empty(&[&payload.owner, text_value(model, "providerRepositoryOwner")]);
    let mut name = first_non_empty(&[&payload.repository_name, text_value(model, "providerRepositoryName")]);
    if (owner.is_empty() || name.is_empty()) && provider != Provider::Bitbucket {
        match super::provider_repository_by_id(env, provider, token, &job.provider_repository_id).await {
            Ok(repository) => {
                if owner.is_empty() {
                    owner = repository.organization;
                }
                if name.is_empty() {
                    name = repository.name;
                }
            }
            Err(_) => return Ok(Err("The provider repository could not be resolved.".to_owned())),
        }
    }
    if provider == Provider::Bitbucket && (owner.is_empty() || name.is_empty()) {
        let decoded = job.provider_repository_id.replace("%2F", "/").replace("%2f", "/");
        if let Some((workspace, slug)) = decoded.split_once('/') {
            if owner.is_empty() {
                owner = workspace.to_owned();
            }
            if name.is_empty() {
                name = slug.to_owned();
            }
        }
    }
    if owner.is_empty() || name.is_empty() {
        return Ok(Err("The provider repository could not be resolved.".to_owned()));
    }
    Ok(Ok(RepositoryRef { owner, name }))
}

fn archive_url(
    env: &Env,
    provider: Provider,
    job: &ClaimedJob,
    _payload: &BuildPayload,
    repository: &RepositoryRef,
    reference: &str,
) -> Result<String> {
    let encoded_reference = encode(reference);
    Ok(match provider {
        Provider::GitHub => {
            format!(
                "https://api.github.com/repos/{}/{}/tarball/{encoded_reference}",
                encode(&repository.owner),
                encode(&repository.name)
            )
        }
        Provider::GitLab => {
            let project = if job.provider_repository_id.is_empty() {
                encode(&format!("{}/{}", repository.owner, repository.name))
            } else {
                encode(&job.provider_repository_id)
            };
            format!("{}/projects/{project}/repository/archive.tar.gz?sha={encoded_reference}", provider.api_base(env))
        }
        Provider::Gitea => format!(
            "{}/repos/{}/{}/archive/{encoded_reference}.tar.gz",
            provider.api_base(env),
            encode(&repository.owner),
            encode(&repository.name)
        ),
        Provider::Bitbucket => format!(
            "https://bitbucket.org/{}/{}/get/{encoded_reference}.tar.gz",
            encode(&repository.owner),
            encode(&repository.name)
        ),
        Provider::Entire | Provider::Origin => {
            return Err(worker::Error::RustError("this provider has no deployment archive".into()));
        }
    })
}

enum ArchiveFailure {
    Retry(String),
    Terminal(String),
}

async fn fetch_archive(
    env: &Env,
    provider: Provider,
    token: &str,
    url: &str,
) -> std::result::Result<Vec<u8>, ArchiveFailure> {
    let headers = Headers::new();
    headers.set("user-agent", "Appwrite").map_err(|_| ArchiveFailure::Retry("invalid headers".to_owned()))?;
    let authorization = match provider {
        Provider::Gitea => format!("token {token}"),
        Provider::Bitbucket if token.contains(':') => {
            use base64::{Engine, engine::general_purpose::STANDARD};
            format!("Basic {}", STANDARD.encode(token))
        }
        _ => format!("Bearer {token}"),
    };
    headers.set("authorization", &authorization).map_err(|_| ArchiveFailure::Retry("invalid headers".to_owned()))?;
    let mut init = RequestInit::new();
    // Archive downloads normally redirect to a signed storage URL. The runtime
    // follows the redirect and strips `authorization` when the target is a
    // different origin, so the installation token is not handed to the CDN.
    init.with_method(Method::Get).with_headers(headers);
    let request = Request::new_with_init(url, &init)
        .map_err(|_| ArchiveFailure::Terminal("The archive request could not be built.".to_owned()))?;
    let signal: worker::AbortSignal = worker::web_sys::AbortSignal::timeout_with_u32(FETCH_TIMEOUT_MS).into();
    let mut response = match Fetch::Request(request).send_with_signal(&signal).await {
        Ok(response) => response,
        Err(_) => return Err(ArchiveFailure::Retry("The provider did not answer the archive request.".to_owned())),
    };
    let status = response.status_code();
    if !(200..300).contains(&status) {
        let message = format!("The provider answered the archive request with HTTP {status}.");
        return Err(match status {
            429 | 500..=599 => ArchiveFailure::Retry(message),
            _ => ArchiveFailure::Terminal(message),
        });
    }
    let bytes =
        response.bytes().await.map_err(|_| ArchiveFailure::Retry("The archive body could not be read.".to_owned()))?;
    let limit = size_limit(env).min(ARCHIVE_HARD_LIMIT);
    if bytes.len() as u64 > limit {
        return Err(ArchiveFailure::Terminal("The deployment source exceeds the configured size limit.".to_owned()));
    }
    Ok(bytes)
}

fn build_options(job: &ClaimedJob, model: &Value, activate: bool) -> std::result::Result<Value, String> {
    let (entrypoint, commands, output) = if job.resource_type == "function" {
        let entrypoint = text_value(model, "entrypoint");
        if entrypoint.is_empty() || entrypoint == "0" {
            return Err(
                "Entrypoint for your Appwrite Function is missing. Please specify it when making deployment or update the entrypoint under your function's \"Settings\" > \"Configuration\" > \"Entrypoint\"."
                    .to_owned(),
            );
        }
        (entrypoint.to_owned(), text_value(model, "commands").to_owned(), String::new())
    } else {
        let commands = [text_value(model, "installCommand"), text_value(model, "buildCommand")]
            .into_iter()
            .filter(|command| !command.is_empty() && *command != "0")
            .collect::<Vec<_>>()
            .join(" && ");
        (String::new(), commands, text_value(model, "outputDirectory").to_owned())
    };
    Ok(json!({
        "entrypoint": entrypoint,
        "commands": commands,
        "output": output,
        "startCommand": text_value(model, "startCommand"),
        "adapter": text_value(model, "adapter"),
        "fallbackFile": text_value(model, "fallbackFile"),
        "activate": activate,
    }))
}

enum Created {
    Stored(String),
    Existing,
    Missing,
}

#[allow(clippy::too_many_arguments)]
async fn create_deployment(
    env: &Env,
    db: &D1Database,
    job: &ClaimedJob,
    payload: &BuildPayload,
    model: &Value,
    resource: &Resource,
    deployment_id: &str,
    source: Vec<u8>,
    options: Value,
    activate: bool,
    now: i64,
) -> Result<Created> {
    let stamp = iso(now)?;
    let mut deployment = compute_models::defaults("deployment").clone();
    deployment.insert("$id".to_owned(), deployment_id.into());
    deployment.insert("$createdAt".to_owned(), stamp.as_str().into());
    deployment.insert("$updatedAt".to_owned(), stamp.as_str().into());
    deployment.insert("type".to_owned(), "vcs".into());
    deployment.insert("resourceId".to_owned(), job.resource_id.as_str().into());
    deployment.insert("resourceType".to_owned(), format!("{}s", job.resource_type).into());
    deployment.insert("entrypoint".to_owned(), text_value(model, "entrypoint").into());
    deployment.insert("status".to_owned(), "waiting".into());
    deployment.insert("activate".to_owned(), activate.into());
    deployment.insert("sourceSize".to_owned(), (source.len() as u64).into());
    deployment.insert("totalSize".to_owned(), (source.len() as u64).into());
    deployment.insert("buildSize".to_owned(), 0.into());
    deployment.insert("buildDuration".to_owned(), 0.into());
    deployment.insert("buildLogs".to_owned(), "".into());
    deployment.insert("buildId".to_owned(), "".into());
    deployment.insert("providerRepositoryName".to_owned(), repository_name(model, payload).into());
    deployment.insert("providerRepositoryOwner".to_owned(), repository_owner(model, payload).into());
    deployment.insert("providerRepositoryUrl".to_owned(), repository_url(model, payload).into());
    deployment.insert("providerCommitHash".to_owned(), payload.commit_hash.as_str().into());
    deployment.insert("providerCommitAuthor".to_owned(), payload.head_commit_author_name.as_str().into());
    deployment.insert("providerCommitAuthorUrl".to_owned(), payload.author_url.as_str().into());
    deployment.insert("providerCommitMessage".to_owned(), payload.head_commit_message.as_str().into());
    deployment.insert("providerCommitUrl".to_owned(), payload.head_commit_url.as_str().into());
    deployment.insert("providerBranch".to_owned(), payload.branch.as_str().into());
    deployment.insert("providerBranchUrl".to_owned(), payload.branch_url.as_str().into());
    deployment.insert("providerRootDirectory".to_owned(), text_value(model, "providerRootDirectory").into());
    if job.resource_type == "site" {
        deployment.insert("screenshotLight".to_owned(), "".into());
        deployment.insert("screenshotDark".to_owned(), "".into());
    }
    let document = Value::Object(deployment).to_string();
    let options = options.to_string();
    if source.is_empty() {
        return Ok(Created::Missing);
    }
    let chunks = source.chunks(SOURCE_PART_BYTES).collect::<Vec<_>>();
    if chunks.is_empty() || chunks.len() > 10_000 {
        return Ok(Created::Missing);
    }
    let bucket = env.bucket("FILES")?;
    let mut manifest = Vec::with_capacity(chunks.len());
    for (number, chunk) in chunks.iter().enumerate() {
        let part = identifiers::unique()?;
        let key = keys::object(&job.project_id, "compute-source", &[&part])
            .ok_or_else(|| worker::Error::RustError("the compute source key is invalid".to_owned()))?;
        let sha = format!("{:x}", Sha256::digest(chunk));
        db.prepare("INSERT INTO platform_storage_gc(object_key,remove_after_ms) VALUES (?1,?2)")
            .bind_refs([&D1Type::Text(&key), &D1Type::Real((now + STAGING_LIFETIME_MS) as f64)])?
            .run()
            .await?;
        bucket.put(&key, chunk.to_vec()).execute().await?;
        manifest.push(json!({
            "number": number + 1,
            "object_key": key,
            "sha256": sha,
            "size": chunk.len(),
        }));
    }
    let manifest = serde_json::to_string(&manifest)?;
    let adapter = text_value(model, "adapter");
    let fallback = text_value(model, "fallbackFile");
    let allocate = db
        .prepare(
            "INSERT INTO platform_compute_deployment_sequences(project_id,last_sequence)
             SELECT ?1,1 WHERE NOT EXISTS (
               SELECT 1 FROM platform_compute_deployments WHERE (project_id,id)=(?1,?2)
             )
             ON CONFLICT(project_id) DO UPDATE SET last_sequence=last_sequence+1",
        )
        .bind_refs([D1Type::Text(&job.project_id), D1Type::Text(deployment_id)].iter())?;
    let insert = db
        .prepare(
            "INSERT INTO platform_compute_deployments(
                 project_id,id,resource_kind,resource_id,resource_sequence,source_sequence,created_at_ms,
                 provider_branch,installation_id,status,adapter,fallback_file,document
             )
             SELECT ?1,?2,?3,?4,?5,
                 (SELECT CAST(last_sequence AS TEXT) FROM platform_compute_deployment_sequences WHERE project_id=?1),
                 ?6,?7,?8,'waiting',?9,?10,?11
             WHERE EXISTS (
                 SELECT 1 FROM platform_compute_resources
                 WHERE (project_id,kind,id,source_sequence)=(?1,?3,?4,?5)
             ) AND NOT EXISTS (
                 SELECT 1 FROM platform_compute_deployments WHERE (project_id,id)=(?1,?2)
             )",
        )
        .bind_refs(
            [
                D1Type::Text(&job.project_id),
                D1Type::Text(deployment_id),
                D1Type::Text(&job.resource_type),
                D1Type::Text(&job.resource_id),
                D1Type::Text(&resource.source_sequence),
                D1Type::Real(now as f64),
                D1Type::Text(&payload.branch),
                D1Type::Text(text_value(model, "installationId")),
                D1Type::Text(adapter),
                D1Type::Text(fallback),
                D1Type::Text(&document),
            ]
            .iter(),
        )?;
    let upload = db
        .prepare(
            "INSERT INTO platform_compute_uploads(project_id,deployment_id,source_size,parts,options,created_at_ms)
             SELECT ?1,?2,?3,?4,?5,?6 WHERE changes()=1",
        )
        .bind_refs(
            [
                D1Type::Text(&job.project_id),
                D1Type::Text(deployment_id),
                D1Type::Real(source.len() as f64),
                D1Type::Integer(chunks.len() as i32),
                D1Type::Text(&options),
                D1Type::Real(now as f64),
            ]
            .iter(),
        )?;
    let copy = db
        .prepare(
            "INSERT INTO platform_compute_upload_parts(project_id,deployment_id,number,object_key,sha256,size)
             SELECT ?1,?2,json_extract(value,'$.number'),json_extract(value,'$.object_key'),
                    json_extract(value,'$.sha256'),json_extract(value,'$.size')
             FROM json_each(?3) WHERE changes()=1",
        )
        .bind_refs([D1Type::Text(&job.project_id), D1Type::Text(deployment_id), D1Type::Text(&manifest)].iter())?;
    let queue = db
        .prepare(
            "INSERT OR IGNORE INTO platform_compute_build_intents(project_id,deployment_id,created_at_ms)
             SELECT project_id,deployment_id,?3 FROM platform_compute_uploads
             WHERE (project_id,deployment_id)=(?1,?2) AND received=parts",
        )
        .bind_refs([D1Type::Text(&job.project_id), D1Type::Text(deployment_id), D1Type::Real(now as f64)].iter())?;
    let event = format!("{}s.{}.deployments.{deployment_id}.create", job.resource_type, job.resource_id);
    let audit_resource = format!("{}/{}", job.resource_type, job.resource_id);
    let outbox = db
        .prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT ?1,'',?2,'deployment.create',?3,?4,?5 WHERE changes()>0",
        )
        .bind_refs(
            [
                D1Type::Text(&job.project_id),
                D1Type::Text(&event),
                D1Type::Text(&audit_resource),
                D1Type::Text(&document),
                D1Type::Text(&stamp),
            ]
            .iter(),
        )?;
    let latest = db
        .prepare(
            "UPDATE platform_compute_resources
             SET document=json_set(document,'$.latestDeploymentId',?4,'$.latestDeploymentCreatedAt',?5,
                                   '$.latestDeploymentStatus','waiting')
             WHERE (project_id,kind,id,source_sequence)=(?1,?2,?3,?6) AND changes()=1",
        )
        .bind_refs(
            [
                D1Type::Text(&job.project_id),
                D1Type::Text(&job.resource_type),
                D1Type::Text(&job.resource_id),
                D1Type::Text(deployment_id),
                D1Type::Text(&stamp),
                D1Type::Text(&resource.source_sequence),
            ]
            .iter(),
        )?;
    let deactivate = db
        .prepare(
            "UPDATE platform_compute_deployments SET document=json_set(document,'$.activate',json('false'))
             WHERE (project_id,resource_kind,resource_id,resource_sequence)=(?1,?2,?3,?4) AND id<>?5
                 AND json_extract(document,'$.activate')=1 AND changes()=1",
        )
        .bind_refs(
            [
                D1Type::Text(&job.project_id),
                D1Type::Text(&job.resource_type),
                D1Type::Text(&job.resource_id),
                D1Type::Text(&resource.source_sequence),
                D1Type::Text(deployment_id),
            ]
            .iter(),
        )?;
    let release = db
        .prepare(
            "DELETE FROM platform_storage_gc
             WHERE object_key IN (SELECT json_extract(value,'$.object_key') FROM json_each(?1))
               AND EXISTS (SELECT 1 FROM platform_compute_upload_parts WHERE object_key=platform_storage_gc.object_key)",
        )
        .bind_refs([D1Type::Text(&manifest)].iter())?;
    db.batch(vec![allocate, insert, upload, copy, queue, outbox, latest, deactivate, release]).await?;
    let sequence = db
        .prepare("SELECT source_sequence FROM platform_compute_deployments WHERE project_id=?1 AND id=?2")
        .bind_refs([D1Type::Text(&job.project_id), D1Type::Text(deployment_id)].iter())?
        .first::<String>(Some("source_sequence"))
        .await?;
    match sequence {
        Some(sequence) => Ok(Created::Stored(sequence)),
        None => {
            let exists = db
                .prepare(
                    "SELECT 1 AS present FROM platform_compute_resources WHERE project_id=?1 AND kind=?2 AND id=?3",
                )
                .bind_refs(
                    [D1Type::Text(&job.project_id), D1Type::Text(&job.resource_type), D1Type::Text(&job.resource_id)]
                        .iter(),
                )?
                .first::<u8>(Some("present"))
                .await?;
            if exists.is_some() { Ok(Created::Existing) } else { Ok(Created::Missing) }
        }
    }
}

fn repository_name(model: &Value, payload: &BuildPayload) -> String {
    first_non_empty(&[&payload.repository_name, text_value(model, "providerRepositoryName")])
}

fn repository_owner(model: &Value, payload: &BuildPayload) -> String {
    first_non_empty(&[&payload.owner, text_value(model, "providerRepositoryOwner")])
}

fn repository_url(model: &Value, payload: &BuildPayload) -> String {
    first_non_empty(&[&payload.repository_url, text_value(model, "providerRepositoryUrl")])
}

fn first_non_empty(values: &[&str]) -> String {
    values.iter().find(|value| !value.is_empty()).map_or_else(String::new, |value| (*value).to_owned())
}

fn text_value<'a>(model: &'a Value, field: &str) -> &'a str {
    model[field].as_str().unwrap_or_default()
}

fn size_limit(env: &Env) -> u64 {
    origin::variable(env, "_APP_COMPUTE_SIZE_LIMIT")
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(DEFAULT_SIZE_LIMIT)
}

fn encode(value: &str) -> String {
    use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
    utf8_percent_encode(value, NON_ALPHANUMERIC).to_string()
}

// ---------------------------------------------------------------------------
// Status
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct JobRow {
    project_id: String,
    id: String,
    provider: String,
    kind: String,
    event: String,
    delivery_id: String,
    installation_id: String,
    resource_type: String,
    resource_id: String,
    status: String,
    attempts: u32,
    last_error: String,
    created_at_ms: i64,
    finished_at_ms: Option<i64>,
    created_at: String,
    updated_at: String,
}

const JOB_COLUMNS: &str = "project_id,id,provider,kind,event,delivery_id,installation_id,resource_type,resource_id,\
                           status,attempts,last_error,created_at_ms,finished_at_ms,created_at,updated_at";

pub(crate) async fn list(db: &D1Database, project: &str) -> Result<Value> {
    let rows = db
        .prepare(format!(
            "SELECT {JOB_COLUMNS} FROM platform_vcs_jobs WHERE project_id=?1
             ORDER BY created_at_ms DESC, id DESC LIMIT ?2"
        ))
        .bind_refs([D1Type::Text(project), D1Type::Integer(LIST_LIMIT)].iter())?
        .all()
        .await?
        .results::<JobRow>()?;
    let mut jobs = Vec::with_capacity(rows.len());
    for row in &rows {
        jobs.push(model(db, row).await?);
    }
    Ok(json!({ "total": jobs.len(), "jobs": jobs }))
}

pub(crate) async fn status(db: &D1Database, project: &str, id: &str) -> Result<Option<Value>> {
    let row = db
        .prepare(format!("SELECT {JOB_COLUMNS} FROM platform_vcs_jobs WHERE project_id=?1 AND id=?2"))
        .bind_refs([D1Type::Text(project), D1Type::Text(id)].iter())?
        .first::<JobRow>(None)
        .await?;
    match row {
        Some(row) => Ok(Some(model(db, &row).await?)),
        None => Ok(None),
    }
}

async fn model(db: &D1Database, row: &JobRow) -> Result<Value> {
    let mut value = json!({
        "$id": &row.id,
        "$createdAt": &row.created_at,
        "$updatedAt": &row.updated_at,
        "projectId": &row.project_id,
        "provider": &row.provider,
        "kind": &row.kind,
        "event": &row.event,
        "deliveryId": &row.delivery_id,
        "installationId": &row.installation_id,
        "resourceType": &row.resource_type,
        "resourceId": &row.resource_id,
        "status": &row.status,
        "attempts": row.attempts,
        "lastError": &row.last_error,
        "finishedAt": row.finished_at_ms.map(iso).transpose()?,
    });
    if row.kind == "build" {
        let id = deployment_id(&row.project_id, &row.id);
        let deployment = db
            .prepare("SELECT status FROM platform_compute_deployments WHERE project_id=?1 AND id=?2")
            .bind_refs([D1Type::Text(&row.project_id), D1Type::Text(&id)].iter())?
            .first::<String>(Some("status"))
            .await?;
        value["deploymentId"] = Value::String(id);
        value["deploymentStatus"] = deployment.map_or(Value::Null, Value::String);
    }
    Ok(value)
}

// ---------------------------------------------------------------------------
// Retention
// ---------------------------------------------------------------------------

async fn prune(db: &D1Database, project: Option<&str>) -> Result<()> {
    let now = now_ms();
    let scope = " AND (?4='' OR project_id=?4)";
    let oauth_scope = " AND (?3='' OR project_id=?3)";
    db.batch(vec![
        db.prepare(format!(
            "DELETE FROM platform_vcs_jobs WHERE rowid IN (
               SELECT rowid FROM platform_vcs_jobs
               WHERE ((status IN ('done','failed') AND finished_at_ms IS NOT NULL AND finished_at_ms < ?1)
                  OR (status IN ('pending','processing') AND created_at_ms < ?3)){scope}
               ORDER BY created_at_ms, project_id, id LIMIT ?2
             )"
        ))
        .bind_refs(
            [
                D1Type::Real((now - TERMINAL_RETENTION_MS) as f64),
                D1Type::Integer(PRUNE_BATCH),
                D1Type::Real((now - BUILD_TTL_MS) as f64),
                D1Type::Text(project.unwrap_or_default()),
            ]
            .iter(),
        )?,
        db.prepare(format!(
            "DELETE FROM platform_vcs_pkce WHERE rowid IN (
               SELECT rowid FROM platform_vcs_pkce WHERE expires_at_ms < ?1{oauth_scope} ORDER BY expires_at_ms LIMIT ?2
             )"
        ))
        .bind_refs(
            [
                D1Type::Real(now as f64),
                D1Type::Integer(PRUNE_BATCH),
                D1Type::Text(project.unwrap_or_default()),
            ]
            .iter(),
        )?,
        db.prepare(format!(
            "DELETE FROM platform_vcs_state_locks WHERE rowid IN (
               SELECT rowid FROM platform_vcs_state_locks WHERE expires_at_ms < ?1{oauth_scope} ORDER BY expires_at_ms LIMIT ?2
             )"
        ))
        .bind_refs(
            [
                D1Type::Real(now as f64),
                D1Type::Integer(PRUNE_BATCH),
                D1Type::Text(project.unwrap_or_default()),
            ]
            .iter(),
        )?,
    ])
    .await?;
    Ok(())
}

fn now_ms() -> i64 {
    Date::now().as_millis() as i64
}

fn stamp() -> Result<String> {
    iso(now_ms())
}
