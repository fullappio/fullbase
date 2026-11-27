//! `/v1/avatars/photo` and `/v1/avatars/teams/:teamId/photo`: the profile
//! photos users and teams upload.
//!
//! The reference stores the bytes in the files device and the `photoId` /
//! `photoSize` attributes on the user or team document, then resolves a photo
//! through a provider chain. This port keeps the bytes in the `AVATARS` R2
//! bucket (falling back to `FILES` when the binding is not configured) and the
//! metadata in `platform_user_photos` / `platform_team_photos`, so the account
//! and team models keep exactly the attributes they expose in the reference.
//!
//! ## Authorization
//!
//! The reference route scopes are `avatars.read` / `avatars.write` for the
//! account photo and `teams.read` / `teams.write` for a team photo. Both are
//! resolved against the project named by `X-Appwrite-Project` (or `?project=`):
//!
//! * a project session (cookie, `x-appwrite-session`, or JWT) in that project;
//! * a project API key holding the matching scope;
//! * the console in admin mode (`x-appwrite-mode: admin`), where the console
//!   session must be a confirmed member of the project's organization team —
//!   the console project itself accepts its own signed-in user.
//!
//! Public avatar generation (`/v1/avatars/flags`, …) stays public and never
//! reaches this module.

use serde_json::Value;
use sha2::{Digest, Sha256};
use worker::{
    Bucket, Date, Env, FormEntry, HttpMetadata, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{
    Failure, Fallible, Query,
    generated::{TEAM_MARK, USER_MARK, fallback_png, fetch_picture, initials_png, picture, transform},
    invalid,
};
use crate::{
    access::{self, Access, Denial, Scope},
    account::{invalid_parameter, iso},
    collections::decode_id,
    databases::valid_id,
    http, identifiers, project,
    session::SessionUser,
    storage::keys,
};

const PHOTO_LIMIT: usize = 5 * 1024 * 1024;
const RESOLUTION: u32 = 1024;
const ALLOWED_EXTENSIONS: [&str; 4] = ["png", "jpg", "jpeg", "webp"];
const DEFAULT_WIDTH: i64 = 256;
const DEFAULT_HEIGHT: i64 = 256;
const OUTPUTS: [&str; 3] = ["png", "jpg", "webp"];
const AVATARS_READ: &[&str] = &["avatars.read"];
const AVATARS_WRITE: &[&str] = &["avatars.write"];
const TEAMS_READ: &[&str] = &["teams.read"];
const TEAMS_WRITE: &[&str] = &["teams.write"];

pub(super) enum Route<'a> {
    User(Action),
    Team(&'a str, Action),
    TeamAlias(&'a str, Action),
}

#[derive(Clone, Copy)]
pub(super) enum Action {
    Get,
    Update,
    Delete,
}

impl<'a> Route<'a> {
    pub(super) fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        if path == "photo" {
            return action(method).map(Self::User);
        }
        let rest = path.strip_prefix("teams/")?;
        let (team, tail) = rest.split_once('/')?;
        if tail != "photo" {
            return None;
        }
        Self::team(method, team)
    }

    /// The team photo route, shared by `/v1/avatars/teams/:teamId/photo` and its
    /// `/v1/teams/:teamId/photo` alias.
    pub(super) fn team(method: &Method, team: &'a str) -> Option<Self> {
        if team.is_empty() || team.contains('/') {
            return None;
        }
        action(method).map(|action| Self::Team(team, action))
    }

    pub(super) fn team_alias(method: &Method, team: &'a str) -> Option<Self> {
        if team.is_empty() || team.contains('/') {
            return None;
        }
        action(method).map(|action| Self::TeamAlias(team, action))
    }
}

fn action(method: &Method) -> Option<Action> {
    match method {
        Method::Get => Some(Action::Get),
        Method::Put => Some(Action::Update),
        Method::Delete => Some(Action::Delete),
        _ => None,
    }
}

pub(super) async fn respond(request: &mut Request, env: &Env, route: Route<'_>) -> Fallible {
    match route {
        Route::User(action) => user(request, env, action).await,
        Route::Team(team_id, action) => team(request, env, team_id, action, false).await,
        Route::TeamAlias(team_id, action) => team(request, env, team_id, action, true).await,
    }
}

/// A caller authorized against the active project.
struct Grant {
    project: String,
    session: Option<SessionUser>,
    actor: String,
    admin: bool,
}

/// Resolves the caller of a photo route against `X-Appwrite-Project`.
///
/// `names` are the reference scope names the route requires; `write` marks the
/// routes guests can never reach.
async fn authorize(
    request: &Request,
    env: &Env,
    db: &D1Database,
    names: &'static [&'static str],
) -> Result<std::result::Result<Grant, Response>> {
    let project = access::request_project(request)?;
    if access::admin_mode(request, &project)? {
        return admin_grant(request, db, project).await;
    }
    Ok(match access::require_project(request, env, Scope::Public, &project).await? {
        Access::Denied(denial) => Err(denial.response()?),
        Access::Granted { session: Some(session), .. } => {
            Ok(Grant { project, actor: session.user_id.clone(), session: Some(session), admin: false })
        }
        Access::Granted { session: None, key_digest: Some(digest), .. } => {
            let scopes = access::key_scopes(db, &project, &digest).await?.unwrap_or_default();
            if !names.iter().any(|name| scopes.iter().any(|scope| scope == name)) {
                return Ok(Err(Denial::Scope { names, role: "applications" }.response()?));
            }
            Ok(Grant { project, session: None, actor: String::new(), admin: false })
        }
        // A keyless guest has no team or account scope; the reference refuses
        // both photo routes instead of serving them publicly.
        Access::Granted { .. } => Err(Denial::Scope { names, role: "guests" }.response()?),
    })
}

