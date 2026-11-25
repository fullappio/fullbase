mod memberships;

pub(crate) use memberships::send_pending_mail;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{
    access::{self, Access, Denial, Scope},
    account::{input, input_with_limit, invalid_parameter, iso},
    catalog_page::{self, Page},
    collections::decode_id,
    database_queries::Catalog,
    databases::valid_id,
    http, identifiers,
    session::SessionUser,
};

/// A console session in `mode=admin` acts on another project through its
/// confirmed membership of the organization that owns it. The reference turns
/// those organization roles into bare privileged roles: `owner`, `developer`
/// and `admin` all manage every team of the project, while any other role only
/// receives the base read scope. `access::admin_access` already admits exactly
/// these three roles, so the team routes reuse the same predicate.
macro_rules! admin_predicate {
    () => {
        r#"EXISTS (
    SELECT 1 FROM platform_sessions s
    JOIN platform_users u ON (u.project_id, u.id) = (s.project_id, s.user_id)
    JOIN platform_projects console ON console.id = s.project_id
    JOIN platform_projects target ON target.id = ?1
    JOIN platform_memberships g ON (g.project_id, g.user_id, g.team_id) =
      (s.project_id, s.user_id, json_extract(target.project_metadata, '$.teamId'))
    JOIN json_each(g.roles) r
    WHERE s.project_id = 'console' AND target.id <> 'console'
      AND s.user_id = ?2 AND s.id = ?3 AND s.secret_digest = ?4
      AND s.expires_at_ms >= CAST(?5 AS INTEGER)
      AND (console.sessions_invalidated_at_ms IS NULL OR s.created_at_ms > console.sessions_invalidated_at_ms)
      AND u.enabled = 1 AND u.password_reset_required = 0 AND s.factors >= u.minimum_factors
      AND g.confirmed = 1 AND r.value IN ('owner', 'developer', 'admin')
      AND (?6 = '' OR CAST(?5 AS INTEGER) < CAST(?6 AS INTEGER))
)"#
    };
}

const ADMIN: &str = admin_predicate!();

const AUTHORIZED: &str = concat!(
    "((?2 = '' AND ?4 <> '' AND EXISTS (
        SELECT 1 FROM platform_project_keys k JOIN json_each(k.scopes) sc
        WHERE k.project_id = ?1 AND k.secret_digest = ?4 AND sc.value = ?7
          AND (k.expires_at_ms IS NULL OR k.expires_at_ms >= CAST(?5 AS INTEGER))
    )) OR (?2 <> '' AND EXISTS (
        SELECT 1 FROM platform_users u JOIN platform_projects p ON p.id = u.project_id
        WHERE u.project_id = ?1 AND u.id = ?2 AND u.enabled = 1 AND u.password_reset_required = 0
          AND p.rest_enabled = 1 AND (?7 <> 'account' OR p.account_enabled = 1)
          AND (?7 NOT IN ('teams.read', 'teams.write') OR coalesce(json_extract(p.services, '$.teams'), 1))
          AND (?6 = '' OR CAST(?5 AS INTEGER) < CAST(?6 AS INTEGER))
          AND ((?3 = '' AND ?6 <> '') OR EXISTS (
              SELECT 1 FROM platform_sessions s
              WHERE s.project_id = ?1 AND s.user_id = ?2 AND s.id = ?3 AND s.secret_digest = ?4
                AND s.expires_at_ms >= CAST(?5 AS INTEGER) AND s.factors >= u.minimum_factors
                AND (p.sessions_invalidated_at_ms IS NULL OR s.created_at_ms > p.sessions_invalidated_at_ms)
          ))
    )) OR ",
    admin_predicate!(),
    ")"
);

const MEMBER: &str = concat!(
    "(?2 = '' OR EXISTS (
        SELECT 1 FROM platform_memberships g
         WHERE g.project_id = t.project_id AND g.team_id = t.id AND g.user_id = ?2 AND g.confirmed = 1
    ) OR ",
    admin_predicate!(),
    ")"
);

const OWNER: &str = concat!(
    "(?2 = '' OR EXISTS (
        SELECT 1 FROM platform_memberships g JOIN json_each(g.roles) r
         WHERE g.project_id = t.project_id AND g.team_id = t.id AND g.user_id = ?2 AND g.confirmed = 1
           AND r.value = 'owner'
    ) OR ",
    admin_predicate!(),
    ")"
);

