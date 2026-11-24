//! `/v1/alerts` and `/v1/monitors`: the alerts a project's monitors raise and
//! the monitors themselves.
//!
//! Monitors and alerts live in D1 per project (`platform_monitors`,
//! `platform_monitor_alerts`), with the reference model: type, resource,
//! metric, comparator, threshold, status, the evaluation and resolution
//! timestamps, the alert's readings and notification counter, and a probe
//! monitor's target and last check. Lists take the reference query surface:
//! filters, ordering, limit/offset, cursors and `Query.search` over the IDs,
//! names, metrics and resources.
//!
//! Writes cover every monitor type the Console offers. A usage monitor is
//! created and updated through `/v1/monitors/usage`; `http`, `dns`, `tcp` and
//! `smtp` probes through their own `/v1/monitors/<type>` routes. Rules are
//! validated against the reference metric registry and normalized to the
//! reference query strings; a scoped resource must exist in this project.
//! Deleting a monitor resolves the alert it is firing and keeps its history.
//! Every write records the matching `monitor.create|update|delete` audit.
//!
//! An alert's `status` is owned by the evaluator: it opens as `firing` and
//! becomes `resolved` when the monitor recovers or is deleted. The API only
//! changes the acknowledgement, and only while the alert fires; acknowledging
//! again keeps the first member, and a resolved alert refuses the change with
//! `alert_resolved`. A change records the project event
//! `monitors.[monitorId].alerts.[alertId].acknowledged|unacknowledged` and the
//! `alert.update` audit.
//!
//! `GET /v1/monitors/usage` and `GET /v1/monitors/usage/:monitorId` aggregate
//! the D1 readings in `platform_monitor_usage_metrics` with the monitor's
//! window: counters are summed, gauges take their latest sample. A series with
//! no rows answers with the reference empty series (`points: []`); no value is
//! invented.

use md5::{Digest, Md5};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use crate::{
    access::{self, Access, Denial, Scope},
    account::{input_named_fields, invalid_parameter, iso},
    collections::decode_id,
    databases::valid_id,
    http, identifiers,
    project::{GRANTED, console_proof},
    session,
};

const ALERTS_READ: &[&str] = &["alerts.read"];
const ALERTS_WRITE: &[&str] = &["alerts.write"];
const MONITORS_READ: &[&str] = &["monitors.read"];
const MONITORS_WRITE: &[&str] = &["monitors.write"];

const MAX_QUERIES: usize = 100;
const MAX_QUERY_LENGTH: usize = 4096;
const MAX_QUERY_VALUES: usize = 500;
const MAX_LIMIT: i64 = 5000;
const MAX_OFFSET: i64 = 100_000;
const DEFAULT_LIMIT: i64 = 25;

/// Usage is read this far behind now so events still being written are counted
/// by the next evaluation rather than missed by this one.
const USAGE_LAG_MS: i64 = 120_000;
/// A gauge's latest sample is stale after this long, as in the reference meter.
const GAUGE_MAX_AGE_MS: i64 = 86_400_000;

const MONITOR_COLUMNS: &str = "project_id,id,sequence,name,type,resource_type,resource_id,metric,\
comparator,threshold,window_seconds,interval_seconds,timeout_seconds,cooldown_seconds,notify,severity,\
enabled,status,value,alert_id,evaluated_at,triggered_at,rules,url,http_method,headers,body,status_codes,\
certificate_days,domain,record,resolver,answer,host,port,tls_mode,result,latency,code,\
certificate_expires_at,created_at,updated_at";

const ALERT_COLUMNS: &str = "project_id,id,sequence,monitor_id,name,status,type,resource_type,resource_id,\
metric,comparator,threshold,value,peak,notifications,rules,severity,result,resolved_at,acknowledged_at,\
acknowledged_by,acknowledged_by_name,created_at,updated_at";

pub fn matches(path: &str) -> bool {
    path == "/v1/alerts"
        || path.starts_with("/v1/alerts/")
        || path == "/v1/monitors"
        || path.starts_with("/v1/monitors/")
}

pub async fn respond(request: &mut Request, env: &Env) -> Result<Response> {
    let path = request.path();
    let Some(route) = Route::lookup(request.method(), &path) else {
        return http::route_not_found();
    };
    route.respond(request, env).await
}

enum Route<'a> {
    ListAlerts,
    GetAlert(&'a str),
    UpdateAlert(&'a str),
    ListMonitors,
    GetMonitor(&'a str),
    CreateMonitor(&'static str),
    UpdateMonitor(&'static str, &'a str),
    DeleteMonitor(&'a str),
    ListUsage,
    GetUsage(&'a str),
}

impl<'a> Route<'a> {
    fn lookup(method: Method, path: &'a str) -> Option<Self> {
        if method == Method::Get {
            match path {
                "/v1/alerts" => return Some(Self::ListAlerts),
                "/v1/monitors" => return Some(Self::ListMonitors),
                "/v1/monitors/usage" => return Some(Self::ListUsage),
                _ => {}
            }
        }
        if let Some(id) = path.strip_prefix("/v1/alerts/").filter(|id| !id.contains('/')) {
            return match method {
                Method::Get => Some(Self::GetAlert(id)),
                Method::Patch => Some(Self::UpdateAlert(id)),
                _ => None,
            };
        }
        if let Some(rest) = path.strip_prefix("/v1/monitors/") {
            if !rest.contains('/') {
                if method == Method::Post
                    && let Some(kind) = monitor_kind(rest)
                {
                    return Some(Self::CreateMonitor(kind));
                }
                return match method {
                    Method::Get => Some(Self::GetMonitor(rest)),
                    Method::Delete => Some(Self::DeleteMonitor(rest)),
                    _ => None,
                };
            }
            let (first, id) = rest.split_once('/')?;
            if id.is_empty() || id.contains('/') {
                return None;
            }
            if let Some(kind) = monitor_kind(first) {
                return match method {
                    Method::Get if kind == "usage" => Some(Self::GetUsage(id)),
                    Method::Put => Some(Self::UpdateMonitor(kind, id)),
                    _ => None,
                };
            }
            return None;
        }
        None
    }

    fn scopes(&self) -> &'static [&'static str] {
        match self {
            Self::ListAlerts | Self::GetAlert(_) => ALERTS_READ,
            Self::UpdateAlert(_) => ALERTS_WRITE,
            Self::CreateMonitor(_) | Self::UpdateMonitor(_, _) | Self::DeleteMonitor(_) => MONITORS_WRITE,
            Self::ListMonitors | Self::GetMonitor(_) | Self::ListUsage | Self::GetUsage(_) => MONITORS_READ,
        }
    }

    async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        let project = access::request_project(request)?;
        let db = env.d1("PLATFORM")?;
        let actor = match authorize(request, env, &db, &project, self.scopes()).await? {
            Ok(actor) => actor,
            Err(response) => return Ok(response),
        };
        match self {
            Self::ListAlerts => list_alerts(request, &db, &project).await,
            Self::GetAlert(id) => get_alert(&db, &project, id).await,
            Self::UpdateAlert(id) => update_alert(request, &db, &project, &actor, id).await,
            Self::ListMonitors => list_monitors(request, &db, &project).await,
            Self::GetMonitor(id) => get_monitor(&db, &project, id).await,
            Self::CreateMonitor(kind) => create_monitor(request, &db, &project, &actor, kind).await,
            Self::UpdateMonitor(kind, id) => update_monitor(request, &db, &project, &actor, id, kind).await,
            Self::DeleteMonitor(id) => delete_monitor(&db, &project, &actor, id).await,
            Self::ListUsage => list_usage(request, &db, &project).await,
            Self::GetUsage(id) => get_usage(&db, &project, id).await,
        }
    }
}

struct Actor {
    id: String,
    name: String,
}

/// Server scopes for API keys, console membership roles for admin mode, as the
/// reference authorises the service: owners, admins and developers manage
/// monitors and alerts; members and guests do not. The console project has no
/// monitors of its own.
async fn authorize(
    request: &Request,
    env: &Env,
    db: &D1Database,
    project: &str,
    scopes: &'static [&'static str],
) -> Result<std::result::Result<Actor, Response>> {
    if access::admin_mode(request, project)? {
        let (proof, actor) = match console_proof(request, db).await? {
            Ok(proof) => proof,
            Err(denial) => return Ok(Err(denial.response()?)),
        };
        if project == "console" {
            return Ok(Err(forbidden()?));
        }
        let granted = db
            .prepare(format!("SELECT {GRANTED} AS granted FROM platform_projects WHERE id=?1"))
            .bind_refs([&D1Type::Text(project), &D1Type::Text(&proof), &D1Type::Text(&serde_json::to_string(scopes)?)])?
            .first::<u8>(Some("granted"))
            .await?;
        if granted != Some(1) {
            let exists = db
                .prepare("SELECT 1 AS present FROM platform_projects WHERE id=?1")
                .bind_refs([&D1Type::Text(project)])?
                .first::<u8>(Some("present"))
                .await?
                .is_some();
            return Ok(Err(if exists {
                Denial::Unauthorized.response()?
            } else {
                Denial::ProjectNotFound.response()?
            }));
        }
        let name = db
            .prepare(
                "SELECT coalesce(json_extract(account_profile,'$.name'),'') AS name
                 FROM platform_users WHERE project_id='console' AND id=?1",
            )
            .bind_refs([&D1Type::Text(&actor)])?
            .first::<String>(Some("name"))
            .await?
            .unwrap_or_default();
        return Ok(Ok(Actor { id: actor, name }));
    }

    if let Access::Denied(denial) = access::require_project(request, env, Scope::Public, project).await? {
        return Ok(Err(denial.response()?));
    }
    if request.headers().get("x-appwrite-key")?.filter(|key| !key.is_empty()).is_none() {
        // Project sessions and JWTs hold no server scopes in the reference either.
        let role = if session::resolve(request, db, project).await?.is_some() { "users" } else { "guests" };
        return Ok(Err(Denial::Scope { names: scopes, role }.response()?));
    }
    let (_, granted) = match access::resolve_standard_key(env, db, request, project).await? {
        Ok(key) => key,
        Err(denial) => return Ok(Err(denial.response()?)),
    };
    if !scopes.iter().any(|name| granted.iter().any(|scope| scope == name)) {
        return Ok(Err(Denial::Scope { names: scopes, role: "applications" }.response()?));
    }
    if project == "console" {
        return Ok(Err(forbidden()?));
    }
    Ok(Ok(Actor { id: String::new(), name: String::new() }))
}

fn forbidden() -> Result<Response> {
    http::error(401, "general_access_forbidden", "Access to this API is forbidden.")
}

fn monitor_missing() -> Result<Response> {
    http::error(404, "monitor_not_found", "Monitor with the requested ID could not be found.")
}

fn alert_missing() -> Result<Response> {
    http::error(404, "alert_not_found", "Alert with the requested ID could not be found.")
}

fn alert_resolved() -> Result<Response> {
    http::error(400, "alert_resolved", "The alert has resolved. Only a firing alert can be acknowledged.")
}

fn monitor_type_mismatch(id: &str, kind: &str, requested: &str) -> Result<Response> {
    http::error(
        400,
        "monitor_type_mismatch",
        &format!("Monitor '{id}' is a {kind} monitor, not a {requested} monitor."),
    )
}

fn query_invalid() -> Result<Response> {
    http::error(400, "general_query_invalid", "Invalid query")
}

// ---------------------------------------------------------------------------
// Models
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct MonitorRow {
    project_id: String,
    id: String,
    #[allow(dead_code)]
    sequence: Option<i64>,
    name: String,
    #[serde(rename = "type")]
    kind: String,
    resource_type: String,
    resource_id: String,
    metric: String,
    comparator: String,
    threshold: f64,
    window_seconds: i64,
    interval_seconds: i64,
    timeout_seconds: i64,
    cooldown_seconds: i64,
    notify: String,
    severity: String,
    enabled: i64,
    status: String,
    value: Option<f64>,
    alert_id: String,
    evaluated_at: Option<String>,
    triggered_at: Option<String>,
    rules: String,
    url: String,
    http_method: String,
    headers: String,
    body: String,
    status_codes: String,
    certificate_days: i64,
    domain: String,
    record: String,
    resolver: String,
    answer: String,
    host: String,
    port: i64,
    tls_mode: String,
    result: Option<String>,
    latency: Option<i64>,
    code: Option<i64>,
    certificate_expires_at: Option<String>,
    created_at: String,
    updated_at: String,
}

impl MonitorRow {
    fn model(&self) -> Value {
        json!({
            "$id": self.id,
            "$createdAt": self.created_at,
            "$updatedAt": self.updated_at,
            "name": self.name,
            "projectId": self.project_id,
            "rules": string_array(&self.rules),
            "type": self.kind,
            "resourceType": self.resource_type,
            "resourceId": self.resource_id,
            "window": self.window_seconds,
            "interval": self.interval_seconds,
            "timeout": self.timeout_seconds,
            "url": self.url,
            "method": self.http_method,
            "headers": json_object(&self.headers),
            "body": self.body,
            "statusCodes": number_array(&self.status_codes),
            "certificateDays": self.certificate_days,
            "domain": self.domain,
            "record": self.record,
            "resolver": self.resolver,
            "answer": self.answer,
            "host": self.host,
            "port": self.port,
            "tlsMode": self.tls_mode,
            "result": self.result,
            "latency": self.latency,
            "code": self.code,
            "certificateExpiresAt": self.certificate_expires_at,
            "cooldown": self.cooldown_seconds,
            "enabled": self.enabled != 0,
            "notify": string_array(&self.notify),
            "severity": self.severity,
            "critical": self.severity == "critical",
            "status": self.status,
            "value": self.value.map_or(Value::Null, number),
            "evaluatedAt": self.evaluated_at,
            "alertId": self.alert_id,
            "triggeredAt": self.triggered_at,
        })
    }
}

#[derive(Deserialize)]
struct AlertRow {
    #[allow(dead_code)]
    project_id: String,
    id: String,
    #[allow(dead_code)]
    sequence: Option<i64>,
    monitor_id: String,
    name: String,
    status: String,
    #[serde(rename = "type")]
    kind: String,
    resource_type: String,
    resource_id: String,
    metric: String,
    comparator: String,
    threshold: f64,
    value: f64,
    peak: f64,
    notifications: i64,
    rules: String,
    severity: String,
    result: Option<String>,
    resolved_at: Option<String>,
    acknowledged_at: Option<String>,
    acknowledged_by: String,
    acknowledged_by_name: String,
    created_at: String,
    updated_at: String,
}

impl AlertRow {
    fn model(&self) -> Value {
        json!({
            "$id": self.id,
            "$createdAt": self.created_at,
            "$updatedAt": self.updated_at,
            "monitorId": self.monitor_id,
            "name": self.name,
            "status": self.status,
            "resolvedAt": self.resolved_at,
            "acknowledgedAt": self.acknowledged_at,
            "acknowledgedBy": self.acknowledged_by,
            "acknowledgedByName": self.acknowledged_by_name,
            "rules": string_array(&self.rules),
            "severity": self.severity,
            "critical": self.severity == "critical",
            "metric": if self.metric.is_empty() { Value::Null } else { json!(self.metric) },
            "comparator": if self.comparator.is_empty() { Value::Null } else { json!(self.comparator) },
            "threshold": number(self.threshold),
            "value": number(self.value),
            "peak": number(self.peak),
            "type": self.kind,
            "resourceType": self.resource_type,
            "resourceId": self.resource_id,
            "notifications": self.notifications,
            "result": self.result,
        })
    }
}

/// Integral readings are written as integers, as Appwrite serializes a double
/// with no fractional part.
fn number(value: f64) -> Value {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

fn string_array(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or_else(|_| json!([]))
}

fn number_array(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or_else(|_| json!([]))
}

fn json_object(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or_else(|_| json!({}))
}

// ---------------------------------------------------------------------------
// Reads
// ---------------------------------------------------------------------------

async fn list_monitors(request: &Request, db: &D1Database, project: &str) -> Result<Response> {
    let mut params = match Params::parse(request, Entity::Monitors) {
        Ok(params) => params,
        Err(QueryError::Invalid) => return query_invalid(),
    };
    let include_total = params.include_total;
    let (rows, total) = match monitor_page(&mut params, db, project, include_total).await? {
        Ok(page) => page,
        Err(response) => return Ok(response),
    };
    let monitors = rows.iter().map(MonitorRow::model).collect::<Vec<_>>();
    http::json_response(&json!({"total": total, "monitors": monitors}))
}

async fn get_monitor(db: &D1Database, project: &str, raw: &str) -> Result<Response> {
    let Some(id) = decode_id(raw) else {
        return invalid_parameter("monitorId", "Value must be a valid UID");
    };
    let Some(monitor) = fetch_monitor(db, project, &id).await? else {
        return monitor_missing();
    };
    http::json_response(&monitor.model())
}

async fn fetch_monitor(db: &D1Database, project: &str, id: &str) -> Result<Option<MonitorRow>> {
    db.prepare(format!("SELECT {MONITOR_COLUMNS} FROM platform_monitors WHERE project_id=?1 AND id=?2"))
        .bind_refs([&D1Type::Text(project), &D1Type::Text(id)])?
        .first(None)
        .await
}

async fn list_alerts(request: &Request, db: &D1Database, project: &str) -> Result<Response> {
    let mut params = match Params::parse(request, Entity::Alerts) {
        Ok(params) => params,
        Err(QueryError::Invalid) => return query_invalid(),
    };
    let order = params.effective_order();
    let cursor = match cursor_values(db, Entity::Alerts, project, &params, &order).await? {
        CursorLookup::Values(values) => Some(values),
        CursorLookup::Missing => return cursor_missing("Alert", params.cursor.as_ref().expect("cursor looked up")),
        CursorLookup::Null(attribute) => return order_null(attribute),
    };
    let page = page_query(&mut params, Entity::Alerts, ALERT_COLUMNS, &order, cursor.as_deref());
    let rows = run_page::<AlertRow>(db, project, &page, params.include_total).await?;
    let (rows, total) = match rows {
        Ok(rows) => rows,
        Err(response) => return Ok(response),
    };
    let alerts = rows.iter().map(AlertRow::model).collect::<Vec<_>>();
    http::json_response(&json!({"total": total, "alerts": alerts}))
}

async fn get_alert(db: &D1Database, project: &str, raw: &str) -> Result<Response> {
    let Some(id) = decode_id(raw) else {
        return invalid_parameter("alertId", "Value must be a valid UID");
    };
    let Some(alert) = fetch_alert(db, project, &id).await? else {
        return alert_missing();
    };
    http::json_response(&alert.model())
}

async fn fetch_alert(db: &D1Database, project: &str, id: &str) -> Result<Option<AlertRow>> {
    db.prepare(format!("SELECT {ALERT_COLUMNS} FROM platform_monitor_alerts WHERE project_id=?1 AND id=?2"))
        .bind_refs([&D1Type::Text(project), &D1Type::Text(id)])?
        .first(None)
        .await
}

// ---------------------------------------------------------------------------
// Acknowledgement
// ---------------------------------------------------------------------------

async fn update_alert(
    request: &mut Request,
    db: &D1Database,
    project: &str,
    actor: &Actor,
    raw: &str,
) -> Result<Response> {
    let Some(id) = decode_id(raw) else {
        return invalid_parameter("alertId", "Value must be a valid UID");
    };
    let Some(alert) = fetch_alert(db, project, &id).await? else {
        return alert_missing();
    };
    if alert.status != "firing" {
        return alert_resolved();
    }
    let fields = match input_named_fields(request, &["acknowledged"], 16_384).await? {
        Ok(fields) => fields,
        Err(response) => return Ok(response),
    };
    let acknowledged = match boolean_field(&fields, "acknowledged", false)? {
        Ok(value) => value,
        Err(response) => return Ok(response),
    };
    if acknowledged == alert.acknowledged_at.is_some() {
        // Asking for what the alert already holds changes nothing, so the
        // first member to acknowledge stays on it and no event fires.
        return http::json_response(&alert.model());
    }

    let now = iso(Date::now().as_millis() as i64)?;
    let (acknowledged_at, acknowledged_by, acknowledged_by_name) = if acknowledged {
        (Value::String(now.clone()), actor.id.as_str(), actor.name.as_str())
    } else {
        (Value::Null, "", "")
    };
    let change = if acknowledged { "acknowledged" } else { "unacknowledged" };
    let update = db
        .prepare(format!(
            "UPDATE platform_monitor_alerts
             SET acknowledged_at=?3, acknowledged_by=?4, acknowledged_by_name=?5, updated_at=?6
             WHERE project_id=?1 AND id=?2 AND status='firing'
             RETURNING {ALERT_COLUMNS}"
        ))
        .bind_refs([
            &D1Type::Text(project),
            &D1Type::Text(&id),
            &text_binding(&acknowledged_at),
            &D1Type::Text(acknowledged_by),
            &D1Type::Text(acknowledged_by_name),
            &D1Type::Text(&now),
        ])?;
    let outbox = db
        .prepare(format!(
            "INSERT INTO platform_outbox (project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT a.project_id, ?3,
                    'monitors.' || a.monitor_id || '.alerts.' || a.id || '.' || ?4,
                    'alert.update', 'alert/' || a.id, {}, ?5
             FROM platform_monitor_alerts a
             WHERE (a.project_id,a.id)=(?1,?2) AND a.updated_at=?5 AND changes()=1",
            alert_payload_sql("a")
        ))
        .bind_refs([
            &D1Type::Text(project),
            &D1Type::Text(&id),
            &D1Type::Text(&actor.id),
            &D1Type::Text(change),
            &D1Type::Text(&now),
        ])?;
    let results = db.batch(vec![update, outbox]).await?;
    let Some(updated) = results
        .first()
        .ok_or_else(|| worker::Error::RustError("missing alert update result".into()))?
        .results::<AlertRow>()?
        .into_iter()
        .next()
    else {
        let Some(current) = fetch_alert(db, project, &id).await? else {
            return alert_missing();
        };
        if current.status != "firing" {
            return alert_resolved();
        }
        return http::error(409, "document_update_conflict", "Remote document is newer than local.");
    };
    http::json_response(&updated.model())
}

fn text_binding<'a>(value: &'a Value) -> D1Type<'a> {
    match value {
        Value::String(text) => D1Type::Text(text),
        _ => D1Type::Null,
    }
}

fn boolean_field(
    fields: &Map<String, Value>,
    name: &str,
    default: bool,
) -> Result<std::result::Result<bool, Response>> {
    Ok(match fields.get(name) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(value)) => Ok(*value),
        Some(Value::String(value)) if value == "true" => Ok(true),
        Some(Value::String(value)) if value == "false" => Ok(false),
        Some(_) => Err(http::error(
            400,
            "general_argument_invalid",
            &format!("Invalid `{name}` param: Value must be a boolean"),
        )?),
    })
}