/// The console's admin mode: the signed-in console user acts on another project.
///
/// The project must exist and expose the service, and the caller must hold a
/// confirmed role on the project's organization team. Without that membership
/// check, any console account could read photos of every project.
#[derive(serde::Deserialize)]
struct Gate {
    rest_enabled: u8,
    services: String,
}

async fn admin_grant(
    request: &Request,
    db: &D1Database,
    project: String,
) -> Result<std::result::Result<Grant, Response>> {
    let row = db
        .prepare("SELECT rest_enabled, services FROM platform_projects WHERE id=?1")
        .bind_refs([&D1Type::Text(&project)])?
        .first::<Gate>(None)
        .await?;
    let Some(Gate { rest_enabled, services }) = row else {
        return Ok(Err(Denial::ProjectNotFound.response()?));
    };
    if rest_enabled == 0 {
        return Ok(Err(Denial::ApiDisabled.response()?));
    }
    let services: Value = serde_json::from_str(&services)?;
    if services["avatars"] == false {
        return Ok(Err(Denial::ServiceDisabled.response()?));
    }
    let actor = match project::console_proof(request, db).await? {
        Ok((_, actor)) => actor,
        Err(denial) => return Ok(Err(denial.response()?)),
    };
    if project == "console" {
        return Ok(Ok(Grant { project, session: None, actor, admin: true }));
    }
    let allowed = db
        .prepare(
            "SELECT 1 AS allowed FROM platform_projects p
             JOIN platform_memberships m
               ON (m.project_id,m.team_id)=('console',json_extract(p.project_metadata,'$.teamId'))
             WHERE p.id=?1 AND m.user_id=?2 AND m.confirmed=1 AND json_array_length(m.roles)>0",
        )
        .bind_refs([&D1Type::Text(&project), &D1Type::Text(&actor)])?
        .first::<i64>(Some("allowed"))
        .await?
        .is_some();
    if !allowed {
        return Ok(Err(Denial::Unauthorized.response()?));
    }
    Ok(Ok(Grant { project, session: None, actor, admin: true }))
}

async fn user(request: &mut Request, env: &Env, action: Action) -> Fallible {
    let db = env.d1("PLATFORM")?;
    let names = if matches!(action, Action::Get) { AVATARS_READ } else { AVATARS_WRITE };
    let grant = match authorize(request, env, &db, names).await? {
        Ok(grant) => grant,
        Err(response) => return Ok(response),
    };
    match action {
        Action::Get => user_photo(request, env, &db, &grant).await,
        Action::Update | Action::Delete => {
            // Writes act on the authenticated account. A console admin, an API
            // key or a guest has no account in the active project, which is the
            // reference `USER_UNAUTHORIZED` response.
            let Some(session) = grant.session.as_ref() else {
                return Ok(http::error(
                    401,
                    "user_unauthorized",
                    "The current user is not authorized to perform the requested action.",
                )?);
            };
            if matches!(action, Action::Update) {
                let upload = upload(request).await?;
                replace(env, &db, &grant.project, Owner::User(&session.user_id), &upload).await?;
            } else {
                let placeholder = fallback_png(RESOLUTION, RESOLUTION, USER_MARK)
                    .map_err(|_| worker::Error::RustError("the placeholder could not be rendered".into()))?;
                let upload = Upload { bytes: placeholder, mime: "image/png".to_owned(), size: 0 };
                replace(env, &db, &grant.project, Owner::User(&session.user_id), &upload).await?;
            }
            if matches!(action, Action::Delete) {
                return Ok(Response::empty()?.with_status(204));
            }
            let model = account_model(&db, &grant.project, &session.user_id).await?;
            json(model)
        }
    }
}

