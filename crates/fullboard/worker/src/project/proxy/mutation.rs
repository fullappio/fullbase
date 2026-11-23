use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Date, Request, Response, Result, Url,
    d1::{D1Database, D1Type},
};

use super::{GRANTED, Grant, absent, event, private_json};
use crate::{
    account::{input_named_fields, invalid_parameter, iso},
    compute_catalog::{self, Kind as Resource},
    databases::valid_id,
    http,
};

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Api,
    Redirect,
    Deployment(Resource),
}

impl Kind {
    pub(super) fn parse(value: &str) -> Option<Self> {
        match value {
            "api" => Some(Self::Api),
            "redirect" => Some(Self::Redirect),
            other => Resource::from_parameter(other).map(Self::Deployment),
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Api => "api",
            Self::Redirect => "redirect",
            Self::Deployment(_) => "deployment",
        }
    }

    fn accepts(self, document: &Value) -> bool {
        document["type"] == self.name()
            && match self {
                Self::Deployment(resource) => document["deploymentResourceType"] == resource.name(),
                _ => true,
            }
    }
}

pub(super) async fn fields(request: &mut Request) -> Result<std::result::Result<Map<String, Value>, Response>> {
    input_named_fields(
        request,
        &["domain", "url", "statusCode", "resourceType", "resourceId", "siteId", "functionId", "branch"],
        16 * 1024,
    )
    .await
}

