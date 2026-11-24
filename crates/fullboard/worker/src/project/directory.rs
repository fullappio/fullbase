use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{Project, model::Format, private_json};
use crate::{
    access::{self, Access, Denial, Scope},
    account::invalid_parameter,
    catalog_page::{self, Page},
    collections::decode_id,
    database_queries::Catalog,
    databases::valid_id,
    http,
    session::{ACTIVE_ACCOUNT, SessionUser},
};

mod mocks;
mod organization_keys;
mod schedules;
mod stages;
mod team;
mod transfers;
mod write;

#[derive(Clone, Copy)]
pub(crate) enum Route<'a> {
    List { organization: bool },
    Get(&'a str),
    Create { organization: bool },
    Update { organization: bool, id: &'a str },
    Delete(&'a str),
    Team(&'a str),
    MockNumbers(&'a str),
    Stage(&'a str),
    UpdateStage { project: &'a str, stage: &'a str },
    Schedule { project: &'a str, action: schedules::Route<'a> },
    Transfer(transfers::Route<'a>),
    OrganizationKey { project: &'a str, action: super::keys::Route<'a> },
}

const TEAM_BINDING: &str = r#"
    t.project_id='console' AND t.id=json_extract(p.project_metadata,'$.teamId')
    AND (coalesce(json_extract(p.project_metadata,'$.teamInternalId'),'')=''
         OR CAST(json_extract(p.project_metadata,'$.teamInternalId') AS TEXT)=CAST(t.source_sequence AS TEXT))
"#;

const CONFIRMED_MEMBER: &str = "
    (m.project_id,m.team_id,m.user_id)=(t.project_id,t.id,?2) AND m.confirmed=1
";

const CAN_READ: &str = r#"
    (json_type(p.project_metadata,'$."$permissions"') IS NULL AND EXISTS (
        SELECT 1 FROM json_each(m.roles) role WHERE role.value IN
          ('owner','developer','project-'||p.id||'-owner','project-'||p.id||'-developer')
    )) OR EXISTS (
        SELECT 1 FROM json_each(p.project_metadata,'$."$permissions"') permission
        JOIN json_each(m.roles) role
        WHERE permission.value='read("team:'||t.id||'/'||role.value||'")'
    )
"#;

const RAW_PROJECT: &str = "
    json_object('id',p.id,'display_name',p.display_name,'auth_policy',p.auth_policy,
      'services',p.services,'project_metadata',p.project_metadata,'rest_enabled',p.rest_enabled,
      'graphql_enabled',p.graphql_enabled,'account_enabled',p.account_enabled,'locale_enabled',p.locale_enabled)
";

impl<'a> Route<'a> {
    pub(crate) fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        if let Some(tail) = path.strip_prefix("/v1/organization/transfers") {
            return transfers::Route::lookup(method, tail).map(Self::Transfer);
        }
        let (organization, tail) = if let Some(tail) = path.strip_prefix("/v1/organization/projects") {
            (true, tail)
        } else {
            (false, path.strip_prefix("/v1/projects")?)
        };
        if tail.is_empty() {
            return match method {
                Method::Get => Some(Self::List { organization }),
                Method::Post => Some(Self::Create { organization }),
                _ => None,
            };
        }
        let tail = tail.strip_prefix('/')?;
        let (id, rest) = match tail.split_once('/') {
            Some((id, rest)) => (id, Some(rest)),
            None => (tail, None),
        };
        if id.is_empty() {
            return None;
        }
        match (method, organization, rest) {
            (Method::Get, true, None) => Some(Self::Get(id)),
            (Method::Patch, _, None) => Some(Self::Update { organization, id }),
            (Method::Delete, true, None) => Some(Self::Delete(id)),
            (_, true, Some(rest)) => super::keys::Route::lookup(method, rest, false)
                .map(|action| Self::OrganizationKey { project: id, action }),
            (Method::Patch, false, Some("team")) => Some(Self::Team(id)),
            (Method::Patch, false, Some("auth/mock-numbers")) => Some(Self::MockNumbers(id)),
            (Method::Get, false, Some("stages")) => Some(Self::Stage(id)),
            (Method::Patch, false, Some(rest)) => rest
                .strip_prefix("stages/")
                .filter(|stage| !stage.is_empty() && !stage.contains('/'))
                .map(|stage| Self::UpdateStage { project: id, stage }),
            (Method::Get, false, Some("schedules")) => {
                Some(Self::Schedule { project: id, action: schedules::Route::List })
            }
            (Method::Post, false, Some("schedules")) => {
                Some(Self::Schedule { project: id, action: schedules::Route::Create })
            }
            (Method::Get, false, Some(rest)) => rest
                .strip_prefix("schedules/")
                .filter(|schedule| !schedule.is_empty() && !schedule.contains('/'))
                .map(|schedule| Self::Schedule { project: id, action: schedules::Route::Get(schedule) }),
            _ => None,
        }
    }

    pub(crate) async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        let (organization, read) = match self {
            Self::List { organization } => (organization, true),
            Self::Get(_) => (true, true),
            Self::Create { organization } | Self::Update { organization, .. } => (organization, false),
            Self::Delete(_) => (true, false),
            Self::Team(_)
            | Self::MockNumbers(_)
            | Self::Stage(_)
            | Self::UpdateStage { .. }
            | Self::Schedule { .. }
            | Self::OrganizationKey { .. }
            | Self::Transfer(_) => (false, matches!(self, Self::Stage(_) | Self::Schedule { .. } | Self::Transfer(_))),
        };
        let project = access::request_project(request)?;
        if project != "console" {
            return if organization {
                Denial::Unauthorized.response()
            } else {
                http::error(401, "general_access_forbidden", "Access to this API is forbidden.")
            };
        }
        let user = match access::require_project(request, env, Scope::Account, "console").await? {
            Access::Granted { session: Some(user), .. } => user,
            Access::Denied(Denial::Scope { role, .. }) => {
                return if read {
                    Denial::Scope { role, names: &["projects.read"] }.response()
                } else {
                    Denial::Scope { role, names: &["projects.write"] }.response()
                };
            }
            Access::Denied(denial) => return denial.response(),
            Access::Granted { .. } => return Denial::Unauthorized.response(),
        };
        let db = env.d1("PLATFORM")?;
        let team = if organization {
            request.headers().get("X-Appwrite-Organization")?.unwrap_or_default()
        } else if matches!(self, Self::List { .. }) {
            request
                .url()?
                .query_pairs()
                .filter(|(key, _)| key == "teamId")
                .last()
                .map(|(_, value)| value.into_owned())
                .unwrap_or_default()
        } else {
            String::new()
        };
        if organization || !team.is_empty() {
            if !valid_id(&team) {
                return team_missing();
            }
            match team_access(&db, &user, &team).await? {
                None => return team_missing(),
                Some(membership) if membership.member == 0 => return Denial::Unauthorized.response(),
                Some(_) => {}
            }
        }
        let format = Format::read(request, env)?;
        match self {
            Self::List { .. } => list(request, &db, &user, &team, format).await,
            Self::Get(id) => get(&db, &user, &team, id, format).await,
            Self::Create { .. } => write::create(request, env, &db, &user, &team, organization, format).await,
            Self::Update { id, .. } => write::update(request, &db, &user, &team, id, organization, format).await,
            Self::Delete(id) => write::delete(&db, &user, &team, id).await,
            Self::Team(id) => team::update(request, &db, &user, id, format).await,
            Self::MockNumbers(id) => mocks::update(request, &db, &user, id, format).await,
            Self::Stage(id) => stages::list(&db, &user, id).await,
            Self::UpdateStage { project, stage } => stages::update(request, &db, &user, project, stage).await,
            Self::Schedule { project, action } => schedules::respond(request, &db, &user, project, action).await,
            Self::Transfer(action) => transfers::respond(request, env, &db, &user, action).await,
            Self::OrganizationKey { project, action } => {
                organization_keys::respond(request, env, &db, &user, &team, project, action, format).await
            }
        }
    }
}

#[derive(Deserialize)]
pub(super) struct TeamAccess {
    pub(super) member: u8,
    pub(super) writer: u8,
    pub(super) owner: u8,
}

async fn team_access(db: &D1Database, user: &SessionUser, team: &str) -> Result<Option<TeamAccess>> {
    db.prepare(format!(
        "SELECT EXISTS (SELECT 1 FROM platform_memberships m WHERE {CONFIRMED_MEMBER} AND EXISTS ({ACTIVE_ACCOUNT})) AS member,
                EXISTS (SELECT 1 FROM platform_memberships m JOIN json_each(m.roles) role
                    WHERE {CONFIRMED_MEMBER} AND EXISTS ({ACTIVE_ACCOUNT})
                      AND role.value IN ('owner','developer','admin')) AS writer,
                EXISTS (SELECT 1 FROM platform_memberships m JOIN json_each(m.roles) role
                    WHERE {CONFIRMED_MEMBER} AND EXISTS ({ACTIVE_ACCOUNT})
                      AND role.value='owner') AS owner
         FROM platform_teams t WHERE (t.project_id,t.id)=('console',?7)"
    )).bind_refs(user.active_bindings(Date::now().as_millis()).iter().chain([&D1Type::Text(team)]))?
        .first(None).await
}

/// Loads a project and the organization it currently belongs to. Console routes
/// under `/v1/projects/:projectId` derive their team from the project itself,
/// like the reference, so a header cannot move them to another organization.
pub(super) struct Owned {
    pub(super) project: Project,
    pub(super) team: String,
    pub(super) sequence: String,
}

pub(super) async fn owned(db: &D1Database, raw: &str) -> Result<std::result::Result<Owned, Response>> {
    let Some(id) = decode_id(raw) else {
        return Ok(Err(invalid_parameter("projectId", "Value is not a valid identifier")?));
    };
    let project = db
        .prepare(format!(
            "SELECT {RAW_PROJECT} AS response, json_extract(p.project_metadata,'$.teamId') AS team,
                    CAST(json_extract(p.project_metadata,'$.teamInternalId') AS TEXT) AS sequence
             FROM platform_projects p WHERE p.id=?1 AND p.id<>'console'
               AND coalesce(json_extract(p.project_metadata,'$.status'),'active')<>'deleting'"
        ))
        .bind_refs([&D1Type::Text(id.as_ref())])?
        .first::<StoredProject>(None)
        .await?;
    match project {
        Some(StoredProject { response, team, sequence }) => Ok(Ok(Owned {
            project: serde_json::from_str(&response)?,
            team: team.unwrap_or_default(),
            sequence: sequence.unwrap_or_default(),
        })),
        None => Ok(Err(Denial::ProjectNotFound.response()?)),
    }
}

#[derive(Deserialize)]
struct StoredProject {
    response: String,
    team: Option<String>,
    sequence: Option<String>,
}

pub(super) async fn require_writer(
    db: &D1Database,
    user: &SessionUser,
    team: &str,
) -> Result<std::result::Result<(), Response>> {
    if team.is_empty() || !valid_id(team) {
        return Ok(Err(team_missing()?));
    }
    match team_access(db, user, team).await? {
        None => Ok(Err(team_missing()?)),
        Some(membership) if membership.member == 0 => Ok(Err(Denial::Unauthorized.response()?)),
        Some(membership) if membership.writer == 0 => {
            Ok(Err(Denial::Scope { names: &["projects.write"], role: "users" }.response()?))
        }
        Some(_) => Ok(Ok(())),
    }
}

fn visible_projects() -> String {
    format!(
        "FROM platform_projects p
         JOIN platform_teams t ON {TEAM_BINDING}
         JOIN platform_memberships m ON {CONFIRMED_MEMBER}
         WHERE p.id<>'console' AND coalesce(json_extract(p.project_metadata,'$.status'),'active')<>'deleting'
           AND (?7='' OR t.id=?7) AND EXISTS ({ACTIVE_ACCOUNT})
           AND ({CAN_READ})"
    )
}

async fn list(request: &Request, db: &D1Database, user: &SessionUser, team: &str, format: Format) -> Result<Response> {
    let visible = visible_projects();
    let source = format!(
        r#"SELECT p.id AS cursor_key,p.rowid AS project_rowid,1 AS eligible,
            coalesce(nullif(CAST(json_extract(p.project_metadata,'$.sourceSequence') AS INTEGER),0),p.rowid) AS sequence,
            p.display_name AS project_name,t.id AS team_id,
            json_extract(p.project_metadata,'$.labels') AS project_labels,
            nullif(json_extract(p.project_metadata,'$.accessedAt'),'') AS accessed_at,
            json_extract(p.project_metadata,'$."$createdAt"') AS project_created_at,
            json_extract(p.project_metadata,'$."$updatedAt"') AS project_updated_at,
            {RAW_PROJECT} AS response
            {visible}"#
    );
    let [project, actor, session, digest, now, expiry] = user.active_bindings(Date::now().as_millis());
    let fixed = [project, actor, session, digest, now, expiry, D1Type::Text(team)];
    match catalog_page::read_mapped(request, db, Catalog::Projects, &source, &fixed, "Project", |response| {
        project_model(&serde_json::from_str(response)?, format)
    })
    .await?
    {
        Page::Rows { total, documents } => private_json(&json!({"total":total,"projects":documents})),
        Page::Rejected(response) => Ok(response),
    }
}

async fn get(db: &D1Database, user: &SessionUser, team: &str, raw: &str, format: Format) -> Result<Response> {
    let Some(id) = decode_id(raw) else {
        return invalid_parameter("projectId", "Value is not a valid identifier");
    };
    let sql = format!("SELECT {RAW_PROJECT} AS response {} AND p.id=?8", visible_projects());
    let row = db
        .prepare(sql)
        .bind_refs(
            user.active_bindings(Date::now().as_millis()).iter().chain([&D1Type::Text(team), &D1Type::Text(&id)]),
        )?
        .first::<String>(Some("response"))
        .await?;
    match row {
        Some(row) => private_json(&Value::Object(project_model(&serde_json::from_str(&row)?, format)?)),
        None => Denial::ProjectNotFound.response(),
    }
}

pub(super) fn project_model(project: &Project, format: Format) -> Result<Map<String, Value>> {
    let mut model = project.view(&serde_json::from_str(&project.auth_policy)?)?;
    format.shape(&mut model);
    let Value::Object(fields) = model else {
        return Err("Project model is not an object.".into());
    };
    Ok(fields)
}

pub(super) fn team_missing() -> Result<Response> {
    http::error(404, "team_not_found", "Team with the requested ID could not be found.")
}
