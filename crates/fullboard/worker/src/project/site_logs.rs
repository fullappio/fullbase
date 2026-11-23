use serde::Deserialize;
use serde_json::{Value, json};
use worker::{
    Date, Env, Headers, Method, Request, Response, Result, Url,
    d1::{D1Database, D1Type},
};

use super::{GRANTED, Grant, private_json};
use crate::{
    access::{Denial, Scope},
    account::iso,
    catalog_page::{self, Page},
    collections::decode_id,
    database_queries::Catalog,
    http, identifiers, origin,
};

pub(crate) enum Route<'a> {
    List(&'a str),
    Get(&'a str, &'a str),
    Delete(&'a str, &'a str),
}

impl<'a> Route<'a> {
    pub fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        let (site, suffix) = path.strip_prefix("/v1/sites/")?.split_once('/')?;
        if site.is_empty() {
            return None;
        }
        if *method == Method::Get && suffix == "logs" {
            return Some(Self::List(site));
        }
        let log = suffix.strip_prefix("logs/").filter(|id| !id.is_empty() && !id.contains('/'))?;
        match method {
            Method::Get => Some(Self::Get(site, log)),
            Method::Delete => Some(Self::Delete(site, log)),
            _ => None,
        }
    }

    pub fn scope(&self) -> Scope {
        match self {
            Self::List(_) | Self::Get(_, _) => Scope::SiteLogsRead,
            Self::Delete(_, _) => Scope::SiteLogsWrite,
        }
    }

    pub(super) async fn respond(self, request: &Request, db: &D1Database, grant: &Grant<'_>) -> Result<Response> {
        let Some(project) = grant.read(db).await? else {
            return grant.denied(db).await;
        };
        if project.rest_enabled == 0 {
            return Denial::ApiDisabled.response();
        }
        if serde_json::from_str::<Value>(&project.services)?["sites"] == false {
            return Denial::ServiceDisabled.response();
        }
        let (raw_site, log, delete) = match self {
            Self::List(site) => (site, None, false),
            Self::Get(site, log) => (site, Some(log), false),
            Self::Delete(site, log) => (site, Some(log), true),
        };
        let Some(site) = decode_id(raw_site) else {
            return invalid_id("siteId");
        };
        let log = match log.map(decode_id) {
            Some(None) => return invalid_id("logId"),
            Some(Some(log)) => Some(log),
            None => None,
        };
        let Some(parent) = db
            .prepare("SELECT source_sequence,enabled FROM platform_compute_resources WHERE project_id=?1 AND kind='site' AND id=?2")
            .bind_refs([grant.project, site.as_ref()].map(D1Type::Text).iter())?
            .first::<Parent>(None).await?
            .filter(|parent| parent.enabled != 0 || delete) else {
                return http::error(404, "site_not_found", "Site with the requested ID could not be found.");
        };
        let scopes = grant.scopes()?;
        let scope = [grant.project, grant.proof, &scopes, site.as_ref(), &parent.source_sequence];
        match log {
            Some(log) if delete => remove(db, grant, &scope, &log).await,
            Some(log) => get(db, &scope, &log).await,
            None => list(request, db, &scope).await,
        }
    }
}

#[derive(Deserialize)]
struct Parent {
    source_sequence: String,
    enabled: u8,
}

const PARENT: &str = "platform_compute_resources p ON (p.project_id,p.kind,p.id,p.source_sequence)=
    (l.project_id,'site',l.site_id,l.site_sequence)";
const MASKED: &str = "CASE WHEN json_type(?2,'$.key') IS NOT NULL THEN l.response
    ELSE json_set(l.response,'$.logs','','$.errors','') END";
const TIMED_OUT: &str = "json_extract(l.response,'$.status') IN ('waiting','processing')
    AND unixepoch('subsec')*1000-l.created_at_ms>=p.request_timeout_seconds*1000";

async fn list(request: &Request, db: &D1Database, scope: &[&str]) -> Result<Response> {
    let source = format!(
        "SELECT l.id AS cursor_key,l.source_order AS sequence,
                json_set(({MASKED}),'$._fullboardTimedOut',({TIMED_OUT})) AS response,1 AS eligible
         FROM platform_site_logs l JOIN {PARENT} AND p.enabled=1
         WHERE l.project_id=?1 AND l.site_id=?4 AND l.site_sequence=?5 AND {GRANTED}"
    );
    match catalog_page::read(request, db, Catalog::SiteLogs, &source, scope, "Log").await? {
        Page::Rows { total, documents } => private_json(&json!({"total":total,"executions":documents})),
        Page::Rejected(response) => Ok(response),
    }
}

async fn get(db: &D1Database, scope: &[&str], log: &str) -> Result<Response> {
    let document = db
        .prepare(format!(
            "SELECT CASE WHEN {TIMED_OUT}
                     THEN json_set(({MASKED}),'$.status','failed') ELSE ({MASKED}) END AS response
         FROM platform_site_logs l JOIN {PARENT} AND p.enabled=1
         WHERE l.project_id=?1 AND l.site_id=?4 AND l.site_sequence=?5 AND {GRANTED} AND l.id=?6"
        ))
        .bind_refs(scope.iter().copied().chain([log]).map(D1Type::Text).collect::<Vec<_>>().iter())?
        .first::<String>(Some("response"))
        .await?;
    match document {
        Some(document) => private_json(&serde_json::from_str(&document)?),
        None => log_not_found(),
    }
}