async fn team(request: &mut Request, env: &Env, raw: &str, action: Action, alias: bool) -> Fallible {
    let db = env.d1("PLATFORM")?;
    let names = if matches!(action, Action::Get) { TEAMS_READ } else { TEAMS_WRITE };
    let grant = match authorize(request, env, &db, names).await? {
        Ok(grant) => grant,
        Err(response) => {
            // A session credential that belongs to another project is refused
            // by the scope gate; the reference resolves the team first and
            // answers team_not_found. A keyless guest keeps the 401.
            let carries_session = request.headers().get("cookie")?.is_some_and(|cookie| cookie.contains("a_session_"))
                || request.headers().get("x-appwrite-session")?.is_some_and(|value| !value.is_empty());
            let project = access::request_project(request)?;
            let admin = access::admin_mode(request, &project)?;
            if !alias && matches!(action, Action::Get) && response.status_code() == 401 && carries_session && !admin {
                return Ok(team_missing()?);
            }
            return Ok(response);
        }
    };
    let Some(team_id) = decode_id(raw) else {
        return Ok(invalid_parameter("teamId", "Value is not a valid identifier")?);
    };
    if !valid_id(&team_id) {
        return Ok(invalid_parameter("teamId", "Value is not a valid identifier")?);
    }
    let project = grant.project.as_str();
    // Keys and the console act with the scope alone, as the reference actions
    // do; a project session must belong to the team (owner for writes).
    let membership = if grant.session.is_some() {
        let actor = grant.actor.as_str();
        if matches!(action, Action::Get) {
            team_name(&db, project, &team_id, actor, false).await?
        } else {
            team_name(&db, project, &team_id, actor, true).await?
        }
    } else {
        None
    };
    if grant.session.is_some() && membership.is_none() {
        return Ok(if team_exists(&db, project, &team_id).await? {
            Denial::Unauthorized.response()?
        } else {
            team_missing()?
        });
    }
    match action {
        Action::Get => {
            let name = match membership {
                Some(name) => Some(name),
                None => team_name_unchecked(&db, project, &team_id).await?,
            };
            let Some(name) = name else {
                return Ok(team_missing()?);
            };
            let photo = team_photo(&db, project, &team_id).await?;
            team_picture(request, env, project, &team_id, &name, photo.as_ref()).await
        }
        Action::Update | Action::Delete => {
            if team_name_unchecked(&db, project, &team_id).await?.is_none() {
                return Ok(team_missing()?);
            }
            if matches!(action, Action::Update) {
                let upload = upload(request).await?;
                replace(env, &db, project, Owner::Team(&team_id), &upload).await?;
            } else {
                let placeholder = fallback_png(RESOLUTION, RESOLUTION, TEAM_MARK)
                    .map_err(|_| worker::Error::RustError("the placeholder could not be rendered".into()))?;
                let upload = Upload { bytes: placeholder, mime: "image/png".to_owned(), size: 0 };
                replace(env, &db, project, Owner::Team(&team_id), &upload).await?;
            }
            if matches!(action, Action::Delete) {
                return Ok(Response::empty()?.with_status(204));
            }
            match team_model(&db, project, &team_id).await? {
                Some(model) => json(model),
                None => Ok(team_missing()?),
            }
        }
    }
}

fn json(body: impl serde::Serialize) -> Fallible {
    let mut response = http::json_response(&body)?.with_status(200);
    response.headers_mut().set("Cache-Control", "private, no-store")?;
    Ok(response)
}

fn team_missing() -> Result<Response> {
    http::error(404, "team_not_found", "Team with the requested ID could not be found.")
}

fn user_missing() -> Result<Response> {
    http::error(404, "user_not_found", "User with the requested ID could not be found.")
}

struct Upload {
    bytes: Vec<u8>,
    mime: String,
    size: usize,
}

