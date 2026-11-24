use chrono::DateTime;
use serde::Deserialize;
use serde_json::{Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{team_access, team_missing};
use crate::{
    access::Denial,
    account::{input_named_fields, invalid_parameter, iso},
    collections::decode_id,
    databases::valid_id,
    http, identifiers,
    project::{model::Format, private_json},
    session::SessionUser,
};

const DEFAULT_EXPIRE_SECONDS: i64 = 24 * 60 * 60;
const MAX_EXPIRE_SECONDS: i64 = 30 * 24 * 60 * 60;
const CLOCK_SKEW_SECONDS: i64 = 5 * 60;

#[derive(Clone, Copy)]
pub(crate) enum Route<'a> {
    List,
    Create,
    Get(&'a str),
    Delete(&'a str),
    UpdateStatus(&'a str),
}

impl<'a> Route<'a> {
    pub(super) fn lookup(method: &Method, tail: &'a str) -> Option<Self> {
        if tail.is_empty() {
            return match method {
                Method::Get => Some(Self::List),
                Method::Post => Some(Self::Create),
                _ => None,
            };
        }
        let tail = tail.strip_prefix('/')?;
        match (method, tail.split_once('/')) {
            (Method::Get, None) => Some(Self::Get(tail)),
            (Method::Delete, None) => Some(Self::Delete(tail)),
            (Method::Patch, Some((id, "status"))) if !id.is_empty() => Some(Self::UpdateStatus(id)),
            _ => None,
        }
    }
}

pub(super) async fn respond(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    user: &SessionUser,
    action: Route<'_>,
) -> Result<Response> {
    let team = request.headers().get("X-Appwrite-Organization")?.unwrap_or_default();
    if !valid_id(&team) {
        return team_missing();
    }
    let Some(membership) = team_access(db, user, &team).await? else {
        return team_missing();
    };
    if membership.member == 0 {
        return Denial::Unauthorized.response();
    }
    let format = Format::read(request, env)?;
    match action {
        Route::List => list(request, db, &team, membership.owner == 1).await,
        Route::Create => create(request, db, user, &team, membership.owner == 1).await,
        Route::Get(id) => get(request, db, &team, membership.owner == 1, id).await,
        Route::Delete(id) => {
            if membership.owner == 0 {
                return owner_required();
            }
            delete(db, user, &team, id).await
        }
        Route::UpdateStatus(id) => {
            if membership.owner == 0 {
                return http::error(
                    401,
                    "user_unauthorized",
                    "Claiming a project requires the owner role on the organization claiming it.",
                );
            }
            claim(request, db, user, &team, id, format).await
        }
    }
}

fn owner_required() -> Result<Response> {
    http::error(
        401,
        "user_unauthorized",
        "Transferring a project requires the owner role on the organization that owns it.",
    )
}

async fn create(
    request: &mut Request,
    db: &D1Database,
    user: &SessionUser,
    team: &str,
    owner: bool,
) -> Result<Response> {
    if !owner {
        return owner_required();
    }
    let input = match input_named_fields(request, &["projectId", "recipientId", "expire"], 16_384).await? {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    let Some(project_id) = input.get("projectId").and_then(Value::as_str).filter(|id| !id.is_empty()) else {
        return http::error(400, "general_argument_invalid", "Param \"projectId\" is not optional.");
    };
    if !valid_id(project_id) {
        return invalid_parameter("projectId", "Value is not a valid identifier");
    }
    let recipient = input.get("recipientId").and_then(Value::as_str).unwrap_or_default();
    if !recipient.is_empty() && !valid_id(recipient) {
        return invalid_parameter("recipientId", "Value is not a valid identifier");
    }
    let now = Date::now().as_millis() as i64;
    let expires_at = match input.get("expire") {
        None | Some(Value::Null) => iso(now + DEFAULT_EXPIRE_SECONDS * 1000)?,
        Some(value) => {
            let Some(millis) = value
                .as_str()
                .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
                .map(|date| date.timestamp_millis())
            else {
                return invalid_parameter("expire", "Value must be a valid date");
            };
            if millis <= now {
                return invalid_parameter("expire", "Value must be a valid date");
            }
            if millis > now + (MAX_EXPIRE_SECONDS + CLOCK_SKEW_SECONDS) * 1000 {
                return http::error(
                    400,
                    "general_argument_invalid",
                    "Expiration time must be at most 30 days from now.",
                );
            }
            iso(millis)?
        }
    };
    let Some(sequence) = team_sequence(db, team).await? else {
        return team_missing();
    };
    let project_name = db
        .prepare(
            "SELECT display_name FROM platform_projects
             WHERE id=?1 AND id<>'console'
               AND coalesce(json_extract(project_metadata,'$.status'),'active')<>'deleting'
               AND json_extract(project_metadata,'$.teamId')=?2
               AND CAST(json_extract(project_metadata,'$.teamInternalId') AS TEXT)=?3",
        )
        .bind_refs([project_id, team, &sequence].map(D1Type::Text).iter())?
        .first::<String>(Some("display_name"))
        .await?;
    let Some(project_name) = project_name else {
        return Denial::ProjectNotFound.response();
    };
    let (recipient_id, recipient_sequence, recipient_name) = if recipient.is_empty() {
        (String::new(), String::new(), String::new())
    } else {
        let Some(sequence) = team_sequence(db, recipient).await? else {
            return team_missing();
        };
        if sequence == team_sequence(db, team).await?.unwrap_or_default() {
            return http::error(400, "transfer_already_owned", "The resource already belongs to this recipient.");
        }
        let name = team_name(db, recipient).await?.unwrap_or_default();
        (recipient.to_owned(), sequence, name)
    };
    let sender_name = team_name(db, team).await?.unwrap_or_default();
    let id = identifiers::unique()?;
    let secret = identifiers::random_hex::<128>()?;
    let stamp = iso(now)?;
    let insert = db
        .prepare(
            "INSERT INTO platform_project_transfers
               (id,project_id,sender_team_id,sender_team_sequence,recipient_team_id,recipient_team_sequence,
                secret,expires_at,expires_at_ms,created_at,updated_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,CAST(unixepoch(?8)*1000 AS INTEGER),?9,?9)
             RETURNING id",
        )
        .bind_refs(
            [
                D1Type::Text(&id),
                D1Type::Text(project_id),
                D1Type::Text(team),
                D1Type::Text(&sequence),
                D1Type::Text(&recipient_id),
                D1Type::Text(&recipient_sequence),
                D1Type::Text(&secret),
                D1Type::Text(&expires_at),
                D1Type::Text(&stamp),
            ]
            .iter(),
        )?;
    let resource = format!("project/{project_id}");
    let payload = json!({"$id": id, "projectId": project_id, "teamId": recipient_id}).to_string();
    let outbox = db
        .prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT 'console',?1,'transfer.create','transfer.create',?2,?3,?4 WHERE changes()=1",
        )
        .bind_refs([user.user_id.as_str(), &resource, &payload, &stamp].map(D1Type::Text).iter())?;
    let results = db.batch(vec![insert, outbox]).await?;
    if results[0].results::<Value>()?.is_empty() {
        return http::error(409, "document_already_exists", "Document with the requested ID already exists.");
    }
    Ok(private_json(&json!({
        "$id": id, "$createdAt": stamp, "$updatedAt": stamp,
        "resourceType": "projects", "resourceId": project_id, "resourceName": project_name,
        "senderType": "teams", "senderId": team, "senderName": sender_name,
        "recipientType": "teams", "recipientId": recipient_id, "recipientName": recipient_name,
        "expire": expires_at, "secret": secret,
    }))?
    .with_status(201))
}

async fn list(request: &Request, db: &D1Database, team: &str, owner: bool) -> Result<Response> {
    let page = match Page::parse(request) {
        Ok(page) => page,
        Err(_) => return http::error(400, "general_query_invalid", "Invalid query"),
    };
    let project = request
        .url()?
        .query_pairs()
        .filter(|(name, _)| name == "projectId")
        .last()
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default();
    let Some(sequence) = team_sequence(db, team).await? else {
        return team_missing();
    };
    let filter = "t.resource_type='projects' AND t.sender_team_id=?1 AND t.sender_team_sequence=?2
                  AND (?3='' OR t.project_id=?3)";
    let total: u32 = if page.include_total {
        db.prepare(format!("SELECT count(*) AS total FROM platform_project_transfers t WHERE {filter}"))
            .bind_refs([team, sequence.as_str(), project.as_str()].map(D1Type::Text).iter())?
            .first::<u32>(Some("total"))
            .await?
            .unwrap_or(0)
    } else {
        0
    };
    let mut args: Vec<D1Type> = [team, sequence.as_str(), project.as_str()].map(D1Type::Text).into_iter().collect();
    args.push(D1Type::Integer(page.limit as i32));
    args.push(D1Type::Integer(page.offset as i32));
    let rows = db
        .prepare(format!(
            "SELECT {TRANSFER} FROM platform_project_transfers t
             LEFT JOIN platform_projects p ON p.id=t.project_id
             LEFT JOIN platform_teams s ON (s.project_id,s.id)=('console',t.sender_team_id)
             LEFT JOIN platform_teams r ON (r.project_id,r.id)=('console',t.recipient_team_id)
             WHERE {filter}
             ORDER BY t.created_at {},t.rowid {} LIMIT ?4 OFFSET ?5",
            if page.ascending { "ASC" } else { "DESC" },
            if page.ascending { "ASC" } else { "DESC" }
        ))
        .bind_refs(args.iter())?
        .all()
        .await?
        .results::<TransferRow>()?;
    let transfers = rows.into_iter().map(|row| row.view(if owner { &row.secret } else { "" })).collect::<Vec<_>>();
    private_json(&json!({"total": total, "transfers": transfers}))
}

async fn get(request: &Request, db: &D1Database, team: &str, owner: bool, raw: &str) -> Result<Response> {
    let Some(id) = decode_id(raw) else {
        return transfer_missing();
    };
    let Some(row) = load(db, &id).await? else {
        return transfer_missing();
    };
    let secret = request
        .url()?
        .query_pairs()
        .filter(|(name, _)| name == "secret")
        .last()
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default();
    let sender = row.sender_team_id == team;
    if !sender {
        if secret.is_empty() {
            return transfer_missing();
        }
        if !constant_time_eq(row.secret.as_bytes(), secret.as_bytes()) {
            return transfer_invalid_secret();
        }
        if row.expires_at_ms < Date::now().as_millis() as i64 {
            return transfer_expired();
        }
    }
    if row.project_present(db).await?.is_none() {
        return transfer_missing();
    }
    let reveal = sender && owner;
    private_json(&row.view(if reveal { &row.secret } else { "" }))
}

async fn delete(db: &D1Database, user: &SessionUser, team: &str, raw: &str) -> Result<Response> {
    let Some(id) = decode_id(raw) else {
        return transfer_missing();
    };
    let Some(sequence) = team_sequence(db, team).await? else {
        return team_missing();
    };
    let stamp = iso(Date::now().as_millis() as i64)?;
    let delete = db
        .prepare(
            "DELETE FROM platform_project_transfers
             WHERE id=?1 AND resource_type='projects' AND sender_team_id=?2 AND sender_team_sequence=?3
             RETURNING project_id",
        )
        .bind_refs([id.as_ref(), team, &sequence].map(D1Type::Text).iter())?;
    let resource = format!("transfer/{id}");
    let outbox = db
        .prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT 'console',?1,'transfer.delete','transfer.delete',?2,?3,?4 WHERE changes()=1",
        )
        .bind_refs(
            [user.user_id.as_str(), &resource, &json!({"$id": id}).to_string(), &stamp].map(D1Type::Text).iter(),
        )?;
    let results = db.batch(vec![delete, outbox]).await?;
    if results[0].results::<Value>()?.is_empty() {
        return transfer_missing();
    }
    Ok(Response::empty()?.with_status(204))
}

async fn claim(
    request: &mut Request,
    db: &D1Database,
    user: &SessionUser,
    team: &str,
    raw: &str,
    format: Format,
) -> Result<Response> {
    let Some(id) = decode_id(raw) else {
        return transfer_missing();
    };
    let input = match input_named_fields(request, &["secret"], 16_384).await? {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    let Some(secret) = input.get("secret").and_then(Value::as_str) else {
        return http::error(400, "general_argument_invalid", "Param \"secret\" is not optional.");
    };
    let Some(row) = load(db, &id).await? else {
        return transfer_missing();
    };
    if !constant_time_eq(row.secret.as_bytes(), secret.as_bytes()) {
        return transfer_invalid_secret();
    }
    if row.expires_at_ms < Date::now().as_millis() as i64 {
        return transfer_expired();
    }
    let Some(destination_sequence) = team_sequence(db, team).await? else {
        return team_missing();
    };
    if !row.recipient_team_sequence.is_empty() && row.recipient_team_sequence != destination_sequence {
        return http::error(403, "transfer_recipient_mismatch", "The transfer can only be claimed by its recipient.");
    }
    if row.sender_team_sequence == destination_sequence {
        return http::error(400, "transfer_already_owned", "The resource already belongs to this recipient.");
    }
    if row.project_present(db).await?.is_none() {
        return transfer_missing();
    }
    let stamp = iso(Date::now().as_millis() as i64)?;
    let permissions = json!(super::write::permissions(team, &row.project_id)).to_string();
    let update = db
        .prepare(
            "UPDATE platform_projects AS p SET
               project_metadata=json_set(p.project_metadata,'$.teamId',?3,'$.teamInternalId',?4,
                 '$.\"$permissions\"',json(?5),'$.\"$updatedAt\"',?6)
             WHERE p.id=?1
               AND CAST(json_extract(p.project_metadata,'$.teamInternalId') AS TEXT)=?2
               AND EXISTS (SELECT 1 FROM platform_project_transfers
                 WHERE id=?7 AND secret=?8 AND resource_type='projects'
                   AND expires_at_ms>=CAST(unixepoch('subsec')*1000 AS INTEGER))
             RETURNING id,display_name,auth_policy,services,project_metadata,
               rest_enabled,graphql_enabled,account_enabled,locale_enabled",
        )
        .bind_refs(
            [
                D1Type::Text(&row.project_id),
                D1Type::Text(&row.sender_team_sequence),
                D1Type::Text(team),
                D1Type::Text(&destination_sequence),
                D1Type::Text(&permissions),
                D1Type::Text(&stamp),
                D1Type::Text(&id),
                D1Type::Text(secret),
            ]
            .iter(),
        )?;
    let event = format!("projects.{}.update.team", row.project_id);
    let resource = format!("project/{}", row.project_id);
    let payload = json!({"$id": row.project_id, "teamId": team}).to_string();
    let outbox = db
        .prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT 'console',?1,?2,'transfer.update',?3,?4,?5 WHERE changes()=1",
        )
        .bind_refs([user.user_id.as_str(), &event, &resource, &payload, &stamp].map(D1Type::Text).iter())?;
    let delete = db
        .prepare("DELETE FROM platform_project_transfers WHERE id=?1 AND changes()=1 RETURNING id")
        .bind_refs([&D1Type::Text(&id)])?;
    let siblings = db
        .prepare("DELETE FROM platform_project_transfers WHERE project_id=?1 AND changes()=1 RETURNING id")
        .bind_refs([&D1Type::Text(&row.project_id)])?;
    let results = db.batch(vec![update, outbox, delete, siblings]).await?;
    match results[0].results::<crate::project::Project>()?.into_iter().next() {
        Some(project) => {
            let auth = serde_json::from_str(&project.auth_policy)?;
            let mut model = project.view(&auth)?;
            format.shape(&mut model);
            private_json(&model)
        }
        None => transfer_missing(),
    }
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter().zip(right).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

fn transfer_missing() -> Result<Response> {
    http::error(404, "transfer_not_found", "Transfer with the requested ID could not be found.")
}

fn transfer_invalid_secret() -> Result<Response> {
    http::error(
        401,
        "transfer_invalid_secret",
        "The transfer secret is invalid. Please ask the sender for a new transfer link.",
    )
}

fn transfer_expired() -> Result<Response> {
    http::error(410, "transfer_expired", "The transfer has expired. Please ask the sender for a new transfer link.")
}

async fn team_name(db: &D1Database, team: &str) -> Result<Option<String>> {
    db.prepare("SELECT name FROM platform_teams WHERE (project_id,id)=('console',?1)")
        .bind_refs([&D1Type::Text(team)])?
        .first::<String>(Some("name"))
        .await
}

async fn team_sequence(db: &D1Database, team: &str) -> Result<Option<String>> {
    db.prepare(
        "SELECT CAST(source_sequence AS TEXT) AS sequence FROM platform_teams
         WHERE (project_id,id)=('console',?1)",
    )
    .bind_refs([&D1Type::Text(team)])?
    .first::<String>(Some("sequence"))
    .await
}

const TRANSFER: &str = "t.id,t.resource_type,t.project_id,t.sender_team_id,t.sender_team_sequence,
    t.recipient_team_id,t.recipient_team_sequence,t.secret,t.expires_at,t.expires_at_ms,
    t.created_at,t.updated_at,p.display_name AS resource_name,s.name AS sender_name,
    r.name AS recipient_name";

#[derive(Deserialize)]
struct TransferRow {
    id: String,
    resource_type: String,
    project_id: String,
    sender_team_id: String,
    sender_team_sequence: String,
    recipient_team_id: String,
    recipient_team_sequence: String,
    secret: String,
    expires_at: String,
    expires_at_ms: i64,
    created_at: String,
    updated_at: String,
    resource_name: Option<String>,
    sender_name: Option<String>,
    recipient_name: Option<String>,
}

impl TransferRow {
    fn view(&self, secret: &str) -> Value {
        json!({
            "$id": self.id,
            "$createdAt": self.created_at,
            "$updatedAt": self.updated_at,
            "resourceType": self.resource_type,
            "resourceId": self.project_id,
            "resourceName": self.resource_name.as_deref().unwrap_or_default(),
            "senderType": "teams",
            "senderId": self.sender_team_id,
            "senderName": self.sender_name.as_deref().unwrap_or_default(),
            "recipientType": "teams",
            "recipientId": self.recipient_team_id,
            "recipientName": self.recipient_name.as_deref().unwrap_or_default(),
            "expire": self.expires_at,
            "secret": secret,
        })
    }

    async fn project_present(&self, db: &D1Database) -> Result<Option<String>> {
        db.prepare(
            "SELECT display_name FROM platform_projects
             WHERE id=?1 AND id<>'console'
               AND coalesce(json_extract(project_metadata,'$.status'),'active')<>'deleting'
               AND CAST(json_extract(project_metadata,'$.teamInternalId') AS TEXT)=?2",
        )
        .bind_refs([&D1Type::Text(&self.project_id), &D1Type::Text(&self.sender_team_sequence)])?
        .first::<String>(Some("display_name"))
        .await
    }
}

async fn load(db: &D1Database, id: &str) -> Result<Option<TransferRow>> {
    db.prepare(format!(
        "SELECT {TRANSFER} FROM platform_project_transfers t
         LEFT JOIN platform_projects p ON p.id=t.project_id
         LEFT JOIN platform_teams s ON (s.project_id,s.id)=('console',t.sender_team_id)
         LEFT JOIN platform_teams r ON (r.project_id,r.id)=('console',t.recipient_team_id)
         WHERE t.id=?1 AND t.resource_type='projects'"
    ))
    .bind_refs([&D1Type::Text(id)])?
    .first(None)
    .await
}

struct Page {
    limit: usize,
    offset: usize,
    include_total: bool,
    ascending: bool,
}

impl Page {
    fn parse(request: &Request) -> std::result::Result<Self, ()> {
        let url = request.url().map_err(|_| ())?;
        let mut page = Self { limit: 25, offset: 0, include_total: true, ascending: false };
        let mut queries = 0;
        for (key, value) in url.query_pairs() {
            match key.as_ref() {
                "total" => {
                    page.include_total = match value.as_ref() {
                        "true" | "1" => true,
                        "false" | "0" => false,
                        _ => return Err(()),
                    };
                }
                name if name == "queries" || (name.starts_with("queries[") && name.ends_with(']')) => {
                    queries += 1;
                    if queries > 100 || value.len() > 4096 {
                        return Err(());
                    }
                    let query: Wire = serde_json::from_str(&value).map_err(|_| ())?;
                    match query.method.as_str() {
                        "limit" => page.limit = query.integer(1)?,
                        "offset" => page.offset = query.integer(0)?,
                        "orderAsc" if query.attribute.as_deref() == Some("$createdAt") => page.ascending = true,
                        "orderDesc" if query.attribute.as_deref() == Some("$createdAt") => page.ascending = false,
                        _ => return Err(()),
                    }
                }
                _ => (),
            }
        }
        Ok(page)
    }
}

#[derive(Deserialize)]
struct Wire {
    method: String,
    #[serde(default)]
    values: Vec<Value>,
    #[serde(default)]
    attribute: Option<String>,
}

impl Wire {
    fn integer(&self, default: i64) -> std::result::Result<usize, ()> {
        match self.values.first() {
            None => usize::try_from(default).map_err(|_| ()),
            Some(value) => {
                let value = value.as_i64().or_else(|| value.as_str().and_then(|value| value.parse().ok())).ok_or(())?;
                usize::try_from(value).map_err(|_| ())
            }
        }
    }
}
