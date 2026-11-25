use serde::Deserialize;
use serde_json::{Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{GRANTED, Grant, private_json, site_logs::public_headers};
use crate::{
    access::{self, Access, Denial, Scope},
    account::{invalid_parameter, iso},
    catalog_page::{self, Page},
    collections::decode_id,
    compute_runtime::Deployment,
    database_queries::Catalog,
    http, origin, permissions,
};

#[derive(Clone, Copy)]
pub(crate) enum Route<'a> {
    Create(&'a str),
    List(&'a str),
    Get(&'a str, &'a str),
    Delete(&'a str, &'a str),
}

impl<'a> Route<'a> {
    pub fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        let (function, tail) = path.strip_prefix("/v1/functions/")?.split_once('/')?;
        if function.is_empty() {
            return None;
        }
        if tail == "executions" {
            return match method {
                Method::Post => Some(Self::Create(function)),
                Method::Get => Some(Self::List(function)),
                _ => None,
            };
        }
        let id = tail.strip_prefix("executions/").filter(|id| !id.is_empty() && !id.contains('/'))?;
        match method {
            Method::Get => Some(Self::Get(function, id)),
            Method::Delete => Some(Self::Delete(function, id)),
            _ => None,
        }
    }

    pub fn scope(self) -> Scope {
        match self {
            Self::List(_) | Self::Get(_, _) => Scope::ExecutionsRead,
            Self::Create(_) | Self::Delete(_, _) => Scope::ExecutionsWrite,
        }
    }

    pub(super) async fn respond_project(
        self,
        request: &mut Request,
        env: &Env,
        db: &D1Database,
        target: &str,
    ) -> Result<Response> {
        let (scope, actor, proof, privileged) =
            match access::require_project(request, env, self.scope(), target).await? {
                Access::Denied(denial) => return denial.response(),
                Access::Granted { key_digest: Some(key), .. } => {
                    (self.scope(), String::new(), json!({"key":key}).to_string(), true)
                }
                Access::Granted { session: Some(user), .. } => {
                    let roles = permissions::caller_roles(Some(&user))?;
                    let reads = roles.iter().map(|role| permissions::format("read", role)).collect::<Vec<_>>();
                    (
                        self.scope(),
                        user.user_id.clone(),
                        json!({
                            "member":user.user_id,"session":user.session_id,"digest":user.digest,
                        "jwtExpires":user.jwt_expires_at_ms,"reads":reads,"roles":roles
                        })
                        .to_string(),
                        false,
                    )
                }
                Access::Granted { .. } if matches!(self, Self::Create(_)) => {
                    (self.scope(), String::new(), json!({"guest":true,"roles":["any","guests"]}).to_string(), false)
                }
                Access::Granted { .. } => return missing(),
            };
        let grant =
            Grant { project: target, actor: &actor, proof: &proof, scope, has_jwt: false, names: None, trusted: false };
        self.respond(request, env, db, &grant, privileged).await
    }

    pub(super) async fn respond_admin(
        self,
        request: &mut Request,
        env: &Env,
        db: &D1Database,
        grant: &Grant<'_>,
    ) -> Result<Response> {
        let Some(project) = grant.read(db).await? else {
            return grant.denied(db).await;
        };
        if project.rest_enabled == 0 {
            return Denial::ApiDisabled.response();
        }
        if serde_json::from_str::<Value>(&project.services)?["functions"] == false {
            return Denial::ServiceDisabled.response();
        }
        self.respond(request, env, db, grant, true).await
    }

    async fn respond(
        self,
        request: &mut Request,
        env: &Env,
        db: &D1Database,
        grant: &Grant<'_>,
        privileged: bool,
    ) -> Result<Response> {
        if let Self::Create(function) = self {
            return create::respond(request, env, db, grant, function, privileged).await;
        }
        let (raw_function, raw_id) = match self {
            Self::Create(_) => unreachable!(),
            Self::List(function) => (function, None),
            Self::Get(function, id) | Self::Delete(function, id) => (function, Some(id)),
        };
        let Some(function) = decode_id(raw_function) else {
            return invalid_parameter("functionId", "Value is not a valid identifier");
        };
        let id = match raw_id.map(decode_id) {
            Some(None) => return invalid_parameter("executionId", "Value is not a valid identifier"),
            Some(Some(id)) => Some(id),
            None => None,
        };
        let deleting = matches!(self, Self::Delete(_, _));
        let Some(parent) = db.prepare(
            "SELECT source_sequence,enabled FROM platform_compute_resources WHERE project_id=?1 AND kind='function' AND id=?2"
        ).bind_refs([grant.project,function.as_ref()].map(D1Type::Text).iter())?
            .first::<Function>(None).await?
            .filter(|parent| privileged || deleting || parent.enabled == 1) else {
            return http::error(404, "function_not_found", "Function with the requested ID could not be found.");
        };
        let scopes = grant.scopes()?;
        let scope = [grant.project, grant.proof, &scopes, function.as_ref(), &parent.source_sequence];
        let enabled = if deleting { "" } else { "p.enabled=1 AND " };
        let audience = format!("({GRANTED} OR ({enabled}{OWNED} AND {MEMBER_ACTIVE}))");
        match (self, id) {
            (Self::List(_), None) => list(request, db, &scope, &audience).await,
            (Self::Get(_, _), Some(id)) => get(db, &scope, &audience, &id).await,
            (Self::Delete(_, _), Some(id)) => remove(env, db, grant, &scope, &audience, &id).await,
            _ => unreachable!("execution route and ID are matched together"),
        }
    }
}

#[derive(Deserialize)]
struct Function {
    source_sequence: String,
    enabled: u8,
}

const PARENT: &str = "platform_compute_resources p ON (p.project_id,p.kind,p.id,p.source_sequence)=
    (l.project_id,'function',l.function_id,l.function_sequence)";
const MEMBER_ACTIVE: &str = "EXISTS (
      SELECT 1 FROM platform_users u JOIN platform_projects p2 ON p2.id=u.project_id
      WHERE u.project_id=?1 AND u.id=json_extract(?2,'$.member')
        AND u.enabled=1 AND u.password_reset_required=0 AND p2.rest_enabled=1
        AND coalesce(json_extract(p2.services,'$.functions')<>0,1)
        AND (json_extract(?2,'$.jwtExpires') IS NULL OR unixepoch('subsec')*1000<json_extract(?2,'$.jwtExpires'))
        AND ((json_extract(?2,'$.session')='' AND json_extract(?2,'$.jwtExpires') IS NOT NULL) OR EXISTS (
          SELECT 1 FROM platform_sessions s
          WHERE (s.project_id,s.user_id,s.id,s.secret_digest) =
                 (u.project_id,u.id,json_extract(?2,'$.session'),json_extract(?2,'$.digest'))
            AND s.expires_at_ms>=unixepoch('subsec')*1000 AND s.factors>=u.minimum_factors
            AND (p2.sessions_invalidated_at_ms IS NULL OR s.created_at_ms>p2.sessions_invalidated_at_ms)
        ))
    )";