/// The alert as the reference event carries it. Kept in step with `AlertRow::model`.
fn alert_payload_sql(alias: &str) -> String {
    let a = alias;
    format!(
        "json_object(
            '$id', {a}.id,
            '$createdAt', {a}.created_at,
            '$updatedAt', {a}.updated_at,
            'monitorId', {a}.monitor_id,
            'name', {a}.name,
            'status', {a}.status,
            'resolvedAt', {a}.resolved_at,
            'acknowledgedAt', {a}.acknowledged_at,
            'acknowledgedBy', {a}.acknowledged_by,
            'acknowledgedByName', {a}.acknowledged_by_name,
            'rules', json({a}.rules),
            'severity', {a}.severity,
            'critical', json(CASE WHEN {a}.severity = 'critical' THEN 'true' ELSE 'false' END),
            'metric', nullif({a}.metric, ''),
            'comparator', nullif({a}.comparator, ''),
            'threshold', {a}.threshold,
            'value', {a}.value,
            'peak', {a}.peak,
            'type', {a}.type,
            'resourceType', {a}.resource_type,
            'resourceId', {a}.resource_id,
            'notifications', {a}.notifications,
            'result', {a}.result
        )"
    )
}

// ---------------------------------------------------------------------------
// Monitor writes
// ---------------------------------------------------------------------------

const COMPARATORS: &[&str] = &["greaterThan", "greaterThanEqual", "lessThan", "lessThanEqual"];
const MONITOR_ROLES: &[&str] = &["owner", "developer"];
const RESOURCE_TYPES: &[&str] = &["project", "database", "bucket", "function", "site"];
const MONITOR_TYPES: &[&str] = &["usage", "http", "dns", "tcp", "smtp"];
const HTTP_METHODS: &[&str] = &["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"];
const DNS_RECORDS: &[&str] = &["A", "AAAA", "CNAME", "MX", "TXT", "NS"];
const TLS_MODES: &[&str] = &["", "none", "starttls", "implicit"];

const PROBE_INTERVAL_MIN: i64 = 30;
const PROBE_INTERVAL_MAX: i64 = 86_400;
const PROBE_TIMEOUT_MAX: i64 = 300;

/// The usage metrics `app/config/alerts.php` registers, with the resource types
/// each is recorded for. A monitor's comparison must name one of these.
const METRICS: &[(&str, &[&str])] = &[
    ("network.requests", &["project"]),
    ("network.inbound", &["project"]),
    ("network.outbound", &["project"]),
    ("executions", &["project", "function", "site"]),
    ("executions.mbSeconds", &["project", "function", "site"]),
    ("realtime.connections", &["project"]),
    ("webhooks.events.sent", &["project"]),
    ("webhooks.events.failed", &["project"]),
    ("users.mau", &["project"]),
    ("auth.method.phone", &["project"]),
    ("users", &["project"]),
    ("databases.operations.reads", &["project", "database"]),
    ("databases.operations.writes", &["project", "database"]),
    ("databases.storage", &["project", "database"]),
    ("storage", &["project", "bucket", "database", "function", "site"]),
    ("files.storage", &["project"]),
    ("messages.sent", &["project"]),
    ("messages.sms.sent", &["project"]),
    ("messages.failed", &["project"]),
    ("avatars.screenshotsGenerated", &["project"]),
];

fn monitor_kind(value: &str) -> Option<&'static str> {
    MONITOR_TYPES.iter().copied().find(|kind| *kind == value)
}

#[derive(Deserialize)]
struct RuleWire {
    method: String,
    #[serde(default)]
    attribute: String,
    #[serde(default)]
    values: Vec<Value>,
}

struct Rules {
    rules: Vec<String>,
    metric: String,
    comparator: String,
    threshold: f64,
    resource_type: String,
    resource_id: String,
}