async fn remove(db: &D1Database, grant: &Grant<'_>, scope: &[&str], log: &str) -> Result<Response> {
    let event = format!("sites.{}.logs.{log}.delete", scope[3]);
    let audit = format!("site/{}", scope[3]);
    let stamp = iso(Date::now().as_millis() as i64)?;
    let enqueue = db
        .prepare(format!(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT ?1,?7,?8,'logs.delete',?9,l.response,?10
         FROM platform_site_logs l
         WHERE l.project_id=?1 AND l.site_id=?4 AND l.site_sequence=?5 AND l.id=?6 AND {GRANTED}"
        ))
        .bind_refs(
            scope
                .iter()
                .copied()
                .chain([log, grant.actor, &event, &audit, &stamp])
                .map(D1Type::Text)
                .collect::<Vec<_>>()
                .iter(),
        )?;
    let delete = db.prepare(
        "DELETE FROM platform_site_logs WHERE project_id=?1 AND site_id=?2 AND site_sequence=?3 AND id=?4 AND changes()=1
         RETURNING id"
    ).bind_refs([scope[0],scope[3],scope[4],log].map(D1Type::Text).iter())?;
    let result = db.batch(vec![enqueue, delete]).await?;
    if result[1].results::<Value>()?.is_empty() {
        return log_not_found();
    }
    Ok(Response::empty()?.with_status(204))
}

fn invalid_id(field: &str) -> Result<Response> {
    crate::account::invalid_parameter(field, "Value is not a valid identifier")
}

fn log_not_found() -> Result<Response> {
    http::error(404, "log_not_found", "Log with the requested ID could not be found.")
}

pub(crate) struct Target<'a> {
    pub project: &'a str,
    pub site: &'a str,
    pub site_sequence: &'a str,
    pub deployment: &'a str,
}

impl Target<'_> {
    pub async fn append(
        self,
        db: &D1Database,
        request: &Request,
        url: &Url,
        response: &mut Response,
        began_at: u64,
    ) -> Result<()> {
        let id = identifiers::unique()?;
        let now = Date::now().as_millis();
        let stamp = chrono::DateTime::from_timestamp_millis(now as i64)
            .ok_or_else(|| worker::Error::RustError("invalid site log time".into()))?
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, false);
        let path = url.query().map_or_else(|| url.path().to_owned(), |query| format!("{}?{query}", url.path()));
        let status = response.status_code();
        let mut request_headers =
            public_headers(request.headers(), &["content-type", "agent", "content-length", "host"]);
        if let Some(ip) = request.headers().get("CF-Connecting-IP")?
            && ip.parse::<std::net::IpAddr>().is_ok()
        {
            request_headers.push(json!({"name":"x-appwrite-client-ip","value":ip}));
        }
        let document = json!({
            "$id":id, "$createdAt":stamp, "$updatedAt":stamp, "$permissions":[],
            "resourceId":self.site,"resourceType":"sites","deploymentId":self.deployment,"trigger":"",
            "status":if status >= 500 {"failed"} else {"completed"},
            "requestMethod":request.method().to_string(),"requestPath":path,
            "requestHeaders":request_headers,
            "responseStatusCode":status,"responseBody":"",
            "responseHeaders":public_headers(response.headers(), &["content-type","content-length"]),
            "logs":"","errors":"","duration":now.saturating_sub(began_at) as f64 / 1000.0,"scheduledAt":null
        })
        .to_string();
        let inserted = db
            .prepare(
            "INSERT INTO platform_site_logs(project_id,site_id,site_sequence,id,created_at_ms,source_order,response)
             SELECT project_id,id,source_sequence,?4,?5,?5*1000,?6 FROM platform_compute_resources
             WHERE project_id=?1 AND kind='site' AND id=?2 AND source_sequence=?3 AND enabled=1 RETURNING id",
            )
            .bind_refs(
                [
                    D1Type::Text(self.project),
                    D1Type::Text(self.site),
                    D1Type::Text(self.site_sequence),
                    D1Type::Text(&id),
                    D1Type::Real(now as f64),
                    D1Type::Text(&document),
                ]
                .iter(),
            )?
            .first::<String>(Some("id"))
            .await?;
        if inserted.is_some() {
            response.headers_mut().set("X-Appwrite-Log-Id", &id)?;
        }
        Ok(())
    }
}

pub(super) fn public_headers(headers: &Headers, allowed: &[&str]) -> Vec<Value> {
    headers
        .entries()
        .filter(|(name, _)| allowed.iter().any(|header| name.eq_ignore_ascii_case(header)))
        .map(|(name, value)| json!({"name":name,"value":value}))
        .collect()
}

pub(crate) async fn prune(env: &Env) -> Result<()> {
    let seconds = origin::variable(env, "_APP_MAINTENANCE_RETENTION_EXECUTION")
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(1_209_600);
    let cutoff = (Date::now().as_millis() as i64).saturating_sub(i64::from(seconds) * 1000);
    env.d1("PLATFORM")?
        .prepare(
            "DELETE FROM platform_site_logs WHERE sequence IN (
          SELECT sequence FROM platform_site_logs WHERE created_at_ms<=?1 ORDER BY created_at_ms,sequence LIMIT 1000
        )",
        )
        .bind_refs([&D1Type::Real(cutoff as f64)])?
        .run()
        .await?;
    Ok(())
}