const OWNED: &str = "EXISTS (
      SELECT 1 FROM json_each(l.response,'$.\"$permissions\"') permission
      JOIN json_each(?2,'$.reads') role ON role.value=permission.value
    )";
const MASKED: &str = "CASE WHEN json_extract(?2,'$.member') IS NULL THEN l.response
    ELSE json_set(l.response,'$.logs','','$.errors','') END";
const TIMED_OUT: &str = "json_extract(l.response,'$.status') IN ('waiting','processing')
    AND unixepoch('subsec')*1000-coalesce(
        (SELECT j.started_at_ms FROM platform_function_jobs j
         WHERE (j.project_id,j.execution_id)=(l.project_id,l.id)),l.created_at_ms
    )>=p.request_timeout_seconds*1000";
const EXACT: &str = "l.project_id=?1 AND l.function_id=?4 AND l.function_sequence=?5";
/// What the queue consumer records when the invocation exceeds the resource timeout.
/// The read-side projection uses the same fields so a timed-out row reads the same
/// before and after the worker writes its result.
const TIMEOUT_ERROR: &str = "Asynchronous function execution timed out.";

async fn list(request: &Request, db: &D1Database, scope: &[&str], audience: &str) -> Result<Response> {
    let source = format!(
        "SELECT l.id AS cursor_key,l.source_order AS sequence,
                CASE WHEN {TIMED_OUT}
                     THEN json_set(({MASKED}),'$._fullboardTimedOut',1,'$.status','failed',
                                   '$.responseStatusCode',500,'$.errors','{TIMEOUT_ERROR}')
                     ELSE json_set(({MASKED}),'$._fullboardTimedOut',0) END AS response,1 AS eligible
         FROM platform_function_executions l JOIN {PARENT} WHERE {EXACT} AND {audience}"
    );
    match catalog_page::read(request, db, Catalog::FunctionExecutions, &source, scope, "Execution").await? {
        Page::Rows { total, documents } => private_json(&json!({"total":total,"executions":documents})),
        Page::Rejected(response) => Ok(response),
    }
}