/// Parses and validates the single `file` part of the request.
async fn upload(request: &mut Request) -> std::result::Result<Upload, Failure> {
    if request.headers().get("content-range")?.is_some_and(|value| !value.is_empty()) {
        return Err(Failure::Client(http::error(
            400,
            "storage_invalid_content_range",
            "Photo must be sent in a single request",
        )?));
    }
    if request
        .headers()
        .get("content-length")?
        .and_then(|value| value.parse::<usize>().ok())
        .is_some_and(|size| size > PHOTO_LIMIT + 65_536)
    {
        return Err(Failure::Client(http::error(400, "storage_invalid_file_size", "Photo must be at most 5MB")?));
    }
    let form = match request.form_data().await {
        Ok(form) => form,
        Err(_) => {
            return Err(Failure::Client(http::error(400, "storage_invalid_file", "The uploaded file is invalid.")?));
        }
    };
    let Some(FormEntry::File(file)) = form.get("file").or_else(|| form.get("0")) else {
        return Err(Failure::Client(http::error(400, "storage_file_empty", "No file sent")?));
    };
    let name = file.name();
    let Some((_, extension)) = name.rsplit_once('.') else {
        return Err(Failure::Client(http::error(400, "storage_file_type_unsupported", "File extension not allowed")?));
    };
    if !ALLOWED_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str()) {
        return Err(Failure::Client(http::error(400, "storage_file_type_unsupported", "File extension not allowed")?));
    }
    let size = file.size();
    if size == 0 || size > PHOTO_LIMIT {
        return Err(Failure::Client(http::error(400, "storage_invalid_file_size", "Photo must be at most 5MB")?));
    }
    let bytes = file.bytes().await?;
    let mime = match mime(&bytes) {
        Some(mime) => mime,
        None => {
            return Err(Failure::Client(http::error(
                400,
                "storage_file_type_unsupported",
                "Photo must be a PNG, JPEG, or WebP image",
            )?));
        }
    };
    Ok(Upload { bytes, mime: mime.to_owned(), size })
}

fn mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if bytes.starts_with(b"\xFF\xD8\xFF") {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        return Some("image/webp");
    }
    None
}

enum Owner<'a> {
    User(&'a str),
    Team(&'a str),
}

impl Owner<'_> {
    fn id(&self) -> &str {
        match self {
            Self::User(user) => user,
            Self::Team(team) => team,
        }
    }

    /// The project-namespaced key for a new photo.
    fn key(&self, project: &str, photo: &str) -> Option<String> {
        match self {
            Self::User(user) => keys::object(project, "avatars", &["users", user, photo]),
            Self::Team(team) => keys::object(project, "avatars", &["teams", team, photo]),
        }
    }

    /// The key the pre-namespacing writer used, kept so old photos stay
    /// readable and are removed when they are replaced.
    fn legacy_key(&self, photo: &str) -> String {
        match self {
            Self::User(user) => format!("_photos/{user}/{photo}"),
            Self::Team(team) => format!("_photos_teams/{team}/{photo}"),
        }
    }
}

