use base64::{Engine, engine::general_purpose::STANDARD};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use worker::{
    Date, Env, Fetch, Method, Request, RequestInit, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{GRANTED, Grant, private_json, resource_missing, sequence, uploads};
use crate::{
    account::{input_with_limit, invalid_parameter, iso},
    auth_secrets, compute_builds,
    compute_catalog::Kind,
    compute_models,
    compute_runtime::catalog,
    http, identifiers, origin,
    storage::keys,
};

const PART_BYTES: usize = 5 * 1024 * 1024;
const STAGING_LIFETIME_MS: i64 = 15 * 60 * 1000;
const FETCH_TIMEOUT_MS: u32 = 30_000;
const DEFAULT_LIMIT: u64 = 30_000_000;
const TOKEN_PURPOSE: &str = "vcs-installation";

#[derive(Deserialize)]
struct StoredResource {
    source_sequence: String,
    revision: String,
    document: String,
}

#[derive(Deserialize)]
struct Installation {
    provider: String,
    provider_installation_id: String,
    access_token: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Provider {
    GitHub,
    GitLab,
    Gitea,
    Bitbucket,
    Entire,
    Origin,
}

impl Provider {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "github" => Some(Self::GitHub),
            "gitlab" => Some(Self::GitLab),
            "gitea" => Some(Self::Gitea),
            "bitbucket" => Some(Self::Bitbucket),
            "entire" => Some(Self::Entire),
            "origin" => Some(Self::Origin),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::GitHub => "GitHub",
            Self::GitLab => "GitLab",
            Self::Gitea => "Gitea",
            Self::Bitbucket => "Bitbucket",
            Self::Entire => "Entire",
            Self::Origin => "Origin",
        }
    }

    /// Public browser base, used for the deployment's provider URLs.
    fn web(self, env: &Env) -> String {
        match self {
            Self::GitHub => "https://github.com".to_owned(),
            Self::GitLab => endpoint(env, "_APP_VCS_GITLAB_ENDPOINT", "https://gitlab.com"),
            Self::Gitea => {
                endpoint(env, "_APP_VCS_GITEA_BROWSER_ENDPOINT", &endpoint(env, "_APP_VCS_GITEA_ENDPOINT", ""))
            }
            Self::Bitbucket => fixture_origin(env).unwrap_or_else(|| "https://bitbucket.org".to_owned()),
            Self::Entire | Self::Origin => String::new(),
        }
    }

    fn api(self, env: &Env) -> String {
        if let Some(fixture) = fixture_origin(env) {
            return match self {
                Self::GitHub | Self::Bitbucket => fixture,
                Self::GitLab => format!("{fixture}/api/v4"),
                Self::Gitea => format!("{fixture}/api/v1"),
                Self::Entire | Self::Origin => fixture,
            };
        }
        match self {
            Self::GitHub => "https://api.github.com".to_owned(),
            Self::GitLab => format!("{}/api/v4", self.web(env)),
            Self::Gitea => format!("{}/api/v1", self.web(env)),
            Self::Bitbucket => "https://api.bitbucket.org/2.0".to_owned(),
            Self::Entire | Self::Origin => String::new(),
        }
    }

    /// Git-only providers: their content is reachable through their own git
    /// transport, not an HTTP archive.
    fn supports_archive(self) -> bool {
        !matches!(self, Self::Entire | Self::Origin)
    }
}

fn endpoint(env: &Env, name: &str, fallback: &str) -> String {
    origin::variable(env, name).unwrap_or_else(|| fallback.to_owned()).trim_end_matches('/').to_owned()
}

fn fixture_origin(env: &Env) -> Option<String> {
    origin::variable(env, "_APP_VCS_FIXTURE_ORIGIN").map(|value| value.trim_end_matches('/').to_owned())
}

struct Archive {
    url: String,
    authorization: Option<String>,
}

struct Repository {
    owner: String,
    name: String,
    path: String,
}

/// A deployment source the route can persist. `External` is the deterministic
/// answer for a source only the open-runtimes jobs service can fetch (a Git
/// protocol clone, or a template push into a connected repository): the route
/// still creates the deployment, and the native build worker fails it with the
/// documented message instead of silently building the wrong tree.
pub(super) enum SourcePayload {
    Bytes(Vec<u8>),
    External(String),
}

pub(super) struct Commit {
    pub hash: String,
    pub author: String,
    pub author_url: String,
    pub message: String,
    pub url: String,
}

pub(super) struct DeploymentSource {
    pub payload: SourcePayload,
    pub installation: String,
    pub owner: String,
    pub repository: String,
    pub repository_url: String,
    pub branch: String,
    pub branch_url: String,
    pub commit: Option<Commit>,
}

const EXTERNAL_CLONE: &str = "This deployment needs the open-runtimes jobs service to fetch its source over the Git protocol; the Cloudflare build pipeline cannot run git.";
const EXTERNAL_TEMPLATE: &str = "This deployment needs the open-runtimes Builds worker to commit the template into the connected repository; the Cloudflare build pipeline cannot push Git commits.";

