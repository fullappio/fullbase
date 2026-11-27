use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{Grant, Project, model::Format, private_json};
use crate::{
    access::{self, Access, Denial, Scope},
    account::invalid_parameter,
    catalog_page::{self, Page},
    collections::decode_id,
    compat,
    database_queries::Catalog,
    databases::valid_id,
    http,
    session::{ACTIVE_ACCOUNT, SessionUser},
};
use sha2::{Digest, Sha256};

mod mocks;
mod organization_keys;
mod schedules;
mod stages;
pub(crate) use stages::complete as complete_onboarding;
mod team;
pub(crate) mod transfers;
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
            Self::OrganizationKey { action, .. } => {
                (true, matches!(action, super::keys::Route::List | super::keys::Route::Get(_)))
            }
            Self::Transfer(action) => (true, matches!(action, transfers::Route::List | transfers::Route::Get(_))),
            Self::Team(_)
            | Self::MockNumbers(_)
            | Self::Stage(_)
            | Self::UpdateStage { .. }
            | Self::Schedule { .. } => (false, matches!(self, Self::Stage(_) | Self::Schedule { .. })),
        };
        let project = access::request_project(request)?;
        if project != "console" {
            if organization {
                return Denial::Unauthorized.response();
            }
            // The legacy directory routes run the shared scope check on the
            // named project, where no role carries `projects.*`: a key answers
            // as its service account, a session of that project as its user,
            // anything else (a console session included) as a guest
            // (app/controllers/shared/api.php:560).
            let names: &'static [&'static str] = if read { &["projects.read"] } else { &["projects.write"] };
            if request.headers().get("X-Appwrite-Key")?.is_some_and(|key| !key.is_empty()) {
                return Denial::key_scope(request, &project, names).response();
            }
            let db = env.d1("PLATFORM")?;
            return match crate::session::resolve(request, &db, &project).await? {
                Some(user) => {
                    Denial::ScopeActor { names, role: "users", actor: access::session_actor(&user) }.response()
                }
                None => Denial::Scope { names, role: "guests" }.response(),
            };
        }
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
        if organization && !valid_id(&team) {
            return team_missing();
        }
        let required: &'static [&'static str] = match self {
            Self::OrganizationKey { action, .. } => {
                if matches!(action, super::keys::Route::List | super::keys::Route::Get(_)) {
                    organization_keys::READ
                } else {
                    organization_keys::WRITE
                }
            }
            _ if read => &["projects.read"],
            _ => &["projects.write"],
        };
        let user = match request.headers().get("X-Appwrite-Key")?.filter(|key| !key.is_empty()) {
            Some(secret) => {
                if !organization {
                    return Denial::Unauthorized.response();
                }
                let digest = format!("{:x}", Sha256::digest(secret.as_bytes()));
                let key = db
                    .prepare(
                        "SELECT id,profile,scopes FROM platform_project_keys
                         WHERE project_id='console' AND secret_digest=?1 AND ephemeral=0
                           AND (expires_at_ms IS NULL OR expires_at_ms>=CAST(unixepoch('subsec')*1000 AS INTEGER))",
                    )
                    .bind_refs([&D1Type::Text(&digest)])?
                    .first::<OrganizationKey>(None)
                    .await?;
                let Some(key) = key else { return Denial::Unauthorized.response() };
                let profile: Value = serde_json::from_str(&key.profile)?;
                let key_team =
                    profile.get("teamId").or_else(|| profile.get("team")).and_then(Value::as_str).unwrap_or_default();
                if key_team.is_empty() || key_team != team {
                    return Denial::Unauthorized.response();
                }
                let scopes: Vec<String> = serde_json::from_str(&key.scopes)?;
                if !required.iter().any(|name| scopes.iter().any(|scope| scope == name)) {
                    return Denial::Scope { names: required, role: "applications" }.response();
                }
                if !team_exists(&db, &team).await? {
                    return team_missing();
                }
                organization_key_session(&key.id, &team)?
            }
            None => {
                if access::admin_mode(request, "console")? {
                    match super::console_session(request, &db).await? {
                        Ok(user) => user,
                        Err(denial) => return denial.response(),
                    }
                } else {
                    match access::require_project(request, env, Scope::Account, "console").await? {
                        Access::Granted { session: Some(user), .. } => user,
                        Access::Denied(Denial::Scope { role, .. } | Denial::ScopeActor { role, .. }) => {
                            return Denial::Scope { role, names: required }.response();
                        }
                        Access::Denied(denial) => return denial.response(),
                        Access::Granted { .. } => return Denial::Unauthorized.response(),
                    }
                }
            }
        };
        let mut keys_visible = false;
        if organization || !team.is_empty() {
            match team_access(&db, &user, &team).await? {
                None => return team_missing(),
                Some(membership) if membership.member == 0 => return Denial::Unauthorized.response(),
                Some(membership) => keys_visible = membership.writer == 1 && !is_organization_key(&user),
            }
        }
        let format = Format::read(request, env)?;
        match self {
            Self::List { .. } if is_organization_key(&user) => list_team(request, env, &db, &team, format, false).await,
            Self::Get(id) if is_organization_key(&user) => get_team(env, &db, &team, id, format, false).await,
            Self::List { organization } => {
                list(request, env, &db, &user, &team, organization, format, keys_visible).await
            }
            Self::Get(id) => get(env, &db, &user, &team, id, format, keys_visible).await,
            Self::Create { .. } => write::create(request, env, &db, &user, &team, organization, format).await,
            Self::Update { id, .. } => write::update(request, env, &db, &user, &team, id, organization, format).await,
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
struct OrganizationKey {
    id: String,
    profile: String,
    scopes: String,
}

fn organization_key_session(id: &str, team: &str) -> Result<SessionUser> {
    Ok(SessionUser {
        project_id: "console".to_owned(),
        user_id: id.to_owned(),
        session_id: String::new(),
        digest: String::new(),
        enabled: 1,
        password_reset_required: 0,
        minimum_factors: 0,
        factors: 0,
        prefs: json!({"team": team}).to_string(),
        membership_roles: "[]".to_owned(),
        account_profile: json!({"$organizationKey": true}).to_string(),
        jwt_expires_at_ms: None,
        impersonated_by: None,
    })
}

fn empty_console_user() -> SessionUser {
    SessionUser {
        project_id: "console".to_owned(),
        user_id: String::new(),
        session_id: String::new(),
        digest: String::new(),
        enabled: 1,
        password_reset_required: 0,
        minimum_factors: 0,
        factors: 0,
        prefs: String::new(),
        membership_roles: String::new(),
        account_profile: String::new(),
        jwt_expires_at_ms: None,
        impersonated_by: None,
    }
}

pub(super) fn organization_key_team(user: &SessionUser) -> Option<String> {
    if user.session_id.is_empty()
        && serde_json::from_str::<Value>(&user.account_profile)
            .is_ok_and(|profile| profile["$organizationKey"].as_bool() == Some(true))
    {
        return serde_json::from_str::<Value>(&user.prefs)
            .ok()
            .and_then(|prefs| prefs["team"].as_str().map(str::to_owned));
    }
    None
}

pub(super) fn is_organization_key(user: &SessionUser) -> bool {
    organization_key_team(user).is_some()
}

async fn team_exists(db: &D1Database, team: &str) -> Result<bool> {
    Ok(db
        .prepare("SELECT 1 AS present FROM platform_teams WHERE (project_id,id)=('console',?1)")
        .bind_refs([&D1Type::Text(team)])?
        .first::<u8>(Some("present"))
        .await?
        .is_some())
}

#[derive(Deserialize)]
pub(super) struct TeamAccess {
    pub(super) member: u8,
    pub(super) writer: u8,
    pub(super) owner: u8,
}

async fn team_access(db: &D1Database, user: &SessionUser, team: &str) -> Result<Option<TeamAccess>> {
    if let Some(key_team) = organization_key_team(user) {
        let member = u8::from(key_team == team);
        return Ok(Some(TeamAccess { member, writer: member, owner: member }));
    }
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
        Some(membership) if membership.writer == 0 => Ok(Err(Denial::ScopeActor {
            names: &["projects.write"],
            role: "users",
            actor: crate::access::session_actor(user),
        }
        .response()?)),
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

async fn list(
    request: &Request,
    env: &Env,
    db: &D1Database,
    user: &SessionUser,
    team: &str,
    organization: bool,
    format: Format,
    keys_visible: bool,
) -> Result<Response> {
    let visible = if organization { organization_visible() } else { visible_projects() };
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
    let selected = selected_fields(request)?;
    let [project, actor, session, digest, now, expiry] = user.active_bindings(Date::now().as_millis());
    let fixed = [project, actor, session, digest, now, expiry, D1Type::Text(team)];
    match catalog_page::read_mapped_unprojected(
        request,
        db,
        Catalog::Projects,
        &source,
        &fixed,
        "Project",
        |response| Ok(serde_json::from_str(response)?),
    )
    .await?
    {
        Page::Rows { total, documents } => {
            let mut projects = Vec::with_capacity(documents.len());
            for document in documents {
                let project: Project = serde_json::from_value(Value::Object(document))?;
                let mut response = project_response(env, db, user, &project, format, keys_visible).await?;
                if !selected.is_empty() {
                    // The database adds its internal attributes to every
                    // selection; of those the project model shows the
                    // identifier and both timestamps.
                    response.retain(|name, _| {
                        matches!(name.as_str(), "$id" | "$createdAt" | "$updatedAt")
                            || selected.iter().any(|field| field == name)
                    });
                }
                projects.push(response);
            }
            private_json(&json!({"total":total,"projects":projects}))
        }
        Page::Rejected(response) => Ok(response),
    }
}

/// The `select` values of the request, in order. The list routes rebuild the
/// project before answering, so the projection is applied to that final model.
fn selected_fields(request: &Request) -> Result<Vec<String>> {
    let mut fields = Vec::new();
    for (key, value) in request.url()?.query_pairs() {
        if key != "queries[]" && !key.starts_with("queries[") {
            continue;
        }
        let Ok(query) = serde_json::from_str::<Value>(&value) else { continue };
        if query.get("method").and_then(Value::as_str) != Some("select") {
            continue;
        }
        if let Some(values) = query.get("values").and_then(Value::as_array) {
            fields.extend(values.iter().filter_map(Value::as_str).map(str::to_owned));
        }
    }
    Ok(fields)
}

async fn list_team(
    request: &Request,
    env: &Env,
    db: &D1Database,
    team: &str,
    format: Format,
    keys_visible: bool,
) -> Result<Response> {
    let source = format!(
        r#"SELECT p.id AS cursor_key,p.rowid AS project_rowid,1 AS eligible,
            coalesce(nullif(CAST(json_extract(p.project_metadata,'$.sourceSequence') AS INTEGER),0),p.rowid) AS sequence,
            p.display_name AS project_name,t.id AS team_id,
            json_extract(p.project_metadata,'$.labels') AS project_labels,
            nullif(json_extract(p.project_metadata,'$.accessedAt'),'') AS accessed_at,
            json_extract(p.project_metadata,'$."$createdAt"') AS project_created_at,
            json_extract(p.project_metadata,'$."$updatedAt"') AS project_updated_at,
            {RAW_PROJECT} AS response
         FROM platform_projects p JOIN platform_teams t ON {TEAM_BINDING}
         WHERE p.id<>'console' AND coalesce(json_extract(p.project_metadata,'$.status'),'active')<>'deleting'
           AND t.id=?1"#
    );
    match catalog_page::read_mapped(
        request,
        db,
        Catalog::Projects,
        &source,
        &[D1Type::Text(team)],
        "Project",
        |response| Ok(serde_json::from_str(response)?),
    )
    .await?
    {
        Page::Rows { total, documents } => {
            let user = empty_console_user();
            let mut projects = Vec::with_capacity(documents.len());
            for document in documents {
                let project: Project = serde_json::from_value(Value::Object(document))?;
                projects.push(project_response(env, db, &user, &project, format, keys_visible).await?);
            }
            private_json(&json!({"total":total,"projects":projects}))
        }
        Page::Rejected(response) => Ok(response),
    }
}

async fn get_team(
    env: &Env,
    db: &D1Database,
    team: &str,
    raw: &str,
    format: Format,
    keys_visible: bool,
) -> Result<Response> {
    let Some(id) = decode_id(raw) else {
        return invalid_parameter("projectId", "Value is not a valid identifier");
    };
    let row = db
        .prepare(format!(
            "SELECT {RAW_PROJECT} AS response FROM platform_projects p
             JOIN platform_teams t ON {TEAM_BINDING}
             WHERE p.id=?1 AND p.id<>'console' AND t.id=?2
               AND coalesce(json_extract(p.project_metadata,'$.status'),'active')<>'deleting'"
        ))
        .bind_refs([D1Type::Text(id.as_ref()), D1Type::Text(team)].iter())?
        .first::<String>(Some("response"))
        .await?;
    match row {
        Some(row) => {
            let user = empty_console_user();
            let project: Project = serde_json::from_str(&row)?;
            let model = project_response(env, db, &user, &project, format, keys_visible).await?;
            private_json(&Value::Object(model))
        }
        None => Denial::ProjectNotFound.response(),
    }
}

fn organization_visible() -> String {
    format!(
        "FROM platform_projects p
         JOIN platform_teams t ON {TEAM_BINDING}
         JOIN platform_memberships m ON {CONFIRMED_MEMBER}
         WHERE p.id<>'console' AND coalesce(json_extract(p.project_metadata,'$.status'),'active')<>'deleting'
           AND (?7='' OR t.id=?7) AND EXISTS ({ACTIVE_ACCOUNT})
           AND ({CAN_READ})"
    )
}

async fn get(
    env: &Env,
    db: &D1Database,
    user: &SessionUser,
    team: &str,
    raw: &str,
    format: Format,
    keys_visible: bool,
) -> Result<Response> {
    let Some(id) = decode_id(raw) else {
        return invalid_parameter("projectId", "Value is not a valid identifier");
    };
    let sql = format!("SELECT {RAW_PROJECT} AS response {} AND p.id=?8", organization_visible());
    let row = db
        .prepare(sql)
        .bind_refs(
            user.active_bindings(Date::now().as_millis()).iter().chain([&D1Type::Text(team), &D1Type::Text(&id)]),
        )?
        .first::<String>(Some("response"))
        .await?;
    match row {
        Some(row) => {
            let project: Project = serde_json::from_str(&row)?;
            let model = project_response(env, db, user, &project, format, keys_visible).await?;
            private_json(&Value::Object(model))
        }
        None => Denial::ProjectNotFound.response(),
    }
}

/// A project response for clients that did not request a `< 1.9.5` model.
///
/// The legacy project expansion lives only in [`crate::compat`] (`V26`); this keeps the
/// platform, webhook and key assets out of the hot path for current clients.
pub(super) fn project_model(project: &Project, format: Format) -> Result<Map<String, Value>> {
    let auth: Value = serde_json::from_str(&project.auth_policy)?;
    let metadata: Value = serde_json::from_str(&project.project_metadata)?;
    let mut model = project.view(&auth)?;
    format.shape(&mut model);
    if format.before((1, 9, 5)) {
        let raw =
            compat::ProjectRaw { id: &project.id, metadata: Some(&metadata), auths: Some(&auth), ..Default::default() };
        let context = compat::Context { projects: std::slice::from_ref(&raw), ..Default::default() };
        compat::shape_response_selected(format.selection(), "project", &mut model, &context);
    }
    let Value::Object(fields) = model else {
        return Err("Project model is not an object.".into());
    };
    Ok(fields)
}

/// The raw assets V26 embeds in a `< 1.9.5` project model.
struct Assets {
    metadata: Value,
    auths: Value,
    platforms: Vec<Value>,
    webhooks: Vec<Value>,
    keys: Vec<Value>,
}

/// Loads the current project, platforms, webhooks and keys for one legacy response.
async fn assets(env: &Env, db: &D1Database, user: &SessionUser, project: &Project) -> Result<Assets> {
    let proof = json!({"user": user.user_id, "session": user.session_id, "digest": user.digest}).to_string();
    let grant = Grant {
        project: &project.id,
        proof: &proof,
        actor: &user.user_id,
        scope: Scope::KeysRead,
        has_jwt: false,
        names: None,
        trusted: is_organization_key(user),
    };
    Ok(Assets {
        metadata: serde_json::from_str(&project.project_metadata)?,
        auths: serde_json::from_str(&project.auth_policy)?,
        platforms: super::platforms::documents(db, &project.id).await?,
        webhooks: crate::webhooks::documents(db, &project.id).await?,
        keys: super::keys::legacy_profiles(env, db, &grant).await?,
    })
}

/// One project item, with the full `< 1.9.5` expansion when the client asked for it.
async fn project_response(
    env: &Env,
    db: &D1Database,
    user: &SessionUser,
    project: &Project,
    format: Format,
    keys_visible: bool,
) -> Result<Map<String, Value>> {
    let auth: Value = serde_json::from_str(&project.auth_policy)?;
    let mut model = project.view(&auth)?;
    format.shape(&mut model);
    if !format.before((1, 9, 5)) {
        let Value::Object(fields) = model else {
            return Err("Project model is not an object.".into());
        };
        return Ok(fields);
    }
    let assets = assets(env, db, user, project).await?;
    let scopes: &[&str] = if keys_visible { &["keys.write"] } else { &[] };
    let raw = compat::ProjectRaw {
        id: &project.id,
        metadata: Some(&assets.metadata),
        auths: Some(&assets.auths),
        platforms: &assets.platforms,
        webhooks: &assets.webhooks,
        keys: &assets.keys,
    };
    let context = compat::Context { projects: std::slice::from_ref(&raw), scopes, ..Default::default() };
    compat::shape_response_selected(format.selection(), "project", &mut model, &context);
    let Value::Object(fields) = model else {
        return Err("Project model is not an object.".into());
    };
    Ok(fields)
}

pub(super) fn team_missing() -> Result<Response> {
    http::error(404, "team_not_found", "Team with the requested ID could not be found.")
}