/// The organization projects a deleted team owns. Only the console project
/// keeps projects, so the predicate is inert for every other project. A project
/// is owned when its metadata names the team and, when it records the internal
/// id, that id still matches the team's sequence (the same rule the project
/// directory uses).
fn team_projects() -> String {
    format!(
        "p.id <> 'console' AND ?1 = 'console'
        AND coalesce(json_extract(p.project_metadata, '$.status'), 'active') <> 'deleting'
        AND EXISTS (
            SELECT 1 FROM platform_teams t
            WHERE t.project_id = ?1 AND t.id = ?8 AND {AUTHORIZED} AND {OWNER}
              AND json_extract(p.project_metadata, '$.teamId') = t.id
              AND (coalesce(json_extract(p.project_metadata, '$.teamInternalId'), '') = ''
                   OR CAST(json_extract(p.project_metadata, '$.teamInternalId') AS TEXT) =
                      CAST(t.source_sequence AS TEXT))
        )"
    )
}

const TEAM_MODELS: &str = r#"SELECT t.id AS cursor_key, coalesce(t.source_sequence, t.rowid) AS sequence,
    t.billing_plan, t.rowid AS team_rowid, 1 AS eligible,
    json_object('$id', t.id, '$createdAt', t.created_at, '$updatedAt', t.updated_at, 'name', t.name,
      'total', (SELECT count(*) FROM platform_memberships m
                WHERE m.project_id = t.project_id AND m.team_id = t.id AND m.confirmed = 1),
      'prefs', json(t.prefs)) AS response
    FROM platform_teams t"#;