/// The reference rule language: one comparison of a registered metric with a
/// threshold, optionally scoped with `equal('resourceType')` and
/// `equal('resourceId')`. Rules are normalized to the reference JSON form.
fn parse_rules(rules: &[String]) -> std::result::Result<Rules, String> {
    let mut comparison: Option<(String, String, f64)> = None;
    let mut scope: Vec<(String, String)> = Vec::new();
    for (index, raw) in rules.iter().enumerate() {
        let wire: RuleWire = serde_json::from_str(raw).map_err(|_| format!("Rule {index} is not a valid query."))?;
        let attribute = wire.attribute.as_str();
        if attribute == "resourceType" || attribute == "resourceId" {
            let [Value::String(value)] = wire.values.as_slice() else {
                return Err(format!("Rule {index} must be equal('{attribute}', [<value>]) with one value."));
            };
            if wire.method != "equal" || value.is_empty() {
                return Err(format!("Rule {index} must be equal('{attribute}', [<value>]) with one value."));
            }
            if scope.iter().any(|(key, _)| key == attribute) {
                return Err(format!("Only one rule may set '{attribute}'."));
            }
            scope.push((attribute.to_owned(), value.clone()));
            continue;
        }
        if !COMPARATORS.contains(&wire.method.as_str()) {
            return Err(format!(
                "Rule {index} uses '{}'. A metric is compared with {}.",
                wire.method,
                COMPARATORS.join(", ")
            ));
        }
        if !METRICS.iter().any(|(name, _)| *name == attribute) {
            let metrics = METRICS.iter().map(|(name, _)| *name).collect::<Vec<_>>().join(", ");
            return Err(format!("Rule {index} compares '{attribute}', which is not a metric. Metrics: {metrics}."));
        }
        let [value] = wire.values.as_slice() else {
            return Err(format!("Rule {index} must compare '{attribute}' with one number."));
        };
        let Some(number) = value.as_f64().filter(|number| number.is_finite()) else {
            return Err(format!("Rule {index} must compare '{attribute}' with one number."));
        };
        if comparison.is_some() {
            return Err("A monitor takes one metric comparison.".to_owned());
        }
        comparison = Some((attribute.to_owned(), wire.method.clone(), number));
    }
    let Some((metric, comparator, threshold)) = comparison else {
        return Err(
            "A monitor needs one rule comparing a metric with a threshold, such as greaterThan('network.outbound', [5000])."
                .to_owned(),
        );
    };
    let resource_type = scope
        .iter()
        .find(|(key, _)| key == "resourceType")
        .map(|(_, value)| value.clone())
        .unwrap_or_else(|| "project".to_owned());
    let resource_id =
        scope.iter().find(|(key, _)| key == "resourceId").map(|(_, value)| value.clone()).unwrap_or_default();
    if !RESOURCE_TYPES.contains(&resource_type.as_str()) {
        return Err(format!(
            "Resource type '{resource_type}' cannot be monitored. Resource types: {}.",
            RESOURCE_TYPES.join(", ")
        ));
    }
    if !resource_id.is_empty() && !scope.iter().any(|(key, _)| key == "resourceType") {
        return Err("A rule on 'resourceId' needs a rule on 'resourceType'.".to_owned());
    }
    let Some((_, allowed)) = METRICS.iter().find(|(name, _)| *name == metric.as_str()) else {
        return Err(format!("Rule 0 compares '{metric}', which is not a metric."));
    };
    if !allowed.contains(&resource_type.as_str()) {
        return Err(format!("Metric '{metric}' is not recorded for resource type '{resource_type}'."));
    }
    let mut normalized = vec![rule_string(&comparator, &metric, vec![number(threshold)])];
    for key in ["resourceType", "resourceId"] {
        if let Some((_, value)) = scope.iter().find(|(name, _)| name == key) {
            normalized.push(rule_string("equal", key, vec![Value::String(value.clone())]));
        }
    }
    Ok(Rules { rules: normalized, metric, comparator, threshold, resource_type, resource_id })
}

fn rule_string(method: &str, attribute: &str, values: Vec<Value>) -> String {
    serde_json::to_string(&json!({"method": method, "attribute": attribute, "values": values})).unwrap_or_default()
}

enum RuleFailure {
    Invalid(String),
    Missing(String),
}

async fn resolve_resource(
    db: &D1Database,
    project: &str,
    rules: &Rules,
) -> Result<std::result::Result<String, RuleFailure>> {
    match rules.resource_type.as_str() {
        "project" => Ok(Ok(project.to_owned())),
        "database" => resolve_catalog_resource(db, project, "database", &rules.resource_id).await,
        "bucket" => resolve_catalog_resource(db, project, "bucket", &rules.resource_id).await,
        "function" => resolve_catalog_resource(db, project, "function", &rules.resource_id).await,
        "site" => resolve_catalog_resource(db, project, "site", &rules.resource_id).await,
        other => Ok(Err(RuleFailure::Invalid(format!("Resource type '{other}' cannot be monitored.")))),
    }
}

async fn resolve_catalog_resource(
    db: &D1Database,
    project: &str,
    resource_type: &str,
    resource_id: &str,
) -> Result<std::result::Result<String, RuleFailure>> {
    if resource_id.is_empty() {
        return Ok(Err(RuleFailure::Invalid(format!(
            "A rule on 'resourceId' is required for resource type '{resource_type}'."
        ))));
    }
    let found = match resource_type {
        "database" => {
            db.prepare("SELECT 1 AS present FROM platform_database_catalog WHERE project_id=?1 AND id=?2")
                .bind_refs([&D1Type::Text(project), &D1Type::Text(resource_id)])?
                .first::<u8>(Some("present"))
                .await?
        }
        "bucket" => {
            db.prepare("SELECT 1 AS present FROM platform_storage_buckets WHERE project_id=?1 AND id=?2")
                .bind_refs([&D1Type::Text(project), &D1Type::Text(resource_id)])?
                .first::<u8>(Some("present"))
                .await?
        }
        "function" | "site" => {
            db.prepare("SELECT 1 AS present FROM platform_compute_resources WHERE project_id=?1 AND kind=?2 AND id=?3")
                .bind_refs([&D1Type::Text(project), &D1Type::Text(resource_type), &D1Type::Text(resource_id)])?
                .first::<u8>(Some("present"))
                .await?
        }
        _ => None,
    };
    if found.is_none() {
        return Ok(Err(RuleFailure::Missing(format!(
            "Resource '{resource_id}' of type '{resource_type}' could not be found."
        ))));
    }
    Ok(Ok(resource_id.to_owned()))
}

fn rules_invalid(message: &str) -> Result<Response> {
    http::error(400, "monitor_rules_invalid", message)
}

fn resource_missing(message: &str) -> Result<Response> {
    http::error(400, "monitor_resource_not_found", message)
}

fn monitor_exists() -> Result<Response> {
    http::error(
        409,
        "monitor_already_exists",
        "Monitor with the same ID already exists. Try again with a different ID.",
    )
}

fn param_required(name: &str) -> Result<Response> {
    http::error(400, "general_argument_invalid", &format!("Param \"{name}\" is not optional."))
}

async fn body_object(request: &mut Request) -> Result<std::result::Result<Map<String, Value>, Response>> {
    match input_named_fields(request, &[], 16_384).await? {
        Ok(fields) => Ok(Ok(fields)),
        Err(response) => Ok(Err(response)),
    }
}

fn text_field(
    fields: &Map<String, Value>,
    name: &str,
    max: usize,
) -> Result<std::result::Result<Option<String>, Response>> {
    Ok(match fields.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if value.chars().count() <= max => Ok(Some(value.clone())),
        Some(Value::String(_)) => Err(http::error(
            400,
            "general_argument_invalid",
            &format!("Invalid `{name}` param: Value must be a valid string no longer than {max} characters"),
        )?),
        Some(_) => Err(http::error(
            400,
            "general_argument_invalid",
            &format!("Invalid `{name}` param: Value must be a string"),
        )?),
    })
}

fn integer_field(
    fields: &Map<String, Value>,
    name: &str,
    minimum: i64,
    maximum: i64,
) -> Result<std::result::Result<Option<i64>, Response>> {
    Ok(match fields.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => {
            let number = value.as_i64().or_else(|| {
                value.as_f64().filter(|number| number.is_finite() && number.fract() == 0.0).map(|number| number as i64)
            });
            match number {
                Some(number) if (minimum..=maximum).contains(&number) => Ok(Some(number)),
                _ => Err(http::error(
                    400,
                    "general_argument_invalid",
                    &format!("Invalid `{name}` param: Value must be between {minimum} and {maximum}"),
                )?),
            }
        }
    })
}

fn boolean_param(fields: &Map<String, Value>, name: &str) -> Result<std::result::Result<Option<bool>, Response>> {
    Ok(match fields.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(Value::String(value)) if value == "true" => Ok(Some(true)),
        Some(Value::String(value)) if value == "false" => Ok(Some(false)),
        Some(_) => Err(http::error(
            400,
            "general_argument_invalid",
            &format!("Invalid `{name}` param: Value must be a boolean"),
        )?),
    })
}

fn string_list_field(
    fields: &Map<String, Value>,
    name: &str,
    maximum: usize,
    max_length: usize,
) -> Result<std::result::Result<Option<Vec<String>>, Response>> {
    Ok(match fields.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            if items.len() > maximum {
                return Ok(Err(http::error(
                    400,
                    "general_argument_invalid",
                    &format!("Invalid `{name}` param: Value must contain at most {maximum} items"),
                )?));
            }
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                match item.as_str() {
                    Some(value) if value.chars().count() <= max_length => values.push(value.to_owned()),
                    _ => {
                        return Ok(Err(http::error(
                            400,
                            "general_argument_invalid",
                            &format!(
                                "Invalid `{name}` param: Value must be a list of strings no longer than {max_length} characters"
                            ),
                        )?));
                    }
                }
            }
            Ok(Some(values))
        }
        Some(_) => {
            Err(http::error(400, "general_argument_invalid", &format!("Invalid `{name}` param: Value must be a list"))?)
        }
    })
}

fn integer_list_field(
    fields: &Map<String, Value>,
    name: &str,
    minimum: i64,
    maximum: i64,
    max_items: usize,
) -> Result<std::result::Result<Option<Vec<i64>>, Response>> {
    Ok(match fields.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            if items.len() > max_items {
                return Ok(Err(http::error(
                    400,
                    "general_argument_invalid",
                    &format!("Invalid `{name}` param: Value must contain at most {max_items} items"),
                )?));
            }
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                let value = item.as_i64().filter(|value| (minimum..=maximum).contains(value));
                match value {
                    Some(value) => values.push(value),
                    None => {
                        return Ok(Err(http::error(
                            400,
                            "general_argument_invalid",
                            &format!(
                                "Invalid `{name}` param: Value must be a list of numbers between {minimum} and {maximum}"
                            ),
                        )?));
                    }
                }
            }
            Ok(Some(values))
        }
        Some(_) => {
            Err(http::error(400, "general_argument_invalid", &format!("Invalid `{name}` param: Value must be a list"))?)
        }
    })
}

/// HTTP monitor headers: an object of names to values. The Console sends an
/// empty list when no header is set, which is stored as the empty object.
fn headers_field(fields: &Map<String, Value>) -> Result<std::result::Result<Option<String>, Response>> {
    Ok(match fields.get("headers") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(headers)) => {
            if headers.len() > 100
                || headers.iter().any(|(name, value)| {
                    name.is_empty() || name.len() > 128 || value.as_str().is_none_or(|value| value.len() > 4096)
                })
            {
                return Ok(Err(http::error(
                    400,
                    "general_argument_invalid",
                    "Invalid `headers` param: Value must be an object of header names to string values",
                )?));
            }
            Ok(Some(serde_json::to_string(headers)?))
        }
        Some(Value::Array(items)) if items.is_empty() => Ok(Some("{}".to_owned())),
        Some(_) => Err(http::error(
            400,
            "general_argument_invalid",
            "Invalid `headers` param: Value must be an object of header names to string values",
        )?),
    })
}

fn monitor_roles(roles: Vec<String>) -> Result<std::result::Result<Vec<String>, Response>> {
    let mut unique = Vec::new();
    for role in roles {
        if !MONITOR_ROLES.contains(&role.as_str()) {
            return Ok(Err(http::error(
                400,
                "general_argument_invalid",
                &format!("Invalid `notify` param: Value must be one of: {}", MONITOR_ROLES.join(", ")),
            )?));
        }
        if !unique.contains(&role) {
            unique.push(role);
        }
    }
    Ok(Ok(unique))
}

async fn project_team(db: &D1Database, project: &str) -> Result<String> {
    Ok(db
        .prepare("SELECT coalesce(json_extract(project_metadata,'$.teamId'),'') AS team_id FROM platform_projects WHERE id=?1")
        .bind_refs([&D1Type::Text(project)])?
        .first::<String>(Some("team_id"))
        .await?
        .unwrap_or_default())
}

fn valid_host(value: &str, maximum: usize) -> bool {
    !value.is_empty()
        && value.len() <= maximum
        && !value.chars().any(|character| character.is_whitespace() || character == '/')
}

fn valid_http_url(value: &str) -> bool {
    worker::Url::parse(value).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https") && url.host_str().is_some_and(|host| !host.is_empty())
    })
}

/// The column values of a monitor: the reference document kept in D1.
struct MonitorDraft {
    kind: String,
    name: String,
    resource_type: String,
    resource_id: String,
    metric: String,
    comparator: String,
    threshold: f64,
    window: i64,
    interval: i64,
    timeout: i64,
    cooldown: i64,
    notify: String,
    severity: String,
    enabled: bool,
    rules: String,
    url: String,
    method: String,
    headers: String,
    body: String,
    status_codes: String,
    certificate_days: i64,
    domain: String,
    record: String,
    resolver: String,
    answer: String,
    host: String,
    port: i64,
    tls_mode: String,
}

impl MonitorDraft {
    fn usage(
        project: &str,
        name: String,
        rules: &Rules,
        window: i64,
        cooldown: i64,
        notify: Vec<String>,
        severity: String,
        enabled: bool,
    ) -> Self {
        Self {
            kind: "usage".to_owned(),
            name,
            resource_type: rules.resource_type.clone(),
            resource_id: if rules.resource_id.is_empty() { project.to_owned() } else { rules.resource_id.clone() },
            metric: rules.metric.clone(),
            comparator: rules.comparator.clone(),
            threshold: rules.threshold,
            window,
            interval: 0,
            timeout: 0,
            cooldown,
            notify: serde_json::to_string(&notify).unwrap_or_else(|_| "[]".to_owned()),
            severity,
            enabled,
            rules: serde_json::to_string(&rules.rules).unwrap_or_else(|_| "[]".to_owned()),
            url: String::new(),
            method: String::new(),
            headers: "{}".to_owned(),
            body: String::new(),
            status_codes: "[]".to_owned(),
            certificate_days: 0,
            domain: String::new(),
            record: String::new(),
            resolver: String::new(),
            answer: String::new(),
            host: String::new(),
            port: 0,
            tls_mode: String::new(),
        }
    }

