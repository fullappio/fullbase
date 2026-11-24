use serde_json::{Value, json};
use worker::{
    Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{GRANTED, Grant, private_json};
use crate::{
    access::{Denial, Scope},
    account::invalid_parameter,
    catalog_page::{self, Page},
    collections::decode_id,
    compute_catalog::Kind,
    compute_models,
    database_queries::Catalog,
    http,
};

#[derive(Clone, Copy)]
pub(crate) enum Route<'a> {
    List(Kind),
    Specifications(Kind),
    Templates(Kind, Option<&'a str>),
    Template(Kind, &'a str),
    Vcs(Kind, &'a str),
    JobEvent,
    Get(Kind, &'a str),
    Variables(Kind, &'a str, variables::Route<'a>),
    Deployments(Kind, &'a str, Option<&'a str>),
    Download(Kind, &'a str, &'a str),
    Duplicate(Kind, &'a str, Option<&'a str>, Option<&'a str>),
    Upload(Kind, &'a str),
    Activate(Kind, &'a str, Option<&'a str>),
    ChangeDeployment(Kind, &'a str, &'a str, deployment_mutation::Operation),
    Create(Kind),
    Update(Kind, &'a str),
    Delete(Kind, &'a str),
}

impl<'a> Route<'a> {
    pub fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        if path == "/v1/jobs/event" {
            return (*method == Method::Post).then_some(Self::JobEvent);
        }
        let tail = path.strip_prefix("/v1/")?;
        let (collection, suffix) = tail.split_once('/').unwrap_or((tail, ""));
        let kind = match collection {
            "functions" => Kind::Function,
            "sites" => Kind::Site,
            _ => return None,
        };
        if suffix.is_empty() {
            return match method {
                Method::Get => Some(Self::List(kind)),
                Method::Post => Some(Self::Create(kind)),
                _ => None,
            };
        }
        let (id, operation) = suffix.split_once('/').unwrap_or((suffix, ""));
        if id.is_empty() {
            return None;
        }
        if id == "templates" {
            if *method != Method::Get {
                return None;
            }
            return if operation.is_empty() {
                Some(Self::Templates(kind, None))
            } else if !operation.contains('/') {
                Some(Self::Templates(kind, Some(operation)))
            } else {
                None
            };
        }
        if *method == Method::Post {
            match operation {
                "deployments/template" => return Some(Self::Template(kind, id)),
                "deployments/vcs" => return Some(Self::Vcs(kind, id)),
                _ => (),
            }
        }
        if let Some(route) = variables::Route::lookup(method, operation) {
            return Some(Self::Variables(kind, id, route));
        }
        if *method == Method::Post && operation == "deployments/duplicate" {
            return Some(Self::Duplicate(kind, id, None, None));
        }
        if let Some(deployment_path) = operation.strip_prefix("deployments/") {
            let (deployment, action) = deployment_path.split_once('/').unwrap_or((deployment_path, ""));
            if !deployment.is_empty() {
                if *method == Method::Post && kind == Kind::Function {
                    if action == "build" {
                        return Some(Self::Duplicate(kind, id, Some(deployment), None));
                    }
                    if let Some(build) = action.strip_prefix("builds/").filter(|id| !id.is_empty() && !id.contains('/'))
                    {
                        return Some(Self::Duplicate(kind, id, Some(deployment), Some(build)));
                    }
                }
                if *method == Method::Get
                    && (action == "download" || kind == Kind::Function && action == "build/download")
                {
                    return Some(Self::Download(kind, id, deployment));
                }
                if *method == Method::Delete && action.is_empty() {
                    return Some(Self::ChangeDeployment(kind, id, deployment, deployment_mutation::Operation::Delete));
                }
                if *method == Method::Patch && (action == "status" || kind == Kind::Function && action == "build") {
                    return Some(Self::ChangeDeployment(kind, id, deployment, deployment_mutation::Operation::Cancel));
                }
            }
        }
        if !matches!(method, Method::Get | Method::Patch) {
            return match (method, operation) {
                (Method::Post, "deployments") => Some(Self::Upload(kind, id)),
                (Method::Put, "") => Some(Self::Update(kind, id)),
                (Method::Delete, "") => Some(Self::Delete(kind, id)),
                _ => None,
            };
        }
        if *method == Method::Patch {
            if operation == "deployment" {
                return Some(Self::Activate(kind, id, None));
            }
            let deployment = operation.strip_prefix("deployments/").filter(|id| !id.is_empty() && !id.contains('/'))?;
            return matches!(kind, Kind::Function).then_some(Self::Activate(kind, id, Some(deployment)));
        }
        if operation.is_empty() {
            if id == "specifications" {
                return Some(Self::Specifications(kind));
            }
            if matches!(kind, Kind::Site) && id == "frameworks" || matches!(kind, Kind::Function) && id == "runtimes" {
                return None;
            }
            return Some(Self::Get(kind, id));
        }
        if operation == "deployments" {
            return Some(Self::Deployments(kind, id, None));
        }
        let deployment = operation.strip_prefix("deployments/").filter(|id| !id.is_empty() && !id.contains('/'))?;
        Some(Self::Deployments(kind, id, Some(deployment)))
    }

    fn kind(self) -> Kind {
        match self {
            Self::List(kind)
            | Self::Specifications(kind)
            | Self::Templates(kind, _)
            | Self::Template(kind, _)
            | Self::Vcs(kind, _)
            | Self::Get(kind, _)
            | Self::Variables(kind, _, _)
            | Self::Deployments(kind, _, _)
            | Self::Download(kind, _, _)
            | Self::Duplicate(kind, _, _, _)
            | Self::Upload(kind, _)
            | Self::Activate(kind, _, _)
            | Self::ChangeDeployment(kind, _, _, _)
            | Self::Create(kind)
            | Self::Update(kind, _)
            | Self::Delete(kind, _) => kind,
            Self::JobEvent => Kind::Function,
        }
    }

    pub fn scope(self) -> Scope {
        match self {
            // The reference lists and reads templates with the `public` scope.
            Self::Templates(_, _) | Self::JobEvent => Scope::Public,
            Self::Variables(kind, _, route) => route.scope(kind),
            Self::Activate(kind, _, _)
            | Self::Duplicate(kind, _, _, _)
            | Self::Upload(kind, _)
            | Self::ChangeDeployment(kind, _, _, _)
            | Self::Template(kind, _)
            | Self::Vcs(kind, _)
            | Self::Create(kind)
            | Self::Update(kind, _)
            | Self::Delete(kind, _) => match kind {
                Kind::Function => Scope::FunctionsWrite,
                Kind::Site => Scope::SitesWrite,
            },
            other => match other.kind() {
                Kind::Function => Scope::FunctionsRead,
                Kind::Site => Scope::SitesRead,
            },
        }
    }

    pub(super) async fn respond(
        self,
        request: &mut Request,
        env: &Env,
        db: &D1Database,
        grant: &Grant<'_>,
    ) -> Result<Response> {
        if matches!(self, Self::JobEvent) {
            return jobs::respond(request, env).await;
        }
        if let Self::Templates(kind, template) = self {
            // `public` templates do not pass the project-scope grant query; the
            // project document and its REST/service flags are checked directly.
            return templates::respond(request, env, db, grant.project, kind, template).await;
        }
        let Some(project) = grant.read(db).await? else {
            return grant.denied(db).await;
        };
        let (collection, label, parameter) = match self.kind() {
            Kind::Function => ("functions", "Function", "functionId"),
            Kind::Site => ("sites", "Site", "siteId"),
        };
        if project.rest_enabled == 0 {
            return Denial::ApiDisabled.response();
        }
        if serde_json::from_str::<Value>(&project.services)?[collection] == false {
            return Denial::ServiceDisabled.response();
        }
        let kind = self.kind();
        let scopes = grant.scopes()?;
        let base = [grant.project, grant.proof, &scopes, kind.name()];
        match self {
            Self::Variables(_, raw, route) => {
                let Some(id) = decode_id(raw) else {
                    return invalid_parameter(parameter, "Value is not a valid identifier");
                };
                return route.respond(request, env, db, grant, kind, &id, &scopes).await;
            }
            Self::Specifications(_) => return descriptors::specifications(request, env, &project.project_metadata),
            Self::Create(_) => return mutations::write(request, env, db, grant, kind, parameter, None, &scopes).await,
            Self::Update(_, id) => {
                return mutations::write(request, env, db, grant, kind, parameter, Some(id), &scopes).await;
            }
            Self::Delete(_, id) => {
                let Some(id) = decode_id(id) else {
                    return invalid_parameter(parameter, "Value is not a valid identifier");
                };
                return mutations::delete(db, grant, kind, &id, &scopes).await;
            }
            Self::Upload(_, id) => {
                let Some(id) = decode_id(id) else {
                    return invalid_parameter(parameter, "Value is not a valid identifier");
                };
                return uploads::respond(request, env, db, grant, kind, &id, &scopes).await;
            }
            Self::Download(_, id, deployment) => {
                let Some(id) = decode_id(id) else {
                    return invalid_parameter(parameter, "Value is not a valid identifier");
                };
                let Some(deployment) = decode_id(deployment) else {
                    return invalid_parameter("deploymentId", "Value is not a valid identifier");
                };
                return downloads::respond(request, env, db, grant, kind, &id, &deployment, &scopes).await;
            }
            Self::Duplicate(_, id, deployment, build) => {
                let Some(id) = decode_id(id) else {
                    return invalid_parameter(parameter, "Value is not a valid identifier");
                };
                return duplicates::respond(request, env, db, grant, kind, &id, deployment, build, &scopes).await;
            }
            Self::Template(_, id) | Self::Vcs(_, id) => {
                let Some(id) = decode_id(id) else {
                    return invalid_parameter(parameter, "Value is not a valid identifier");
                };
                let scopes = grant.scopes()?;
                return match self {
                    Self::Template(_, _) => remote::template(request, env, db, grant, kind, &id, &scopes).await,
                    _ => remote::vcs(request, env, db, grant, kind, &id, &scopes).await,
                };
            }
            Self::ChangeDeployment(_, id, deployment, action) => {
                let Some(id) = decode_id(id) else {
                    return invalid_parameter(parameter, "Value is not a valid identifier");
                };
                let Some(deployment) = decode_id(deployment) else {
                    return invalid_parameter("deploymentId", "Value is not a valid identifier");
                };
                return deployment_mutation::respond(db, grant, kind, &id, &deployment, &scopes, action).await;
            }
            _ => {}
        }
        if let Self::Activate(_, resource, alias) = self {
            let Some(resource) = decode_id(resource) else {
                return invalid_parameter(parameter, "Value is not a valid identifier");
            };
            return activation::respond(request, db, grant, kind, &resource, alias, &scopes).await;
        }
        if let Self::Deployments(_, parent, deployment) = self {
            let Some(parent) = decode_id(parent) else {
                return invalid_parameter(parameter, "Value is not a valid identifier");
            };
            return deployments(request, db, &base, &parent, deployment, kind).await;
        }
        let defaults = serde_json::to_string(compute_models::defaults(kind.name()))?;
        let execute = match kind {
            Kind::Function => ", '$.execute', json(r.execute_roles)",
            Kind::Site => "",
        };
        let source = format!(
            r#"SELECT r.id AS cursor_key,r.rowid AS resource_rowid,
                      CASE WHEN r.source_sequence NOT GLOB '*[^0-9]*' THEN CAST(r.source_sequence AS INTEGER)
                           ELSE r.rowid END AS sequence, 1 AS eligible,
                      json_extract(r.document,'$.scheduleNext') AS schedule_next,
                      json_extract(r.document,'$.schedulePrevious') AS schedule_previous,
                      json_remove(json_set(
                        CASE WHEN r.document='{{}}' THEN json(?5) ELSE r.document END,
                        '$."$id"',r.id,'$.enabled',json(CASE WHEN r.enabled=1 THEN 'true' ELSE 'false' END),
                        '$.deploymentId',r.active_deployment_id{execute}
                      ),'$.scheduleNext','$.schedulePrevious') AS response
               FROM platform_compute_resources r WHERE r.project_id=?1 AND r.kind=?4 AND {GRANTED}"#
        );
        let args = [base[0], base[1], base[2], base[3], &defaults];
        if let Self::Get(_, raw) = self {
            let Some(id) = decode_id(raw) else {
                return invalid_parameter(parameter, "Value is not a valid identifier");
            };
            return match get(db, &source, &args, &id).await? {
                Some(document) => private_json(&document),
                None => resource_missing(kind),
            };
        }
        list(request, db, Catalog::ComputeResources(kind), &source, &args, label, collection).await
    }
}

async fn deployments(
    request: &Request,
    db: &D1Database,
    base: &[&str; 4],
    resource: &str,
    raw: Option<&str>,
    kind: Kind,
) -> Result<Response> {
    let deployment = match raw.map(decode_id) {
        Some(None) => return invalid_parameter("deploymentId", "Value is not a valid identifier"),
        Some(Some(id)) => Some(id),
        None => None,
    };
    let parent = db.prepare(format!(
        "SELECT 1 AS present FROM platform_compute_resources WHERE project_id=?1 AND kind=?4 AND id=?5 AND {GRANTED}"
    )).bind_refs(base.iter().copied().chain([resource]).map(D1Type::Text).collect::<Vec<_>>().iter())?
        .first::<u8>(Some("present")).await?;
    if parent.is_none() {
        return resource_missing(kind);
    }
    let defaults = serde_json::to_string(compute_models::defaults("deployment"))?;
    let source = format!(
        r#"SELECT d.id AS cursor_key,
                  CASE WHEN d.source_sequence NOT GLOB '*[^0-9]*' THEN CAST(d.source_sequence AS INTEGER)
                       ELSE d.rowid END AS sequence,1 AS eligible,
                  json_set(CASE WHEN d.document='{{}}' THEN json(?6) ELSE d.document END,
                    '$."$id"',d.id,
                    '$."$createdAt"',coalesce(json_extract(d.document,'$."$createdAt"'),
                       strftime('%Y-%m-%dT%H:%M:%f+00:00',d.created_at_ms/1000.0,'unixepoch')),
                    '$.resourceId',d.resource_id,
                    '$.resourceType',coalesce(json_extract(d.document,'$.resourceType'),d.resource_kind||'s'),
                    '$.status',d.status,'$.providerBranch',d.provider_branch
                  ) AS response
           FROM platform_compute_deployments d JOIN platform_compute_resources r ON
               (r.project_id,r.kind,r.id,r.source_sequence)=
               (d.project_id,d.resource_kind,d.resource_id,d.resource_sequence)
           WHERE d.project_id=?1 AND d.resource_kind=?4 AND d.resource_id=?5 AND {GRANTED}
             AND (?7='1' OR coalesce(json_extract(d.document,'$.resourceType'),d.resource_kind||'s')=d.resource_kind||'s')"#
    );
    let direct = if deployment.is_some() { "1" } else { "0" };
    let args = [base[0], base[1], base[2], base[3], resource, &defaults, direct];
    if let Some(id) = deployment {
        return match get(db, &source, &args, &id).await? {
            Some(document) => private_json(&document),
            None => crate::compute_runtime::deployment_missing(),
        };
    }
    list(request, db, Catalog::ComputeDeployments, &source, &args, "Deployment", "deployments").await
}

async fn get(db: &D1Database, source: &str, args: &[&str], id: &str) -> Result<Option<Value>> {
    let parameter = args.len() + 1;
    let row = db
        .prepare(format!("SELECT response FROM ({source}) WHERE cursor_key=?{parameter}"))
        .bind_refs(args.iter().copied().chain([id]).map(D1Type::Text).collect::<Vec<_>>().iter())?
        .first::<String>(Some("response"))
        .await?;
    row.map(|value| serde_json::from_str(&value).map_err(Into::into)).transpose()
}

async fn list(
    request: &Request,
    db: &D1Database,
    catalog: Catalog<'_>,
    source: &str,
    args: &[&str],
    label: &'static str,
    collection: &str,
) -> Result<Response> {
    match catalog_page::read(request, db, catalog, source, args, label).await? {
        Page::Rows { total, documents } => private_json(&json!({"total":total,(collection):documents})),
        Page::Rejected(response) => Ok(response),
    }
}

fn resource_missing(kind: Kind) -> Result<Response> {
    match kind {
        Kind::Function => http::error(404, "function_not_found", "Function with the requested ID could not be found."),
        Kind::Site => http::error(404, "site_not_found", "Site with the requested ID could not be found."),
    }
}
mod activation;
pub(super) mod cron;
mod deployment_mutation;
pub(super) mod descriptors;
mod downloads;
mod duplicates;
mod jobs;
mod mutations;
mod remote;
mod sequence;
mod templates;
mod uploads;
pub(super) mod variables;
