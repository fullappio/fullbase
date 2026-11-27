mod invitation;

pub(crate) use invitation::send_pending_mail;
use serde::Deserialize;
use serde_json::{Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use super::{AUTHORIZED, Grant, MEMBER, OWNER, get, private_json, stamp, team_missing, valid_roles};
use crate::{
    access::{Denial, Scope},
    account::{
        abuse::{Kind, Reservation},
        authenticate::{account_profile, contact_target, email_policy, valid_email},
        input, invalid_parameter,
        policy::{self, Policy},
        users::valid_phone,
    },
    catalog_page::{self, Page},
    collections::decode_id,
    database_queries::Catalog,
    databases::valid_id,
    email, http, identifiers,
};

const MODELS: &str = r#"SELECT m.id AS cursor_key, coalesce(m.source_sequence, m.rowid) AS sequence,
  m.user_id AS member_user, m.team_id AS member_team, m.invited_at AS member_invited,
  m.joined_at AS member_joined, m.confirmed AS member_confirmed, m.roles AS member_roles,
  m.rowid AS membership_rowid, 1 AS eligible,
  json_object('$id', m.id, '$createdAt', m.created_at, '$updatedAt', m.updated_at,
    'userId', m.user_id,
    'userName', CASE WHEN ?2 IN ('', m.user_id) OR coalesce(json_extract(p.auth_policy, '$.membershipsUserName'), 1)
                     THEN coalesce(json_extract(u.account_profile, '$.name'), '') ELSE '' END,
    'userEmail', CASE WHEN ?2 IN ('', m.user_id) OR coalesce(json_extract(p.auth_policy, '$.membershipsUserEmail'), 1)
                      THEN coalesce(u.email, '') ELSE '' END,
    'userPhone', CASE WHEN ?2 IN ('', m.user_id) OR coalesce(json_extract(p.auth_policy, '$.membershipsUserPhone'), 1)
                      THEN coalesce(json_extract(u.account_profile, '$.phone'), '') ELSE '' END,
    'userAccessedAt', CASE WHEN ?2 IN ('', m.user_id) OR coalesce(json_extract(p.auth_policy, '$.membershipsUserAccessedAt'), 0)
                          THEN coalesce(json_extract(u.account_profile, '$.accessedAt'), '') ELSE '' END,
    'mfa', json(CASE WHEN (?2 IN ('', m.user_id) OR coalesce(json_extract(p.auth_policy, '$.membershipsMfa'), 1))
                     AND json_extract(u.account_profile, '$.mfa') AND u.minimum_factors > 1 THEN 'true' ELSE 'false' END),
    'teamId', m.team_id, 'teamName', t.name, 'invited', m.invited_at, 'joined', coalesce(m.joined_at, ''),
    'confirm', json(iif(m.confirmed, 'true', 'false')), 'roles', json(m.roles)
  ) AS response
  FROM platform_memberships m
  JOIN platform_teams t ON (t.project_id, t.id) = (m.project_id, m.team_id)
  JOIN platform_users u ON (u.project_id, u.id) = (m.project_id, m.user_id)
  JOIN platform_projects p ON p.id = m.project_id"#;

pub(crate) enum Route<'a> {
    ListTeam(&'a str),
    ListSelf,
    ListUser(&'a str),
    Get(&'a str, &'a str),
    Create(&'a str),
    Update(&'a str, &'a str),
    Delete(&'a str, &'a str),
    Accept(&'a str, &'a str),
}

impl<'a> Route<'a> {
    pub(super) fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        if *method == Method::Get {
            if path == "/v1/account/memberships" {
                return Some(Self::ListSelf);
            }
            if let Some(id) = path.strip_prefix("/v1/users/").and_then(|path| path.strip_suffix("/memberships"))
                && !id.is_empty()
                && !id.contains('/')
            {
                return Some(Self::ListUser(id));
            }
        }
        let (team, tail) = path.strip_prefix("/v1/teams/")?.split_once('/')?;
        if team.is_empty() {
            return None;
        }
        if tail == "memberships" {
            return match method {
                Method::Get => Some(Self::ListTeam(team)),
                Method::Post => Some(Self::Create(team)),
                _ => None,
            };
        }
        let id = tail.strip_prefix("memberships/")?;
        if *method == Method::Patch
            && let Some(id) = id.strip_suffix("/status")
            && !id.is_empty()
            && !id.contains('/')
        {
            return Some(Self::Accept(team, id));
        }
        if id.is_empty() || id.contains('/') {
            return None;
        }
        match method {
            Method::Get => Some(Self::Get(team, id)),
            Method::Patch => Some(Self::Update(team, id)),
            Method::Delete => Some(Self::Delete(team, id)),
            _ => None,
        }
    }

    pub(super) fn scope(&self) -> Scope {
        match self {
            Self::ListSelf => Scope::Account,
            Self::ListUser(_) => Scope::UsersRead,
            Self::ListTeam(_) | Self::Get(..) => Scope::TeamsRead,
            Self::Accept(..) => Scope::Public,
            _ => Scope::TeamsWrite,
        }
    }

    pub(super) async fn respond(
        self,
        request: &mut Request,
        env: &Env,
        db: &D1Database,
        grant: &Grant,
    ) -> Result<Response> {
        let rate = match self {
            Self::Create(_) => Some("team-invitation-create"),
            Self::Accept(..) => Some("team-invitation-accept"),
            _ => None,
        };
        if let Some(label) = rate {
            let ip = policy::client_ip(request)?;
            let limiter = match Reservation::acquire(
                env,
                db,
                &grant.project,
                &ip,
                Kind::TeamInvitation(label),
                grant.key(),
                Date::now().as_millis() as i64,
            )
            .await?
            {
                Ok(limit) => limit,
                Err(response) => return Ok(response),
            };
            let mut response = self.dispatch(request, env, db, grant).await?;
            limiter.headers(&mut response)?;
            return Ok(response);
        }
        self.dispatch(request, env, db, grant).await
    }

    async fn dispatch(self, request: &mut Request, env: &Env, db: &D1Database, grant: &Grant) -> Result<Response> {
        let team = match self {
            Self::Accept(team, id) => return invitation::accept(request, db, grant, team, id).await,
            Self::ListSelf => return list(request, db, grant, "m.user_id = ?8", &grant.actor, None).await,
            Self::ListUser(raw) => {
                let Some(id) = decode_id(raw) else {
                    return invalid_parameter("userId", "Value is not a valid identifier");
                };
                let Some(identity) = user_identity(db, grant, &id).await? else {
                    return user_missing();
                };
                return list(request, db, grant, "m.user_id = ?8", &id, Some(identity)).await;
            }
            Self::ListTeam(team)
            | Self::Get(team, _)
            | Self::Create(team)
            | Self::Update(team, _)
            | Self::Delete(team, _) => team,
        };
        let Some(team) = decode_id(team) else {
            return invalid_parameter("teamId", "Value is not a valid identifier");
        };
        if get(db, grant, &team).await?.is_none() {
            return team_missing();
        }
        match self {
            Self::ListTeam(_) => list(request, db, grant, &format!("m.team_id = ?8 AND {MEMBER}"), &team, None).await,
            Self::Create(_) => create(request, env, db, grant, &team).await,
            Self::Get(_, raw) | Self::Update(_, raw) | Self::Delete(_, raw) => {
                let Some(id) = decode_id(raw) else {
                    return invalid_parameter("membershipId", "Value is not a valid identifier");
                };
                match self {
                    Self::Get(..) => match model(db, grant, &team, &id).await? {
                        Some(mut member) => {
                            hide_foreign_user_id(db, grant, &mut member).await?;
                            private_json(&member, 200)
                        }
                        None => missing(db, grant, &id, false).await,
                    },
                    _ => change(request, db, grant, &team, &id, matches!(self, Self::Delete(..))).await,
                }
            }
            _ => Err(worker::Error::RustError("unexpected membership route".into())),
        }
    }
}

async fn user_identity(db: &D1Database, grant: &Grant, user: &str) -> Result<Option<(String, String)>> {
    #[derive(Deserialize)]
    struct Identity {
        name: String,
        email: String,
    }
    Ok(db
        .prepare(format!(
            "SELECT coalesce(json_extract(account_profile, '$.name'), '') AS name,
                    coalesce(email, '') AS email
             FROM platform_users WHERE project_id = ?1 AND id = ?8 AND {AUTHORIZED}"
        ))
        .bind_refs(grant.bindings().iter().chain([&D1Type::Text(user)]))?
        .first::<Identity>(None)
        .await?
        .map(|identity| (identity.name, identity.email)))
}

async fn list(
    request: &Request,
    db: &D1Database,
    grant: &Grant,
    filter: &str,
    id: &str,
    reveal: Option<(String, String)>,
) -> Result<Response> {
    let sql = format!("{MODELS} WHERE m.project_id = ?1 AND {AUTHORIZED} AND {filter}");
    let args: Vec<_> = grant.args().into_iter().chain([id]).collect();
    match catalog_page::read(request, db, Catalog::Memberships, &sql, &args, "Membership").await? {
        Page::Rows { total, documents } => {
            let mut documents: Vec<_> = documents.into_iter().map(Value::Object).collect();
            if matches!(grant.scope, "account" | "users.read") {
                documents.iter_mut().for_each(clear_profile_fields);
            }
            match reveal {
                Some((name, email)) => {
                    for member in &mut documents {
                        member["userId"] = json!(id);
                        member["userName"] = json!(&name);
                        member["userEmail"] = json!(&email);
                    }
                }
                None if grant.scope == "teams.read" => {
                    let visible = user_id_visible(db, grant).await?;
                    for member in &mut documents {
                        hide_user_id(member, grant, visible);
                    }
                }
                None => {}
            }
            if grant.admin {
                for member in &mut documents {
                    reveal_admin(db, grant, member).await?;
                }
            }
            private_json(&json!({"total": total, "memberships": documents}), 200)
        }
        Page::Rejected(response) => Ok(response),
    }
}

/// The `membershipsUserId` privacy flag hides other members' IDs from team
/// listings and reads. A member always sees their own, and an API key bypasses
/// the flag.
async fn user_id_visible(db: &D1Database, grant: &Grant) -> Result<bool> {
    if grant.privileged() {
        return Ok(true);
    }
    let visible = db
        .prepare(
            "SELECT coalesce(json_extract(auth_policy, '$.membershipsUserId'), 1) AS visible
             FROM platform_projects WHERE id = ?1",
        )
        .bind_refs([&D1Type::Text(&grant.project)])?
        .first::<u8>(Some("visible"))
        .await?;
    Ok(visible != Some(0))
}

fn hide_user_id(member: &mut Value, grant: &Grant, visible: bool) {
    if !visible && member["userId"].as_str() != Some(grant.actor.as_str()) {
        member["userId"] = json!("");
    }
}

async fn hide_foreign_user_id(db: &D1Database, grant: &Grant, member: &mut Value) -> Result<()> {
    hide_user_id(member, grant, user_id_visible(db, grant).await?);
    Ok(())
}

async fn model(db: &D1Database, grant: &Grant, team: &str, id: &str) -> Result<Option<Value>> {
    let member = db
        .prepare(format!(
            "SELECT response FROM ({MODELS} WHERE m.project_id = ?1 AND m.team_id = ?8 AND m.id = ?9
        AND {AUTHORIZED} AND ({MEMBER} OR m.user_id = ?2))"
        ))
        .bind_refs(grant.bindings().iter().chain([&D1Type::Text(team), &D1Type::Text(id)]))?
        .first::<String>(Some("response"))
        .await?
        .map(|data| serde_json::from_str::<Value>(&data))
        .transpose()?;
    let Some(mut member) = member else {
        return Ok(None);
    };
    reveal_admin(db, grant, &mut member).await?;
    Ok(Some(member))
}

/// A privileged caller sees every member's identity regardless of the
/// project's membership privacy flags, like the reference's server mode.
async fn reveal_admin(db: &D1Database, grant: &Grant, member: &mut Value) -> Result<()> {
    if !grant.admin {
        return Ok(());
    }
    #[derive(Deserialize)]
    struct Identity {
        name: String,
        email: String,
    }
    let Some(user) = member["userId"].as_str().filter(|id| !id.is_empty()) else {
        return Ok(());
    };
    let identity = db
        .prepare(
            "SELECT coalesce(json_extract(account_profile, '$.name'), '') AS name,
                    coalesce(email, '') AS email
             FROM platform_users WHERE project_id = ?1 AND id = ?2",
        )
        .bind_refs([&D1Type::Text(&grant.project), &D1Type::Text(user)])?
        .first::<Identity>(None)
        .await?;
    if let Some(identity) = identity {
        member["userName"] = json!(identity.name);
        member["userEmail"] = json!(identity.email);
    }
    Ok(())
}

async fn missing(db: &D1Database, grant: &Grant, id: &str, delete: bool) -> Result<Response> {
    // The reference reads a membership by id before comparing its team, so an
    // id that belongs to another team is a mismatch even when the caller is not
    // a member of that other team.
    let exists = db
        .prepare("SELECT 1 AS present FROM platform_memberships WHERE project_id = ?1 AND id = ?8")
        .bind_refs(grant.bindings().iter().chain([&D1Type::Text(id)]))?
        .first::<u8>(Some("present"))
        .await?
        .is_some();
    if exists {
        return http::error(404, "team_membership_mismatch", "The membership ID does not belong to the team ID.");
    }
    if delete {
        return http::error(404, "team_invite_not_found", "The requested team invitation could not be found.");
    }
    http::error(404, "membership_not_found", "Membership with the requested ID could not be found.")
}

fn user_missing() -> Result<Response> {
    http::error(404, "user_not_found", "User with the requested ID could not be found.")
}

pub(super) fn clear_profile_fields(value: &mut Value) {
    value["userPhone"] = json!("");
    value["userAccessedAt"] = json!("");
    value["mfa"] = Value::Bool(false);
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Invite {
    user_id: Option<String>,
    email: Option<String>,
    phone: Option<String>,
    membership_id: Option<String>,
    roles: Vec<String>,
    url: Option<String>,
    name: Option<String>,
}

#[derive(Deserialize)]
struct Invitee {
    id: String,
    email: String,
    phone: String,
    #[serde(skip)]
    provisioning: Option<Provision>,
}

struct Provision {
    profile: String,
    policy: String,
}

impl Invitee {
    fn prepare_account(
        &self,
        db: &D1Database,
        grant: &Grant,
        team: &str,
        nonce: &str,
        writes: &mut Vec<D1PreparedStatement>,
    ) -> Result<()> {
        let Some(account) = &self.provisioning else {
            return Ok(());
        };
        writes.push(db.prepare(format!(
            "INSERT INTO platform_users (project_id,id,enabled,password_reset_required,minimum_factors,prefs,
                                         account_profile,email,registration_nonce,password_options)
             SELECT ?1,?9,1,0,1,'{{}}',?10,nullif(?11,''),?12,'{options}'
             FROM platform_teams t JOIN platform_projects p ON p.id = t.project_id
             WHERE t.project_id = ?1 AND t.id = ?8 AND {AUTHORIZED} AND {OWNER} AND p.auth_policy = ?13
               AND NOT EXISTS (SELECT 1 FROM platform_identity_emails e WHERE e.project_id = ?1 AND e.email = nullif(?11,''))
               AND (?2 = '' OR ?1 = 'console' OR coalesce(json_extract(p.auth_policy,'$.limit'),0) = 0
                    OR (SELECT count(*) FROM platform_users WHERE project_id = ?1) < json_extract(p.auth_policy,'$.limit'))
             ON CONFLICT DO NOTHING",
            // `hashOptions` of the reference invitee (`Memberships/Create.php:264-265`).
            options = crate::account::password::current_options(),
        )).bind_refs(grant.bindings().iter().chain([
            &D1Type::Text(team), &D1Type::Text(&self.id), &D1Type::Text(&account.profile), &D1Type::Text(&self.email),
            &D1Type::Text(nonce), &D1Type::Text(&account.policy),
        ]))?);
        Ok(())
    }

    fn finish_account(
        &self,
        db: &D1Database,
        grant: &Grant,
        nonce: &str,
        writes: &mut Vec<D1PreparedStatement>,
    ) -> Result<()> {
        if self.provisioning.is_none() {
            return Ok(());
        }
        let bindings = [D1Type::Text(&grant.project), D1Type::Text(&self.id), D1Type::Text(nonce)];
        writes.push(
            db.prepare(
                "DELETE FROM platform_users WHERE project_id = ?1 AND id = ?2 AND registration_nonce = ?3
             AND NOT EXISTS (SELECT 1 FROM platform_memberships WHERE project_id = ?1 AND user_id = ?2)",
            )
            .bind_refs(bindings.iter())?,
        );
        writes.push(db.prepare(
            "UPDATE platform_users SET registration_nonce = NULL WHERE project_id = ?1 AND id = ?2 AND registration_nonce = ?3",
        ).bind_refs(bindings.iter())?);
        Ok(())
    }
}

async fn invites_enabled(db: &D1Database, project: &str) -> Result<bool> {
    let enabled = db
        .prepare("SELECT coalesce(json_extract(auth_policy, '$.invites'), 1) AS enabled FROM platform_projects WHERE id = ?1")
        .bind_refs([&D1Type::Text(project)])?
        .first::<u8>(Some("enabled"))
        .await?;
    Ok(enabled != Some(0))
}

/// The address the reference searches when `canonicalEmails` is on: the
/// provider's canonical local part with the domain the caller typed. `None`
/// when the address has no alias to strip.
fn unaliased_email(email: &str) -> Option<String> {
    let parsed = valid_email(email)?;
    let canonical = parsed.canonical().ok()?;
    let local = String::from_utf8_lossy(&canonical.local);
    let unaliased = format!("{local}@{}", String::from_utf8_lossy(parsed.domain()));
    (unaliased != email).then_some(unaliased)
}

async fn valid_project_url(db: &D1Database, grant: &Grant, value: &str) -> Result<bool> {
    let hosts = db
        .prepare("SELECT platform_hosts AS hosts FROM platform_projects WHERE id = ?1")
        .bind_refs([&D1Type::Text(&grant.project)])?
        .first::<String>(Some("hosts"))
        .await?;
    Ok(hosts.is_some_and(|hosts| {
        serde_json::from_str::<Vec<String>>(&hosts)
            .is_ok_and(|hosts| http::registered_redirect(value, &hosts).is_some())
    }))
}

async fn create(request: &mut Request, env: &Env, db: &D1Database, grant: &Grant, team: &str) -> Result<Response> {
    let body = match input::<Invite>(request).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    // An API key and a console admin in `mode=admin` are the server: they add a
    // confirmed member directly, without a redirect, the invites policy or a
    // mail transport. Only a session invitation needs those.
    let privileged = grant.privileged();
    let url = body.url.as_deref().unwrap_or_default();
    if url.is_empty() {
        if !privileged {
            return http::error(400, "general_argument_invalid", "URL is required");
        }
    } else if !valid_project_url(db, grant, url).await? {
        return invalid_parameter("url", "Redirect URL must use a hostname registered for the project.");
    }
    if !privileged && !invites_enabled(db, &grant.project).await? {
        return http::error(501, "user_auth_method_unsupported", "Invites authentication is disabled for this project");
    }
    if !privileged && email::sender(env).is_none() {
        return http::error(503, "general_smtp_disabled", "SMTP disabled");
    }
    let user = body.user_id.as_deref().unwrap_or_default();
    let email = body.email.as_deref().unwrap_or_default().to_ascii_lowercase();
    let phone = body.phone.as_deref().unwrap_or_default();
    if user.is_empty() && email.is_empty() && phone.is_empty() {
        return http::error(400, "general_argument_invalid", "At least one of userId, email, or phone is required");
    }
    if !user.is_empty() && !valid_id(user) {
        return invalid_parameter("userId", "Value is not a valid identifier");
    }
    let validated_email = if email.is_empty() { None } else { valid_email(&email) };
    if !email.is_empty() && validated_email.is_none() {
        return invalid_parameter("email", "Value must be a valid email address");
    }
    if !phone.is_empty() && !valid_phone(phone) {
        return invalid_parameter("phone", "Phone number must start with a '+' can have a maximum of fifteen digits.");
    }
    let roles = body.roles;
    if !valid_roles(&roles) {
        return invalid_parameter("roles", "Value must contain up to 100 valid role names");
    }
    let id = match body.membership_id.as_deref() {
        None | Some("" | "unique()") => identifiers::unique()?,
        Some(id) if valid_id(id) => id.to_owned(),
        _ => return invalid_parameter("membershipId", "Value is not a valid identifier"),
    };
    let owner = db.prepare(format!(
        "SELECT 1 AS allowed FROM platform_teams t WHERE t.project_id = ?1 AND t.id = ?8 AND {AUTHORIZED} AND {OWNER}",
    )).bind_refs(grant.bindings().iter().chain([&D1Type::Text(team)]))?
        .first::<u8>(Some("allowed")).await?.is_some();
    if !owner {
        return http::error(401, "user_unauthorized", "User is not allowed to send invitations for this team");
    }
    let Some(policy) = policy::policy_document(db, &grant.project).await? else {
        return team_missing();
    };
    let settings: Policy = serde_json::from_str(&policy)?;
    let lookup = |column: &'static str, value: &str| {
        db.prepare(format!(
            "SELECT id, coalesce(email, '') AS email, coalesce(json_extract(account_profile, '$.phone'), '') AS phone
             FROM platform_users WHERE project_id = ?1 AND {column} = ?2 LIMIT 1",
        ))
        .bind_refs([&D1Type::Text(&grant.project), &D1Type::Text(value)])
    };
    let mut invitee = db
        .prepare(
            "SELECT id, coalesce(email, '') AS email, coalesce(json_extract(account_profile, '$.phone'), '') AS phone
         FROM platform_users WHERE project_id = ?1 AND (
           (?2 <> '' AND id = ?2) OR (?2 = '' AND ?3 <> '' AND email = ?3) OR
           (?2 = '' AND ?3 = '' AND ?4 <> '' AND json_extract(account_profile, '$.phone') = ?4))
         LIMIT 1",
        )
        .bind_refs([&D1Type::Text(&grant.project), &D1Type::Text(user), &D1Type::Text(&email), &D1Type::Text(phone)])?
        .first::<Invitee>(None)
        .await?;
    // The reference searches the unaliased address when `canonicalEmails` is
    // on, so an invitation to `user+tag@provider` reaches the account that
    // owns `user@provider` instead of creating a second one.
    if invitee.is_none()
        && user.is_empty()
        && settings.canonical_emails
        && let Some(unaliased) = unaliased_email(&email)
    {
        invitee = lookup("email", &unaliased)?.first::<Invitee>(None).await?;
    }
    let invitee = match invitee {
        Some(invitee) => invitee,
        None if !user.is_empty() => return http::error(404, "user_not_found", "User with given userId doesn't exist."),
        None => {
            if !privileged && grant.project != "console" {
                let limit = settings.limit.unwrap_or(0);
                if limit != 0 {
                    let total = db
                        .prepare("SELECT count(*) AS total FROM platform_users WHERE project_id = ?1")
                        .bind_refs([&D1Type::Text(&grant.project)])?
                        .first::<u32>(Some("total"))
                        .await?
                        .unwrap_or(0);
                    if total >= limit {
                        return http::error(
                            400,
                            "user_count_exceeded",
                            "Project registration is restricted. Contact your administrator for more information.",
                        );
                    }
                }
            }
            let identity = db
                .prepare(
                    "SELECT 1 AS present FROM platform_identity_emails WHERE project_id = ?1 AND email = ?2 LIMIT 1",
                )
                .bind_refs([&D1Type::Text(&grant.project), &D1Type::Text(&email)])?
                .first::<u8>(Some("present"))
                .await?;
            if identity.is_some() {
                return http::error(
                    409,
                    "user_email_already_exists",
                    "A user with the same email already exists in the current project.",
                );
            }
            let id = identifiers::unique()?;
            let name = body.name.as_deref().filter(|name| !name.is_empty()).unwrap_or(&email);
            if name.chars().count() > 128 || name.contains('\0') {
                return invalid_parameter("name", "Value must be at most 128 characters");
            }
            let mut profile = account_profile(
                &id,
                name,
                (!email.is_empty()).then_some(email.as_str()),
                Date::now().as_millis() as i64,
            )?;
            profile["passwordUpdate"] = json!("");
            if let Some(parsed) = validated_email {
                let metadata = match email_policy(&parsed, &settings)? {
                    Ok(data) => data,
                    Err(response) => return Ok(response),
                };
                profile.as_object_mut().expect("new profile object").extend(metadata);
            }
            if !phone.is_empty() {
                profile["phone"] = json!(phone);
                let target = contact_target(&id, "sms", phone, &stamp()?)?;
                profile["targets"].as_array_mut().expect("new profile targets").push(target);
            }
            Invitee {
                id,
                email: email.clone(),
                phone: phone.to_owned(),
                provisioning: Some(Provision { profile: profile.to_string(), policy }),
            }
        }
    };
    if !email.is_empty() && email != invitee.email && !user.is_empty() {
        return http::error(409, "user_already_exists", "Given userId and email doesn't match");
    }
    if !phone.is_empty() && phone != invitee.phone {
        let message = if user.is_empty() {
            "Given email and phone doesn't match"
        } else {
            "Given userId and phone doesn't match"
        };
        return http::error(409, "user_already_exists", message);
    }
    if !privileged {
        return invitation::create(env, db, grant, team, &id, &invitee, &roles, url).await;
    }
    let date = stamp()?;
    let nonce = identifiers::mutation_token()?;
    let roles = serde_json::to_string(&roles)?;
    let insert = db
        .prepare(format!(
            "INSERT INTO platform_memberships (project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,
                                           invited_at,joined_at,mutation_id)
         SELECT ?1, ?9, t.id, ?10, ?11, 1, ?12, ?12, ?12, ?12, ?13
         FROM platform_teams t JOIN platform_users u ON u.project_id = t.project_id AND u.id = ?10
         WHERE t.project_id = ?1 AND t.id = ?8 AND {AUTHORIZED} AND {OWNER}
           AND coalesce(u.email,'') = ?14 AND coalesce(json_extract(u.account_profile, '$.phone'),'') = ?15
         ON CONFLICT (project_id, team_id, user_id) DO UPDATE SET
            confirmed = 1, invited_at = excluded.invited_at, joined_at = excluded.joined_at,
            updated_at = excluded.updated_at, invite_digest = NULL, mutation_id = excluded.mutation_id
         WHERE platform_memberships.confirmed = 0
         ON CONFLICT DO NOTHING RETURNING id",
        ))
        .bind_refs(grant.bindings().iter().chain([
            &D1Type::Text(team),
            &D1Type::Text(&id),
            &D1Type::Text(&invitee.id),
            &D1Type::Text(&roles),
            &D1Type::Text(&date),
            &D1Type::Text(&nonce),
            &D1Type::Text(&invitee.email),
            &D1Type::Text(&invitee.phone),
        ]))?;
    let event = db
        .prepare(format!(
        "INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
         SELECT ?1, ?2, 'teams.' || ?8 || '.memberships.' || cursor_key || '.create',
                'membership.create', 'team/' || ?8,
                json_set(response, '$.userPhone', '', '$.userAccessedAt', '', '$.mfa', json('false')), ?10
         FROM ({MODELS} WHERE m.project_id = ?1 AND m.team_id = ?8 AND m.mutation_id = ?9 AND {AUTHORIZED})",
    ))
        .bind_refs(grant.bindings().iter().chain([&D1Type::Text(team), &D1Type::Text(&nonce), &D1Type::Text(&date)]))?;
    let mut writes = Vec::new();
    invitee.prepare_account(db, grant, team, &nonce, &mut writes)?;
    let slot = writes.len();
    writes.extend([insert, event]);
    invitee.finish_account(db, grant, &nonce, &mut writes)?;
    let rows = db.batch(writes).await?;
    if let Some(row) = rows[slot].results::<Value>()?.into_iter().next()
        && let Some(member) = row["id"].as_str()
        && let Some(mut member) = model(db, grant, team, member).await?
    {
        clear_profile_fields(&mut member);
        member["userId"] = json!(invitee.id);
        return private_json(&member, 201);
    }
    let confirmed = db.prepare(
        "SELECT 1 AS present FROM platform_memberships WHERE project_id = ?1 AND team_id = ?2 AND user_id = ?3 AND confirmed = 1",
    ).bind_refs([&D1Type::Text(&grant.project), &D1Type::Text(team), &D1Type::Text(&invitee.id)])?
        .first::<u8>(Some("present")).await?.is_some();
    if confirmed {
        return http::error(409, "membership_already_confirmed", "Membership is already confirmed.");
    }
    http::error(
        409,
        "membership_already_exists",
        "Membership with the requested ID already exists. Try again with a different ID or use ID.unique() to generate a unique ID.",
    )
}