    fn probe(
        project: &str,
        kind: &str,
        name: String,
        cooldown: i64,
        notify: Vec<String>,
        severity: String,
        enabled: bool,
    ) -> Self {
        Self {
            kind: kind.to_owned(),
            name,
            resource_type: "project".to_owned(),
            resource_id: project.to_owned(),
            metric: String::new(),
            comparator: String::new(),
            threshold: 0.0,
            window: 0,
            interval: 60,
            timeout: 10,
            cooldown,
            notify: serde_json::to_string(&notify).unwrap_or_else(|_| "[]".to_owned()),
            severity,
            enabled,
            rules: "[]".to_owned(),
            url: String::new(),
            method: "GET".to_owned(),
            headers: "{}".to_owned(),
            body: String::new(),
            status_codes: "[]".to_owned(),
            certificate_days: 14,
            domain: String::new(),
            record: "A".to_owned(),
            resolver: String::new(),
            answer: String::new(),
            host: String::new(),
            port: 0,
            tls_mode: String::new(),
        }
    }

    fn from_row(row: &MonitorRow) -> Self {
        Self {
            kind: row.kind.clone(),
            name: row.name.clone(),
            resource_type: row.resource_type.clone(),
            resource_id: row.resource_id.clone(),
            metric: row.metric.clone(),
            comparator: row.comparator.clone(),
            threshold: row.threshold,
            window: row.window_seconds,
            interval: row.interval_seconds,
            timeout: row.timeout_seconds,
            cooldown: row.cooldown_seconds,
            notify: row.notify.clone(),
            severity: row.severity.clone(),
            enabled: row.enabled != 0,
            rules: row.rules.clone(),
            url: row.url.clone(),
            method: row.http_method.clone(),
            headers: row.headers.clone(),
            body: row.body.clone(),
            status_codes: row.status_codes.clone(),
            certificate_days: row.certificate_days,
            domain: row.domain.clone(),
            record: row.record.clone(),
            resolver: row.resolver.clone(),
            answer: row.answer.clone(),
            host: row.host.clone(),
            port: row.port,
            tls_mode: row.tls_mode.clone(),
        }
    }

    fn insert(
        &self,
        db: &D1Database,
        project: &str,
        id: &str,
        team_id: &str,
        now: &str,
    ) -> Result<worker::d1::D1PreparedStatement> {
        db.prepare(format!(
            "INSERT INTO platform_monitors
             (project_id,id,name,team_id,type,resource_type,resource_id,metric,comparator,threshold,
              window_seconds,interval_seconds,timeout_seconds,cooldown_seconds,notify,severity,enabled,
              status,value,alert_id,evaluated_at,triggered_at,rules,url,http_method,headers,body,
              status_codes,certificate_days,domain,record,resolver,answer,host,port,tls_mode,
              result,latency,code,certificate_expires_at,created_at,updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,
                     'ok',NULL,'','',NULL,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27,?28,?29,?30,?31,
                     NULL,NULL,NULL,NULL,?32,?33)
             ON CONFLICT (project_id,id) DO NOTHING
             RETURNING {MONITOR_COLUMNS}"
        ))
        .bind_refs([
            &D1Type::Text(project),
            &D1Type::Text(id),
            &D1Type::Text(&self.name),
            &D1Type::Text(team_id),
            &D1Type::Text(&self.kind),
            &D1Type::Text(&self.resource_type),
            &D1Type::Text(&self.resource_id),
            &D1Type::Text(&self.metric),
            &D1Type::Text(&self.comparator),
            &D1Type::Real(self.threshold),
            &D1Type::Real(self.window as f64),
            &D1Type::Real(self.interval as f64),
            &D1Type::Real(self.timeout as f64),
            &D1Type::Real(self.cooldown as f64),
            &D1Type::Text(&self.notify),
            &D1Type::Text(&self.severity),
            &D1Type::Integer(i32::from(self.enabled)),
            &D1Type::Text(&self.rules),
            &D1Type::Text(&self.url),
            &D1Type::Text(&self.method),
            &D1Type::Text(&self.headers),
            &D1Type::Text(&self.body),
            &D1Type::Text(&self.status_codes),
            &D1Type::Real(self.certificate_days as f64),
            &D1Type::Text(&self.domain),
            &D1Type::Text(&self.record),
            &D1Type::Text(&self.resolver),
            &D1Type::Text(&self.answer),
            &D1Type::Text(&self.host),
            &D1Type::Real(self.port as f64),
            &D1Type::Text(&self.tls_mode),
            &D1Type::Text(now),
            &D1Type::Text(now),
        ])
    }

    fn update(&self, db: &D1Database, project: &str, id: &str, now: &str) -> Result<worker::d1::D1PreparedStatement> {
        db.prepare(format!(
            "UPDATE platform_monitors
             SET name=?3, resource_type=?4, resource_id=?5, metric=?6, comparator=?7, threshold=?8,
                 window_seconds=?9, interval_seconds=?10, timeout_seconds=?11, cooldown_seconds=?12,
                 notify=?13, severity=?14, enabled=?15, rules=?16, url=?17, http_method=?18,
                 headers=?19, body=?20, status_codes=?21, certificate_days=?22, domain=?23,
                 record=?24, resolver=?25, answer=?26, host=?27, port=?28, tls_mode=?29,
                 updated_at=?30
             WHERE project_id=?1 AND id=?2
             RETURNING {MONITOR_COLUMNS}"
        ))
        .bind_refs([
            &D1Type::Text(project),
            &D1Type::Text(id),
            &D1Type::Text(&self.name),
            &D1Type::Text(&self.resource_type),
            &D1Type::Text(&self.resource_id),
            &D1Type::Text(&self.metric),
            &D1Type::Text(&self.comparator),
            &D1Type::Real(self.threshold),
            &D1Type::Real(self.window as f64),
            &D1Type::Real(self.interval as f64),
            &D1Type::Real(self.timeout as f64),
            &D1Type::Real(self.cooldown as f64),
            &D1Type::Text(&self.notify),
            &D1Type::Text(&self.severity),
            &D1Type::Integer(i32::from(self.enabled)),
            &D1Type::Text(&self.rules),
            &D1Type::Text(&self.url),
            &D1Type::Text(&self.method),
            &D1Type::Text(&self.headers),
            &D1Type::Text(&self.body),
            &D1Type::Text(&self.status_codes),
            &D1Type::Real(self.certificate_days as f64),
            &D1Type::Text(&self.domain),
            &D1Type::Text(&self.record),
            &D1Type::Text(&self.resolver),
            &D1Type::Text(&self.answer),
            &D1Type::Text(&self.host),
            &D1Type::Real(self.port as f64),
            &D1Type::Text(&self.tls_mode),
            &D1Type::Text(now),
        ])
    }
}

/// Applies the fields a probe route takes. Existing values stay when a field is
/// omitted, as the reference per-type update params do.
fn apply_probe_fields(
    fields: &Map<String, Value>,
    kind: &str,
    draft: &mut MonitorDraft,
    creating: bool,
) -> Result<std::result::Result<bool, Response>> {
    let mut changed = false;
    if let Some(interval) = match integer_field(fields, "interval", PROBE_INTERVAL_MIN, PROBE_INTERVAL_MAX)? {
        Ok(interval) => interval,
        Err(response) => return Ok(Err(response)),
    } {
        draft.interval = interval;
        changed = true;
    }
    if let Some(timeout) = match integer_field(fields, "timeout", 1, PROBE_TIMEOUT_MAX)? {
        Ok(timeout) => timeout,
        Err(response) => return Ok(Err(response)),
    } {
        draft.timeout = timeout;
        changed = true;
    }
    match kind {
        "http" => {
            let url = match text_field(fields, "url", 2048)? {
                Ok(url) => url,
                Err(response) => return Ok(Err(response)),
            };
            match url {
                Some(url) => {
                    if !valid_http_url(&url) {
                        return Ok(Err(http::error(
                            400,
                            "general_argument_invalid",
                            "Invalid `url` param: Value must be an http:// or https:// URL",
                        )?));
                    }
                    draft.url = url;
                    changed = true;
                }
                None if creating => return Ok(Err(param_required("url")?)),
                None => {}
            }
            if let Some(method) = match text_field(fields, "method", 16)? {
                Ok(method) => method,
                Err(response) => return Ok(Err(response)),
            } {
                if !HTTP_METHODS.contains(&method.as_str()) {
                    return Ok(Err(http::error(
                        400,
                        "general_argument_invalid",
                        &format!("Invalid `method` param: Value must be one of: {}", HTTP_METHODS.join(", ")),
                    )?));
                }
                draft.method = method;
                changed = true;
            }
            if let Some(headers) = match headers_field(fields)? {
                Ok(headers) => headers,
                Err(response) => return Ok(Err(response)),
            } {
                draft.headers = headers;
                changed = true;
            }
            if let Some(body) = match text_field(fields, "body", 65_535)? {
                Ok(body) => body,
                Err(response) => return Ok(Err(response)),
            } {
                draft.body = body;
                changed = true;
            }
            if let Some(codes) = match integer_list_field(fields, "statusCodes", 100, 599, 100)? {
                Ok(codes) => codes,
                Err(response) => return Ok(Err(response)),
            } {
                draft.status_codes = serde_json::to_string(&codes)?;
                changed = true;
            }
            if let Some(days) = match integer_field(fields, "certificateDays", 0, 3650)? {
                Ok(days) => days,
                Err(response) => return Ok(Err(response)),
            } {
                draft.certificate_days = days;
                changed = true;
            }
        }
        "dns" => {
            let domain = match text_field(fields, "domain", 253)? {
                Ok(domain) => domain,
                Err(response) => return Ok(Err(response)),
            };
            match domain {
                Some(domain) => {
                    if !valid_host(&domain, 253) || domain.contains(':') {
                        return Ok(Err(http::error(
                            400,
                            "general_argument_invalid",
                            "Invalid `domain` param: Value must be a domain name",
                        )?));
                    }
                    draft.domain = domain;
                    changed = true;
                }
                None if creating => return Ok(Err(param_required("domain")?)),
                None => {}
            }
            if let Some(record) = match text_field(fields, "record", 8)? {
                Ok(record) => record,
                Err(response) => return Ok(Err(response)),
            } {
                if !DNS_RECORDS.contains(&record.as_str()) {
                    return Ok(Err(http::error(
                        400,
                        "general_argument_invalid",
                        &format!("Invalid `record` param: Value must be one of: {}", DNS_RECORDS.join(", ")),
                    )?));
                }
                draft.record = record;
                changed = true;
            }
            if let Some(resolver) = match text_field(fields, "resolver", 255)? {
                Ok(resolver) => resolver,
                Err(response) => return Ok(Err(response)),
            } {
                if !resolver.is_empty() && !valid_host(&resolver, 255) {
                    return Ok(Err(http::error(
                        400,
                        "general_argument_invalid",
                        "Invalid `resolver` param: Value must be an address or hostname",
                    )?));
                }
                draft.resolver = resolver;
                changed = true;
            }
            if let Some(answer) = match text_field(fields, "answer", 2048)? {
                Ok(answer) => answer,
                Err(response) => return Ok(Err(response)),
            } {
                draft.answer = answer;
                changed = true;
            }
        }
        "tcp" | "smtp" => {
            let host = match text_field(fields, "host", 255)? {
                Ok(host) => host,
                Err(response) => return Ok(Err(response)),
            };
            match host {
                Some(host) => {
                    if !valid_host(&host, 255) {
                        return Ok(Err(http::error(
                            400,
                            "general_argument_invalid",
                            "Invalid `host` param: Value must be a hostname or IP address",
                        )?));
                    }
                    draft.host = host;
                    changed = true;
                }
                None if creating => return Ok(Err(param_required("host")?)),
                None => {}
            }
            let port = match integer_field(fields, "port", 1, 65_535)? {
                Ok(port) => port,
                Err(response) => return Ok(Err(response)),
            };
            match port {
                Some(port) => {
                    draft.port = port;
                    changed = true;
                }
                None if creating => return Ok(Err(param_required("port")?)),
                None => {}
            }
            if kind == "smtp" {
                if let Some(mode) = match text_field(fields, "tlsMode", 16)? {
                    Ok(mode) => mode,
                    Err(response) => return Ok(Err(response)),
                } {
                    if !TLS_MODES.contains(&mode.as_str()) {
                        return Ok(Err(http::error(
                            400,
                            "general_argument_invalid",
                            "Invalid `tlsMode` param: Value must be one of: none, starttls, implicit",
                        )?));
                    }
                    draft.tls_mode = mode;
                    changed = true;
                }
            }
        }
        _ => {
            return Ok(Err(http::error(400, "general_argument_invalid", "Unknown monitor type")?));
        }
    }
    if draft.timeout > draft.interval {
        return Ok(Err(http::error(
            400,
            "general_argument_invalid",
            "Invalid `timeout` param: Value must not be longer than the interval",
        )?));
    }
    Ok(Ok(changed))
}

