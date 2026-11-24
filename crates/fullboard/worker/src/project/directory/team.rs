use serde_json::json;
use worker::{
    Date, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{Project, owned, project_model, team_access, team_missing, write::permissions};
use crate::{
    access::Denial,
    account::{input_named_fields, invalid_parameter, iso},
    collections::decode_id,
    http,
    project::{model::Format, private_json},
    session::SessionUser,
};

pub(super) async fn update(
    request: &mut Request,
    db: &D1Database,
    user: &SessionUser,
    raw: &str,
    format: Format,
) -> Result<Response> {
    let source = match owned(db, raw).await? {
        Ok(owned) => owned,
        Err(response) => return Ok(response),
    };
    let Some(id) = decode_id(raw) else {
        return invalid_parameter("projectId", "Value is not a valid identifier");
    };
    let input = match input_named_fields(request, &["teamId"], 16_384).await? {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    let Some(destination) = input.get("teamId").and_then(|value| value.as_str()) else {
        return http::error(400, "general_argument_invalid", "Param \"teamId\" is not optional.");
    };
    if !crate::databases::valid_id(destination) {
        return invalid_parameter("teamId", "Value is not a valid identifier");
    }
    let Some(source_membership) = team_access(db, user, &source.team).await? else {
        return Denial::ProjectNotFound.response();
    };
    let Some(destination_membership) = team_access(db, user, destination).await? else {
        return team_missing();
    };
    if source_membership.owner == 0 || destination_membership.owner == 0 {
        return http::error(
            401,
            "user_unauthorized",
            "Transferring a project requires the owner role on both the current and the destination organization.",
        );
    }
    let destination_sequence = db
        .prepare(
            "SELECT CAST(source_sequence AS TEXT) AS sequence FROM platform_teams
             WHERE (project_id,id)=('console',?1)",
        )
        .bind_refs([&D1Type::Text(destination)])?
        .first::<String>(Some("sequence"))
        .await?;
    let Some(destination_sequence) = destination_sequence else {
        return team_missing();
    };
    let stamp = iso(Date::now().as_millis() as i64)?;
    let permissions = json!(permissions(destination, &id)).to_string();
    let update = db
        .prepare(
            "UPDATE platform_projects AS p SET
               project_metadata=json_set(p.project_metadata,'$.teamId',?3,'$.teamInternalId',?4,
                 '$.\"$permissions\"',json(?5),'$.\"$updatedAt\"',?6)
             WHERE p.id=?1 AND p.id<>'console'
               AND CAST(json_extract(p.project_metadata,'$.teamInternalId') AS TEXT)=?2
             RETURNING id,display_name,auth_policy,services,project_metadata,
               rest_enabled,graphql_enabled,account_enabled,locale_enabled",
        )
        .bind_refs(
            [id.as_ref(), &source.sequence, destination, &destination_sequence, &permissions, &stamp]
                .map(D1Type::Text)
                .iter(),
        )?;
    let event = format!("projects.{id}.update.team");
    let payload = json!({"$id": id, "teamId": destination}).to_string();
    let resource = format!("project/{id}");
    let outbox = db
        .prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT 'console',?1,?2,'projects.team.update',?3,?4,?5 WHERE changes()=1",
        )
        .bind_refs([user.user_id.as_str(), &event, &resource, &payload, &stamp].map(D1Type::Text).iter())?;
    let results = db.batch(vec![update, outbox]).await?;
    match results[0].results::<Project>()?.into_iter().next() {
        Some(project) => private_json(&json!(project_model(&project, format)?)),
        None => Denial::ProjectNotFound.response(),
    }
}
