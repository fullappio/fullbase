use serde::Deserialize;
use serde_json::Value;
use worker::{
    Date, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{GRANTED, Grant, private_json, resource_missing};
use crate::{
    account::{input, invalid_parameter, iso},
    collections::decode_id,
    compute_catalog::Kind,
    compute_models, compute_runtime, http,
};

#[derive(Deserialize)]
struct Target {
    source_sequence: String,
    revision: String,
    document: String,
    enabled: u8,
    execute_roles: String,
    deployment_sequence: Option<String>,
    status: Option<String>,
    created_at: Option<String>,
    branch: Option<String>,
    screenshot_light: Option<String>,
    screenshot_dark: Option<String>,
}

pub(super) async fn respond(
    request: &mut Request,
    db: &D1Database,
    grant: &Grant<'_>,
    kind: Kind,
    resource: &str,
    alias: Option<&str>,
    scopes: &str,
) -> Result<Response> {
    let raw = if let Some(id) = alias {
        match decode_id(id) {
            Some(id) => id.into_owned(),
            None => return invalid_parameter("deploymentId", "Value is not a valid identifier"),
        }
    } else if request.inner().body().is_some() {
        match input::<Value>(request).await? {
            Ok(body) => body["deploymentId"].as_str().unwrap_or_default().to_owned(),
            Err(response) => return Ok(response),
        }
    } else {
        request
            .url()?
            .query_pairs()
            .find(|(name, _)| name == "deploymentId")
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default()
    };
    if !crate::databases::valid_id(&raw) {
        return invalid_parameter("deploymentId", "Value is not a valid identifier");
    }
    let project = grant.project;
    let target = db
        .prepare(format!(
            r#"SELECT r.source_sequence,r.revision,r.document,r.enabled,r.execute_roles,
                  d.source_sequence AS deployment_sequence,d.status,
                  coalesce(json_extract(d.document,'$."$createdAt"'),
                    strftime('%Y-%m-%dT%H:%M:%f+00:00',d.created_at_ms/1000.0,'unixepoch')) AS created_at,
                  CASE WHEN d.installation_id<>'' THEN d.provider_branch ELSE '' END AS branch,
                  json_extract(d.document,'$.screenshotLight') AS screenshot_light,
                  json_extract(d.document,'$.screenshotDark') AS screenshot_dark
           FROM platform_compute_resources r LEFT JOIN platform_compute_deployments d ON
              (d.project_id,d.resource_kind,d.resource_id,d.resource_sequence,d.id) =
              (r.project_id,r.kind,r.id,r.source_sequence,?6)
           WHERE r.project_id=?1 AND r.kind=?4 AND r.id=?5 AND {GRANTED}"#
        ))
        .bind_refs([project, grant.proof, scopes, kind.name(), resource, &raw].map(D1Type::Text).iter())?
        .first::<Target>(None)
        .await?;
    let Some(target) = target else {
        if grant.read(db).await?.is_none() {
            return grant.denied(db).await;
        }
        return resource_missing(kind);
    };
    let Some(deployment_sequence) = target.deployment_sequence.as_deref() else {
        return compute_runtime::deployment_missing();
    };
    if target.status.as_deref() != Some("ready") {
        return http::error(
            400,
            "build_not_ready",
            "Build with the requested ID is building and not ready for execution.",
        );
    }
    let stamp = iso(Date::now().as_millis() as i64)?;
    let mut document: serde_json::Map<String, Value> = serde_json::from_str(&target.document)?;
    if document.is_empty() {
        document = compute_models::defaults(kind.name()).clone();
    }
    document.insert("$id".to_owned(), resource.into());
    document.insert("$updatedAt".to_owned(), stamp.as_str().into());
    document.insert("enabled".to_owned(), (target.enabled == 1).into());
    document.insert("deploymentId".to_owned(), raw.as_str().into());
    document.insert("deploymentCreatedAt".to_owned(), target.created_at.unwrap_or_default().into());
    match kind {
        Kind::Function => {
            document.insert("execute".to_owned(), serde_json::from_str(&target.execute_roles)?);
        }
        Kind::Site => {
            document.insert("deploymentScreenshotLight".to_owned(), target.screenshot_light.unwrap_or_default().into());
            document.insert("deploymentScreenshotDark".to_owned(), target.screenshot_dark.unwrap_or_default().into());
        }
    }
    let stored = serde_json::to_string(&document)?;
    for field in ["scheduleNext", "schedulePrevious"] {
        document.remove(field);
    }
    let response = Value::Object(document);
    let payload = response.to_string();
    let update = db
        .prepare(format!(
            "UPDATE platform_compute_resources AS r SET active_deployment_id=?8,document=?10
         WHERE r.project_id=?1 AND r.kind=?4 AND r.id=?5 AND r.source_sequence=?6 AND r.revision=?7
           AND {GRANTED} AND EXISTS (
              SELECT 1 FROM platform_compute_deployments d
              WHERE (d.project_id,d.resource_kind,d.resource_id,d.resource_sequence,d.id,d.source_sequence)
                 =(r.project_id,r.kind,r.id,r.source_sequence,?8,?9) AND d.status='ready'
           ) RETURNING id"
        ))
        .bind_refs(
            [
                project,
                grant.proof,
                scopes,
                kind.name(),
                resource,
                &target.source_sequence,
                &target.revision,
                &raw,
                deployment_sequence,
                &stored,
            ]
            .map(D1Type::Text)
            .iter(),
        )?;
    let event = format!("{}s.{resource}.deployments.{raw}.update", kind.name());
    let audit = format!("{}/{resource}", kind.name());
    let outbox = db
        .prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT ?1,?2,?3,'deployment.update',?4,?5,?6 WHERE changes()=1",
        )
        .bind_refs([project, grant.actor, &event, &audit, &payload, &stamp].map(D1Type::Text).iter())?;
    let repoint = db
        .prepare(
            r#"UPDATE platform_proxy_rules
           SET document=json_set(document,'$.deploymentId',?5,'$."$updatedAt"',?8),
               metadata=json_set(metadata,'$.deploymentInternalId',?6)
           WHERE project_id=?1 AND changes()=1 AND json_extract(document,'$.type')='deployment'
             AND json_extract(document,'$.trigger')='manual'
             AND json_extract(document,'$.deploymentResourceType')=?2
             AND json_extract(document,'$.deploymentResourceId')=?3
             AND CAST(json_extract(metadata,'$.deploymentResourceInternalId') AS TEXT)=?4
             AND coalesce(json_extract(document,'$.deploymentVcsProviderBranch'),'') IN ('',?7)"#,
        )
        .bind_refs(
            [
                project,
                kind.name(),
                resource,
                &target.source_sequence,
                &raw,
                deployment_sequence,
                target.branch.as_deref().unwrap_or_default(),
                &stamp,
            ]
            .map(D1Type::Text)
            .iter(),
        )?;
    let result = db.batch(vec![update, outbox, repoint]).await?;
    if result[0].results::<Value>()?.is_empty() {
        if grant.read(db).await?.is_none() {
            return grant.denied(db).await;
        }
        return http::error(409, "general_conflict", "The resource or deployment changed while activating it.");
    }
    private_json(&response)
}