async fn get(db: &D1Database, scope: &[&str], audience: &str, id: &str) -> Result<Response> {
    let document = db
        .prepare(format!(
            "SELECT CASE WHEN {TIMED_OUT}
                     THEN json_set(({MASKED}),'$.status','failed','$.responseStatusCode',500,
                                   '$.errors','{TIMEOUT_ERROR}') ELSE ({MASKED}) END AS response
         FROM platform_function_executions l JOIN {PARENT} WHERE {EXACT} AND {audience} AND l.id=?6"
        ))
        .bind_refs(scope.iter().copied().chain([id]).map(D1Type::Text).collect::<Vec<_>>().iter())?
        .first::<String>(Some("response"))
        .await?;
    match document {
        Some(document) => private_json(&serde_json::from_str(&document)?),
        None => missing(),
    }
}

async fn remove(
    env: &Env,
    db: &D1Database,
    grant: &Grant<'_>,
    scope: &[&str],
    audience: &str,
    id: &str,
) -> Result<Response> {
    let event = format!("functions.{}.executions.{id}.delete", scope[3]);
    let stamp = iso(Date::now().as_millis() as i64)?;
    let stage = db
        .prepare(format!(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT ?1,?7,?8,'executions.delete','function/'||?4,l.response,?9
         FROM platform_function_executions l JOIN {PARENT}
         WHERE {EXACT} AND l.id=?6 AND {audience}
           AND (json_extract(l.response,'$.status') IN ('completed','failed') OR
                (json_extract(l.response,'$.status')='scheduled' AND EXISTS(
                    SELECT 1 FROM platform_function_jobs j WHERE (j.project_id,j.execution_id)=(l.project_id,l.id)
                      AND j.started_at_ms IS NULL
                )) OR ({TIMED_OUT} AND NOT EXISTS (
                    SELECT 1 FROM platform_function_jobs j WHERE (j.project_id,j.execution_id)=(l.project_id,l.id)
                )))"
        ))
        .bind_refs(
            scope.iter().copied().chain([id, grant.actor, &event, &stamp]).map(D1Type::Text).collect::<Vec<_>>().iter(),
        )?;
    let delete = db
        .prepare(
            "DELETE FROM platform_function_executions WHERE project_id=?1 AND function_id=?2
           AND function_sequence=?3 AND id=?4 AND changes()=1 RETURNING id",
        )
        .bind_refs([scope[0], scope[3], scope[4], id].map(D1Type::Text).iter())?;
    // A scheduled execution with a job that never started has no queue message
    // yet; remove the job too so the scheduler does not announce a deleted row.
    let cancel = db
        .prepare("DELETE FROM platform_function_jobs WHERE project_id=?1 AND execution_id=?2 AND changes()=1")
        .bind_refs([scope[0], id].map(D1Type::Text).iter())?;
    let result = db.batch(vec![stage, delete, cancel]).await?;
    if result[1].results::<Value>()?.is_empty() {
        let present = db
            .prepare(format!(
                "SELECT 1 AS present FROM platform_function_executions l JOIN {PARENT}
             WHERE {EXACT} AND l.id=?6 AND {audience}"
            ))
            .bind_refs(scope.iter().copied().chain([id]).map(D1Type::Text).collect::<Vec<_>>().iter())?
            .first::<u8>(Some("present"))
            .await?
            .is_some();
        if present {
            return http::error(
                400,
                "execution_in_progress",
                "Can't delete ongoing execution. Please wait for execution to finish before deleting it.",
            );
        }
        return missing();
    }
    jobs::cleanup_input(env, grant.project, id).await;
    Ok(Response::empty()?.with_status(204))
}