/// Stores the bytes, records the photo metadata and publishes the update.
async fn replace(env: &Env, db: &D1Database, project: &str, owner: Owner<'_>, upload: &Upload) -> Result<()> {
    let photo = identifiers::unique()?;
    let Some(key) = owner.key(project, &photo) else {
        return Err(worker::Error::RustError("the photo key is invalid".to_owned()));
    };
    let stamp = iso(Date::now().as_millis() as i64)?;
    let bucket = bucket(env)?;
    bucket
        .put(key.clone(), upload.bytes.clone())
        .http_metadata(HttpMetadata { content_type: Some(upload.mime.clone()), ..HttpMetadata::default() })
        .execute()
        .await?;
    let previous = match previous_photo(db, project, &owner).await {
        Ok(previous) => previous,
        Err(error) => {
            let _ = bucket.delete(key).await;
            return Err(error);
        }
    };
    let written = async {
        let size = upload.size as f64;
        let statements = match &owner {
            Owner::User(user) => vec![
                db.prepare(
                    "INSERT INTO platform_user_photos(project_id,user_id,photo_id,mime_type,size,updated_at)
                     VALUES(?1,?2,?3,?4,?5,?6)
                     ON CONFLICT(project_id,user_id) DO UPDATE SET
                       photo_id=excluded.photo_id,mime_type=excluded.mime_type,
                       size=excluded.size,updated_at=excluded.updated_at",
                )
                .bind_refs([
                    &D1Type::Text(project),
                    &D1Type::Text(*user),
                    &D1Type::Text(&photo),
                    &D1Type::Text(&upload.mime),
                    &D1Type::Real(size),
                    &D1Type::Text(&stamp),
                ])?,
                db.prepare(
                    "UPDATE platform_users SET account_profile=json_set(account_profile,'$.\"$updatedAt\"',?3)
                     WHERE project_id=?1 AND id=?2",
                )
                .bind_refs([&D1Type::Text(project), &D1Type::Text(*user), &D1Type::Text(&stamp)])?,
                db.prepare(
                    "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
                     SELECT ?1,?2,'users.'||?2||'.update.avatar','user.update','user/'||?2,account_profile,?3
                     FROM platform_users WHERE project_id=?1 AND id=?2",
                )
                .bind_refs([&D1Type::Text(project), &D1Type::Text(*user), &D1Type::Text(&stamp)])?,
            ],
            Owner::Team(team) => vec![
                db.prepare(
                    "INSERT INTO platform_team_photos(project_id,team_id,photo_id,mime_type,size,updated_at)
                     VALUES(?1,?2,?3,?4,?5,?6)
                     ON CONFLICT(project_id,team_id) DO UPDATE SET
                       photo_id=excluded.photo_id,mime_type=excluded.mime_type,
                       size=excluded.size,updated_at=excluded.updated_at",
                )
                .bind_refs([
                    &D1Type::Text(project),
                    &D1Type::Text(team),
                    &D1Type::Text(&photo),
                    &D1Type::Text(&upload.mime),
                    &D1Type::Real(size),
                    &D1Type::Text(&stamp),
                ])?,
                db.prepare("UPDATE platform_teams SET updated_at=?3 WHERE project_id=?1 AND id=?2")
                    .bind_refs([&D1Type::Text(project), &D1Type::Text(team), &D1Type::Text(&stamp)])?,
                db.prepare(
                    "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
                     SELECT ?1,'','teams.'||?2||'.update','team.update','team/'||?2,
                       json_object('$id',t.id,'$createdAt',t.created_at,'$updatedAt',t.updated_at,'name',t.name,
                         'total',(SELECT count(*) FROM platform_memberships m
                                  WHERE m.project_id=t.project_id AND m.team_id=t.id AND m.confirmed=1),
                         'prefs',json(t.prefs)),?3
                     FROM platform_teams t WHERE t.project_id=?1 AND t.id=?2",
                )
                .bind_refs([&D1Type::Text(project), &D1Type::Text(team), &D1Type::Text(&stamp)])?,
            ],
        };
        db.batch(statements).await?;
        Ok::<(), worker::Error>(())
    }
    .await;
    if let Err(error) = written {
        let _ = bucket.delete(key).await;
        return Err(error);
    }
    if !previous.is_empty() {
        if let Some(key) = owner.key(project, &previous) {
            let _ = bucket.delete(key).await;
        }
        let _ = bucket.delete(owner.legacy_key(&previous)).await;
    }
    Ok(())
}

async fn previous_photo(db: &D1Database, project: &str, owner: &Owner<'_>) -> Result<String> {
    let (table, column) = match owner {
        Owner::User(_) => ("platform_user_photos", "user_id"),
        Owner::Team(_) => ("platform_team_photos", "team_id"),
    };
    let sql = format!("SELECT photo_id FROM {table} WHERE project_id=?1 AND {column}=?2");
    Ok(db
        .prepare(sql)
        .bind_refs([&D1Type::Text(project), &D1Type::Text(owner.id())])?
        .first::<String>(Some("photo_id"))
        .await?
        .unwrap_or_default())
}

fn bucket(env: &Env) -> Result<Bucket> {
    // The reference keeps photos in the project's files device. Deployments
    // that provision a dedicated AVATARS bucket use it; otherwise the shared
    // FILES bucket carries the same `_photos` keys.
    env.bucket("AVATARS").or_else(|_| env.bucket("FILES"))
}

struct Photo {
    id: String,
}

async fn user_photo_row(db: &D1Database, project: &str, user: &str) -> Result<Option<Photo>> {
    Ok(db
        .prepare("SELECT photo_id FROM platform_user_photos WHERE project_id=?1 AND user_id=?2")
        .bind_refs([&D1Type::Text(project), &D1Type::Text(user)])?
        .first::<String>(Some("photo_id"))
        .await?
        .map(|id| Photo { id }))
}

async fn team_photo(db: &D1Database, project: &str, team: &str) -> Result<Option<Photo>> {
    Ok(db
        .prepare("SELECT photo_id FROM platform_team_photos WHERE project_id=?1 AND team_id=?2")
        .bind_refs([&D1Type::Text(project), &D1Type::Text(team)])?
        .first::<String>(Some("photo_id"))
        .await?
        .map(|id| Photo { id }))
}