pub(super) struct Amendment<'a> {
    parent: Option<(Resource, &'a str)>,
    branch: Option<&'a str>,
    redirect: Option<(&'a str, u16)>,
}

pub(super) struct Target {
    pub(super) anchor: Option<String>,
    resource_sequence: Option<String>,
    deployment_id: Option<String>,
    deployment_sequence: Option<String>,
}

impl<'a> Amendment<'a> {
    pub(super) fn read(kind: Kind, fields: &'a Map<String, Value>) -> std::result::Result<Self, InputError> {
        match kind {
            Kind::Api => Ok(Self { parent: None, branch: None, redirect: None }),
            Kind::Redirect => {
                let url = text(fields, "url")?;
                if !valid_redirect(url) {
                    return Err(InputError::Invalid("url", "Value must be a valid HTTP or HTTPS URL."));
                }
                let code = fields.get("statusCode").ok_or(InputError::Missing("statusCode"))?;
                let code = code.as_u64().or_else(|| code.as_str()?.parse().ok());
                let code = match code {
                    Some(code @ (301 | 302 | 307 | 308)) => code as u16,
                    _ => return Err(InputError::Invalid("statusCode", "Value must be one of (301, 302, 307, 308).")),
                };
                let kind = Resource::from_parameter(text(fields, "resourceType")?)
                    .ok_or(InputError::Invalid("resourceType", "Value must be one of (site, function)."))?;
                let id = identifier(fields, "resourceId")?;
                Ok(Self { parent: Some((kind, id)), branch: None, redirect: Some((url, code)) })
            }
            Kind::Deployment(resource) => {
                let field = match resource {
                    Resource::Function => "functionId",
                    Resource::Site => "siteId",
                };
                let id = identifier(fields, field)?;
                let branch = match fields.get("branch") {
                    None | Some(Value::Null) => "",
                    Some(Value::String(value)) if value.chars().count() <= 255 && !value.contains('\0') => value,
                    _ => {
                        return Err(InputError::Invalid("branch", "Value must be a string of at most 255 characters."));
                    }
                };
                Ok(Self { parent: Some((resource, id)), branch: Some(branch), redirect: None })
            }
        }
    }

    pub(super) async fn target(
        &self,
        db: &D1Database,
        project: &str,
        updating: bool,
    ) -> Result<std::result::Result<Target, Response>> {
        let Some((kind, id)) = self.parent else {
            return Ok(Ok(Target {
                anchor: None,
                resource_sequence: None,
                deployment_id: None,
                deployment_sequence: None,
            }));
        };
        let selected = compute_catalog::resolve(db, project, kind, id, self.branch).await?;
        let Some(selected) = selected else {
            return Ok(Err(http::error(
                404,
                "rule_resource_not_found",
                "Resource could not be found. Please check if the resourceId and resourceType are correct, or if the resource actually exists.",
            )?));
        };
        if updating
            && selected.deployment_id.is_none()
            && let Some(branch) = self.branch.filter(|branch| !branch.is_empty())
        {
            return Ok(Err(http::error(
                404,
                "deployment_not_found",
                &format!("No ready deployment found for branch: {branch}"),
            )?));
        }
        let anchor = json!({"kind": kind, "id": id, "revision": selected.revision}).to_string();
        Ok(Ok(Target {
            anchor: Some(anchor),
            resource_sequence: Some(selected.resource_sequence),
            deployment_id: selected.deployment_id,
            deployment_sequence: selected.deployment_sequence,
        }))
    }

    pub(super) fn apply(&self, target: &Target, document: &mut Value, metadata: &mut Value) {
        if let Some((resource, id)) = self.parent {
            document["deploymentResourceType"] = json!(resource.name());
            document["deploymentResourceId"] = json!(id);
            metadata["deploymentResourceInternalId"] = json!(target.resource_sequence.as_deref().unwrap_or_default());
        }
        if let Some(branch) = self.branch {
            document["deploymentVcsProviderBranch"] = json!(branch);
            document["deploymentId"] = json!(target.deployment_id.as_deref().unwrap_or_default());
            metadata["deploymentInternalId"] = json!(target.deployment_sequence.as_deref().unwrap_or_default());
        }
        if let Some((url, code)) = self.redirect {
            document["redirectUrl"] = json!(url);
            document["redirectStatusCode"] = json!(code);
        }
    }
}

#[derive(Deserialize)]
struct Current {
    document: String,
    metadata: String,
    ownership_token: String,
}

pub(super) async fn update(
    request: &mut Request,
    db: &D1Database,
    grant: &Grant<'_>,
    scopes: &str,
    id: &str,
    kind: Kind,
) -> Result<Response> {
    let fields = match fields(request).await? {
        Ok(fields) => fields,
        Err(response) => return Ok(response),
    };
    let changes = match Amendment::read(kind, &fields) {
        Ok(changes) => changes,
        Err(error) => return error.response(),
    };
    let args = [grant.project, grant.proof, scopes, id].map(D1Type::Text);
    let current_parent = compute_catalog::still_current(9);
    for _ in 0..3 {
        let current = db.prepare(format!(
            "SELECT document,metadata,ownership_token FROM platform_proxy_rules WHERE project_id=?1 AND id=?4 AND {GRANTED}"
        )).bind_refs(args.iter())?.first::<Current>(None).await?;
        let Some(current) = current else { return absent(db, grant).await };
        let mut document: Value = serde_json::from_str(&current.document)?;
        if !kind.accepts(&document) {
            return absent(db, grant).await;
        }
        let target = match changes.target(db, grant.project, true).await? {
            Ok(target) => target,
            Err(response) => return Ok(response),
        };
        let mut metadata: Value = serde_json::from_str(&current.metadata)?;
        let stamp = iso(Date::now().as_millis() as i64)?;
        document["$updatedAt"] = json!(stamp);
        changes.apply(&target, &mut document, &mut metadata);
        let stored = document.to_string();
        let metadata = metadata.to_string();
        let write = db
            .prepare(format!(
                "UPDATE platform_proxy_rules SET document=?5,metadata=?6
             WHERE project_id=?1 AND id=?4 AND ownership_token=?7 AND document=?8
               AND {GRANTED} AND {current_parent}
             RETURNING id"
            ))
            .bind_refs(args.iter().chain([
                &D1Type::Text(&stored),
                &D1Type::Text(&metadata),
                &D1Type::Text(&current.ownership_token),
                &D1Type::Text(&current.document),
                &target.anchor.as_deref().map_or(D1Type::Null, D1Type::Text),
            ]))?;
        unverified(&mut document);
        let payload = document.to_string();
        let result = db.batch(vec![write, event(db, grant, id, "update", &stamp, &payload)?]).await?;
        if !result[0].results::<Value>()?.is_empty() {
            return mutation_response(document);
        }
    }
    if grant.read(db).await?.is_none() {
        return grant.denied(db).await;
    }
    conflict()
}

pub(super) fn conflict() -> Result<Response> {
    http::error(409, "general_conflict", "The rule or its parent resource changed during this request. Please retry.")
}

pub(super) fn unverified(document: &mut Value) {
    if document["status"] == "created" {
        document["status"] = json!("unverified");
    }
}

pub(super) fn mutation_response(mut document: Value) -> Result<Response> {
    // The historical mutation returns the rule model without joining certificate details.
    document["renewAt"] = json!("datetime");
    document["expireAt"] = json!("");
    document["certificateStatus"] = json!("");
    private_json(&document)
}

pub(super) fn valid_redirect(value: &str) -> bool {
    value.split_once("://").is_some_and(|(_, authority)| !authority.is_empty() && !authority.starts_with('/'))
        && !value.bytes().any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace() || byte == b'\\')
        && Url::parse(value).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.host().is_some()
                && url.username().is_empty()
                && url.password().is_none()
        })
}

pub(super) enum InputError {
    Missing(&'static str),
    Invalid(&'static str, &'static str),
}

impl InputError {
    pub(super) fn response(self) -> Result<Response> {
        match self {
            Self::Missing(field) => {
                http::error(400, "general_bad_request", &format!("Missing required parameter: \"{field}\""))
            }
            Self::Invalid(field, message) => invalid_parameter(field, message),
        }
    }
}

fn text<'a>(fields: &'a Map<String, Value>, field: &'static str) -> std::result::Result<&'a str, InputError> {
    fields
        .get(field)
        .ok_or(InputError::Missing(field))?
        .as_str()
        .ok_or(InputError::Invalid(field, "Value must be a string."))
}

fn identifier<'a>(fields: &'a Map<String, Value>, field: &'static str) -> std::result::Result<&'a str, InputError> {
    let value = text(fields, field)?;
    valid_id(value).then_some(value).ok_or(InputError::Invalid(field, "Value must be a valid ID."))
}
