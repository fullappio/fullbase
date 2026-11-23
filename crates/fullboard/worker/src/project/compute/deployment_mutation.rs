use chrono::DateTime;
use serde::Deserialize;
use serde_json::{Map, Value};
use worker::{
    Date, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{GRANTED, Grant, private_json, resource_missing};
use crate::{account::iso, compute_catalog::Kind, compute_models, compute_runtime, http};

const LOG_LIMIT: usize = 1_000_000;

#[derive(Clone, Copy)]
pub(crate) enum Operation {
    Delete,
    Cancel,
}

#[derive(Deserialize)]
struct Deployment {
    revision: String,
    source_sequence: Option<String>,
    status: Option<String>,
    document: Option<String>,
    created_at_ms: Option<i64>,
    build_started_at_ms: Option<i64>,
    provider_branch: Option<String>,
}

pub(super) async fn respond(
    db: &D1Database,
    grant: &Grant<'_>,
    kind: Kind,
    id: &str,
    deployment: &str,
    scopes: &str,
    operation: Operation,
) -> Result<Response> {
    let base = [grant.project, grant.proof, scopes, kind.name(), id, deployment].map(D1Type::Text);
    let target = db
        .prepare(format!(
        "SELECT r.revision,d.source_sequence,d.status,d.document,d.created_at_ms,d.build_started_at_ms,d.provider_branch
         FROM platform_compute_resources r LEFT JOIN platform_compute_deployments d
         ON (d.project_id,d.resource_kind,d.resource_id,d.resource_sequence,d.id)=
            (r.project_id,r.kind,r.id,r.source_sequence,?6)
         WHERE r.project_id=?1 AND r.kind=?4 AND r.id=?5 AND {GRANTED}"
    ))
        .bind_refs(base.iter())?
        .first::<Deployment>(None)
        .await?;
    let Some(target) = target else {
        return if grant.read(db).await?.is_some() { resource_missing(kind) } else { grant.denied(db).await };
    };
    let (Some(sequence), Some(status)) = (target.source_sequence.as_deref(), target.status.as_deref()) else {
        return compute_runtime::deployment_missing();
    };
    let mut model = compute_models::defaults("deployment").clone();
    if let Some(document) = &target.document {
        model.extend(serde_json::from_str::<Map<String, Value>>(document)?);
    }
    let ty = format!("{}s", kind.name());
    let resource_type = match target.document.as_deref() {
        Some("{}") => ty.as_str(),
        _ => model.get("resourceType").and_then(Value::as_str).unwrap_or_default(),
    };
    if resource_type != ty
        && !(matches!(operation, Operation::Delete) && kind == Kind::Function && resource_type.is_empty())
    {
        return compute_runtime::deployment_missing();
    }
    if matches!(operation, Operation::Cancel) && matches!(status, "ready" | "failed") {
        return http::error(
            400,
            "build_already_completed",
            "Build with the requested ID is already completed and cannot be canceled.",
        );
    }
    let resource_type = resource_type.to_owned();
    model.insert("$id".to_owned(), deployment.into());
    if model["$createdAt"] == "" {
        model.insert("$createdAt".to_owned(), iso(target.created_at_ms.unwrap_or_default())?.into());
    }
    model.insert("resourceId".to_owned(), id.into());
    model.insert("resourceType".to_owned(), resource_type.into());
    model.insert("providerBranch".to_owned(), target.provider_branch.unwrap_or_default().into());
    model.insert("status".to_owned(), status.into());

    let now = Date::now().as_millis() as i64;
    let stamp = iso(now)?;
    let revision = D1Type::Text(&target.revision);
    let sequence = D1Type::Text(sequence);
    let bindings = || base.iter().chain([&revision, &sequence]);
    let guarded = format!(
        "WHERE project_id=?1 AND resource_kind=?4 AND resource_id=?5 AND id=?6 AND source_sequence=?8
           AND {GRANTED} AND EXISTS (
             SELECT 1 FROM platform_compute_resources r
             WHERE (r.project_id,r.kind,r.id,r.source_sequence)=(?1,?4,?5,platform_compute_deployments.resource_sequence)
               AND r.revision=?7
           )"
    );

    let change;
    let audit;
    let mut event = String::new();
    let output;
    match operation {
        Operation::Delete => {
            change = db
                .prepare(format!("DELETE FROM platform_compute_deployments {guarded} RETURNING id"))
                .bind_refs(bindings())?;
            audit = "deployment.delete";
            event = format!("{ty}.{id}.deployments.{deployment}.delete");
            output = Value::Object(model);
        }
        Operation::Cancel => {
            cancel_model(&mut model, now, &stamp, target.build_started_at_ms)?;
            output = Value::Object(model);
            let stored = output.to_string();
            change = db
                .prepare(format!(
                    "UPDATE platform_compute_deployments
                 SET status='canceled',document=?9,build_ended_at_ms=?10
                 {guarded} AND status NOT IN ('ready','failed') RETURNING id"
                ))
                .bind_refs(bindings().chain([&D1Type::Text(&stored), &D1Type::Real(now as f64)]))?;
            audit = "deployment.update";
        }
    }
    let payload = output.to_string();
    let resource = format!("{}/{id}", kind.name());
    let outbox = db
        .prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT ?1,?2,?3,?4,?5,?6,?7 WHERE changes()=1",
        )
        .bind_refs([grant.project, grant.actor, &event, audit, &resource, &payload, &stamp].map(D1Type::Text).iter())?;
    if !db.batch(vec![change, outbox]).await?[0].results::<Value>()?.is_empty() {
        return match operation {
            Operation::Delete => Ok(Response::empty()?.with_status(204)),
            Operation::Cancel => private_json(&output),
        };
    }
    if grant.read(db).await?.is_none() {
        return grant.denied(db).await;
    }
    http::error(409, "general_conflict", "The deployment changed while applying the operation.")
}

fn cancel_model(model: &mut Map<String, Value>, now: i64, stamp: &str, started: Option<i64>) -> Result<()> {
    let time = DateTime::from_timestamp_millis(now).ok_or("invalid deployment build time")?;
    let clock = time.format("%H:%M:%S");
    let mut logs = model.get("buildLogs").and_then(Value::as_str).unwrap_or_default().to_owned();
    logs.push_str(&format!(
        "\u{001b}[90m[{clock}] \u{001b}[90m[\u{001b}[0mappwrite\u{001b}[90m]\u{001b}[33m Build has been canceled. \u{001b}[0m\n"
    ));
    let mut start = logs.len().saturating_sub(LOG_LIMIT);
    while !logs.is_char_boundary(start) {
        start += 1;
    }
    let duration = now.div_euclid(1000).saturating_sub(started.unwrap_or(now).div_euclid(1000));
    model.insert("status".to_owned(), "canceled".into());
    model.insert("$updatedAt".to_owned(), stamp.into());
    model.insert("buildDuration".to_owned(), duration.into());
    model.insert("buildLogs".to_owned(), logs[start..].into());
    Ok(())
}
