use serde::Deserialize;
use serde_json::{Map, Value};
use worker::{
    Env, Request, Result, Url,
    d1::{D1Database, D1Type},
};

use super::Deployment;
use crate::{http, origin, project::compute_runtime_size, runtimes};

#[derive(Deserialize)]
struct Row {
    region: String,
    resource: String,
    deployment: String,
    extra: String,
    branch: String,
}

pub(super) async fn extend_environment(
    db: &D1Database,
    deployment: &Deployment<'_>,
    api_origin: &str,
    request: &Request,
    bindings: &mut Map<String, Value>,
) -> Result<()> {
    let row = db
        .prepare(
            "SELECT coalesce(json_extract(p.project_metadata,'$.region'),'') AS region,
                    r.document AS resource, d.document AS deployment,
                    d.runtime_metadata AS extra, d.provider_branch AS branch
             FROM platform_compute_deployments d
             JOIN platform_compute_resources r
               ON (r.project_id,r.kind,r.id,r.source_sequence)
                =(d.project_id,d.resource_kind,d.resource_id,d.resource_sequence)
             JOIN platform_projects p ON p.id=d.project_id
             WHERE (d.project_id,d.resource_kind,d.resource_id,d.resource_sequence,d.id,d.source_sequence)
                =(?1,?2,?3,?4,?5,?6) AND d.status='ready'",
        )
        .bind_refs(
            [
                deployment.project,
                deployment.kind,
                deployment.resource,
                deployment.resource_sequence,
                deployment.id,
                deployment.sequence,
            ]
            .map(D1Type::Text)
            .iter(),
        )?
        .first::<Row>(None)
        .await?
        .ok_or("Compute deployment is no longer ready.")?;

    let resource: Value = serde_json::from_str(&row.resource)?;
    let details: Value = serde_json::from_str(&row.deployment)?;
    let extra: Value = serde_json::from_str(&row.extra)?;
    let kind = match deployment.kind {
        "function" => "FUNCTION",
        "site" => "SITE",
        _ => return Err("Invalid compute deployment type.".into()),
    };
    let runtime_id = if kind == "SITE" { text(&resource, "buildRuntime") } else { text(&resource, "runtime") };
    let profile = runtimes::describe(runtime_id).unwrap_or_default();
    let (cpus, memory) = compute_runtime_size(resource["runtimeSpecification"].as_str());
    let endpoint = format!("{api_origin}/v1");
    let cpus = cpus.to_string();
    let memory = memory.to_string();
    for (suffix, value) in [
        ("API_ENDPOINT", endpoint.as_str()),
        ("ID", deployment.resource),
        ("NAME", text(&resource, "name")),
        ("DEPLOYMENT", deployment.id),
        ("PROJECT_ID", deployment.project),
        ("RUNTIME_NAME", profile.0),
        ("RUNTIME_VERSION", profile.1),
        ("CPUS", cpus.as_str()),
        ("MEMORY", memory.as_str()),
    ] {
        bindings.insert(format!("APPWRITE_{kind}_{suffix}"), value.into());
    }
    if kind == "FUNCTION" && text(&resource, "version") == "v2" {
        let header = |name: &str| request.headers().get(name).ok().flatten().unwrap_or_default();
        let data = match request.clone_mut() {
            Ok(mut clone) => clone.text().await.unwrap_or_default(),
            Err(_) => String::new(),
        };
        for (name, value) in [
            ("APPWRITE_FUNCTION_TRIGGER", header("x-appwrite-trigger")),
            ("APPWRITE_FUNCTION_USER_ID", header("x-appwrite-user-id")),
            ("APPWRITE_FUNCTION_JWT", header("x-appwrite-user-jwt")),
            ("APPWRITE_FUNCTION_DATA", data),
        ] {
            bindings.insert(name.to_owned(), value.into());
        }
    }
    for (name, value) in [
        ("APPWRITE_VERSION", http::API_VERSION),
        ("APPWRITE_REGION", row.region.as_str()),
        ("APPWRITE_DEPLOYMENT_TYPE", text(&details, "type")),
        ("APPWRITE_VCS_REPOSITORY_ID", text(&extra, "providerRepositoryId")),
        ("APPWRITE_VCS_REPOSITORY_NAME", text(&details, "providerRepositoryName")),
        ("APPWRITE_VCS_REPOSITORY_OWNER", text(&details, "providerRepositoryOwner")),
        ("APPWRITE_VCS_REPOSITORY_URL", text(&details, "providerRepositoryUrl")),
        ("APPWRITE_VCS_REPOSITORY_BRANCH", row.branch.as_str()),
        ("APPWRITE_VCS_REPOSITORY_BRANCH_URL", text(&details, "providerBranchUrl")),
        ("APPWRITE_VCS_COMMIT_HASH", text(&details, "providerCommitHash")),
        ("APPWRITE_VCS_COMMIT_MESSAGE", text(&details, "providerCommitMessage")),
        ("APPWRITE_VCS_COMMIT_URL", text(&details, "providerCommitUrl")),
        ("APPWRITE_VCS_COMMIT_AUTHOR_NAME", text(&details, "providerCommitAuthor")),
        ("APPWRITE_VCS_COMMIT_AUTHOR_URL", text(&details, "providerCommitAuthorUrl")),
        ("APPWRITE_VCS_ROOT_DIRECTORY", text(&extra, "providerRootDirectory")),
    ] {
        bindings.insert(name.to_owned(), value.into());
    }
    Ok(())
}

fn text<'a>(document: &'a Value, field: &str) -> &'a str {
    document.get(field).and_then(Value::as_str).unwrap_or_default()
}

pub(super) fn api_origin(env: &Env) -> Result<String> {
    let protocol =
        if origin::variable(env, "_APP_OPTIONS_FORCE_HTTPS").as_deref() == Some("disabled") { "http" } else { "https" };
    let host = origin::variable(env, "_APP_DOMAIN").unwrap_or_else(|| "localhost".to_owned());
    let url = Url::parse(&format!("{protocol}://{host}"))?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || url.host_str().is_none()
    {
        return Err("Invalid Appwrite runtime API domain.".into());
    }
    Ok(url.origin().ascii_serialization())
}