pub(super) async fn template(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant<'_>,
    kind: Kind,
    resource: &str,
    scopes: &str,
) -> Result<Response> {
    let input = match input_with_limit::<Map<String, Value>>(request, 16_384).await? {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    let repository = match text(&input, "repository", 128, true) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let owner = match text(&input, "owner", 128, true) {
        Ok(value) => value,
        Err(response) => return response,
    };
    if !component(&repository) || !component(&owner) {
        return invalid_parameter("repository", "Value must be a repository inside the configured provider.");
    }
    let root = match text(&input, "rootDirectory", 128, false) {
        Ok(value) => value,
        Err(response) => return response,
    };
    if !directory(&root) {
        return invalid_parameter(
            "rootDirectory",
            "Value must be a directory inside the repository, at most 128 chars long, without `..` or `.git` segments or control characters.",
        );
    }
    let reference_type = match text(&input, "type", 16, true) {
        Ok(value) if matches!(value.as_str(), "branch" | "commit" | "tag") => value,
        Ok(_) => return invalid_parameter("type", "Value must be one of: branch, commit, tag"),
        Err(response) => return response,
    };
    let reference = match text(&input, "reference", 128, true) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let activate = match boolean(&input, "activate") {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Some(stored) = load(db, grant, kind, resource, scopes).await? else {
        return resource_missing(kind);
    };
    let model = serde_json::from_str::<Value>(&stored.document)?;
    if let Some(response) = runtime_unsupported(env, kind, &model) {
        return Ok(response);
    }
    if model["providerRepositoryId"].as_str().is_some_and(|value| !value.is_empty()) {
        // A connected repository builds through the Builds worker, which
        // clones the repository, merges the template and pushes a commit
        // before submitting the build. A Worker cannot push Git commits, so
        // the deployment is created and the native build fails it with the
        // documented message instead of building the template outside the
        // repository the user connected.
        let source = match connected_template_source(
            env,
            db,
            grant.project,
            kind,
            &model,
            resource,
            &reference_type,
            &reference,
        )
        .await?
        {
            Ok(source) => source,
            Err(response) => return Ok(response),
        };
        let deployment = deployment_model(kind, resource, &model, &source);
        let mut options = match uploads::options(None, &model, kind) {
            Ok(options) => options,
            Err(response) => return response,
        };
        options["activate"] = activate.into();
        return store(
            env,
            db,
            grant,
            kind,
            resource,
            &stored,
            deployment,
            options,
            source.payload,
            &source.installation,
            &source.branch,
            source.commit.as_ref(),
            scopes,
        )
        .await;
    }
    let url = format!(
        "{}/{owner}/{repository}/tar.gz/{}",
        template_origin(env),
        utf8_percent_encode(&reference, NON_ALPHANUMERIC)
    );
    let source = match public_template_source(env, &url, &root).await? {
        Ok(source) => source,
        Err(response) => return Ok(response),
    };
    let provider_url = format!("https://github.com/{owner}/{repository}");
    let mut deployment = compute_models::defaults("deployment").clone();
    deployment.insert("type".to_owned(), "vcs".into());
    deployment.insert("resourceId".to_owned(), resource.into());
    deployment.insert("resourceType".to_owned(), format!("{}s", kind.name()).into());
    deployment.insert("entrypoint".to_owned(), text_value(&model, "entrypoint").into());
    deployment.insert("providerRepositoryName".to_owned(), repository.as_str().into());
    deployment.insert("providerRepositoryOwner".to_owned(), owner.as_str().into());
    deployment.insert("providerRepositoryUrl".to_owned(), provider_url.as_str().into());
    deployment.insert("providerBranchUrl".to_owned(), format!("{provider_url}/blob/{reference}").as_str().into());
    deployment.insert("providerBranch".to_owned(), reference.as_str().into());
    deployment.insert("providerRootDirectory".to_owned(), root.as_str().into());
    if reference_type == "commit" {
        deployment.insert("providerCommitHash".to_owned(), reference.as_str().into());
    }
    deployment.insert("activate".to_owned(), activate.into());
    let mut options = match uploads::options(None, &model, kind) {
        Ok(options) => options,
        Err(response) => return response,
    };
    options["activate"] = activate.into();
    detect_site_adapter(kind, &model, &mut options, Some(&source));
    store(
        env,
        db,
        grant,
        kind,
        resource,
        &stored,
        deployment,
        options,
        SourcePayload::Bytes(source),
        "",
        &reference,
        None,
        scopes,
    )
    .await
}

pub(super) async fn vcs(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant<'_>,
    kind: Kind,
    resource: &str,
    scopes: &str,
) -> Result<Response> {
    let input = match input_with_limit::<Map<String, Value>>(request, 16_384).await? {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    let allowed = if kind == Kind::Site { &["branch", "commit", "tag"][..] } else { &["branch", "commit"][..] };
    let reference_type = match text(&input, "type", 16, true) {
        Ok(value) if allowed.contains(&value.as_str()) => value,
        Ok(_) => {
            return invalid_parameter("type", &format!("Value must be one of: {}", allowed.join(", ")));
        }
        Err(response) => return response,
    };
    let reference = match text(&input, "reference", 255, true) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let activate = match boolean(&input, "activate") {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Some(stored) = load(db, grant, kind, resource, scopes).await? else {
        return resource_missing(kind);
    };
    let model = serde_json::from_str::<Value>(&stored.document)?;
    if let Some(response) = runtime_unsupported(env, kind, &model) {
        return Ok(response);
    }
    let source = match vcs_source(
        env,
        db,
        grant.project,
        kind,
        &model,
        resource,
        &reference_type,
        &reference,
        text_value(&model, "providerRootDirectory"),
        true,
    )
    .await?
    {
        Ok(source) => source,
        Err(response) => return Ok(response),
    };
    let deployment = deployment_model(kind, resource, &model, &source);
    let mut options = match uploads::options(None, &model, kind) {
        Ok(options) => options,
        Err(response) => return response,
    };
    options["activate"] = activate.into();
    let bytes = match &source.payload {
        SourcePayload::Bytes(bytes) => Some(bytes.as_slice()),
        SourcePayload::External(_) => None,
    };
    detect_site_adapter(kind, &model, &mut options, bytes);
    store(
        env,
        db,
        grant,
        kind,
        resource,
        &stored,
        deployment,
        options,
        source.payload,
        &source.installation,
        &source.branch,
        source.commit.as_ref(),
        scopes,
    )
    .await
}

fn deployment_model(kind: Kind, resource: &str, model: &Value, source: &DeploymentSource) -> Map<String, Value> {
    let mut deployment = compute_models::defaults("deployment").clone();
    deployment.insert("type".to_owned(), "vcs".into());
    deployment.insert("resourceId".to_owned(), resource.into());
    deployment.insert("resourceType".to_owned(), format!("{}s", kind.name()).into());
    deployment.insert("entrypoint".to_owned(), text_value(model, "entrypoint").into());
    deployment.insert("providerRepositoryName".to_owned(), source.repository.as_str().into());
    deployment.insert("providerRepositoryOwner".to_owned(), source.owner.as_str().into());
    deployment.insert("providerRepositoryUrl".to_owned(), source.repository_url.as_str().into());
    deployment.insert("providerBranchUrl".to_owned(), source.branch_url.as_str().into());
    deployment.insert("providerBranch".to_owned(), source.branch.as_str().into());
    deployment.insert("providerRootDirectory".to_owned(), text_value(model, "providerRootDirectory").into());
    if let Some(commit) = &source.commit {
        deployment.insert("providerCommitHash".to_owned(), commit.hash.as_str().into());
        deployment.insert("providerCommitAuthor".to_owned(), commit.author.as_str().into());
        deployment.insert("providerCommitAuthorUrl".to_owned(), commit.author_url.as_str().into());
        deployment.insert("providerCommitMessage".to_owned(), truncate_message(&commit.message).into());
        deployment.insert("providerCommitUrl".to_owned(), commit.url.as_str().into());
    } else if kind == Kind::Function {
        deployment.insert("providerCommitHash".to_owned(), "".into());
    }
    deployment
}

fn truncate_message(message: &str) -> String {
    if message.chars().count() <= 255 {
        return message.to_owned();
    }
    let mut truncated = message.chars().take(252).collect::<String>();
    truncated.push_str("...");
    truncated
}

/// Resolves a VCS deployment's source: installation, provider, repository
/// metadata, commit details and (when the provider serves archives) the
/// normalized tarball. Providers that only serve content over Git produce an
/// `External` payload instead.
#[allow(clippy::too_many_arguments)]
pub(super) async fn vcs_source(
    env: &Env,
    db: &D1Database,
    project: &str,
    kind: Kind,
    model: &Value,
    resource: &str,
    reference_type: &str,
    reference: &str,
    root: &str,
    fetch_archive: bool,
) -> Result<std::result::Result<DeploymentSource, Response>> {
    let installation_id = text_value(model, "installationId").to_owned();
    if installation_id.is_empty() {
        return Ok(Err(installation_not_found()?));
    }
    let Some(installation) = installation(db, project, &installation_id).await? else {
        return Ok(Err(installation_not_found()?));
    };
    if installation.provider_installation_id.is_empty() {
        return Ok(Err(installation_not_found()?));
    }
    let Some(provider) = Provider::parse(&installation.provider) else {
        return Ok(Err(http::error(
            500,
            "general_server_error",
            &format!("VCS provider \"{}\" is unavailable in the Worker build pipeline.", installation.provider),
        )?));
    };
    if matches!(provider, Provider::Entire | Provider::Origin) {
        return Ok(Err(http::error(
            500,
            "general_server_error",
            &format!("Deployments are not supported by {}", provider.name()),
        )?));
    }
    if provider.web(env).is_empty() && fixture_origin(env).is_none() {
        return Ok(Err(provider_unconfigured(provider)?));
    }
    let token = match installation_token(env, project, &installation_id, &installation, provider)? {
        Ok(token) => token,
        Err(response) => return Ok(Err(response)),
    };
    let Some(repository_id) = repository_id(db, project, kind, model, resource).await? else {
        return Ok(Err(provider_repository_not_found()?));
    };
    let repository = if provider.supports_archive() {
        match repository(env, provider, &repository_id, &token).await? {
            Ok(repository) => repository,
            Err(response) => return Ok(Err(response)),
        }
    } else {
        repository_from_id(&repository_id)
    };
    let repository_url =
        if provider.web(env).is_empty() { String::new() } else { format!("{}/{}", provider.web(env), repository.path) };
    let branch = if reference_type == "commit" { String::new() } else { reference.to_owned() };
    let commit = commit_details(env, provider, &repository, reference, &token).await?;
    let branch_url = branch_url(provider, &repository_url, reference_type, reference);
    let payload = if !fetch_archive {
        SourcePayload::External(EXTERNAL_TEMPLATE.to_owned())
    } else if provider.supports_archive() {
        let archive = archive(provider, env, &repository, reference, &token);
        let bytes = match fetch(env, &archive.url, archive.authorization.as_deref()).await? {
            Ok(bytes) => bytes,
            Err(response) => return Ok(Err(response)),
        };
        match compute_builds::normalize_remote_source(&bytes, root) {
            Ok(source) => SourcePayload::Bytes(source),
            Err(error) => return Ok(Err(invalid_parameter("reference", &error)?)),
        }
    } else {
        SourcePayload::External(EXTERNAL_CLONE.to_owned())
    };
    Ok(Ok(DeploymentSource {
        payload,
        installation: installation_id,
        owner: repository.owner,
        repository: repository.name,
        repository_url,
        branch,
        branch_url,
        commit,
    }))
}

/// A template deployment into a repository the resource is connected to. The
/// Builds worker owns the clone/merge/push, so the route creates the deployment
/// with the resource's repository coordinates and the native build reports that
/// the Git write is external.
#[allow(clippy::too_many_arguments)]
pub(super) async fn connected_template_source(
    env: &Env,
    db: &D1Database,
    project: &str,
    kind: Kind,
    model: &Value,
    resource: &str,
    reference_type: &str,
    reference: &str,
) -> Result<std::result::Result<DeploymentSource, Response>> {
    let root = text_value(model, "providerRootDirectory");
    let mut source =
        match vcs_source(env, db, project, kind, model, resource, reference_type, reference, root, false).await? {
            Ok(source) => source,
            Err(response) => return Ok(Err(response)),
        };
    source.payload = SourcePayload::External(EXTERNAL_TEMPLATE.to_owned());
    Ok(Ok(source))
}

/// A site template that does not pin a rendering mode builds as a static site
/// when its archive has no Worker descriptor. This mirrors the reference's
/// manifest detection without requiring the open-runtimes jobs service.
pub(super) fn detect_site_adapter(kind: Kind, model: &Value, options: &mut Value, payload: Option<&[u8]>) {
    if kind != Kind::Site || !text_value(model, "adapter").is_empty() {
        return;
    }
    let Some(source) = payload else { return };
    if !has_worker_descriptor(source) {
        options["adapter"] = "static".into();
    }
}

fn has_worker_descriptor(source: &[u8]) -> bool {
    let decoder = flate2::read::MultiGzDecoder::new(std::io::Cursor::new(source));
    let mut archive = tar::Archive::new(decoder);
    archive
        .entries()
        .map(|entries| {
            entries.filter_map(|entry| entry.ok()).any(|entry| entry.path_bytes().as_ref() == b"worker.json")
        })
        .unwrap_or(false)
}

fn repository_from_id(id: &str) -> Repository {
    match id.split_once('/') {
        Some((owner, name)) if !owner.is_empty() && !name.is_empty() => {
            Repository { owner: owner.to_owned(), name: name.to_owned(), path: id.to_owned() }
        }
        _ => Repository { owner: String::new(), name: id.to_owned(), path: id.to_owned() },
    }
}

/// Fetches and normalizes a public template repository tarball.
pub(super) async fn public_template_source(
    env: &Env,
    url: &str,
    root: &str,
) -> Result<std::result::Result<Vec<u8>, Response>> {
    let bytes = match fetch(env, url, None).await? {
        Ok(bytes) => bytes,
        Err(response) => return Ok(Err(response)),
    };
    match compute_builds::normalize_remote_source(&bytes, root) {
        Ok(source) => Ok(Ok(source)),
        Err(error) => Ok(Err(invalid_parameter("reference", &error)?)),
    }
}

async fn commit_details(
    env: &Env,
    provider: Provider,
    repository: &Repository,
    reference: &str,
    token: &str,
) -> Result<Option<Commit>> {
    let encoded_ref = urlencode(reference);
    let (url, authorization) = match provider {
        Provider::GitHub => (
            format!("{}/repos/{}/{}/commits/{encoded_ref}", provider.api(env), repository.owner, repository.name),
            format!("Bearer {token}"),
        ),
        Provider::GitLab => (
            format!("{}/projects/{}/repository/commits/{encoded_ref}", provider.api(env), urlencode(&repository.path)),
            format!("Bearer {token}"),
        ),
        Provider::Gitea => (
            format!(
                "{}/repos/{}/{}/commits?sha={encoded_ref}&limit=1",
                provider.api(env),
                repository.owner,
                repository.name
            ),
            format!("token {token}"),
        ),
        Provider::Bitbucket => (
            format!(
                "{}/repositories/{}/{}/commits/{encoded_ref}?pagelen=1",
                provider.api(env),
                repository.owner,
                repository.name
            ),
            bitbucket_authorization(token),
        ),
        Provider::Entire | Provider::Origin => return Ok(None),
    };
    let Ok(bytes) = fetch(env, &url, Some(&authorization)).await? else {
        // Commit metadata is decorative: the reference logs and continues when
        // the provider cannot answer, and the deployment still builds.
        return Ok(None);
    };
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else { return Ok(None) };
    let commit = match provider {
        Provider::GitHub | Provider::Gitea => {
            let value = value.get(0).unwrap_or(&value);
            Commit {
                hash: value["sha"].as_str().unwrap_or_default().to_owned(),
                author: value["commit"]["author"]["name"].as_str().unwrap_or("Unknown").to_owned(),
                author_url: value["author"]["html_url"].as_str().unwrap_or_default().to_owned(),
                message: value["commit"]["message"].as_str().unwrap_or("No message").to_owned(),
                url: value["html_url"].as_str().unwrap_or_default().to_owned(),
            }
        }
        Provider::GitLab => Commit {
            hash: value["id"].as_str().unwrap_or_default().to_owned(),
            author: value["author_name"].as_str().unwrap_or("Unknown").to_owned(),
            author_url: String::new(),
            message: value["message"].as_str().unwrap_or("No message").to_owned(),
            url: value["web_url"].as_str().unwrap_or_default().to_owned(),
        },
        Provider::Bitbucket => {
            let value = value["values"].get(0).unwrap_or(&value);
            let author = &value["author"];
            let name = author["user"]["display_name"]
                .as_str()
                .or_else(|| author["raw"].as_str().and_then(|raw| raw.split('<').next()).map(str::trim))
                .unwrap_or("Unknown");
            Commit {
                hash: value["hash"].as_str().unwrap_or_default().to_owned(),
                author: name.to_owned(),
                author_url: author["user"]["links"]["html"]["href"].as_str().unwrap_or_default().to_owned(),
                message: value["message"].as_str().unwrap_or("No message").to_owned(),
                url: value["links"]["html"]["href"].as_str().unwrap_or_default().to_owned(),
            }
        }
        Provider::Entire | Provider::Origin => unreachable!(),
    };
    Ok((!commit.hash.is_empty()).then_some(commit))
}

fn provider_unconfigured(provider: Provider) -> Result<Response> {
    http::error(
        500,
        "general_server_error",
        &format!(
            "{} provider is not configured. Please configure VCS (Version Control System) variables in .env file.",
            provider.name()
        ),
    )
}

/// Deployment and branch/commit preview rules for a site. The deployment rule
/// is the one the console lists; the branch and commit rules make a VCS build
/// reachable at its deterministic preview hostname, matching
/// `Compute\Base::{branchDomain,commitDomain}`.
#[allow(clippy::too_many_arguments)]
pub(super) fn preview_rules(
    env: &Env,
    db: &D1Database,
    project: &str,
    kind: Kind,
    resource: &str,
    deployment: &str,
    resource_sequence: &str,
    stamp: &str,
    branch: &str,
    commit: Option<&Commit>,
) -> Result<Vec<worker::d1::D1PreparedStatement>> {
    if kind != Kind::Site {
        return Ok(Vec::new());
    }
    let Some(sites_domain) = origin::variable(env, "_APP_DOMAIN_SITES").filter(|domain| !domain.is_empty()) else {
        return Ok(Vec::new());
    };
    let mut rules =
        vec![(identifiers::unique()?, format!("{}.{}", identifiers::unique()?, sites_domain), String::new())];
    if !branch.is_empty() {
        if let Some(domain) = branch_domain(project, resource, branch, &sites_domain) {
            let id = md5_id(&domain);
            rules.push((id.clone(), domain, format!("{id} {sites_domain}")));
        }
    }
    if let Some(commit) = commit
        && !commit.hash.is_empty()
    {
        let domain = commit_domain(project, resource, &commit.hash, &sites_domain);
        let id = md5_id(&domain);
        rules.push((id.clone(), domain, format!("{id} {sites_domain}")));
    }
    let mut statements = Vec::with_capacity(rules.len());
    for (id, domain, search) in rules {
        let document = json!({
            "$id":id,"$createdAt":stamp,"$updatedAt":stamp,"domain":domain,"type":"deployment","trigger":"deployment",
            "status":"verified","deploymentId":deployment,"deploymentVcsProviderBranch":branch,
            "deploymentResourceType":"site","deploymentResourceId":resource,
            "certificateId":"","search":search,"owner":"Appwrite","region":""
        })
        .to_string();
        statements.push(
            db.prepare(
                "INSERT INTO platform_proxy_rules(project_id,id,domain,route_enabled,metadata,document)
                 SELECT ?1,?2,?3,1,
                   json_object('deploymentInternalId',(SELECT source_sequence FROM platform_compute_deployments
                       WHERE (project_id,id)=(?1,?6)),'deploymentResourceInternalId',?7),?5
                 WHERE EXISTS (SELECT 1 FROM platform_compute_deployments WHERE (project_id,id)=(?1,?6))
                 ON CONFLICT(project_id,id) DO NOTHING",
            )
            .bind_refs(
                [
                    D1Type::Text(project),
                    D1Type::Text(&id),
                    D1Type::Text(&domain),
                    D1Type::Text(""),
                    D1Type::Text(&document),
                    D1Type::Text(deployment),
                    D1Type::Text(resource_sequence),
                ]
                .iter(),
            )?,
        );
    }
    Ok(statements)
}

fn md5_id(value: &str) -> String {
    use md5::{Digest as _, Md5};
    format!("{:x}", Md5::digest(value.as_bytes()))
}

fn branch_domain(project: &str, resource: &str, branch: &str, sites_domain: &str) -> Option<String> {
    const MAX_PREFIX: usize = 16;
    const HASH_SUFFIX: usize = 7;
    let prefix = branch.chars().take(MAX_PREFIX).collect::<String>();
    let prefix = sanitize_branch(&prefix);
    if branch.chars().count() > MAX_PREFIX {
        let rest = branch.chars().skip(MAX_PREFIX).collect::<String>();
        let suffix = format!("{:x}", Sha256::digest(rest.as_bytes()));
        return host(&format!("branch-{prefix}-{}.{sites_domain}", &suffix[..HASH_SUFFIX]));
    }
    let hash = resource_hash(project, resource);
    host(&format!("branch-{prefix}-{hash}.{sites_domain}"))
}

fn commit_domain(project: &str, resource: &str, commit: &str, sites_domain: &str) -> String {
    let hash = resource_hash(project, resource);
    let commit = commit.chars().take(16).collect::<String>().to_lowercase();
    format!("commit-{commit}-{hash}.{sites_domain}").to_lowercase()
}

fn resource_hash(project: &str, resource: &str) -> String {
    format!("{:x}", Sha256::digest(format!("{project}:{resource}").as_bytes()))[..16].to_owned()
}

fn sanitize_branch(branch: &str) -> String {
    let mut sanitized = String::new();
    for character in branch.chars() {
        if character.is_ascii_alphanumeric() || character == '-' {
            sanitized.push(character);
        } else if !sanitized.is_empty() && !sanitized.ends_with('-') {
            sanitized.push('-');
        }
    }
    sanitized.trim_matches('-').to_owned()
}

fn host(domain: &str) -> Option<String> {
    let domain = domain.to_lowercase();
    if domain.len() > 253 {
        return None;
    }
    let valid = domain.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    });
    (valid && domain.contains('.')).then_some(domain)
}

async fn load(
    db: &D1Database,
    grant: &Grant<'_>,
    kind: Kind,
    resource: &str,
    scopes: &str,
) -> Result<Option<StoredResource>> {
    db.prepare(format!(
        "SELECT source_sequence,revision,document FROM platform_compute_resources
         WHERE project_id=?1 AND kind=?4 AND id=?5 AND {GRANTED}"
    ))
    .bind_refs([grant.project, grant.proof, scopes, kind.name(), resource].map(D1Type::Text).iter())?
    .first(None)
    .await
}

async fn installation(db: &D1Database, project: &str, id: &str) -> Result<Option<Installation>> {
    db.prepare(
        "SELECT provider,provider_installation_id,access_token FROM platform_vcs_installations
         WHERE project_id=?1 AND id=?2",
    )
    .bind_refs([project, id].map(D1Type::Text).iter())?
    .first(None)
    .await
}

async fn repository_id(
    db: &D1Database,
    project: &str,
    kind: Kind,
    model: &Value,
    resource: &str,
) -> Result<Option<String>> {
    let linked = db
        .prepare(
            "SELECT provider_repository_id FROM platform_vcs_repositories
             WHERE project_id=?1 AND resource_type=?2 AND resource_id=?3
             ORDER BY created_at DESC LIMIT 1",
        )
        .bind_refs([project, kind.name(), resource].map(D1Type::Text).iter())?
        .first::<String>(Some("provider_repository_id"))
        .await?;
    Ok(linked.or_else(|| model["providerRepositoryId"].as_str().filter(|id| !id.is_empty()).map(str::to_owned)))
}

async fn repository(
    env: &Env,
    provider: Provider,
    id: &str,
    token: &str,
) -> Result<std::result::Result<Repository, Response>> {
    if provider == Provider::Bitbucket {
        let decoded = percent_encoding::percent_decode_str(id).decode_utf8_lossy();
        let Some((owner, name)) = decoded.split_once('/') else {
            return Ok(Err(provider_repository_not_found()?));
        };
        return Ok(Ok(Repository { owner: owner.to_owned(), name: name.to_owned(), path: format!("{owner}/{name}") }));
    }
    let (url, authorization) = match provider {
        Provider::GitHub => (format!("{}/repositories/{id}", provider.api(env)), format!("Bearer {token}")),
        Provider::GitLab => (format!("{}/projects/{id}", provider.api(env)), format!("Bearer {token}")),
        Provider::Gitea => (format!("{}/repositories/{id}", provider.api(env)), format!("token {token}")),
        Provider::Bitbucket | Provider::Entire | Provider::Origin => unreachable!(),
    };
    let bytes = match fetch(env, &url, Some(&authorization)).await? {
        Ok(bytes) => bytes,
        Err(response) => return Ok(Err(response)),
    };
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|_| worker::Error::RustError("invalid provider repository response".into()))?;
    let (owner, name, path): (Option<String>, Option<String>, Option<String>) = match provider {
        Provider::GitHub => {
            let name = value["name"].as_str().filter(|name| !name.is_empty()).map(str::to_owned);
            let owner = value["full_name"]
                .as_str()
                .and_then(|full_name| full_name.split_once('/').map(|(owner, _)| owner))
                .or_else(|| value["owner"]["login"].as_str())
                .filter(|owner| !owner.is_empty())
                .map(str::to_owned);
            (owner, name, None)
        }
        Provider::GitLab => {
            let path =
                value["path_with_namespace"].as_str().filter(|path| !path.is_empty()).map(str::to_owned).or_else(
                    || {
                        let namespace = value["namespace"]["full_path"].as_str().unwrap_or_default();
                        let name = value["path"].as_str().or_else(|| value["name"].as_str()).unwrap_or_default();
                        (!namespace.is_empty() && !name.is_empty()).then(|| format!("{namespace}/{name}"))
                    },
                );
            let Some(path) = path else { return Ok(Err(provider_repository_not_found()?)) };
            let (owner, name) = path
                .rsplit_once('/')
                .map(|(owner, name)| (owner.to_owned(), name.to_owned()))
                .unwrap_or_else(|| (path.clone(), path.clone()));
            (Some(owner), Some(name), Some(path))
        }
        Provider::Gitea => {
            let name = value["name"].as_str().filter(|name| !name.is_empty()).map(str::to_owned);
            let owner = value["owner"]["login"].as_str().filter(|owner| !owner.is_empty()).map(str::to_owned);
            (owner, name, None)
        }
        Provider::Bitbucket | Provider::Entire | Provider::Origin => unreachable!(),
    };
    let (Some(owner), Some(name)) = (owner, name) else {
        return Ok(Err(provider_repository_not_found()?));
    };
    Ok(Ok(Repository {
        owner: owner.to_owned(),
        name: name.to_owned(),
        path: path.unwrap_or(format!("{owner}/{name}")),
    }))
}

fn installation_token(
    env: &Env,
    project: &str,
    id: &str,
    installation: &Installation,
    provider: Provider,
) -> Result<std::result::Result<String, Response>> {
    if !installation.access_token.is_empty() {
        return match auth_secrets::open(env, project, "", TOKEN_PURPOSE, id, &installation.access_token) {
            Ok(token) => Ok(Ok(token)),
            Err(_) => Ok(Err(installation_not_found()?)),
        };
    }
    if fixture_origin(env).is_some()
        && let Some(token) = origin::variable(env, "_APP_VCS_FIXTURE_ACCESS_TOKEN")
    {
        return Ok(Ok(token));
    }
    // The reference refreshes this token from the provider app credentials, a
    // helper owned by the `vcs` module and not exposed to compute.
    Ok(Err(http::error(
        500,
        "general_server_error",
        &format!(
            "The {} installation token is unavailable. Refresh the installation token before creating a deployment.",
            provider.name()
        ),
    )?))
}

fn archive(provider: Provider, env: &Env, repository: &Repository, reference: &str, token: &str) -> Archive {
    let encoded = utf8_percent_encode(reference, NON_ALPHANUMERIC).to_string();
    let keep_slashes = encoded.replace("%2F", "/");
    match provider {
        Provider::GitHub => Archive {
            url: format!("{}/repos/{}/{}/tarball/{keep_slashes}", provider.api(env), repository.owner, repository.name),
            authorization: Some(format!("Bearer {token}")),
        },
        Provider::GitLab => Archive {
            url: format!(
                "{}/projects/{}/repository/archive.tar.gz?access_token={}&sha={encoded}",
                provider.api(env),
                utf8_percent_encode(&repository.path, NON_ALPHANUMERIC),
                urlencode(token)
            ),
            authorization: None,
        },
        Provider::Gitea => Archive {
            url: format!(
                "{}/repos/{}/{}/archive/{keep_slashes}.tar.gz?token={}",
                provider.api(env),
                repository.owner,
                repository.name,
                urlencode(token)
            ),
            authorization: None,
        },
        Provider::Bitbucket => Archive {
            url: format!("{}/{}/{}/get/{encoded}.tar.gz", provider.web(env), repository.owner, repository.name),
            authorization: Some(bitbucket_authorization(token)),
        },
        Provider::Entire | Provider::Origin => unreachable!(),
    }
}

fn bitbucket_authorization(token: &str) -> String {
    if token.contains(':') { format!("Basic {}", STANDARD.encode(token)) } else { format!("Bearer {token}") }
}

fn branch_url(provider: Provider, base: &str, kind: &str, reference: &str) -> String {
    match (provider, kind) {
        (Provider::GitHub, "commit") => format!("{base}/commit/{reference}"),
        (Provider::GitHub, "tag") => format!("{base}/releases/tag/{reference}"),
        (Provider::GitHub, _) => format!("{base}/tree/{reference}"),
        (Provider::GitLab, "commit") => format!("{base}/-/commit/{reference}"),
        (Provider::GitLab, "tag") => format!("{base}/-/tags/{reference}"),
        (Provider::GitLab, _) => format!("{base}/-/tree/{reference}"),
        (Provider::Gitea, "commit") => format!("{base}/commit/{reference}"),
        (Provider::Gitea, "tag") => format!("{base}/src/tag/{reference}"),
        (Provider::Gitea, _) => format!("{base}/src/branch/{reference}"),
        (Provider::Bitbucket, "commit") => format!("{base}/commits/{reference}"),
        (Provider::Bitbucket, "tag") => format!("{base}/src/{reference}"),
        (Provider::Bitbucket, _) => format!("{base}/branch/{reference}"),
        (Provider::Entire | Provider::Origin, _) => base.to_owned(),
    }
}

fn urlencode(value: &str) -> String {
    utf8_percent_encode(value, NON_ALPHANUMERIC).to_string()
}

async fn fetch(env: &Env, url: &str, authorization: Option<&str>) -> Result<std::result::Result<Vec<u8>, Response>> {
    let headers = worker::Headers::new();
    headers.set("User-Agent", "fullboard")?;
    if let Some(authorization) = authorization {
        headers.set("Authorization", authorization)?;
    }
    let mut init = RequestInit::new();
    init.with_method(Method::Get).with_headers(headers);
    let request = Request::new_with_init(url, &init)?;
    let signal: worker::AbortSignal = worker::web_sys::AbortSignal::timeout_with_u32(FETCH_TIMEOUT_MS).into();
    let mut response = match Fetch::Request(request).send_with_signal(&signal).await {
        Ok(response) => response,
        Err(_) => return Ok(Err(provider_failure("The provider did not answer the download request.")?)),
    };
    let status = response.status_code();
    if !(200..300).contains(&status) {
        return Ok(Err(provider_failure(&format!("Download failed with status {status}"))?));
    }
    let bytes = response.bytes().await?;
    if bytes.len() as u64 > limit(env) {
        return Ok(Err(invalid_size()?));
    }
    Ok(Ok(bytes))
}

fn limit(env: &Env) -> u64 {
    origin::variable(env, "_APP_COMPUTE_SIZE_LIMIT")
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(DEFAULT_LIMIT)
}

pub(super) fn template_origin(env: &Env) -> String {
    origin::variable(env, "_APP_TEMPLATE_FIXTURE_ORIGIN")
        .or_else(|| origin::variable(env, "_APP_TEMPLATE_SOURCE_ORIGIN"))
        .map(|value| value.trim_end_matches('/').to_owned())
        .unwrap_or_else(|| "https://codeload.github.com".to_owned())
}

#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_arguments)]
async fn store(
    env: &Env,
    db: &D1Database,
    grant: &Grant<'_>,
    kind: Kind,
    resource: &str,
    stored: &StoredResource,
    mut deployment: Map<String, Value>,
    mut options: Value,
    source: SourcePayload,
    installation: &str,
    branch: &str,
    commit: Option<&Commit>,
    scopes: &str,
) -> Result<Response> {
    let deployment_id = identifiers::unique()?;
    let now = Date::now().as_millis() as i64;
    let stamp = iso(now)?;
    let (source, external) = match source {
        SourcePayload::Bytes(bytes) => (bytes, None),
        SourcePayload::External(reason) => (external_placeholder(), Some(reason)),
    };
    if let Some(reason) = &external {
        options["external"] = reason.as_str().into();
    }
    let source_size = if external.is_some() { 0 } else { source.len() as u64 };
    deployment.insert("$id".to_owned(), deployment_id.as_str().into());
    deployment.insert("$createdAt".to_owned(), stamp.as_str().into());
    deployment.insert("$updatedAt".to_owned(), stamp.as_str().into());
    deployment.insert("status".to_owned(), "waiting".into());
    deployment.insert("sourceSize".to_owned(), source_size.into());
    deployment.insert("totalSize".to_owned(), source_size.into());
    deployment.insert("buildSize".to_owned(), 0.into());
    deployment.insert("buildDuration".to_owned(), 0.into());
    deployment.insert("buildLogs".to_owned(), "".into());
    deployment.insert("buildId".to_owned(), "".into());
    if kind == Kind::Site {
        deployment.insert("screenshotLight".to_owned(), "".into());
        deployment.insert("screenshotDark".to_owned(), "".into());
    }
    let encoded = Value::Object(deployment.clone()).to_string();
    let options = options.to_string();
    if source.is_empty() {
        return invalid_parameter("reference", "The deployment source is empty.");
    }
    let chunks = source.chunks(PART_BYTES).collect::<Vec<_>>();
    let bucket = env.bucket("FILES")?;
    let mut manifest = Vec::with_capacity(chunks.len());
    for (number, chunk) in chunks.iter().enumerate() {
        let id = identifiers::unique()?;
        let key = keys::object(grant.project, "compute-source", &[&id])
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
    let base = [
        grant.project,
        grant.proof,
        scopes,
        kind.name(),
        resource,
        stored.source_sequence.as_str(),
        stored.revision.as_str(),
        deployment_id.as_str(),
    ]
    .map(D1Type::Text);
    let owner_guard = format!(
        "{GRANTED} AND EXISTS (
             SELECT 1 FROM platform_compute_resources r
             WHERE (r.project_id,r.kind,r.id,r.source_sequence,r.revision)=(?1,?4,?5,?6,?7)
         ) AND NOT EXISTS (SELECT 1 FROM platform_compute_deployments WHERE (project_id,id)=(?1,?8))"
    );
    let allocate = sequence::allocate(db, &owner_guard).bind_refs(base.iter())?;
    let allocated = sequence::CURRENT;
    let insert = db
        .prepare(format!(
            "INSERT INTO platform_compute_deployments(
                 project_id,id,resource_kind,resource_id,resource_sequence,source_sequence,created_at_ms,
                 provider_branch,installation_id,status,adapter,fallback_file,document
             )
             SELECT ?1,?8,?4,?5,?6,{allocated},?9,?10,?13,'waiting',
                 coalesce(json_extract(?11,'$.adapter'),''),coalesce(json_extract(?11,'$.fallbackFile'),''),?12
             WHERE {owner_guard} RETURNING source_sequence"
        ))
        .bind_refs(base.iter().chain([
            &D1Type::Real(now as f64),
            &D1Type::Text(branch),
            &D1Type::Text(&options),
            &D1Type::Text(&encoded),
            &D1Type::Text(installation),
        ]))?;
    let upload = db
        .prepare(
            "INSERT INTO platform_compute_uploads(project_id,deployment_id,source_size,parts,options,created_at_ms)
             SELECT ?1,?2,?3,?4,?5,?6 WHERE changes()=1",
        )
        .bind_refs([
            &base[0],
            &D1Type::Text(&deployment_id),
            &D1Type::Real(source.len() as f64),
            &D1Type::Integer(chunks.len() as i32),
            &D1Type::Text(&options),
            &D1Type::Real(now as f64),
        ])?;
    let copy = db
        .prepare(
            "INSERT INTO platform_compute_upload_parts(project_id,deployment_id,number,object_key,sha256,size)
             SELECT ?1,?2,json_extract(value,'$.number'),json_extract(value,'$.object_key'),
                    json_extract(value,'$.sha256'),json_extract(value,'$.size')
             FROM json_each(?3) WHERE changes()=1",
        )
        .bind_refs([&base[0], &D1Type::Text(&deployment_id), &D1Type::Text(&manifest)])?;
    let queue = db
        .prepare(
            "INSERT INTO platform_compute_build_intents(project_id,deployment_id,created_at_ms)
             SELECT project_id,deployment_id,?3 FROM platform_compute_uploads
             WHERE (project_id,deployment_id)=(?1,?2) AND received=parts AND changes()>0",
        )
        .bind_refs([&base[0], &D1Type::Text(&deployment_id), &D1Type::Real(now as f64)])?;
    let event = format!("{}s.{resource}.deployments.{deployment_id}.create", kind.name());
    let audit_resource = format!("{}/{resource}", kind.name());
    let outbox = db
        .prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT ?1,?2,?3,'deployment.create',?4,?5,?6 WHERE changes()=1",
        )
        .bind_refs([grant.project, grant.actor, &event, &audit_resource, &encoded, &stamp].map(D1Type::Text).iter())?;
    let latest = db
        .prepare(
            "UPDATE platform_compute_resources
             SET document=json_set(document,'$.latestDeploymentId',?4,'$.latestDeploymentCreatedAt',?5,'$.latestDeploymentStatus','waiting')
             WHERE (project_id,kind,id,source_sequence)=(?1,?2,?3,?6) AND changes()=1",
        )
        .bind_refs(
            [grant.project, kind.name(), resource, &deployment_id, &stamp, &stored.source_sequence]
                .map(D1Type::Text)
                .iter(),
        )?;
    let deactivate = db
        .prepare(
            "UPDATE platform_compute_deployments SET document=json_set(document,'$.activate',json('false'))
             WHERE (project_id,resource_kind,resource_id,resource_sequence)=(?1,?2,?3,?4) AND id<>?5
                 AND json_extract(document,'$.activate')=1 AND changes()=1",
        )
        .bind_refs(
            [grant.project, kind.name(), resource, &stored.source_sequence, &deployment_id].map(D1Type::Text).iter(),
        )?;
    let release = db
        .prepare(
            "DELETE FROM platform_storage_gc
             WHERE object_key IN (SELECT json_extract(value,'$.object_key') FROM json_each(?1))
               AND EXISTS (SELECT 1 FROM platform_compute_upload_parts WHERE object_key=platform_storage_gc.object_key)",
        )
        .bind_refs([&D1Type::Text(&manifest)])?;
    let mut statements = vec![allocate, insert, upload, copy, queue, outbox, latest, deactivate, release];
    if kind == Kind::Site {
        // A public template has no installation; its deployment rule is enough.
        // Branch and commit previews belong to a connected repository.
        let (preview_branch, preview_commit) = if installation.is_empty() { ("", None) } else { (branch, commit) };
        statements.extend(preview_rules(
            env,
            db,
            grant.project,
            kind,
            resource,
            &deployment_id,
            &stored.source_sequence,
            &stamp,
            preview_branch,
            preview_commit,
        )?);
    }
    let results = db.batch(statements).await?;
    let Some(source_sequence) = results[1]
        .results::<Value>()?
        .into_iter()
        .next()
        .and_then(|row| row.get("source_sequence").and_then(Value::as_str).map(str::to_owned))
    else {
        return if grant.read(db).await?.is_some() {
            http::error(409, "general_conflict", "The resource changed while creating the deployment.")
        } else {
            grant.denied(db).await
        };
    };
    let wake = compute_builds::BuildWake {
        project_id: grant.project.to_owned(),
        deployment_id: deployment_id.clone(),
        deployment_sequence: source_sequence,
    };
    if let Err(error) = crate::events::send_builds(env, vec![wake]).await {
        worker::console_error!("Failed to enqueue the remote deployment build; the scheduler will recover it: {error}");
    }
    Ok(private_json(&Value::Object(deployment))?.with_status(202))
}