async fn account_model(db: &D1Database, project: &str, user: &str) -> Result<Value> {
    let profile: Option<String> = db
        .prepare("SELECT account_profile FROM platform_users WHERE project_id=?1 AND id=?2")
        .bind_refs([&D1Type::Text(project), &D1Type::Text(user)])?
        .first::<String>(Some("account_profile"))
        .await?;
    profile
        .map(|profile| serde_json::from_str(&profile).map_err(worker::Error::from))
        .transpose()?
        .ok_or_else(|| worker::Error::RustError("the account disappeared".into()))
}

async fn team_model(db: &D1Database, project: &str, team: &str) -> Result<Option<Value>> {
    let model: Option<String> = db
        .prepare(
            "SELECT json_object('$id',t.id,'$createdAt',t.created_at,'$updatedAt',t.updated_at,'name',t.name,
               'total',(SELECT count(*) FROM platform_memberships m
                        WHERE m.project_id=t.project_id AND m.team_id=t.id AND m.confirmed=1),
               'prefs',json(t.prefs)) AS response
             FROM platform_teams t WHERE t.project_id=?1 AND t.id=?2",
        )
        .bind_refs([&D1Type::Text(project), &D1Type::Text(team)])?
        .first::<String>(Some("response"))
        .await?;
    model.map(|model| serde_json::from_str(&model).map_err(worker::Error::from)).transpose()
}

async fn team_exists(db: &D1Database, project: &str, team: &str) -> Result<bool> {
    Ok(db
        .prepare("SELECT 1 AS found FROM platform_teams WHERE project_id=?1 AND id=?2")
        .bind_refs([&D1Type::Text(project), &D1Type::Text(team)])?
        .first::<i64>(Some("found"))
        .await?
        .is_some())
}

/// The team's name when the caller may see it, else `None`.
///
/// Reads require confirmed membership; mutations require the `owner` role, as
/// in the Teams module of this port.
async fn team_name(db: &D1Database, project: &str, team: &str, actor: &str, owner: bool) -> Result<Option<String>> {
    let rule = if owner {
        "EXISTS (SELECT 1 FROM platform_memberships g JOIN json_each(g.roles) r
                 WHERE g.project_id=t.project_id AND g.team_id=t.id AND g.user_id=?3 AND g.confirmed=1
                   AND r.value='owner')"
    } else {
        "EXISTS (SELECT 1 FROM platform_memberships g
                 WHERE g.project_id=t.project_id AND g.team_id=t.id AND g.user_id=?3 AND g.confirmed=1)"
    };
    let sql = format!("SELECT t.name FROM platform_teams t WHERE t.project_id=?1 AND t.id=?2 AND {rule}");
    db.prepare(sql)
        .bind_refs([&D1Type::Text(project), &D1Type::Text(team), &D1Type::Text(actor)])?
        .first::<String>(Some("name"))
        .await
}

/// The team's name without a membership predicate, for callers the scope alone
/// authorizes (an API key or the console in admin mode).
async fn team_name_unchecked(db: &D1Database, project: &str, team: &str) -> Result<Option<String>> {
    db.prepare("SELECT name FROM platform_teams WHERE project_id=?1 AND id=?2")
        .bind_refs([&D1Type::Text(project), &D1Type::Text(team)])?
        .first::<String>(Some("name"))
        .await
}

struct Options {
    width: u32,
    height: u32,
    quality: Option<u8>,
    output: &'static str,
}

impl Options {
    fn parse(request: &Request) -> std::result::Result<Self, Response> {
        let query = Query::parse(request).map_err(|_| invalid("output"))?;
        let width = query.number("width", DEFAULT_WIDTH, 0..=2000)?;
        let height = query.number("height", DEFAULT_HEIGHT, 0..=2000)?;
        let quality = query.number("quality", 100, 0..=100)? as u8;
        let output = query.text_or("output", "png", 5)?;
        let output = OUTPUTS.iter().copied().find(|candidate| *candidate == output).ok_or_else(|| invalid("output"))?;
        Ok(Self { width: width as u32, height: height as u32, quality: Some(quality), output })
    }

    /// The size `process()` resizes to, as the reference computes it: both zero
    /// keeps the source size, and a single zero side falls back to 256 while the
    /// other keeps what the caller asked for.
    fn target(&self) -> (u32, u32) {
        if self.width == 0 && self.height == 0 {
            return (0, 0);
        }
        let width = if self.width > 0 { self.width } else { DEFAULT_WIDTH as u32 };
        let height = if self.height > 0 { self.height } else { DEFAULT_HEIGHT as u32 };
        (width, height)
    }

