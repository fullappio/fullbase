pub(crate) mod dispatch;
pub(crate) mod messages;
pub(crate) mod providers;
mod subscribers;
pub(crate) mod targets;
mod topics;

use serde_json::{Map, Value, json};
use worker::{
    Env, Method, Request, Response, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use crate::{
    access::{self, Access, Denial, Scope},
    catalog_page::Page,
    http, identifiers, project,
};

const AUTHORIZED: &str = r#"EXISTS (
    SELECT 1 FROM platform_users u JOIN platform_projects p ON p.id=u.project_id
    WHERE (u.project_id,u.id)=(?1,json_extract(?2,'$.member'))
      AND p.rest_enabled=1
      AND CASE WHEN json_extract(?2,'$.account')=1 THEN p.account_enabled
               ELSE coalesce(json_extract(p.services,'$.messaging'),1) END<>0
      AND u.enabled=1 AND u.password_reset_required=0
      AND coalesce(json_extract(?2,'$.jwtExpiry'),9223372036854775807)>CAST(unixepoch('subsec')*1000 AS INTEGER)
      AND (
        (json_extract(?2,'$.memberSession')='' AND json_extract(?2,'$.jwtExpiry') IS NOT NULL)
        OR EXISTS (
          SELECT 1 FROM platform_sessions s
          WHERE (s.project_id,s.user_id,s.id,s.secret_digest)=
                (u.project_id,u.id,json_extract(?2,'$.memberSession'),json_extract(?2,'$.memberDigest'))
            AND s.expires_at_ms>=CAST(unixepoch('subsec')*1000 AS INTEGER) AND s.factors>=u.minimum_factors
            AND (p.sessions_invalidated_at_ms IS NULL OR s.created_at_ms>p.sessions_invalidated_at_ms)
        )
      )
)"#;