/// A tiny archive staged for a deployment whose source only the external jobs
/// service can fetch. The native build reports `options.external` before it
/// reads the archive, so these bytes never reach a build.
pub(super) fn external_placeholder() -> Vec<u8> {
    b"fullboard:external-source".to_vec()
}

fn runtime_unsupported(env: &Env, kind: Kind, model: &Value) -> Option<Response> {
    let field = if kind == Kind::Function { "runtime" } else { "buildRuntime" };
    let runtime = text_value(model, field);
    if runtime.is_empty() || catalog::supported(env, runtime) {
        return None;
    }
    let response = if kind == Kind::Function {
        http::error(404, "function_runtime_unsupported", &format!(r#"Runtime "{runtime}" is not supported"#))
    } else {
        http::error(400, "general_argument_invalid", &format!(r#"Runtime "{runtime}" is not supported"#))
    };
    response.ok()
}

fn text(
    input: &Map<String, Value>,
    field: &str,
    maximum: usize,
    required: bool,
) -> std::result::Result<String, Result<Response>> {
    let value = input.get(field).and_then(Value::as_str).unwrap_or_default().trim();
    if (required && value.is_empty()) || value.chars().count() > maximum || value.chars().any(char::is_control) {
        return Err(invalid_parameter(
            field,
            &format!("Value must be a non-empty string of at most {maximum} characters"),
        ));
    }
    Ok(value.to_owned())
}

fn boolean(input: &Map<String, Value>, field: &str) -> std::result::Result<bool, Result<Response>> {
    match input.get(field) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(Value::Number(value)) if value.as_i64() == Some(0) => Ok(false),
        Some(Value::Number(value)) if value.as_i64() == Some(1) => Ok(true),
        _ => Err(invalid_parameter(field, "Value must be a valid boolean")),
    }
}

fn component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && !matches!(value, "." | "..")
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn directory(value: &str) -> bool {
    value.chars().count() <= 128
        && !value.chars().any(char::is_control)
        && !value.split('/').any(|segment| segment == ".." || segment.eq_ignore_ascii_case(".git"))
}

fn text_value<'a>(model: &'a Value, field: &str) -> &'a str {
    model[field].as_str().unwrap_or_default()
}

fn installation_not_found() -> Result<Response> {
    http::error(
        404,
        "installation_not_found",
        "Installation with the requested ID could not be found. Check to see if the ID is correct, or create the installation.",
    )
}

fn provider_repository_not_found() -> Result<Response> {
    http::error(
        404,
        "provider_repository_not_found",
        "VCS (Version Control System) repository with the requested ID could not be found. Check to see if the ID is correct, and if the installation you provided still has access to it.",
    )
}

fn provider_failure(detail: &str) -> Result<Response> {
    http::error(
        400,
        "general_provider_failure",
        &format!("VCS (Version Control System) provider failed to process the request. {detail}"),
    )
}

fn invalid_size() -> Result<Response> {
    http::error(
        400,
        "deployment_invalid_file_size",
        "The deployment file size is either not valid or exceeds the maximum allowed size. Please check the file or the value of the _APP_COMPUTE_SIZE_LIMIT environment variable.",
    )
}