    fn format(&self) -> utopia_image::OutputFormat {
        match self.output {
            "jpg" => utopia_image::OutputFormat::Jpeg,
            "webp" => utopia_image::OutputFormat::Webp,
            _ => utopia_image::OutputFormat::Png,
        }
    }

    fn content_type(&self) -> &'static str {
        match self.output {
            "jpg" => "image/jpeg",
            "webp" => "image/webp",
            _ => "image/png",
        }
    }
}

async fn user_photo(request: &Request, env: &Env, db: &D1Database, grant: &Grant) -> Fallible {
    let options = match Options::parse(request) {
        Ok(options) => options,
        Err(response) => return Ok(response),
    };
    let query = Query::parse(request)?;
    let rating = query.text_or("rating", "g", 2)?;
    if !matches!(rating, "g" | "pg" | "r" | "x") {
        return Ok(invalid("rating"));
    }
    let user_id = query.text_or("userId", "", 36)?;
    let email_hash = query.text("emailHash", 64, 64)?;
    if let Some(hash) = email_hash
        && !hash.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Ok(invalid("emailHash"));
    }
    let name = query.text("name", 0, 128)?.unwrap_or_default();
    let current = user_id.is_empty() && email_hash.is_none() && name.is_empty();
    if !current && !user_id.is_empty() && user_id != "current()" && !valid_id(user_id) {
        return Ok(invalid("userId"));
    }

    // A project user is named explicitly, or the caller's own account answers
    // `current()`. Without either, an `emailHash` or `name` resolves the avatar
    // from those values alone, keeping the session user (and their photo) out
    // of the chain. A console admin acts as the signed-in console user.
    let explicit = !user_id.is_empty() && user_id != "current()";
    let current_user = user_id == "current()" || current;
    let (photo_user, profile) = if explicit {
        let profile = user_profile(db, &grant.project, user_id).await?;
        match profile {
            Some(profile) => (user_id.to_owned(), profile),
            None => return Ok(user_missing()?),
        }
    } else if current_user {
        if let Some(session) = grant.session.as_ref() {
            (session.user_id.clone(), session.account_profile.clone())
        } else if grant.admin {
            match user_profile(db, "console", &grant.actor).await? {
                Some(profile) => (grant.actor.clone(), profile),
                None => (String::new(), "{}".to_owned()),
            }
        } else {
            (String::new(), "{}".to_owned())
        }
    } else {
        (String::new(), "{}".to_owned())
    };

    let profile = serde_json::from_str::<Value>(&profile)?;
    // The D1 row and the object key resolve in the same project: a console
    // admin reads the console user's own photo, not the target project's.
    let photo_project = if grant.admin && grant.session.is_none() { "console" } else { grant.project.as_str() };
    let photo = if photo_user.is_empty() { None } else { user_photo_row(db, photo_project, &photo_user).await? };
    let mut name = name.to_owned();
    if name.is_empty() {
        name = profile["name"].as_str().unwrap_or_default().to_owned();
    }
    let mut email_hash = email_hash.map(str::to_ascii_lowercase).unwrap_or_default();
    if email_hash.is_empty()
        && let Some(email) = profile["email"].as_str().filter(|email| !email.is_empty())
    {
        email_hash = format!("{:x}", Sha256::digest(email.trim().to_lowercase().as_bytes()));
    }

    // Providers are tried in the reference order and the first one that decodes
    // answers the request, so a custom photo never costs a Gravatar round trip.
    if let Some(photo) = &photo
        && let Some(bytes) = custom(env, photo_project, &Owner::User(&photo_user), &photo.id).await?
    {
        return render_stored(bytes, &options);
    }
    if !photo_user.is_empty() {
        for bytes in identity_photos(db, &grant.project, &photo_user, 10).await? {
            if let Some(response) = render(bytes, &options) {
                return response;
            }
        }
    }
    if !email_hash.is_empty() {
        for base in ["https://www.gravatar.com/avatar/", "https://seccdn.libravatar.org/avatar/"] {
            let requested = options.width.max(options.height);
            let size = if requested > 0 { requested } else { 256 };
            let url = format!("{base}{email_hash}?s={size}&d=404&r={rating}");
            if let Some(bytes) = fetch_picture(&url).await?
                && let Some(response) = render(bytes, &options)
            {
                return response;
            }
        }
    }
    if !name.is_empty()
        && !initials_text_is_empty(&name)
        && let Ok(bytes) = initials_png(&name, options.width, options.height, "")
        && let Some(response) = render(bytes, &options)
    {
        return response;
    }
    if let Ok(bytes) = fallback_png(options.width, options.height, USER_MARK)
        && let Some(response) = render(bytes, &options)
    {
        return response;
    }
    Ok(super::avatar_not_found()?)
}