#[derive(Clone, Copy)]
pub(crate) enum Route<'a> {
    Topics,
    CreateTopic,
    Topic(&'a str),
    UpdateTopic(&'a str),
    DeleteTopic(&'a str),
    Subscribers(&'a str),
    CreateSubscriber(&'a str),
    Subscriber(&'a str, &'a str),
    DeleteSubscriber(&'a str, &'a str),
}

impl<'a> Route<'a> {
    pub fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        let path = path.strip_prefix("/v1/messaging/topics")?;
        if path.is_empty() {
            return match method {
                Method::Get => Some(Self::Topics),
                Method::Post => Some(Self::CreateTopic),
                _ => None,
            };
        }
        let mut parts = path.strip_prefix('/')?.split('/');
        let topic = parts.next().filter(|part| !part.is_empty())?;
        match (method, parts.next(), parts.next(), parts.next()) {
            (Method::Get, None, None, None) => Some(Self::Topic(topic)),
            (Method::Patch, None, None, None) => Some(Self::UpdateTopic(topic)),
            (Method::Delete, None, None, None) => Some(Self::DeleteTopic(topic)),
            (Method::Get, Some("subscribers"), None, None) => Some(Self::Subscribers(topic)),
            (Method::Post, Some("subscribers"), None, None) => Some(Self::CreateSubscriber(topic)),
            (Method::Get, Some("subscribers"), Some(id), None) if !id.is_empty() => Some(Self::Subscriber(topic, id)),
            (Method::Delete, Some("subscribers"), Some(id), None) if !id.is_empty() => {
                Some(Self::DeleteSubscriber(topic, id))
            }
            _ => None,
        }
    }

    pub async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        let scope = match self {
            Self::Topics | Self::Topic(_) => Scope::TopicsRead,
            Self::CreateTopic | Self::UpdateTopic(_) | Self::DeleteTopic(_) => Scope::TopicsWrite,
            Self::Subscribers(_) | Self::Subscriber(..) => Scope::SubscribersRead,
            Self::CreateSubscriber(_) | Self::DeleteSubscriber(..) => Scope::SubscribersWrite,
        };
        let db = env.d1("PLATFORM")?;
        let grant = match Grant::authenticate(request, env, &db, scope).await? {
            Ok(grant) => grant,
            Err(denial) => return denial.response(),
        };
        match self {
            Self::Topics | Self::Topic(_) | Self::CreateTopic | Self::UpdateTopic(_) | Self::DeleteTopic(_) => {
                topics::respond(self, request, &db, &grant).await
            }
            _ => subscribers::respond(self, request, &db, &grant).await,
        }
    }
}

struct Grant {
    project: String,
    actor: String,
    proof: String,
    scopes: String,
    member: bool,
}

impl Grant {
    async fn authenticate(
        request: &Request,
        env: &Env,
        db: &D1Database,
        scope: Scope,
    ) -> Result<std::result::Result<Self, Denial>> {
        let project = access::request_project(request)?;
        let scopes = serde_json::to_string(scope.names())?;
        let account = matches!(scope, Scope::TargetsWrite);
        let (proof, actor, member) = if access::admin_mode(request, &project)? {
            if account {
                return Ok(Err(Denial::UnsupportedCredentials));
            }
            let (proof, actor) = match project::console_proof(request, db).await? {
                Ok(proof) => proof,
                Err(denial) => return Ok(Err(denial)),
            };
            (proof, actor, false)
        } else {
            match access::require_project(request, env, scope, &project).await? {
                Access::Granted { key_digest: Some(key), .. } => (json!({"key":key}).to_string(), String::new(), false),
                Access::Granted { session: Some(user), .. } => (
                    json!({
                        "member":user.user_id, "memberSession":user.session_id, "memberDigest":user.digest,
                        "jwtExpiry":user.jwt_expires_at_ms, "account":account,
                    })
                    .to_string(),
                    user.user_id,
                    true,
                ),
                Access::Granted { .. } => return Ok(Err(Denial::Unauthorized)),
                Access::Denied(denial) => return Ok(Err(denial)),
            }
        };
        let grant = Self { project, actor, proof, scopes, member };
        if !grant.current(db).await? {
            return Ok(Err(Denial::Unauthorized));
        }
        Ok(Ok(grant))
    }

    fn gate(&self) -> &'static str {
        if self.member { AUTHORIZED } else { project::GRANTED }
    }

    fn bindings(&self) -> [D1Type<'_>; 3] {
        [&self.project, &self.proof, &self.scopes].map(|value| D1Type::Text(value))
    }

    async fn current(&self, db: &D1Database) -> Result<bool> {
        let gate = self.gate();
        // Members use the same statement shape as keys and console users.
        Ok(db
            .prepare(format!("SELECT 1 AS allowed WHERE ?3 IS NOT NULL AND ({gate})"))
            .bind_refs(self.bindings().iter())?
            .first::<i32>(Some("allowed"))
            .await?
            .is_some())
    }

    fn audit(
        &self,
        db: &D1Database,
        event: &str,
        audit: &str,
        resource: &str,
        payload_sql: &str,
        id: &str,
        stamp: &str,
    ) -> Result<D1PreparedStatement> {
        db.prepare(format!(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
            SELECT ?1,?2,?3,?4,?5,({payload_sql}),?7 WHERE changes()=1"
        ))
        .bind_refs([self.project.as_str(), &self.actor, event, audit, resource, id, stamp].map(D1Type::Text).iter())
    }

    fn ownership(&self) -> &str {
        if self.member { &self.actor } else { "" }
    }
}

#[derive(serde::Deserialize)]
struct Stored {
    response: String,
}

fn create_id(input: &Map<String, Value>, field: &str) -> Result<Option<String>> {
    let id = input.get(field).and_then(Value::as_str).unwrap_or_default();
    if id == "unique()" {
        return Ok(Some(identifiers::unique()?));
    }
    Ok(crate::databases::valid_id(id).then(|| id.to_owned()))
}

fn page(result: Page, field: &str) -> Result<Response> {
    match result {
        Page::Rows { total, documents } => json_response(&json!({"total":total,field:documents}), 200),
        Page::Rejected(response) => Ok(response),
    }
}

fn json_response(model: &Value, status: u16) -> Result<Response> {
    let mut response = http::json_response(model)?.with_status(status);
    response.headers_mut().set("Cache-Control", "private, no-store")?;
    Ok(response)
}

fn topic_missing() -> Result<Response> {
    http::error(404, "topic_not_found", "Topic with the request ID could not be found.")
}