async fn create_monitor(
    request: &mut Request,
    db: &D1Database,
    project: &str,
    actor: &Actor,
    kind: &str,
) -> Result<Response> {
    let fields = match body_object(request).await? {
        Ok(fields) => fields,
        Err(response) => return Ok(response),
    };
    let monitor_id = match text_field(&fields, "monitorId", 36)? {
        Ok(Some(value)) => value,
        Ok(None) => return param_required("monitorId"),
        Err(response) => return Ok(response),
    };
    let id = if monitor_id == "unique()" {
        identifiers::unique()?
    } else if valid_id(&monitor_id) {
        monitor_id
    } else {
        return invalid_parameter("monitorId", "Value must be a valid custom ID");
    };
    let name = match text_field(&fields, "name", 128)? {
        Ok(Some(value)) => value,
        Ok(None) => return param_required("name"),
        Err(response) => return Ok(response),
    };
    let cooldown = match integer_field(&fields, "cooldown", 300, 2_592_000)? {
        Ok(Some(value)) => value,
        Ok(None) => 3600,
        Err(response) => return Ok(response),
    };
    let notify = match string_list_field(&fields, "notify", 100, 32)? {
        Ok(Some(value)) => value,
        Ok(None) => vec!["owner".to_owned()],
        Err(response) => return Ok(response),
    };
    let notify = match monitor_roles(notify)? {
        Ok(roles) => roles,
        Err(response) => return Ok(response),
    };
    let severity = match text_field(&fields, "severity", 16)? {
        Ok(Some(value)) => value,
        Ok(None) => "warning".to_owned(),
        Err(response) => return Ok(response),
    };
    if !["info", "warning", "error", "critical"].contains(&severity.as_str()) {
        return invalid_parameter("severity", "Value must be one of: info, warning, error, critical");
    }
    let enabled = match boolean_param(&fields, "enabled")? {
        Ok(Some(value)) => value,
        Ok(None) => true,
        Err(response) => return Ok(response),
    };
    let draft = if kind == "usage" {
        let rules = match string_list_field(&fields, "rules", 100, 4096)? {
            Ok(Some(value)) => value,
            Ok(None) => return param_required("rules"),
            Err(response) => return Ok(response),
        };
        let window = match integer_field(&fields, "window", 60, 2_592_000)? {
            Ok(Some(value)) => value,
            Ok(None) => 3600,
            Err(response) => return Ok(response),
        };
        let rules = match parse_rules(&rules) {
            Ok(rules) => rules,
            Err(message) => return rules_invalid(&message),
        };
        let resource_id = match resolve_resource(db, project, &rules).await? {
            Ok(resource_id) => resource_id,
            Err(RuleFailure::Invalid(message)) => return rules_invalid(&message),
            Err(RuleFailure::Missing(message)) => return resource_missing(&message),
        };
        let mut rules = rules;
        rules.resource_id = resource_id;
        MonitorDraft::usage(project, name, &rules, window, cooldown, notify, severity, enabled)
    } else {
        let mut draft = MonitorDraft::probe(project, kind, name, cooldown, notify, severity, enabled);
        match apply_probe_fields(&fields, kind, &mut draft, true)? {
            Ok(_) => {}
            Err(response) => return Ok(response),
        }
        draft
    };
    let team_id = project_team(db, project).await?;
    let now = iso(Date::now().as_millis() as i64)?;
    let insert = draft.insert(db, project, &id, &team_id, &now)?;
    let outbox = db
        .prepare(format!(
            "INSERT INTO platform_outbox (project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT m.project_id, ?2, '', 'monitor.create', 'monitor/' || m.id, {}, ?3
             FROM platform_monitors m
             WHERE m.project_id=?1 AND m.id=?4 AND changes()=1",
            monitor_payload_sql("m")
        ))
        .bind_refs([&D1Type::Text(project), &D1Type::Text(&actor.id), &D1Type::Text(&now), &D1Type::Text(&id)])?;
    let results = db.batch(vec![insert, outbox]).await?;
    let Some(monitor) = results
        .first()
        .ok_or_else(|| worker::Error::RustError("missing monitor create result".into()))?
        .results::<MonitorRow>()?
        .into_iter()
        .next()
    else {
        return monitor_exists();
    };
    Ok(http::json_response(&monitor.model())?.with_status(201))
}

async fn update_monitor(
    request: &mut Request,
    db: &D1Database,
    project: &str,
    actor: &Actor,
    raw: &str,
    kind: &str,
) -> Result<Response> {
    let Some(id) = decode_id(raw) else {
        return invalid_parameter("monitorId", "Value must be a valid UID");
    };
    let Some(monitor) = fetch_monitor(db, project, &id).await? else {
        return monitor_missing();
    };
    if monitor.kind != kind {
        return monitor_type_mismatch(&monitor.id, &monitor.kind, kind);
    }
    let fields = match body_object(request).await? {
        Ok(fields) => fields,
        Err(response) => return Ok(response),
    };
    let mut draft = MonitorDraft::from_row(&monitor);
    let mut changed = false;
    if let Some(name) = match text_field(&fields, "name", 128)? {
        Ok(name) => name,
        Err(response) => return Ok(response),
    } {
        draft.name = name;
        changed = true;
    }
    if let Some(cooldown) = match integer_field(&fields, "cooldown", 300, 2_592_000)? {
        Ok(cooldown) => cooldown,
        Err(response) => return Ok(response),
    } {
        draft.cooldown = cooldown;
        changed = true;
    }
    if let Some(notify) = match string_list_field(&fields, "notify", 100, 32)? {
        Ok(notify) => notify,
        Err(response) => return Ok(response),
    } {
        let notify = match monitor_roles(notify)? {
            Ok(roles) => roles,
            Err(response) => return Ok(response),
        };
        draft.notify = serde_json::to_string(&notify)?;
        changed = true;
    }
    if let Some(severity) = match text_field(&fields, "severity", 16)? {
        Ok(severity) => severity,
        Err(response) => return Ok(response),
    } {
        if !["info", "warning", "error", "critical"].contains(&severity.as_str()) {
            return invalid_parameter("severity", "Value must be one of: info, warning, error, critical");
        }
        draft.severity = severity;
        changed = true;
    }
    if let Some(enabled) = match boolean_param(&fields, "enabled")? {
        Ok(enabled) => enabled,
        Err(response) => return Ok(response),
    } {
        draft.enabled = enabled;
        changed = true;
    }
    if kind == "usage" {
        if let Some(rules) = match string_list_field(&fields, "rules", 100, 4096)? {
            Ok(rules) => rules,
            Err(response) => return Ok(response),
        } {
            let rules = match parse_rules(&rules) {
                Ok(rules) => rules,
                Err(message) => return rules_invalid(&message),
            };
            let resource_id = match resolve_resource(db, project, &rules).await? {
                Ok(resource_id) => resource_id,
                Err(RuleFailure::Invalid(message)) => return rules_invalid(&message),
                Err(RuleFailure::Missing(message)) => return resource_missing(&message),
            };
            draft.metric = rules.metric;
            draft.comparator = rules.comparator;
            draft.threshold = rules.threshold;
            draft.resource_type = rules.resource_type;
            draft.resource_id = resource_id;
            draft.rules = serde_json::to_string(&rules.rules)?;
            changed = true;
        }
        if let Some(window) = match integer_field(&fields, "window", 60, 2_592_000)? {
            Ok(window) => window,
            Err(response) => return Ok(response),
        } {
            draft.window = window;
            changed = true;
        }
    } else {
        match apply_probe_fields(&fields, kind, &mut draft, false)? {
            Ok(fields_changed) => changed |= fields_changed,
            Err(response) => return Ok(response),
        }
    }
    if !changed {
        return http::json_response(&monitor.model());
    }
    let now = iso(Date::now().as_millis() as i64)?;
    let update = draft.update(db, project, &id, &now)?;
    let outbox = db
        .prepare(format!(
            "INSERT INTO platform_outbox (project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT m.project_id, ?3, '', 'monitor.update', 'monitor/' || m.id, {}, ?4
             FROM platform_monitors m
             WHERE m.project_id=?1 AND m.id=?2 AND m.updated_at=?4 AND changes()=1",
            monitor_payload_sql("m")
        ))
        .bind_refs([&D1Type::Text(project), &D1Type::Text(&id), &D1Type::Text(&actor.id), &D1Type::Text(&now)])?;
    let results = db.batch(vec![update, outbox]).await?;
    let Some(monitor) = results
        .first()
        .ok_or_else(|| worker::Error::RustError("missing monitor update result".into()))?
        .results::<MonitorRow>()?
        .into_iter()
        .next()
    else {
        return monitor_missing();
    };
    http::json_response(&monitor.model())
}

async fn delete_monitor(db: &D1Database, project: &str, actor: &Actor, raw: &str) -> Result<Response> {
    let Some(id) = decode_id(raw) else {
        return invalid_parameter("monitorId", "Value must be a valid UID");
    };
    let Some(monitor) = fetch_monitor(db, project, &id).await? else {
        return monitor_missing();
    };
    let now = iso(Date::now().as_millis() as i64)?;
    let payload = monitor.model().to_string();
    let resolve = db
        .prepare(
            "UPDATE platform_monitor_alerts SET status='resolved', resolved_at=?3, updated_at=?3
             WHERE project_id=?1 AND monitor_id=?2 AND status='firing'",
        )
        .bind_refs([&D1Type::Text(project), &D1Type::Text(&id), &D1Type::Text(&now)])?;
    let delete = db
        .prepare("DELETE FROM platform_monitors WHERE project_id=?1 AND id=?2 RETURNING id")
        .bind_refs([&D1Type::Text(project), &D1Type::Text(&id)])?;
    let audit = db
        .prepare(
            "INSERT INTO platform_outbox (project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT ?1, ?2, '', 'monitor.delete', 'monitor/' || ?3, ?4, ?5 WHERE changes()=1",
        )
        .bind_refs([
            &D1Type::Text(project),
            &D1Type::Text(&actor.id),
            &D1Type::Text(&id),
            &D1Type::Text(&payload),
            &D1Type::Text(&now),
        ])?;
    let results = db.batch(vec![resolve, delete, audit]).await?;
    if results
        .get(1)
        .ok_or_else(|| worker::Error::RustError("missing monitor delete result".into()))?
        .results::<String>()?
        .is_empty()
    {
        return monitor_missing();
    }
    Ok(Response::empty()?.with_status(204))
}

/// The monitor as its audit payload carries it. Kept in step with `MonitorRow::model`.
fn monitor_payload_sql(alias: &str) -> String {
    let m = alias;
    format!(
        "json_object(
            '$id', {m}.id,
            '$createdAt', {m}.created_at,
            '$updatedAt', {m}.updated_at,
            'name', {m}.name,
            'projectId', {m}.project_id,
            'rules', json({m}.rules),
            'type', {m}.type,
            'resourceType', {m}.resource_type,
            'resourceId', {m}.resource_id,
            'window', {m}.window_seconds,
            'interval', {m}.interval_seconds,
            'timeout', {m}.timeout_seconds,
            'url', {m}.url,
            'method', {m}.http_method,
            'headers', json({m}.headers),
            'body', {m}.body,
            'statusCodes', json({m}.status_codes),
            'certificateDays', {m}.certificate_days,
            'domain', {m}.domain,
            'record', {m}.record,
            'resolver', {m}.resolver,
            'answer', {m}.answer,
            'host', {m}.host,
            'port', {m}.port,
            'tlsMode', {m}.tls_mode,
            'result', {m}.result,
            'latency', {m}.latency,
            'code', {m}.code,
            'certificateExpiresAt', {m}.certificate_expires_at,
            'cooldown', {m}.cooldown_seconds,
            'enabled', json(CASE WHEN {m}.enabled=1 THEN 'true' ELSE 'false' END),
            'notify', json({m}.notify),
            'severity', {m}.severity,
            'critical', json(CASE WHEN {m}.severity = 'critical' THEN 'true' ELSE 'false' END),
            'status', {m}.status,
            'value', {m}.value,
            'evaluatedAt', {m}.evaluated_at,
            'alertId', {m}.alert_id,
            'triggeredAt', {m}.triggered_at
        )"
    )
}

// ---------------------------------------------------------------------------
// Scheduled evaluation
// ---------------------------------------------------------------------------

/// How many monitors one scheduled run evaluates. Each monitor costs one
/// measurement query and at most one write batch, so a run stays well inside
/// the D1 queries-per-invocation budget; the next run takes the monitors
/// evaluated longest ago.
const EVALUATE_BATCH: usize = 8;

/// What one evaluation pass did, for logs and proofs.
#[derive(Default)]
pub struct Evaluation {
    pub evaluated: usize,
    pub opened: usize,
    pub resolved: usize,
}

#[derive(Default)]
struct Outcome {
    opened: bool,
    resolved: bool,
}

/// Evaluates a bounded page of enabled monitors against their real D1 signals:
/// usage rows in `platform_monitor_usage_metrics`, probe results recorded in
/// `platform_monitor_probe_signals`. Opening an alert, keeping it firing and
/// resolving it follow the reference transitions; a rerun over the same state
/// writes the same rows and fires no second event. No reading means no
/// comparison: the monitor keeps its status and open alert, as the reference
/// does when its usage store has nothing to read.
pub async fn evaluate(env: &Env) -> Result<Evaluation> {
    let db = env.d1("PLATFORM")?;
    let now = Date::now().as_millis() as i64;
    let monitors = db
        .prepare(format!(
            "SELECT {MONITOR_COLUMNS} FROM platform_monitors WHERE enabled=1
             ORDER BY coalesce(evaluated_at,''), sequence LIMIT {EVALUATE_BATCH}"
        ))
        .all()
        .await?
        .results::<MonitorRow>()?;
    let mut evaluation = Evaluation::default();
    for monitor in &monitors {
        let outcome = evaluate_monitor(&db, monitor, now).await?;
        evaluation.evaluated += 1;
        evaluation.opened += usize::from(outcome.opened);
        evaluation.resolved += usize::from(outcome.resolved);
    }
    Ok(evaluation)
}

#[derive(Deserialize)]
struct ProbeSignal {
    result: String,
    latency_ms: Option<i64>,
    code: Option<i64>,
    certificate_expires_at: Option<String>,
}

enum MetricKind {
    Counter,
    Gauge,
    Growth,
}

fn metric_kind(metric: &str) -> MetricKind {
    match metric {
        "realtime.connections" | "users.mau" | "databases.storage" | "storage" | "files.storage" => MetricKind::Gauge,
        "users" => MetricKind::Growth,
        _ => MetricKind::Counter,
    }
}

fn comparator_matches(comparator: &str, value: f64, threshold: f64) -> bool {
    match comparator {
        "greaterThan" => value > threshold,
        "greaterThanEqual" => value >= threshold,
        "lessThan" => value < threshold,
        "lessThanEqual" => value <= threshold,
        _ => false,
    }
}

fn worse(comparator: &str, value: f64, peak: f64) -> bool {
    match comparator {
        "lessThan" | "lessThanEqual" => value < peak,
        _ => value > peak,
    }
}