async fn user_profile(db: &D1Database, project: &str, user: &str) -> Result<Option<String>> {
    db.prepare("SELECT account_profile FROM platform_users WHERE project_id=?1 AND id=?2")
        .bind_refs([&D1Type::Text(project), &D1Type::Text(user)])?
        .first::<String>(Some("account_profile"))
        .await
}

fn initials_text_is_empty(name: &str) -> bool {
    // Mirrors `Initials::supports()`: the provider only answers when the label
    // yields at least one drawable letter.
    let upper = name.trim().trim_start_matches('@').to_uppercase();
    let mut words: Vec<&str> = upper.split(' ').collect();
    if words.len() == 1 {
        words = words[0].split('_').collect();
    }
    !words.into_iter().any(|word| word.chars().next().is_some_and(|first| first.is_alphabetic() || first.is_numeric()))
}

async fn team_picture(
    request: &Request,
    env: &Env,
    project: &str,
    team: &str,
    name: &str,
    photo: Option<&Photo>,
) -> Fallible {
    let options = match Options::parse(request) {
        Ok(options) => options,
        Err(response) => return Ok(response),
    };
    if let Some(photo) = photo
        && let Some(bytes) = custom(env, project, &Owner::Team(team), &photo.id).await?
    {
        return render_stored(bytes, &options);
    }
    if !initials_text_is_empty(name)
        && let Ok(bytes) = initials_png(name, options.width, options.height, "")
        && let Some(response) = render(bytes, &options)
    {
        return response;
    }
    if let Ok(bytes) = fallback_png(options.width, options.height, TEAM_MARK)
        && let Some(response) = render(bytes, &options)
    {
        return response;
    }
    Ok(super::avatar_not_found()?)
}

/// Answers a stored photo. As the reference `process()`, the first provider
/// with data answers the request: a stored photo the image library cannot
/// re-encode (a damaged file, for one) is sent as it was stored, never
/// replaced by the next provider's picture.
fn render_stored(bytes: Vec<u8>, options: &Options) -> Fallible {
    if let Some(response) = render(bytes.clone(), options) {
        return response;
    }
    let mut response = picture(bytes, options.content_type(), "private, no-store")?;
    response.headers_mut().set("Cache-Control", "private, no-store")?;
    Ok(response)
}

/// Resizes one provider result; `None` when it does not decode, so the caller
/// can fall through to the next provider.
fn render(bytes: Vec<u8>, options: &Options) -> Option<Fallible> {
    let (width, height) = options.target();
    let data = transform(&bytes, width, height, options.format(), options.quality).ok()?;
    Some((|| {
        let mut response = picture(data, options.content_type(), "private, no-store")?;
        response.headers_mut().set("Cache-Control", "private, no-store")?;
        Ok(response)
    })())
}

/// Reads a custom photo: the project-namespaced key first, then the key the
/// pre-namespacing writer used, so photos written before the prefix still load.
async fn custom(env: &Env, project: &str, owner: &Owner<'_>, photo: &str) -> Result<Option<Vec<u8>>> {
    let bucket = bucket(env)?;
    let mut candidates = Vec::with_capacity(2);
    if let Some(key) = owner.key(project, photo) {
        candidates.push(key);
    }
    candidates.push(owner.legacy_key(photo));
    for key in candidates {
        let Some(object) = bucket.get(key).execute().await? else { continue };
        let Some(body) = object.body() else { continue };
        return Ok(Some(body.bytes().await?));
    }
    Ok(None)
}

async fn identity_photos(db: &D1Database, project: &str, user: &str, limit: usize) -> Result<Vec<Vec<u8>>> {
    let rows = db
        .prepare(
            "SELECT json_extract(metadata,'$.photo') AS photo FROM platform_identities
             WHERE project_id=?1 AND user_id=?2
               AND json_type(metadata,'$.photo')='text'
               AND json_extract(metadata,'$.photo')<>''
             ORDER BY source_sequence DESC, id DESC LIMIT ?3",
        )
        .bind_refs([&D1Type::Text(project), &D1Type::Text(user), &D1Type::Integer(limit as i32)])?
        .all()
        .await?;
    let mut photos = Vec::new();
    for photo in rows.results::<String>()? {
        if let Some(bytes) = fetch_picture(&photo).await? {
            photos.push(bytes);
        }
    }
    Ok(photos)
}