pub(crate) enum Route<'a> {
    List,
    Create,
    Get(&'a str),
    Delete(&'a str),
    Name(&'a str),
    GetPrefs(&'a str),
    PutPrefs(&'a str),
    Memberships(memberships::Route<'a>),
}

struct Grant {
    scope: &'static str,
    project: String,
    actor: String,
    session_id: String,
    digest: String,
    now: String,
    expiry: String,
    /// A console session in `mode=admin` acting through its organization
    /// membership. Those callers are privileged like an API key: they create no
    /// creator membership and pass every team role check in the project.
    admin: bool,
}

impl Grant {
    fn new(scope: Scope, project: String, user: Option<SessionUser>, key: Option<String>) -> Self {
        let (actor, session_id, digest, expiry) = match user {
            Some(user) => (
                user.user_id,
                user.session_id,
                user.digest,
                user.jwt_expires_at_ms.map(|value| value.to_string()).unwrap_or_default(),
            ),
            None => (String::new(), String::new(), key.unwrap_or_default(), String::new()),
        };
        Self {
            scope: scope.names()[0],
            project,
            actor,
            session_id,
            digest,
            now: Date::now().as_millis().to_string(),
            expiry,
            admin: false,
        }
    }

    fn args(&self) -> [&str; 7] {
        [&self.project, &self.actor, &self.session_id, &self.digest, &self.now, &self.expiry, self.scope]
    }

    fn bindings(&self) -> [D1Type<'_>; 7] {
        self.args().map(D1Type::Text)
    }

    fn key(&self) -> bool {
        self.actor.is_empty() && !self.digest.is_empty()
    }

    fn privileged(&self) -> bool {
        self.key() || self.admin
    }

    /// A console session reaches a non-console project in `mode=admin`; its
    /// organization roles are the project's privileged roles. The session was
    /// already verified by `access::admin_access`, so this only classifies the
    /// grant for the team routes.
    async fn resolve_admin(&mut self, db: &D1Database) -> Result<()> {
        if self.project == "console" || self.key() || self.actor.is_empty() {
            return Ok(());
        }
        let bindings = self.args()[..6].iter().map(|value| D1Type::Text(value)).collect::<Vec<_>>();
        let admin = db
            .prepare(format!("SELECT 1 AS present WHERE {ADMIN}"))
            .bind_refs(bindings.iter())?
            .first::<u8>(Some("present"))
            .await?
            .is_some();
        self.admin = admin;
        Ok(())
    }
}

impl<'a> Route<'a> {
    pub fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        if path == "/v1/teams" {
            return match method {
                Method::Post => Some(Self::Create),
                Method::Get => Some(Self::List),
                _ => None,
            };
        }
        if let Some(route) = memberships::Route::lookup(method, path) {
            return Some(Self::Memberships(route));
        }
        let path = path.strip_prefix("/v1/teams/")?;
        let (team, tail) = path.split_once('/').unwrap_or((path, ""));
        if team.is_empty() {
            return None;
        }
        match (method, tail) {
            (Method::Get, "") => Some(Self::Get(team)),
            (Method::Delete, "") => Some(Self::Delete(team)),
            (Method::Put, "") => Some(Self::Name(team)),
            (Method::Get, "prefs") => Some(Self::GetPrefs(team)),
            (Method::Put, "prefs") => Some(Self::PutPrefs(team)),
            _ => None,
        }
    }

    pub async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        let scope = match self {
            Self::Get(_) | Self::GetPrefs(_) | Self::List => Scope::TeamsRead,
            Self::Memberships(ref route) => route.scope(),
            _ => Scope::TeamsWrite,
        };
        let mut grant = match access::require(request, env, scope).await? {
            Access::Granted { project, session, key_digest } => Grant::new(scope, project, session, key_digest),
            Access::Denied(denial) => return denial.response(),
        };
        let db = env.d1("PLATFORM")?;
        grant.resolve_admin(&db).await?;
        match self {
            Self::List => list(request, &db, &grant).await,
            Self::Create => create(request, &db, &grant).await,
            Self::Memberships(route) => route.respond(request, env, &db, &grant).await,
            Self::Get(raw) | Self::GetPrefs(raw) | Self::Name(raw) | Self::PutPrefs(raw) | Self::Delete(raw) => {
                let Some(team) = decode_id(raw) else {
                    return invalid_parameter("teamId", "Value is not a valid identifier");
                };
                match self {
                    Self::Get(_) | Self::GetPrefs(_) => match get(&db, &grant, &team).await? {
                        None => team_missing(),
                        Some(model) if matches!(self, Self::GetPrefs(_)) => private_json(&model["prefs"], 200),
                        Some(model) => private_json(&model, 200),
                    },
                    _ => change(request, &db, &grant, &team, self).await,
                }
            }
        }
    }
}

async fn list(request: &Request, db: &D1Database, grant: &Grant) -> Result<Response> {
    let source = format!("{TEAM_MODELS} WHERE t.project_id = ?1 AND {AUTHORIZED} AND {MEMBER}");
    match catalog_page::read(request, db, Catalog::Teams, &source, &grant.args(), "Team").await? {
        Page::Rows { total, documents } => private_json(&json!({"total": total, "teams": documents}), 200),
        Page::Rejected(response) => Ok(response),
    }
}

async fn get(db: &D1Database, grant: &Grant, team: &str) -> Result<Option<Value>> {
    let sql = format!(
        "SELECT response FROM ({TEAM_MODELS} WHERE t.project_id = ?1
        AND t.id = ?8 AND {AUTHORIZED} AND {MEMBER})"
    );
    db.prepare(sql)
        .bind_refs(grant.bindings().iter().chain([&D1Type::Text(team)]))?
        .first::<String>(Some("response"))
        .await?
        .map(|data| serde_json::from_str(&data).map_err(Into::into))
        .transpose()
}

async fn create(request: &mut Request, db: &D1Database, grant: &Grant) -> Result<Response> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Input {
        team_id: String,
        name: String,
        #[serde(default)]
        roles: Vec<String>,
    }
    let body = match input::<Input>(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    let id = if body.team_id == "unique()" {
        identifiers::unique()?
    } else if valid_id(&body.team_id) {
        body.team_id
    } else {
        return invalid_parameter("teamId", "Value is not a valid identifier");
    };
    if !valid_name(&body.name) {
        return invalid_parameter("name", "Value must be between 1 and 128 characters");
    }
    let mut roles = body.roles;
    if !valid_roles(&roles) {
        return invalid_parameter("roles", "Value must contain up to 100 valid role names");
    }
    if grant.project == "console" && grant.key() {
        return Denial::Unauthorized.response();
    }
    let privileged = grant.privileged();
    if !privileged && !roles.iter().any(|role| role == "owner") {
        roles.push("owner".to_owned());
    }
    let nonce = identifiers::mutation_token()?;
    let created = stamp()?;
    let membership = identifiers::unique()?;
    let roles = serde_json::to_string(&roles)?;
    let team = db
        .prepare(format!(
            "INSERT INTO platform_teams (project_id, id, name, created_at, updated_at, mutation_id)
         SELECT p.id, ?8, ?9, ?10, ?10, ?11 FROM platform_projects p
         WHERE p.id = ?1 AND {AUTHORIZED}
           AND (p.id <> 'console' OR NOT EXISTS (SELECT 1 FROM platform_teams t WHERE t.project_id = p.id))
         ON CONFLICT DO NOTHING RETURNING id",
        ))
        .bind_refs(grant.bindings().iter().chain([
            &D1Type::Text(&id),
            &D1Type::Text(&body.name),
            &D1Type::Text(&created),
            &D1Type::Text(&nonce),
        ]))?;
    // The reference adds no creator membership for a privileged caller: an API
    // key or a console admin acts as the server, so the team starts empty.
    let member = (!privileged)
        .then(|| {
            db.prepare(
                "INSERT INTO platform_memberships (project_id, id, team_id, user_id, roles, confirmed,
                                           created_at, updated_at, invited_at, joined_at)
             SELECT ?1, ?3, ?4, ?2, ?5, 1, ?6, ?6, ?6, ?6
             WHERE ?2 <> '' AND EXISTS (
                 SELECT 1 FROM platform_teams WHERE project_id = ?1 AND id = ?4 AND mutation_id = ?7
             )",
            )
            .bind_refs([
                &D1Type::Text(&grant.project),
                &D1Type::Text(&grant.actor),
                &D1Type::Text(&membership),
                &D1Type::Text(&id),
                &D1Type::Text(&roles),
                &D1Type::Text(&created),
                &D1Type::Text(&nonce),
            ])
        })
        .transpose()?;
    let model = json!({"$id": id, "$createdAt": created, "$updatedAt": created, "name": body.name,
        "total": u8::from(!privileged), "prefs": {}});
    let audit = db.prepare(
        "INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
         SELECT ?1, ?2, 'teams.' || ?3 || '.create', 'team.create', 'team/' || ?3, ?4, ?5
         WHERE EXISTS (SELECT 1 FROM platform_teams WHERE project_id = ?1 AND id = ?3 AND mutation_id = ?6)",
    ).bind_refs([
        &D1Type::Text(&grant.project), &D1Type::Text(&grant.actor), &D1Type::Text(&id),
        &D1Type::Text(&model.to_string()), &D1Type::Text(&created), &D1Type::Text(&nonce),
    ])?;
    let mut writes = vec![team];
    writes.extend(member);
    writes.push(audit);
    let rows = db.batch(writes).await?;
    if !rows[0].results::<Value>()?.is_empty() {
        return private_json(&model, 201);
    }
    let exists = db
        .prepare(
            "SELECT 1 AS present FROM platform_teams WHERE project_id = ?1 AND (?1 = 'console' OR id = ?2) LIMIT 1",
        )
        .bind_refs([&D1Type::Text(&grant.project), &D1Type::Text(&id)])?
        .first::<u8>(Some("present"))
        .await?;
    match exists {
        None => Denial::Unauthorized.response(),
        Some(_) if grant.project == "console" => http::error(
            403,
            "organization_creation_prohibited",
            "This self-hosted instance already has an organization. Ask an organization owner to invite you instead.",
        ),
        Some(_) => http::error(
            409,
            "team_already_exists",
            "Team with requested ID already exists. Please choose a different ID and try again.",
        ),
    }
}

async fn change(
    request: &mut Request,
    db: &D1Database,
    grant: &Grant,
    id: &str,
    operation: Route<'_>,
) -> Result<Response> {
    let (column, value, event) = match operation {
        Route::Delete(_) => ("", String::new(), "delete"),
        Route::Name(_) => {
            #[derive(Deserialize)]
            struct Name {
                name: String,
            }
            let parsed = match input::<Name>(request).await? {
                Ok(body) => body,
                Err(response) => return Ok(response),
            };
            if !valid_name(&parsed.name) {
                return invalid_parameter("name", "Value must be between 1 and 128 characters");
            }
            ("name", parsed.name, "update")
        }
        Route::PutPrefs(_) => {
            #[derive(Deserialize)]
            struct Prefs {
                prefs: Value,
            }
            let parsed = match input_with_limit::<Prefs>(request, 66_560).await? {
                Ok(body) => body,
                Err(response) => return Ok(response),
            };
            let data = match parsed.prefs {
                Value::Object(data) => data,
                Value::Array(data) if data.is_empty() => Map::new(),
                _ => return invalid_parameter("prefs", "Value must be a preferences object"),
            };
            let data = serde_json::to_string(&data)?;
            if data.len() > 65_535 {
                return invalid_parameter("prefs", "Value must be a preferences object up to 65535 bytes");
            }
            ("prefs", data, "update.prefs")
        }
        _ => return Err(worker::Error::RustError("unexpected team mutation".into())),
    };
    let where_clause = format!("t.project_id = ?1 AND t.id = ?8 AND {AUTHORIZED} AND {OWNER}");
    let fixed = grant.bindings();
    let team = D1Type::Text(id);
    let now = stamp()?;
    let audit = if column.is_empty() { "team.delete" } else { "team.update" };
    // The reference publishes the response payload with the event: the prefs
    // object for `update.prefs`, and the team model for create/name/delete.
    let source = if column == "prefs" {
        format!("SELECT json(t.prefs) AS response FROM platform_teams t WHERE {where_clause}")
    } else {
        format!("{TEAM_MODELS} WHERE {where_clause}")
    };
    let log = db
        .prepare(format!(
            "INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
         SELECT ?1, ?2, 'teams.' || ?8 || '.' || ?9, ?10, 'team/' || ?8, response, ?11
         FROM ({source})",
        ))
        .bind_refs(fixed.iter().chain([&team, &D1Type::Text(event), &D1Type::Text(audit), &D1Type::Text(&now)]))?;
    let mut writes = Vec::new();
    if column.is_empty() {
        writes.push(log);
        // The reference enqueues `DELETE_TYPE_TEAM_PROJECTS` for a console
        // organization and deletes each owned project in its worker. Reuse the
        // durable per-project job: one bounded job per project, the same
        // deleting status and one delete audit each, all in the team's batch.
        // The membership and invitation cascade is the team's foreign key.
        let owned = team_projects();
        writes.push(
            db.prepare(format!(
                "INSERT INTO platform_project_deletions(project_id,actor_id,stage,deleted_rows,attempts,
                                                       created_at,updated_at)
                 SELECT p.id, ?2, 'tenant', 0, 0, ?9, ?9 FROM platform_projects p WHERE {owned}
                 ON CONFLICT(project_id) DO UPDATE SET actor_id=excluded.actor_id, stage='tenant',
                   deleted_rows=0, attempts=0, created_at=excluded.created_at,
                   updated_at=excluded.updated_at, completed_at=NULL
                 WHERE platform_project_deletions.stage='done'",
            ))
            .bind_refs(fixed.iter().chain([&team, &D1Type::Text(&now)]))?,
        );
        writes.push(
            db.prepare(format!(
                "INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource,
                                             payload, created_at)
                 SELECT p.id, ?2, 'projects.' || p.id || '.delete', 'project.delete', 'project/' || p.id,
                        json_object('$id', p.id), ?9
                 FROM platform_projects p WHERE {owned}",
            ))
            .bind_refs(fixed.iter().chain([&team, &D1Type::Text(&now)]))?,
        );
        writes.push(
            db.prepare(format!(
                "UPDATE platform_projects AS p SET project_metadata =
                   json_set(p.project_metadata, '$.status', 'deleting', '$.deletedAt', ?9,
                            '$.\"$updatedAt\"', ?9)
                 WHERE {owned}",
            ))
            .bind_refs(fixed.iter().chain([&team, &D1Type::Text(&now)]))?,
        );
        writes.push(
            db.prepare(format!("DELETE FROM platform_teams AS t WHERE {where_clause} RETURNING id"))
                .bind_refs(fixed.iter().chain([&team]))?,
        );
    } else {
        writes.push(
            db.prepare(format!(
                "UPDATE platform_teams AS t SET {column} = ?9, updated_at = ?10 WHERE {where_clause} RETURNING id",
            ))
            .bind_refs(fixed.iter().chain([&team, &D1Type::Text(&value), &D1Type::Text(&now)]))?,
        );
        writes.push(log);
    }
    let result = db.batch(writes).await?;
    let changed = if column.is_empty() {
        result.last().ok_or_else(|| worker::Error::RustError("missing team deletion result".into()))?
    } else {
        result.first().ok_or_else(|| worker::Error::RustError("missing team update result".into()))?
    };
    if changed.results::<Value>()?.is_empty() {
        return match get(db, grant, id).await? {
            Some(_) => Denial::Unauthorized.response(),
            None => team_missing(),
        };
    }
    if column.is_empty() {
        return Ok(Response::empty()?.with_status(204));
    }
    let model = get(db, grant, id).await?.ok_or_else(|| worker::Error::RustError("updated team disappeared".into()))?;
    private_json(if column == "prefs" { &model["prefs"] } else { &model }, 200)
}

fn private_json(body: &impl serde::Serialize, status: u16) -> Result<Response> {
    let mut response = http::json_response(body)?.with_status(status);
    response.headers_mut().set("Cache-Control", "private, no-store")?;
    Ok(response)
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.chars().count() <= 128 && !name.contains('\0')
}

fn valid_roles(roles: &[String]) -> bool {
    roles.len() <= 100
        && roles.iter().all(|role| {
            (1..=81).contains(&role.len())
                && role.as_bytes()[0].is_ascii_alphanumeric()
                && role.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
}

fn stamp() -> Result<String> {
    iso(Date::now().as_millis() as i64)
}

fn team_missing() -> Result<Response> {
    http::error(404, "team_not_found", "Team with the requested ID could not be found.")
}