async fn evaluate_monitor(db: &D1Database, monitor: &MonitorRow, now: i64) -> Result<Outcome> {
    let end = now - USAGE_LAG_MS;
    let evaluated_at = iso(now)?;
    let project = monitor.project_id.as_str();

    let (matches, value, result, latency, code, certificate) = if monitor.kind == "usage" {
        let Some(value) = measure_usage(db, monitor, end).await? else {
            db.prepare("UPDATE platform_monitors SET value=NULL, evaluated_at=?3 WHERE project_id=?1 AND id=?2")
                .bind_refs([&D1Type::Text(project), &D1Type::Text(&monitor.id), &D1Type::Text(&evaluated_at)])?
                .run()
                .await?;
            return Ok(Outcome::default());
        };
        (comparator_matches(&monitor.comparator, value, monitor.threshold), Some(value), None, None, None, None)
    } else {
        let Some(signal) = latest_probe_signal(db, monitor, now).await? else {
            db.prepare("UPDATE platform_monitors SET value=NULL, evaluated_at=?3 WHERE project_id=?1 AND id=?2")
                .bind_refs([&D1Type::Text(project), &D1Type::Text(&monitor.id), &D1Type::Text(&evaluated_at)])?
                .run()
                .await?;
            return Ok(Outcome::default());
        };
        (
            signal.result != "ok",
            None,
            Some(signal.result),
            signal.latency_ms,
            signal.code,
            signal.certificate_expires_at,
        )
    };

    let status = if matches { "firing" } else { "ok" };
    if status == "firing" {
        return open_or_continue(db, monitor, &evaluated_at, status, value, result, latency, code, certificate).await;
    }
    if monitor.status == "firing" || !monitor.alert_id.is_empty() {
        return resolve_alert(
            db,
            monitor,
            &evaluated_at,
            value,
            result.as_deref(),
            latency,
            code,
            certificate.as_deref(),
        )
        .await;
    }
    update_monitor_state(
        db,
        monitor,
        status,
        value,
        &monitor.alert_id,
        monitor.triggered_at.as_deref(),
        result.as_deref(),
        latency,
        code,
        certificate.as_deref(),
        &evaluated_at,
    )
    .await?;
    Ok(Outcome::default())
}

async fn latest_probe_signal(db: &D1Database, monitor: &MonitorRow, now: i64) -> Result<Option<ProbeSignal>> {
    // A signal older than three intervals (and at least five minutes) is
    // treated as missing rather than as the target's current state.
    let max_age = (monitor.interval_seconds.max(60) * 3_000).max(300_000);
    db.prepare(
        "SELECT result, latency_ms, code, certificate_expires_at
         FROM platform_monitor_probe_signals
         WHERE project_id=?1 AND monitor_id=?2 AND checked_at_ms>=?3
         ORDER BY checked_at_ms DESC LIMIT 1",
    )
    .bind_refs([&D1Type::Text(&monitor.project_id), &D1Type::Text(&monitor.id), &D1Type::Real((now - max_age) as f64)])?
    .first(None)
    .await
}

/// The reading a usage monitor compares: a counter summed over its window, a
/// gauge's latest sample, or a gauge's growth over the window.
async fn measure_usage(db: &D1Database, monitor: &MonitorRow, end: i64) -> Result<Option<f64>> {
    let project_scope = monitor.resource_type == "project";
    let kind = metric_kind(&monitor.metric);
    let since = end - monitor.window_seconds * 1000;
    match kind {
        MetricKind::Counter => {
            let sql = if project_scope {
                "SELECT sum(value) AS total, count(*) AS samples FROM platform_monitor_usage_metrics
                 WHERE project_id=?1 AND metric=?2 AND resource_type IN ('', 'project')
                   AND kind='counter' AND time_ms>=?3 AND time_ms<?4"
            } else {
                "SELECT sum(value) AS total, count(*) AS samples FROM platform_monitor_usage_metrics
                 WHERE project_id=?1 AND metric=?2 AND resource_type=?3 AND resource_id=?4
                   AND kind='counter' AND time_ms>=?5 AND time_ms<?6"
            };
            let total = if project_scope {
                db.prepare(sql)
                    .bind_refs([
                        &D1Type::Text(&monitor.project_id),
                        &D1Type::Text(&monitor.metric),
                        &D1Type::Real(since as f64),
                        &D1Type::Real(end as f64),
                    ])?
                    .first::<CounterTotal>(None)
                    .await?
            } else {
                db.prepare(sql)
                    .bind_refs([
                        &D1Type::Text(&monitor.project_id),
                        &D1Type::Text(&monitor.metric),
                        &D1Type::Text(&monitor.resource_type),
                        &D1Type::Text(&monitor.resource_id),
                        &D1Type::Real(since as f64),
                        &D1Type::Real(end as f64),
                    ])?
                    .first::<CounterTotal>(None)
                    .await?
            };
            Ok(total.filter(|total| total.samples > 0).map(|total| total.total.unwrap_or_default().max(0.0)))
        }
        MetricKind::Gauge => {
            let sql = if project_scope {
                "SELECT kind,value,time_ms FROM platform_monitor_usage_metrics
                 WHERE project_id=?1 AND metric=?2 AND resource_type IN ('', 'project')
                   AND time_ms<=?3 AND time_ms>=?4 ORDER BY time_ms DESC LIMIT 1"
            } else {
                "SELECT kind,value,time_ms FROM platform_monitor_usage_metrics
                 WHERE project_id=?1 AND metric=?2 AND resource_type=?3 AND resource_id=?4
                   AND time_ms<=?5 AND time_ms>=?6 ORDER BY time_ms DESC LIMIT 1"
            };
            let latest = if project_scope {
                db.prepare(sql)
                    .bind_refs([
                        &D1Type::Text(&monitor.project_id),
                        &D1Type::Text(&monitor.metric),
                        &D1Type::Real(end as f64),
                        &D1Type::Real((end - GAUGE_MAX_AGE_MS) as f64),
                    ])?
                    .first::<LatestReading>(None)
                    .await?
            } else {
                db.prepare(sql)
                    .bind_refs([
                        &D1Type::Text(&monitor.project_id),
                        &D1Type::Text(&monitor.metric),
                        &D1Type::Text(&monitor.resource_type),
                        &D1Type::Text(&monitor.resource_id),
                        &D1Type::Real(end as f64),
                        &D1Type::Real((end - GAUGE_MAX_AGE_MS) as f64),
                    ])?
                    .first::<LatestReading>(None)
                    .await?
            };
            Ok(latest.map(|latest| latest.value.max(0.0)))
        }
        MetricKind::Growth => {
            let Some(latest) = latest_gauge(db, monitor, end, Some(end - GAUGE_MAX_AGE_MS)).await? else {
                return Ok(None);
            };
            let before = latest_gauge(db, monitor, since, None).await?;
            let previous = before.map_or(0.0, |reading| reading.value);
            Ok(Some((latest.value - previous).max(0.0)))
        }
    }
}

async fn latest_gauge(
    db: &D1Database,
    monitor: &MonitorRow,
    at: i64,
    floor: Option<i64>,
) -> Result<Option<LatestReading>> {
    let project_scope = monitor.resource_type == "project";
    let floor_value = floor.unwrap_or(i64::MIN);
    let sql = if project_scope {
        "SELECT kind,value,time_ms FROM platform_monitor_usage_metrics
         WHERE project_id=?1 AND metric=?2 AND resource_type IN ('', 'project')
           AND kind='gauge' AND time_ms<=?3 AND time_ms>=?4 ORDER BY time_ms DESC LIMIT 1"
    } else {
        "SELECT kind,value,time_ms FROM platform_monitor_usage_metrics
         WHERE project_id=?1 AND metric=?2 AND resource_type=?3 AND resource_id=?4
           AND kind='gauge' AND time_ms<=?5 AND time_ms>=?6 ORDER BY time_ms DESC LIMIT 1"
    };
    if project_scope {
        db.prepare(sql)
            .bind_refs([
                &D1Type::Text(&monitor.project_id),
                &D1Type::Text(&monitor.metric),
                &D1Type::Real(at as f64),
                &D1Type::Real(floor_value as f64),
            ])?
            .first(None)
            .await
    } else {
        db.prepare(sql)
            .bind_refs([
                &D1Type::Text(&monitor.project_id),
                &D1Type::Text(&monitor.metric),
                &D1Type::Text(&monitor.resource_type),
                &D1Type::Text(&monitor.resource_id),
                &D1Type::Real(at as f64),
                &D1Type::Real(floor_value as f64),
            ])?
            .first(None)
            .await
    }
}