async fn change(
    request: &mut Request,
    db: &D1Database,
    grant: &Grant,
    team: &str,
    id: &str,
    delete: bool,
) -> Result<Response> {
    let roles = if delete {
        Vec::new()
    } else {
        #[derive(Deserialize)]
        struct Roles {
            roles: Vec<String>,
        }
        match input::<Roles>(request).await? {
            Ok(input) if valid_roles(&input.roles) => input.roles,
            Ok(_) => return invalid_parameter("roles", "Value must contain up to 100 valid role names"),
            Err(response) => return Ok(response),
        }
    };
    let Some(_) = model(db, grant, team, id).await? else {
        return missing(db, grant, id, delete).await;
    };
    let filter = format!("m.project_id = ?1 AND m.team_id = ?8 AND m.id = ?9 AND {AUTHORIZED}
        AND EXISTS (SELECT 1 FROM platform_teams t WHERE t.project_id = ?1 AND t.id = ?8 AND
                    ({OWNER} OR (?11 = 1 AND m.user_id = ?2)))
        AND (?1 <> 'console' OR m.confirmed = 0 OR NOT EXISTS (SELECT 1 FROM json_each(m.roles) WHERE value = 'owner')
             OR (?11 = 0 AND EXISTS (SELECT 1 FROM json_each(?10) WHERE value = 'owner'))
             OR EXISTS (SELECT 1 FROM platform_memberships g JOIN json_each(g.roles) r
                       WHERE g.project_id = ?1 AND g.team_id = ?8 AND g.id <> ?9 AND g.confirmed = 1 AND r.value = 'owner'))");
    let roles = serde_json::to_string(&roles)?;
    let fixed: Vec<_> = grant
        .bindings()
        .into_iter()
        .chain([D1Type::Text(team), D1Type::Text(id), D1Type::Text(&roles), D1Type::Integer(i32::from(delete))])
        .collect();
    let date = stamp()?;
    let nonce = identifiers::mutation_token()?;
    let event_name = if delete { "delete" } else { "update" };
    let event_filter = if delete {
        filter.clone()
    } else {
        format!("m.project_id = ?1 AND m.team_id = ?8 AND m.id = ?9 AND m.mutation_id = ?14 AND {AUTHORIZED}")
    };
    let extra = [D1Type::Text(event_name), D1Type::Text(&date), D1Type::Text(&nonce)];
    // The reference publishes the response model with the event: create and
    // update carry the membership with the write-only fields at their model
    // defaults, and delete carries the raw membership without the derived
    // team/name fields.
    let payload = if delete {
        "json_set(response, '$.teamName', '', '$.userName', '', '$.userEmail', '', '$.userPhone', '', \
         '$.userAccessedAt', '', '$.mfa', json('false'))"
    } else {
        "json_set(response, '$.userPhone', '', '$.userAccessedAt', '', '$.mfa', json('false'))"
    };
    let log = db
        .prepare(format!(
        "INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
         SELECT ?1, ?2, 'teams.' || ?8 || '.memberships.' || ?9 || '.' || ?12,
                'membership.' || ?12, 'team/' || ?8, {payload}, ?13 FROM ({MODELS} WHERE {event_filter})",
    ))
        .bind_refs(fixed.iter().chain(extra.iter().take(if delete { 2 } else { 3 })))?;
    let result = if delete {
        let remove = db
            .prepare(format!("DELETE FROM platform_memberships AS m WHERE {filter} RETURNING id"))
            .bind_refs(fixed.iter())?;
        db.batch(vec![log, remove]).await?
    } else {
        let update = db
            .prepare(format!(
                "UPDATE platform_memberships AS m SET roles = ?10, updated_at = ?12,
              mutation_id = ?13 WHERE {filter} RETURNING id, user_id"
            ))
            .bind_refs(fixed.iter().chain([&D1Type::Text(&date), &D1Type::Text(&nonce)]))?;
        db.batch(vec![update, log]).await?
    };
    let changed = result[usize::from(delete)].results::<Value>()?;
    let Some(changed) = changed.into_iter().next() else {
        return denied_change(db, grant, team, id, delete).await;
    };
    if delete {
        return Ok(Response::empty()?.with_status(204));
    }
    let mut member = model(db, grant, team, id)
        .await?
        .ok_or_else(|| worker::Error::RustError("updated membership disappeared".into()))?;
    clear_profile_fields(&mut member);
    member["userId"] = changed["user_id"].clone();
    private_json(&member, 200)
}

async fn denied_change(db: &D1Database, grant: &Grant, team: &str, id: &str, delete: bool) -> Result<Response> {
    let permitted = db
        .prepare(format!(
            "SELECT 1 AS permitted FROM platform_teams t JOIN platform_memberships m
          ON (t.project_id, t.id) = (m.project_id, m.team_id)
         WHERE t.project_id = ?1 AND t.id = ?8 AND m.id = ?9 AND {AUTHORIZED}
           AND ({OWNER} OR (?10 = 1 AND m.user_id = ?2))",
        ))
        .bind_refs(grant.bindings().iter().chain([
            &D1Type::Text(team),
            &D1Type::Text(id),
            &D1Type::Integer(i32::from(delete)),
        ]))?
        .first::<u8>(Some("permitted"))
        .await?
        .is_some();
    if permitted && grant.project == "console" {
        let code = if delete { "membership_deletion_prohibited" } else { "membership_downgrade_prohibited" };
        return http::error(400, code, "There must be at least one owner in the organization.");
    }
    if delete {
        Denial::Unauthorized.response()
    } else {
        http::error(401, "user_unauthorized", "User is not allowed to modify roles")
    }
}
