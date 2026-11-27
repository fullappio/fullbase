use serde_json::{Map, Value, json};
use worker::{
    Date, Env, Request, Response, Result, Url,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use super::{CONFIRMED_MEMBER, TEAM_BINDING, is_organization_key, project_response, team_access, team_missing};
use crate::{
    access::Denial,
    account::{input, invalid_parameter, iso},
    collections::decode_id,
    compat,
    databases::valid_id,
    http, identifiers, origin,
    project::{
        COLUMNS, Project,
        model::{AUTH_METHODS, Format},
        private_json,
    },
    session::{ACTIVE_ACCOUNT, SessionUser},
};

const WRITE_ROLES: &str = "('owner','developer','admin')";
const LEGAL_FIELDS: &[(&str, usize)] = &[
    ("description", 256),
    ("logo", 1024),
    ("url", 2048),
    ("legalName", 256),
    ("legalCountry", 256),
    ("legalState", 256),
    ("legalCity", 256),
    ("legalAddress", 256),
    ("legalTaxId", 256),
];

pub(super) async fn create(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    user: &SessionUser,
    header_team: &str,
    organization: bool,
    format: Format,
) -> Result<Response> {
    let body = match input::<Value>(request).await? {
        Ok(Value::Object(body)) => body,
        Ok(_) => return invalid_parameter("name", "Value must be a non-empty string of at most 128 characters"),
        Err(response) => return Ok(response),
    };
    let mut body = body;
    if let Err(error) =
        compat::shape_request_selected(format.selection(), "projects.create", &mut body, &compat::Context::default())
    {
        return http::request_error(error);
    }
    let body = Value::Object(body);
    let Some(name) = text(&body, "name", 128).filter(|name| !name.is_empty()) else {
        return invalid_parameter("name", "Value must be a non-empty string of at most 128 characters");
    };
    let team = if organization { header_team } else { body["teamId"].as_str().unwrap_or_default() };
    if !valid_id(team) {
        return invalid_parameter("teamId", "Value is not a valid identifier");
    }
    let id = match body["projectId"].as_str() {
        Some("unique()") => identifiers::unique()?,
        Some(id) if valid_project_id(id) => id.to_owned(),
        _ => {
            return invalid_parameter(
                "projectId",
                "Project IDs must contain at most 36 chars. Valid chars are a-z, 0-9, and hyphen. Can't start with a special char.",
            );
        }
    };
    if id == "console" {
        return http::error(400, "project_reserved_project", "'console' is a reserved project.");
    }
    let default_region = origin::variable(env, "_APP_REGION").unwrap_or_else(|| "default".to_owned());
    let region = match body.get("region") {
        None => default_region.as_str(),
        Some(region) => match region.as_str() {
            Some("default") => "default",
            _ => return invalid_parameter("region", "Value must be one of (default)"),
        },
    };
    if region != "default"
        || origin::variable(env, "_APP_PROJECT_REGIONS")
            .is_some_and(|configured| !configured.split(',').filter(|item| !item.is_empty()).any(|item| item == region))
    {
        return http::error(400, "project_region_unsupported", &format!("Region \"{region}\" is not supported"));
    }

    let now = Date::now().as_millis();
    let stamp = iso(now as i64)?;
    let metadata = json!({
        "$createdAt":stamp, "$updatedAt":stamp, "accessedAt":stamp, "$permissions":permissions(team,&id),
        "teamId":team,"region":region,"labels":[],"prefs":{},"status":"active",
    })
    .to_string();
    let policy = auth_defaults(!organization).to_string();
    let mutation = if crate::project::directory::is_organization_key(user) {
        db.prepare(format!(
            "INSERT INTO platform_projects(id,display_name,auth_policy,project_metadata)
             SELECT ?3,?4,?5,json_set(?6,
                 '$.sourceSequence',CAST((SELECT last_sequence+1 FROM platform_project_sequence WHERE singleton=1) AS TEXT),
                 '$.teamInternalId',CAST(t.source_sequence AS TEXT)
             )
             FROM platform_teams t
             WHERE (t.project_id,t.id)=('console',?2)
             ON CONFLICT(id) DO NOTHING RETURNING {COLUMNS}"
        ))
        .bind_refs([team, id.as_str(), name, &policy, &metadata].map(D1Type::Text).iter())?
    } else {
        db.prepare(format!(
            "INSERT INTO platform_projects(id,display_name,auth_policy,project_metadata)
             SELECT ?8,?9,?10,json_set(?11,
                 '$.sourceSequence',CAST((SELECT last_sequence+1 FROM platform_project_sequence WHERE singleton=1) AS TEXT),
                 '$.teamInternalId',CAST(t.source_sequence AS TEXT)
             )
             FROM platform_teams t JOIN platform_memberships m ON {CONFIRMED_MEMBER}
             WHERE (t.project_id,t.id)=('console',?7) AND EXISTS ({ACTIVE_ACCOUNT})
               AND EXISTS (SELECT 1 FROM json_each(m.roles) role WHERE role.value IN {WRITE_ROLES})
             ON CONFLICT(id) DO NOTHING RETURNING {COLUMNS}"
        ))
        .bind_refs(
            user.active_bindings(now)
                .iter()
                .chain([team, id.as_str(), name, &policy, &metadata].map(D1Type::Text).iter()),
        )?
    };
    let audit = audit(db, user, &id, "create", &json!({"$id":id,"name":name,"teamId":team,"region":region}), &stamp)?;
    let reached = db.batch(vec![mutation, audit]).await?;
    if let Some(project) = reached[0].results::<Project>()?.into_iter().next() {
        let model = project_response(env, db, user, &project, format, !is_organization_key(user)).await?;
        return Ok(private_json(&Value::Object(model))?.with_status(201));
    }

    match team_access(db, user, team).await? {
        None => team_missing(),
        Some(membership) if membership.member == 0 => Denial::Unauthorized.response(),
        Some(membership) if membership.writer == 0 => missing_write_scope(user),
        Some(_) => http::error(
            409,
            "project_already_exists",
            "Project with the requested ID already exists. Try again with a different ID or use ID.unique() to generate a unique ID.",
        ),
    }
}

pub(super) async fn update(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    user: &SessionUser,
    team: &str,
    raw: &str,
    organization: bool,
    format: Format,
) -> Result<Response> {
    let Some(id) = decode_id(raw) else {
        return invalid_parameter("projectId", "Value is not a valid identifier");
    };
    let body = match input::<Value>(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    let Some(name) = text(&body, "name", 128).filter(|name| !name.is_empty()) else {
        return invalid_parameter("name", "Value must be a non-empty string of at most 128 characters");
    };
    let now = Date::now().as_millis();
    let stamp = iso(now as i64)?;
    let mut changes = Map::from_iter([("$updatedAt".to_owned(), Value::String(stamp.clone()))]);
    if !organization {
        for (field, max) in LEGAL_FIELDS {
            let value = match body.get(*field) {
                None => "",
                Some(_) => match text(&body, field, *max) {
                    Some(value) => value,
                    None => {
                        return invalid_parameter(
                            field,
                            &format!("Value must be a string of at most {max} characters"),
                        );
                    }
                },
            };
            if *field == "url"
                && !value.is_empty()
                && !Url::parse(value)
                    .is_ok_and(|parsed| matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some())
            {
                return invalid_parameter("url", "Value must be a valid URL");
            }
            changes.insert((*field).to_owned(), value.into());
        }
    }
    let changes = Value::Object(changes).to_string();
    let update = if crate::project::directory::is_organization_key(user) {
        db.prepare(format!(
            "UPDATE platform_projects AS p SET display_name=?3,project_metadata=json_patch(project_metadata,?4)
             WHERE p.id=?1 AND p.id<>'console'
               AND coalesce(json_extract(p.project_metadata,'$.status'),'active')<>'deleting'
               AND p.teamId=json_extract(p.project_metadata,'$.teamId')
               AND json_extract(p.project_metadata,'$.teamId')=?2
               AND CAST(json_extract(p.project_metadata,'$.teamInternalId') AS TEXT)=
                   CAST((SELECT source_sequence FROM platform_teams WHERE (project_id,id)=('console',?2)) AS TEXT)
             RETURNING {COLUMNS}"
        ))
        .bind_refs([id.as_ref(), team, name, &changes].map(D1Type::Text).iter())?
    } else {
        let authorization = target_authorization();
        db.prepare(format!(
            "UPDATE platform_projects AS p SET display_name=?9,project_metadata=json_patch(project_metadata,?10)
             WHERE p.id=?8 AND p.id<>'console'
               AND coalesce(json_extract(p.project_metadata,'$.status'),'active')<>'deleting' AND {authorization}
             RETURNING {COLUMNS}"
        ))
        .bind_refs(
            user.active_bindings(now).iter().chain([team, id.as_ref(), name, &changes].map(D1Type::Text).iter()),
        )?
    };
    let audit = audit(db, user, &id, "update", &json!({"$id":id,"name":name}), &stamp)?;
    let results = db.batch(vec![update, audit]).await?;
    match results[0].results::<Project>()?.into_iter().next() {
        Some(project) => {
            let model = project_response(env, db, user, &project, format, !is_organization_key(user)).await?;
            private_json(&Value::Object(model))
        }
        None => target_denial(db, user, team, &id).await,
    }
}

pub(super) async fn delete(db: &D1Database, user: &SessionUser, team: &str, raw: &str) -> Result<Response> {
    let Some(id) = decode_id(raw) else {
        return invalid_parameter("projectId", "Value is not a valid identifier");
    };
    let now = Date::now().as_millis();
    let authorized = if crate::project::directory::is_organization_key(user) {
        db.prepare(
            "SELECT 1 AS authorized FROM platform_projects AS p
             WHERE p.id=?1 AND p.id<>'console'
               AND coalesce(json_extract(p.project_metadata,'$.status'),'active')<>'deleting'
               AND json_extract(p.project_metadata,'$.teamId')=?2",
        )
        .bind_refs([D1Type::Text(&id), D1Type::Text(team)].iter())?
        .first::<u8>(Some("authorized"))
        .await?
        .is_some()
    } else {
        let authorization = target_authorization();
        db.prepare(format!(
            "SELECT 1 AS authorized FROM platform_projects AS p
             WHERE p.id=?8 AND p.id<>'console'
               AND coalesce(json_extract(p.project_metadata,'$.status'),'active')<>'deleting'
               AND {authorization}"
        ))
        .bind_refs(user.active_bindings(now).iter().chain([&D1Type::Text(team), &D1Type::Text(&id)]))?
        .first::<u8>(Some("authorized"))
        .await?
        .is_some()
    };
    if !authorized {
        return target_denial(db, user, team, &id).await;
    }
    match crate::project::deletions::enqueue_authorized(db, &id, &user.user_id).await? {
        crate::project::deletions::Enqueued::New | crate::project::deletions::Enqueued::Pending => {
            crate::project::deletions::advance(db, &id, 1).await?;
            Ok(Response::empty()?.with_status(204))
        }
        crate::project::deletions::Enqueued::Missing => Denial::ProjectNotFound.response(),
    }
}

fn target_authorization() -> String {
    format!(
        "EXISTS ({ACTIVE_ACCOUNT}) AND EXISTS (
            SELECT 1 FROM platform_teams t JOIN platform_memberships m ON {CONFIRMED_MEMBER}
            JOIN json_each(m.roles) role
            WHERE {TEAM_BINDING} AND (?7='' OR t.id=?7) AND (
                role.value IN {WRITE_ROLES} OR role.value IN (
                    'project-'||p.id||'-owner','project-'||p.id||'-developer','project-'||p.id||'-admin'
                )
            )
         )"
    )
}

async fn target_denial(db: &D1Database, user: &SessionUser, team: &str, id: &str) -> Result<Response> {
    let present = db
        .prepare(format!(
            "SELECT 1 AS present FROM platform_projects p
         JOIN platform_teams t ON {TEAM_BINDING}
         JOIN platform_memberships m ON {CONFIRMED_MEMBER}
         WHERE p.id=?8 AND p.id<>'console' AND (?7='' OR t.id=?7) AND EXISTS ({ACTIVE_ACCOUNT})"
        ))
        .bind_refs(
            user.active_bindings(Date::now().as_millis()).iter().chain([&D1Type::Text(team), &D1Type::Text(id)]),
        )?
        .first::<u8>(Some("present"))
        .await?;
    if present.is_some() { missing_write_scope(user) } else { Denial::ProjectNotFound.response() }
}

fn audit(
    db: &D1Database,
    user: &SessionUser,
    id: &str,
    action: &str,
    payload: &Value,
    stamp: &str,
) -> Result<D1PreparedStatement> {
    let event = format!("projects.{id}.{action}");
    let label = format!("projects.{action}");
    let resource = format!("project/{id}");
    let payload = payload.to_string();
    db.prepare(
        "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT 'console',?1,?2,?3,?4,?5,?6 WHERE changes()=1",
    )
    .bind_refs([user.user_id.as_str(), &event, &label, &resource, &payload, stamp].map(D1Type::Text).iter())
}

pub(super) fn permissions(team: &str, id: &str) -> Vec<String> {
    let assigned =
        ["owner".to_owned(), "developer".to_owned(), format!("project-{id}-owner"), format!("project-{id}-developer")];
    assigned
        .into_iter()
        .flat_map(|role| ["read", "update", "delete"].map(|action| format!("{action}(\"team:{team}/{role}\")")))
        .collect()
}

fn auth_defaults(legacy: bool) -> Value {
    let mut auth = json!({
        "limit":0,"maxSessions":10,"duration":31536000,"passwordHistory":0,"passwordDictionary":false,
        "passwordRotation":{"enabled":false,"maxAge":31536000},"personalDataCheck":false,
        "passwordPwned":{"enabled":true,"sessions":false,"users":false},"disposableEmails":false,
        "canonicalEmails":false,"freeEmails":false,"corporateEmails":false,"mockNumbers":[],
        "sessionAlerts":false,"membershipsUserName":false,"membershipsUserEmail":false,
        "membershipsMfa":false,"membershipsUserId":false,"membershipsUserPhone":false,"invalidateSessions":true,
        "mfaFactors":{"totp":true,"email":true,"phone":true,"custom":false},
    });
    if legacy {
        auth["passwordStrength"] = json!({"min":8,"uppercase":false,"lowercase":false,"number":false,"symbols":false});
    }
    for (_, field, enabled) in AUTH_METHODS {
        auth[*field] = (*enabled).into();
    }
    auth
}

fn text<'a>(body: &'a Value, field: &str, max: usize) -> Option<&'a str> {
    body.get(field)?.as_str().filter(|s| s.chars().count() <= max)
}

fn valid_project_id(id: &str) -> bool {
    let alphanumeric = |value: u8| value.is_ascii_lowercase() || value.is_ascii_digit();
    id.len() <= 36
        && id.bytes().next().is_some_and(alphanumeric)
        && id.bytes().all(|byte| alphanumeric(byte) || byte == b'-')
}

/// The reference names the member's email before the role
/// (app/controllers/shared/api.php:560).
fn missing_write_scope(user: &SessionUser) -> Result<Response> {
    Denial::ScopeActor { names: &["projects.write"], role: "users", actor: crate::access::session_actor(user) }
        .response()
}