async fn open_or_continue(
    db: &D1Database,
    monitor: &MonitorRow,
    evaluated_at: &str,
    status: &str,
    value: Option<f64>,
    result: Option<String>,
    latency: Option<i64>,
    code: Option<i64>,
    certificate: Option<String>,
) -> Result<Outcome> {
    match find_open_alert(db, monitor).await? {
        Some(mut alert) => {
            // Still firing: keep one alert and fold the new reading into it.
            let peak = match value {
                Some(value) if worse(&monitor.comparator, value, alert.peak) => value,
                _ => alert.peak,
            };
            alert.value = value.unwrap_or(alert.value);
            alert.peak = peak;
            alert.result = result.clone().or(alert.result);
            db.batch(vec![
                db.prepare(
                    "UPDATE platform_monitor_alerts
                     SET value=?3, peak=?4, result=?5, updated_at=?6
                     WHERE project_id=?1 AND id=?2 AND status='firing'",
                )
                .bind_refs([
                    &D1Type::Text(&monitor.project_id),
                    &D1Type::Text(&alert.id),
                    &D1Type::Real(alert.value),
                    &D1Type::Real(alert.peak),
                    &result.as_deref().map(D1Type::Text).unwrap_or(D1Type::Null),
                    &D1Type::Text(evaluated_at),
                ])?,
                monitor_state_statement(
                    db,
                    monitor,
                    status,
                    value,
                    &alert.id,
                    monitor.triggered_at.as_deref().or(Some(evaluated_at)),
                    result.as_deref(),
                    latency,
                    code,
                    certificate.as_deref(),
                    evaluated_at,
                )?,
            ])
            .await?;
            return Ok(Outcome::default());
        }
        None => {
            let (alert, opened) = open_alert(
                db,
                monitor,
                evaluated_at,
                status,
                value,
                result.as_deref(),
                latency,
                code,
                certificate.as_deref(),
            )
            .await?;
            return Ok(Outcome { opened, resolved: false });
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn open_alert(
    db: &D1Database,
    monitor: &MonitorRow,
    evaluated_at: &str,
    status: &str,
    value: Option<f64>,
    result: Option<&str>,
    latency: Option<i64>,
    code: Option<i64>,
    certificate: Option<&str>,
) -> Result<(AlertRow, bool)> {
    let base = alert_id(monitor);
    for id in [base.clone(), format!("{base}-2")] {
        let insert = db
            .prepare(
                "INSERT INTO platform_monitor_alerts
                 (project_id,id,monitor_id,name,status,type,resource_type,resource_id,metric,
                  comparator,threshold,value,peak,notifications,rules,severity,result,
                  resolved_at,acknowledged_at,acknowledged_by,acknowledged_by_name,created_at,updated_at)
                 VALUES (?1,?2,?3,?4,'firing',?5,?6,?7,?8,?9,?10,?11,?11,0,?12,?13,?14,
                         NULL,NULL,'','',?15,?15)
                 ON CONFLICT (project_id,id) DO NOTHING
                 RETURNING {ALERT_COLUMNS}",
            )
            .bind_refs([
                &D1Type::Text(&monitor.project_id),
                &D1Type::Text(&id),
                &D1Type::Text(&monitor.id),
                &D1Type::Text(&monitor.name),
                &D1Type::Text(&monitor.kind),
                &D1Type::Text(&monitor.resource_type),
                &D1Type::Text(&monitor.resource_id),
                &D1Type::Text(&monitor.metric),
                &D1Type::Text(&monitor.comparator),
                &D1Type::Real(monitor.threshold),
                &D1Type::Real(value.unwrap_or_default()),
                &D1Type::Text(&monitor.rules),
                &D1Type::Text(&monitor.severity),
                &result.map(D1Type::Text).unwrap_or(D1Type::Null),
                &D1Type::Text(evaluated_at),
            ])?;
        let event = format!("monitors.{}.alerts.{id}.firing", monitor.id);
        let outbox = db
            .prepare(format!(
                "INSERT INTO platform_outbox (project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
                 SELECT a.project_id, '', ?2, '', '', {}, ?4
                 FROM platform_monitor_alerts a
                 WHERE (a.project_id,a.id)=(?1,?3) AND changes()=1",
                alert_payload_sql("a")
            ))
            .bind_refs([
                &D1Type::Text(&monitor.project_id),
                &D1Type::Text(&event),
                &D1Type::Text(&id),
                &D1Type::Text(evaluated_at),
            ])?;
        let state = monitor_state_statement(
            db,
            monitor,
            status,
            value,
            &id,
            monitor.triggered_at.as_deref().or(Some(evaluated_at)),
            result,
            latency,
            code,
            certificate,
            evaluated_at,
        )?;
        let results = db.batch(vec![insert, outbox, state]).await?;
        let inserted = results
            .first()
            .ok_or_else(|| worker::Error::RustError("missing alert open result".into()))?
            .results::<AlertRow>()?
            .into_iter()
            .next();
        if let Some(alert) = inserted {
            return Ok((alert, true));
        }
        if let Some(alert) = fetch_alert(db, &monitor.project_id, &id).await?
            && alert.status == "firing"
        {
            return Ok((alert, false));
        }
    }
    Err(worker::Error::RustError("could not open a unique alert".into()))
}

async fn resolve_alert(
    db: &D1Database,
    monitor: &MonitorRow,
    evaluated_at: &str,
    value: Option<f64>,
    result: Option<&str>,
    latency: Option<i64>,
    code: Option<i64>,
    certificate: Option<&str>,
) -> Result<Outcome> {
    let Some(alert) = find_open_alert(db, monitor).await? else {
        update_monitor_state(
            db,
            monitor,
            "ok",
            value,
            "",
            monitor.triggered_at.as_deref(),
            result,
            latency,
            code,
            certificate,
            evaluated_at,
        )
        .await?;
        return Ok(Outcome::default());
    };
    let event = format!("monitors.{}.alerts.{}.resolved", monitor.id, alert.id);
    let resolve = db
        .prepare(
            "UPDATE platform_monitor_alerts
             SET status='resolved', resolved_at=?3, updated_at=?3
             WHERE project_id=?1 AND id=?2 AND status='firing'",
        )
        .bind_refs([&D1Type::Text(&monitor.project_id), &D1Type::Text(&alert.id), &D1Type::Text(evaluated_at)])?;
    let outbox = db
        .prepare(format!(
            "INSERT INTO platform_outbox (project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT a.project_id, '', ?2, '', '', {}, ?4
             FROM platform_monitor_alerts a
             WHERE (a.project_id,a.id)=(?1,?3) AND changes()=1",
            alert_payload_sql("a")
        ))
        .bind_refs([
            &D1Type::Text(&monitor.project_id),
            &D1Type::Text(&event),
            &D1Type::Text(&alert.id),
            &D1Type::Text(evaluated_at),
        ])?;
    let monitor_state = monitor_state_statement(
        db,
        monitor,
        "ok",
        value,
        "",
        monitor.triggered_at.as_deref(),
        result,
        latency,
        code,
        certificate,
        evaluated_at,
    )?;
    let results = db.batch(vec![resolve, outbox, monitor_state]).await?;
    let resolved =
        results.first().and_then(|result| result.meta().ok().flatten()).and_then(|meta| meta.changes).unwrap_or(0) > 0;
    Ok(Outcome { opened: false, resolved })
}

async fn find_open_alert(db: &D1Database, monitor: &MonitorRow) -> Result<Option<AlertRow>> {
    if !monitor.alert_id.is_empty()
        && let Some(alert) = fetch_alert(db, &monitor.project_id, &monitor.alert_id).await?
        && alert.status == "firing"
    {
        return Ok(Some(alert));
    }
    db.prepare(format!(
        "SELECT {ALERT_COLUMNS} FROM platform_monitor_alerts
         WHERE project_id=?1 AND monitor_id=?2 AND status='firing'
         ORDER BY sequence DESC LIMIT 1"
    ))
    .bind_refs([&D1Type::Text(&monitor.project_id), &D1Type::Text(&monitor.id)])?
    .first(None)
    .await
}

fn alert_id(monitor: &MonitorRow) -> String {
    let seed = monitor.evaluated_at.as_deref().unwrap_or(&monitor.created_at);
    format!("{:x}", Md5::digest(format!("{}:{}", monitor.sequence.unwrap_or(0), seed).as_bytes()))
}

#[allow(clippy::too_many_arguments)]
fn monitor_state_statement<'a>(
    db: &D1Database,
    monitor: &'a MonitorRow,
    status: &str,
    value: Option<f64>,
    alert_id: &str,
    triggered_at: Option<&str>,
    result: Option<&str>,
    latency: Option<i64>,
    code: Option<i64>,
    certificate: Option<&str>,
    evaluated_at: &str,
) -> Result<D1PreparedStatement> {
    db.prepare(
        "UPDATE platform_monitors
         SET status=?3, value=?4, evaluated_at=?5, alert_id=?6, triggered_at=?7,
             result=?8, latency=?9, code=?10, certificate_expires_at=?11
         WHERE project_id=?1 AND id=?2",
    )
    .bind_refs([
        &D1Type::Text(&monitor.project_id),
        &D1Type::Text(&monitor.id),
        &D1Type::Text(status),
        &value.map(D1Type::Real).unwrap_or(D1Type::Null),
        &D1Type::Text(evaluated_at),
        &D1Type::Text(alert_id),
        &triggered_at.map(D1Type::Text).unwrap_or(D1Type::Null),
        &result.map(D1Type::Text).unwrap_or(D1Type::Null),
        &latency.map(|value| D1Type::Real(value as f64)).unwrap_or(D1Type::Null),
        &code.map(|value| D1Type::Real(value as f64)).unwrap_or(D1Type::Null),
        &certificate.map(D1Type::Text).unwrap_or(D1Type::Null),
    ])
}

async fn update_monitor_state(
    db: &D1Database,
    monitor: &MonitorRow,
    status: &str,
    value: Option<f64>,
    alert_id: &str,
    triggered_at: Option<&str>,
    result: Option<&str>,
    latency: Option<i64>,
    code: Option<i64>,
    certificate: Option<&str>,
    evaluated_at: &str,
) -> Result<()> {
    monitor_state_statement(
        db,
        monitor,
        status,
        value,
        alert_id,
        triggered_at,
        result,
        latency,
        code,
        certificate,
        evaluated_at,
    )?
    .run()
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Usage
// ---------------------------------------------------------------------------

async fn list_usage(request: &Request, db: &D1Database, project: &str) -> Result<Response> {
    let mut params = match Params::parse(request, Entity::Monitors) {
        Ok(params) => params,
        Err(QueryError::Invalid) => return query_invalid(),
    };
    params.predicates.push("type = 'usage'".to_owned());
    let (rows, _) = match monitor_page(&mut params, db, project, false).await? {
        Ok(page) => page,
        Err(response) => return Ok(response),
    };
    let mut series = Vec::with_capacity(rows.len());
    for monitor in &rows {
        series.push(usage_series(db, monitor).await?);
    }
    http::json_response(&json!({"interval": "", "metrics": series}))
}

async fn get_usage(db: &D1Database, project: &str, raw: &str) -> Result<Response> {
    let Some(id) = decode_id(raw) else {
        return invalid_parameter("monitorId", "Value must be a valid UID");
    };
    let Some(monitor) = fetch_monitor(db, project, &id).await? else {
        return monitor_missing();
    };
    if monitor.kind != "usage" {
        return monitor_type_mismatch(&monitor.id, &monitor.kind, "usage");
    }
    let series = usage_series(db, &monitor).await?;
    http::json_response(&json!({"interval": "", "metrics": [series]}))
}

async fn usage_series(db: &D1Database, monitor: &MonitorRow) -> Result<Value> {
    let points = usage_points(db, monitor).await?;
    Ok(json!({
        "metric": monitor.metric,
        "monitorId": monitor.id,
        "resourceType": monitor.resource_type,
        "resourceId": monitor.resource_id,
        "points": points,
    }))
}

#[derive(Deserialize)]
struct LatestReading {
    kind: String,
    value: f64,
    time_ms: i64,
}

#[derive(Deserialize)]
struct CounterTotal {
    total: Option<f64>,
    samples: i64,
}

/// The readings the monitor would compare: a counter summed over its window, a
/// gauge's latest sample. No rows means no point at all.
async fn usage_points(db: &D1Database, monitor: &MonitorRow) -> Result<Value> {
    let end = Date::now().as_millis() as i64 - USAGE_LAG_MS;
    let project_scope = monitor.resource_type == "project";
    let latest_sql = if project_scope {
        "SELECT kind,value,time_ms FROM platform_monitor_usage_metrics
         WHERE project_id=?1 AND metric=?2 AND resource_type IN ('', 'project') AND time_ms<=?3
         ORDER BY time_ms DESC LIMIT 1"
    } else {
        "SELECT kind,value,time_ms FROM platform_monitor_usage_metrics
         WHERE project_id=?1 AND metric=?2 AND resource_type=?3 AND resource_id=?4 AND time_ms<=?5
         ORDER BY time_ms DESC LIMIT 1"
    };
    let latest = if project_scope {
        db.prepare(latest_sql)
            .bind_refs([&D1Type::Text(&monitor.project_id), &D1Type::Text(&monitor.metric), &D1Type::Real(end as f64)])?
            .first::<LatestReading>(None)
            .await?
    } else {
        db.prepare(latest_sql)
            .bind_refs([
                &D1Type::Text(&monitor.project_id),
                &D1Type::Text(&monitor.metric),
                &D1Type::Text(&monitor.resource_type),
                &D1Type::Text(&monitor.resource_id),
                &D1Type::Real(end as f64),
            ])?
            .first::<LatestReading>(None)
            .await?
    };
    let Some(latest) = latest else {
        return Ok(json!([]));
    };

    if latest.kind == "counter" {
        let start = end - monitor.window_seconds * 1000;
        let sum_sql = if project_scope {
            "SELECT sum(value) AS total, count(*) AS samples FROM platform_monitor_usage_metrics
             WHERE project_id=?1 AND metric=?2 AND resource_type IN ('', 'project')
               AND kind='counter' AND time_ms>=?3 AND time_ms<?4"
        } else {
            "SELECT sum(value) AS total, count(*) AS samples FROM platform_monitor_usage_metrics
             WHERE project_id=?1 AND metric=?2 AND resource_type=?3 AND resource_id=?4
               AND kind='counter' AND time_ms>=?5 AND time_ms<?6"
        };
        let total = if project_scope {
            db.prepare(sum_sql)
                .bind_refs([
                    &D1Type::Text(&monitor.project_id),
                    &D1Type::Text(&monitor.metric),
                    &D1Type::Real(start as f64),
                    &D1Type::Real(end as f64),
                ])?
                .first::<CounterTotal>(None)
                .await?
        } else {
            db.prepare(sum_sql)
                .bind_refs([
                    &D1Type::Text(&monitor.project_id),
                    &D1Type::Text(&monitor.metric),
                    &D1Type::Text(&monitor.resource_type),
                    &D1Type::Text(&monitor.resource_id),
                    &D1Type::Real(start as f64),
                    &D1Type::Real(end as f64),
                ])?
                .first::<CounterTotal>(None)
                .await?
        };
        return Ok(match total {
            Some(total) if total.samples > 0 => {
                json!([{"time": iso(end)?, "value": number(total.total.unwrap_or_default())}])
            }
            _ => json!([]),
        });
    }

    if latest.time_ms < end - GAUGE_MAX_AGE_MS {
        return Ok(json!([]));
    }
    Ok(json!([{"time": iso(latest.time_ms)?, "value": number(latest.value)}]))
}

// ---------------------------------------------------------------------------
// Query surface
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Entity {
    Monitors,
    Alerts,
}

impl Entity {
    fn table(self) -> &'static str {
        match self {
            Self::Monitors => "platform_monitors",
            Self::Alerts => "platform_monitor_alerts",
        }
    }

    fn search_table(self) -> &'static str {
        match self {
            Self::Monitors => "platform_monitor_search",
            Self::Alerts => "platform_monitor_alert_search",
        }
    }

    fn field(self, name: &str) -> Option<Field> {
        match (self, name) {
            (_, "$id") => Some(Field::IDENTIFIER),
            (_, "$sequence") => Some(Field::SEQUENCE),
            (_, "$createdAt") => Some(Field::CREATED_AT),
            (_, "$updatedAt") => Some(Field::UPDATED_AT),
            (Self::Monitors, "name") => Some(Field::new("name", Kind::Text, "name")),
            (Self::Monitors | Self::Alerts, "type") => Some(Field::KIND),
            (Self::Monitors | Self::Alerts, "resourceType") => Some(Field::RESOURCE_TYPE),
            (Self::Monitors | Self::Alerts, "resourceId") => Some(Field::RESOURCE_ID),
            (Self::Monitors | Self::Alerts, "metric") => Some(Field::METRIC),
            (Self::Monitors | Self::Alerts, "status") => Some(Field::STATUS),
            (Self::Monitors, "enabled") => Some(Field::ENABLED),
            (Self::Monitors, "severity") => Some(Field::SEVERITY),
            (Self::Monitors, "evaluatedAt") => Some(Field::EVALUATED_AT),
            (Self::Monitors, "triggeredAt") => Some(Field::TRIGGERED_AT),
            (Self::Alerts, "monitorId") => Some(Field::MONITOR_ID),
            (Self::Alerts, "resolvedAt") => Some(Field::RESOLVED_AT),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Text,
    Integer,
    Boolean,
}

#[derive(Clone, Copy)]
struct Field {
    sql: &'static str,
    kind: Kind,
    name: &'static str,
}

impl Field {
    const fn new(sql: &'static str, kind: Kind, name: &'static str) -> Self {
        Self { sql, kind, name }
    }

    const IDENTIFIER: Self = Self::new("id", Kind::Text, "$id");
    const SEQUENCE: Self = Self::new("sequence", Kind::Integer, "$sequence");
    const CREATED_AT: Self = Self::new("created_at", Kind::Text, "$createdAt");
    const UPDATED_AT: Self = Self::new("updated_at", Kind::Text, "$updatedAt");
    const KIND: Self = Self::new("type", Kind::Text, "type");
    const RESOURCE_TYPE: Self = Self::new("resource_type", Kind::Text, "resourceType");
    const RESOURCE_ID: Self = Self::new("resource_id", Kind::Text, "resourceId");
    const METRIC: Self = Self::new("metric", Kind::Text, "metric");
    const STATUS: Self = Self::new("status", Kind::Text, "status");
    const SEVERITY: Self = Self::new("severity", Kind::Text, "severity");
    const ENABLED: Self = Self::new("enabled", Kind::Boolean, "enabled");
    const EVALUATED_AT: Self = Self::new("evaluated_at", Kind::Text, "evaluatedAt");
    const TRIGGERED_AT: Self = Self::new("triggered_at", Kind::Text, "triggeredAt");
    const MONITOR_ID: Self = Self::new("monitor_id", Kind::Text, "monitorId");
    const RESOLVED_AT: Self = Self::new("resolved_at", Kind::Text, "resolvedAt");
}

#[derive(Deserialize)]
struct Wire {
    method: String,
    #[serde(default)]
    attribute: String,
    #[serde(default)]
    values: Vec<Value>,
}

struct Cursor {
    id: String,
    before: bool,
}

struct Params {
    predicates: Vec<String>,
    values: Vec<Value>,
    order: Vec<(Field, bool)>,
    cursor: Option<Cursor>,
    limit: i64,
    offset: i64,
    include_total: bool,
    limit_set: bool,
    offset_set: bool,
    cursor_set: bool,
}

#[derive(Clone, Copy)]
enum QueryError {
    Invalid,
}

impl Params {
    fn parse(request: &Request, entity: Entity) -> std::result::Result<Self, QueryError> {
        let url = request.url().map_err(|_| QueryError::Invalid)?;
        let mut params = Self {
            predicates: Vec::new(),
            values: Vec::new(),
            order: Vec::new(),
            cursor: None,
            limit: DEFAULT_LIMIT,
            offset: 0,
            include_total: true,
            limit_set: false,
            offset_set: false,
            cursor_set: false,
        };
        let mut count = 0;
        for (key, value) in url.query_pairs() {
            match key.as_ref() {
                "total" => {
                    params.include_total = match value.as_ref() {
                        "true" | "1" => true,
                        "false" | "0" => false,
                        _ => return Err(QueryError::Invalid),
                    }
                }
                "search" if !value.is_empty() => {
                    params.search(entity, &value, false)?;
                }
                name if name == "queries" || (name.starts_with("queries[") && name.ends_with(']')) => {
                    count += 1;
                    if count > MAX_QUERIES || value.len() > MAX_QUERY_LENGTH {
                        return Err(QueryError::Invalid);
                    }
                    let wire: Wire = serde_json::from_str(&value).map_err(|_| QueryError::Invalid)?;
                    params.apply(entity, wire)?;
                }
                _ => {}
            }
        }
        Ok(params)
    }

    fn apply(&mut self, entity: Entity, wire: Wire) -> std::result::Result<(), QueryError> {
        match wire.method.as_str() {
            "limit" => {
                let value = single_integer(&wire, 1, MAX_LIMIT)?;
                if !self.limit_set {
                    self.limit = value;
                    self.limit_set = true;
                }
                Ok(())
            }
            "offset" => {
                let value = single_integer(&wire, 0, MAX_OFFSET)?;
                if !self.offset_set {
                    self.offset = value;
                    self.offset_set = true;
                }
                Ok(())
            }
            "orderAsc" | "orderDesc" => {
                let field = if wire.attribute.is_empty() {
                    Field::SEQUENCE
                } else {
                    entity.field(&wire.attribute).ok_or(QueryError::Invalid)?
                };
                if field.name == "search" || self.order.len() >= 16 {
                    return Err(QueryError::Invalid);
                }
                self.order.push((field, wire.method == "orderDesc"));
                Ok(())
            }
            "cursorAfter" | "cursorBefore" => {
                let [Value::String(id)] = wire.values.as_slice() else {
                    return Err(QueryError::Invalid);
                };
                if !valid_id(id) {
                    return Err(QueryError::Invalid);
                }
                if !self.cursor_set {
                    self.cursor = Some(Cursor { id: id.clone(), before: wire.method == "cursorBefore" });
                    self.cursor_set = true;
                }
                Ok(())
            }
            _ => {
                let predicate = self.filter(entity, &wire)?;
                self.predicates.push(predicate);
                Ok(())
            }
        }
    }

    fn filter(&mut self, entity: Entity, wire: &Wire) -> std::result::Result<String, QueryError> {
        if wire.values.len() > MAX_QUERY_VALUES {
            return Err(QueryError::Invalid);
        }
        if wire.attribute == "search" {
            let [Value::String(terms)] = wire.values.as_slice() else {
                return Err(QueryError::Invalid);
            };
            if terms.chars().count() > 256 {
                return Err(QueryError::Invalid);
            }
            let negate = match wire.method.as_str() {
                "search" => false,
                "notSearch" => true,
                _ => return Err(QueryError::Invalid),
            };
            return self.search(entity, terms, negate);
        }
        let field = entity.field(&wire.attribute).ok_or(QueryError::Invalid)?;
        let column = field.sql;
        match wire.method.as_str() {
            "equal" | "notEqual" => {
                if wire.values.is_empty() {
                    return Err(QueryError::Invalid);
                }
                let mut slots = Vec::with_capacity(wire.values.len());
                for value in &wire.values {
                    slots.push(self.bind(validated(field, value)?));
                }
                let operator = if wire.method == "equal" { "IN" } else { "NOT IN" };
                let slots = slots.iter().map(|slot| format!("?{slot}")).collect::<Vec<_>>().join(", ");
                Ok(format!("{column} {operator} ({slots})"))
            }
            "lessThan" | "lessThanEqual" | "greaterThan" | "greaterThanEqual" => {
                let [value] = wire.values.as_slice() else {
                    return Err(QueryError::Invalid);
                };
                let slot = self.bind(validated(field, value)?);
                let operator = match wire.method.as_str() {
                    "lessThan" => "<",
                    "lessThanEqual" => "<=",
                    "greaterThan" => ">",
                    _ => ">=",
                };
                Ok(format!("{column} {operator} ?{slot}"))
            }
            "between" | "notBetween" => {
                let [low, high] = wire.values.as_slice() else {
                    return Err(QueryError::Invalid);
                };
                let low = self.bind(validated(field, low)?);
                let high = self.bind(validated(field, high)?);
                let operator = if wire.method == "between" { "BETWEEN" } else { "NOT BETWEEN" };
                Ok(format!("{column} {operator} ?{low} AND ?{high}"))
            }
            "isNull" => Ok(format!("{column} IS NULL")),
            "isNotNull" => Ok(format!("{column} IS NOT NULL")),
            "startsWith" | "endsWith" | "contains" | "notContains" => {
                let [value] = wire.values.as_slice() else {
                    return Err(QueryError::Invalid);
                };
                let slot = self.bind(validated(field, value)?);
                Ok(match wire.method.as_str() {
                    "startsWith" => format!("instr({column}, ?{slot}) = 1"),
                    "endsWith" => format!("substr({column}, -length(?{slot})) = ?{slot}"),
                    "contains" => format!("instr({column}, ?{slot}) > 0"),
                    _ => format!("instr({column}, ?{slot}) = 0"),
                })
            }
            _ => Err(QueryError::Invalid),
        }
    }

    fn search(&mut self, entity: Entity, terms: &str, negate: bool) -> std::result::Result<String, QueryError> {
        if terms.chars().count() > 256 {
            return Err(QueryError::Invalid);
        }
        let expression = terms
            .split_whitespace()
            .filter(|term| term.chars().any(char::is_alphanumeric))
            .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" AND ");
        if expression.is_empty() {
            return Ok(if negate { "1".to_owned() } else { "0".to_owned() });
        }
        let slot = self.bind(Value::String(expression));
        let table = entity.search_table();
        let operator = if negate { "NOT IN" } else { "IN" };
        Ok(format!("rowid {operator} (SELECT rowid FROM {table} WHERE {table} MATCH ?{slot})"))
    }

    fn bind(&mut self, value: Value) -> usize {
        self.values.push(value);
        self.values.len() + 1
    }

    fn effective_order(&self) -> Vec<(Field, bool)> {
        let mut order = self.order.clone();
        if order.is_empty() {
            order.push((Field::SEQUENCE, false));
        }
        let descending = order[0].1;
        if !order.iter().any(|(field, _)| field.sql == "id") {
            order.push((Field::IDENTIFIER, descending));
        }
        order
    }
}

fn single_integer(wire: &Wire, minimum: i64, maximum: i64) -> std::result::Result<i64, QueryError> {
    let [value] = wire.values.as_slice() else {
        return Err(QueryError::Invalid);
    };
    value.as_i64().filter(|value| (minimum..=maximum).contains(value)).ok_or(QueryError::Invalid)
}

fn validated(field: Field, value: &Value) -> std::result::Result<Value, QueryError> {
    match field.kind {
        Kind::Text => value.as_str().map(|text| Value::String(text.to_owned())).ok_or(QueryError::Invalid),
        Kind::Integer => {
            if let Some(number) = value.as_i64() {
                Ok(json!(number))
            } else if let Some(number) = value.as_f64().filter(|number| number.is_finite() && number.fract() == 0.0) {
                Ok(json!(number as i64))
            } else {
                Err(QueryError::Invalid)
            }
        }
        Kind::Boolean => value.as_bool().map(|flag| json!(flag)).ok_or(QueryError::Invalid),
    }
}

// ---------------------------------------------------------------------------
// Pages
// ---------------------------------------------------------------------------

enum CursorLookup {
    Values(Vec<Value>),
    Missing,
    Null(&'static str),
}

async fn cursor_values(
    db: &D1Database,
    entity: Entity,
    project: &str,
    params: &Params,
    order: &[(Field, bool)],
) -> Result<CursorLookup> {
    let Some(cursor) = &params.cursor else {
        return Ok(CursorLookup::Values(Vec::new()));
    };
    let attributes = order.iter().map(|(field, _)| field.sql).collect::<Vec<_>>().join(", ");
    let sql = format!("SELECT json_array({attributes}) AS sort FROM {} WHERE project_id=?1 AND id=?2", entity.table());
    let sort = db
        .prepare(sql)
        .bind_refs([&D1Type::Text(project), &D1Type::Text(&cursor.id)])?
        .first::<String>(Some("sort"))
        .await?;
    let Some(sort) = sort else {
        return Ok(CursorLookup::Missing);
    };
    let values: Vec<Value> = serde_json::from_str(&sort)?;
    if let Some((index, _)) = values.iter().enumerate().find(|(_, value)| value.is_null()) {
        return Ok(CursorLookup::Null(order[index].0.name));
    }
    Ok(CursorLookup::Values(values))
}

fn page_query(
    params: &mut Params,
    entity: Entity,
    columns: &str,
    order: &[(Field, bool)],
    cursor: Option<&[Value]>,
) -> BuiltPage {
    let table = entity.table();
    let count_sql = params.include_total.then(|| {
        format!(
            "SELECT count(*) AS total FROM (SELECT 1 FROM {table} WHERE project_id=?1{} LIMIT 5000)",
            conditions(&params.predicates)
        )
    });
    let count_values = params.values.clone();
    let mut predicates = params.predicates.clone();
    let mut values = params.values.clone();
    let before = params.cursor.as_ref().is_some_and(|cursor| cursor.before);
    if let Some(cursor) = cursor {
        let mut equal = Vec::new();
        let mut clauses = Vec::new();
        for ((field, descending), value) in order.iter().zip(cursor) {
            values.push(value.clone());
            let slot = values.len() + 1;
            let comparison = if *descending != before { "<" } else { ">" };
            let mut parts = equal.clone();
            parts.push(format!("{} {comparison} ?{slot}", field.sql));
            clauses.push(format!("({})", parts.join(" AND ")));
            equal.push(format!("{} = ?{slot}", field.sql));
        }
        if !clauses.is_empty() {
            predicates.push(format!("({})", clauses.join(" OR ")));
        }
    }
    values.push(json!(params.limit));
    let limit = values.len() + 1;
    values.push(json!(params.offset));
    let offset = values.len() + 1;
    let direction = |descending: bool| if descending != before { "DESC" } else { "ASC" };
    let ordering = order
        .iter()
        .map(|(field, descending)| format!("{} {}", field.sql, direction(*descending)))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT {columns} FROM {table} WHERE project_id=?1{} ORDER BY {ordering} LIMIT ?{limit} OFFSET ?{offset}",
        conditions(&predicates)
    );
    BuiltPage { sql, values, count_sql, count_values, before }
}

fn conditions(predicates: &[String]) -> String {
    if predicates.is_empty() { String::new() } else { format!(" AND {}", predicates.join(" AND ")) }
}

struct BuiltPage {
    sql: String,
    values: Vec<Value>,
    count_sql: Option<String>,
    count_values: Vec<Value>,
    before: bool,
}

fn bindings<'a>(project: &'a str, values: &'a [Value]) -> Vec<D1Type<'a>> {
    std::iter::once(D1Type::Text(project)).chain(values.iter().map(binding)).collect()
}

fn binding(value: &Value) -> D1Type<'_> {
    match value {
        Value::String(text) => D1Type::Text(text),
        Value::Bool(flag) => D1Type::Integer(i32::from(*flag)),
        Value::Number(number) => match number.as_i64() {
            Some(value) if value >= i32::MIN as i64 && value <= i32::MAX as i64 => D1Type::Integer(value as i32),
            Some(value) => D1Type::Real(value as f64),
            None => D1Type::Real(number.as_f64().unwrap_or_default()),
        },
        _ => D1Type::Null,
    }
}

#[derive(Deserialize)]
struct TotalRow {
    total: u32,
}

async fn run_page<T: serde::de::DeserializeOwned>(
    db: &D1Database,
    project: &str,
    page: &BuiltPage,
    include_total: bool,
) -> Result<std::result::Result<(Vec<T>, u32), Response>> {
    let statement = db.prepare(&page.sql).bind_refs(bindings(project, &page.values).iter())?;
    let (mut rows, total) = match (include_total, &page.count_sql) {
        (true, Some(count_sql)) => {
            let count = db.prepare(count_sql).bind_refs(bindings(project, &page.count_values).iter())?;
            let results = db.batch(vec![statement, count]).await?;
            let rows = results
                .first()
                .ok_or_else(|| worker::Error::RustError("missing page result".into()))?
                .results::<T>()?;
            let total = results
                .get(1)
                .ok_or_else(|| worker::Error::RustError("missing count result".into()))?
                .results::<TotalRow>()?
                .first()
                .map_or(0, |row| row.total);
            (rows, total)
        }
        _ => (statement.all().await?.results::<T>()?, 0),
    };
    if page.before {
        rows.reverse();
    }
    Ok(Ok((rows, total)))
}

async fn monitor_page(
    params: &mut Params,
    db: &D1Database,
    project: &str,
    include_total: bool,
) -> Result<std::result::Result<(Vec<MonitorRow>, u32), Response>> {
    params.include_total = include_total;
    let order = params.effective_order();
    let cursor = match cursor_values(db, Entity::Monitors, project, params, &order).await? {
        CursorLookup::Values(values) => Some(values),
        CursorLookup::Missing => {
            return Ok(Err(cursor_missing("Monitor", params.cursor.as_ref().expect("cursor looked up"))?));
        }
        CursorLookup::Null(attribute) => return Ok(Err(order_null(attribute)?)),
    };
    let page = page_query(params, Entity::Monitors, MONITOR_COLUMNS, &order, cursor.as_deref());
    run_page::<MonitorRow>(db, project, &page, include_total).await
}

fn cursor_missing(entity: &str, cursor: &Cursor) -> Result<Response> {
    http::error(400, "general_cursor_not_found", &format!("{entity} '{}' for the 'cursor' value not found.", cursor.id))
}

fn order_null(attribute: &str) -> Result<Response> {
    http::error(
        400,
        "database_query_order_null",
        &format!(
            "The order attribute '{attribute}' had a null value. Cursor pagination requires all documents order attribute values are non-null."
        ),
    )
}