fn missing() -> Result<Response> {
    http::error(404, "execution_not_found", "Execution with the requested ID could not be found.")
}

pub(crate) async fn append_domain(
    db: &D1Database,
    deployment: &Deployment<'_>,
    id: &str,
    request: &Request,
    response: &Response,
    started: u64,
) -> Result<bool> {
    let url = request.url()?;
    let path = url.query().map_or_else(|| url.path().to_owned(), |query| format!("{}?{query}", url.path()));
    let now = Date::now().as_millis();
    let stamp = chrono::DateTime::from_timestamp_millis(now as i64)
        .ok_or_else(|| worker::Error::RustError("invalid execution time".into()))?
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, false);
    let status = response.status_code();
    let document = json!({
        "$id":id, "$createdAt":stamp, "$updatedAt":stamp, "$permissions":[],
        "resourceId":deployment.resource,"resourceType":"functions","deploymentId":deployment.id,"trigger":"http",
        "status":if status >= 500 {"failed"} else {"completed"},
        "requestMethod":request.method().to_string(),"requestPath":path,
        "requestHeaders":public_headers(request.headers(), &["content-type","agent","content-length","host"]),
        "responseStatusCode":status,"responseBody":"",
        "responseHeaders":public_headers(response.headers(), &["content-type","content-length"]),
        "logs":"","errors":"","duration":now.saturating_sub(started) as f64 / 1000.0,"scheduledAt":null
    })
    .to_string();
    Ok(db.prepare(
        "INSERT INTO platform_function_executions(project_id,function_id,function_sequence,id,created_at_ms,source_order,response)
         SELECT project_id,id,source_sequence,?4,?5,?5*1000,?6 FROM platform_compute_resources
         WHERE project_id=?1 AND kind='function' AND id=?2 AND source_sequence=?3 RETURNING id"
    ).bind_refs([
        D1Type::Text(deployment.project),D1Type::Text(deployment.resource),D1Type::Text(deployment.resource_sequence),
        D1Type::Text(id),D1Type::Real(now as f64),D1Type::Text(&document)
    ].iter())?.first::<String>(Some("id")).await?.is_some())
}

pub(crate) async fn prune(env: &Env) -> Result<()> {
    let seconds = origin::variable(env, "_APP_MAINTENANCE_RETENTION_EXECUTION")
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(1_209_600);
    let cutoff = (Date::now().as_millis() as i64).saturating_sub(i64::from(seconds) * 1000);
    env.d1("PLATFORM")?
        .prepare("DELETE FROM platform_function_executions WHERE sequence IN (
          SELECT e.sequence FROM platform_function_executions e WHERE e.created_at_ms<=?1
            AND NOT EXISTS (SELECT 1 FROM platform_function_jobs j WHERE (j.project_id,j.execution_id)=(e.project_id,e.id))
          ORDER BY e.created_at_ms,e.sequence LIMIT 1000
        )")
        .bind_refs([&D1Type::Real(cutoff as f64)])?
        .run()
        .await?;
    Ok(())
}
mod create;
pub(crate) mod event_dispatch;
pub(crate) mod jobs;
pub(crate) mod recurring;
