//! `/v1/usage` — project usage events and gauges.
//!
//! The reference aggregates ClickHouse series; this port reads the local D1
//! store. Two kinds of source exist:
//!
//! * `platform_usage_events` / `platform_usage_gauges` hold the series written
//!   by the bounded producers in `0110_notifications_usage.sql` (site logs,
//!   function executions, terminal messages, user and storage mutations) and
//!   by the `workers/stats.rs` gauge sweep.
//! * Request tables the Worker already writes are aggregated live:
//!   `platform_site_logs` serves `network.requests` / `sites.requests`,
//!   `platform_function_executions` serves `executions`, and the current
//!   `platform_storage_files` snapshot serves `files.storage` / `storage`.
//!
//! A metric without a local source answers an empty series. Counts are never
//! synthesised from a metric name.

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result, Url,
    d1::{D1Database, D1Type},
};

use crate::{
    access::{self, Access, Denial, Scope},
    account::invalid_parameter,
    http,
    origin::variable,
    project,
};

const DEFAULT_LIMIT: i64 = 500;
const MAX_LIMIT: i64 = 5000;
const MAX_OFFSET: i64 = 100_000;
const MAX_BUCKETS: i64 = 5000;
const MAX_FILTERS: usize = 10;
const MAX_FILTER_LENGTH: usize = 4096;
const MAX_VALUES: usize = 100;
const DEFAULT_WINDOW_SECONDS: i64 = 7 * 86_400;
const USAGE_READ: &[&str] = &["usage.read"];

const EVENT_DIMENSIONS: &[&str] = &[
    "path",
    "method",
    "status",
    "service",
    "resourceType",
    "country",
    "continentCode",
    "city",
    "region",
    "hostname",
    "ip",
    "osName",
    "clientType",
    "clientName",
    "deviceName",
    "sdk",
    "sdkVersion",
    "resourceId",
    "protocol",
    "accept",
    "acceptLanguage",
    "queryKeys",
    "postalCode",
    "latitude",
    "longitude",
    "timeZone",
    "weatherCode",
    "isp",
    "autonomousSystemNumber",
    "autonomousSystemOrganization",
    "connectionType",
    "connectionUsageType",
    "connectionOrganization",
];

const GAUGE_DIMENSIONS: &[&str] = &["resourceId", "service", "resourceType", "ordinal"];

const EVENT_FILTERS: &[&str] = EVENT_DIMENSIONS;
const GAUGE_FILTERS: &[&str] = GAUGE_DIMENSIONS;

const EVENT_METHODS: &[&str] = &["equal", "notEqual", "contains", "startsWith", "endsWith", "isNull", "isNotNull"];
const GAUGE_METHODS: &[&str] = &["equal", "notEqual", "isNull", "isNotNull"];

pub fn matches(path: &str) -> bool {
    path == "/v1/usage" || path.starts_with("/v1/usage/")
}

pub async fn respond(request: &mut Request, env: &Env) -> Result<Response> {
    let path = request.path();
    let endpoint = match (request.method(), path.as_str()) {
        (Method::Get, "/v1/usage/events") => Endpoint::Events,
        (Method::Get, "/v1/usage/gauges") => Endpoint::Gauges,
        _ => return http::route_not_found(),
    };
    let project = access::request_project(request)?;
    let db = env.d1("PLATFORM")?;
    if let Err(denial) = authorize(request, env, &db, &project, endpoint).await? {
        return denial.response();
    }
    if variable(env, "_APP_USAGE_STATS").as_deref() == Some("disabled") {
        return http::error(
            403,
            "general_usage_disabled",
            "Usage stats are disabled. You can enable them by setting the _APP_USAGE_STATS environment variable of your Appwrite server.",
        );
    }
    let params = match Params::parse(request, endpoint)? {
        Ok(params) => params,
        Err(response) => return Ok(response),
    };
    let series = match aggregate(&db, &project, endpoint, &params).await {
        Ok(series) => series,
        Err(error) => {
            worker::console_error!("usage aggregate failed: {error}");
            return Err(error);
        }
    };
    http::json_response(&json!({
        "interval": params.interval.map_or("", |interval| interval.label),
        "metrics": series,
    }))
}

#[derive(Clone, Copy)]
enum Endpoint {
    Events,
    Gauges,
}

impl Endpoint {
    fn dimensions(self) -> &'static [&'static str] {
        match self {
            Self::Events => EVENT_DIMENSIONS,
            Self::Gauges => GAUGE_DIMENSIONS,
        }
    }

    fn filters(self) -> &'static [&'static str] {
        match self {
            Self::Events => EVENT_FILTERS,
            Self::Gauges => GAUGE_FILTERS,
        }
    }

    fn methods(self) -> &'static [&'static str] {
        match self {
            Self::Events => EVENT_METHODS,
            Self::Gauges => GAUGE_METHODS,
        }
    }

    fn max_dimensions(self) -> usize {
        match self {
            Self::Events => 10,
            Self::Gauges => 2,
        }
    }
}

/// The reference lets a console session act on a project through `mode=admin`,
/// API keys need `usage.read`, and other sessions only read their own console
/// account usage.
async fn authorize(
    request: &Request,
    env: &Env,
    db: &D1Database,
    project: &str,
    _endpoint: Endpoint,
) -> Result<std::result::Result<(), Denial>> {
    if access::admin_mode(request, project)? {
        let rest = db
            .prepare("SELECT rest_enabled FROM platform_projects WHERE id=?1")
            .bind_refs([D1Type::Text(project)].iter())?
            .first::<u8>(Some("rest_enabled"))
            .await?;
        let Some(rest) = rest else { return Ok(Err(Denial::ProjectNotFound)) };
        if rest == 0 {
            return Ok(Err(Denial::ApiDisabled));
        }
        let (_, user) = match project::console_proof(request, db).await? {
            Ok(proof) => proof,
            Err(denial) => return Ok(Err(denial)),
        };
        let member = db
            .prepare(
                "SELECT 1 AS allowed FROM platform_projects p
                 JOIN platform_memberships m
                   ON (m.project_id,m.team_id)=('console',json_extract(p.project_metadata,'$.teamId'))
                 WHERE p.id=?1 AND m.user_id=?2 AND m.confirmed=1
                   AND EXISTS (SELECT 1 FROM json_each(m.roles) role
                     WHERE role.value IN ('owner','admin','developer')
                        OR role.value IN ('project-'||p.id||'-owner','project-'||p.id||'-admin','project-'||p.id||'-developer'))",
            )
            .bind_refs([D1Type::Text(project), D1Type::Text(&user)].iter())?
            .first::<u8>(Some("allowed"))
            .await?;
        return Ok(if member == Some(1) { Ok(()) } else { Err(Denial::Unauthorized) });
    }
    match access::require_project(request, env, Scope::Public, project).await? {
        Access::Granted { key_digest: Some(digest), .. } => {
            let scopes = access::key_scopes(db, project, &digest).await?.unwrap_or_default();
            Ok(if scopes.iter().any(|scope| scope == "usage.read") {
                Ok(())
            } else {
                Err(Denial::key_scope(request, project, USAGE_READ))
            })
        }
        Access::Granted { session: Some(_), .. } if project == "console" => Ok(Ok(())),
        Access::Granted { session: Some(_), .. } => Ok(Err(Denial::Scope { names: USAGE_READ, role: "users" })),
        Access::Granted { .. } => Ok(Err(Denial::Scope { names: USAGE_READ, role: "guests" })),
        Access::Denied(denial) => Ok(Err(denial)),
    }
}

#[derive(Clone, Copy)]
struct Interval {
    label: &'static str,
    seconds: i64,
    default_window: i64,
}

const INTERVALS: &[Interval] = &[
    Interval { label: "1m", seconds: 60, default_window: 3_600 },
    Interval { label: "15m", seconds: 900, default_window: 86_400 },
    Interval { label: "30m", seconds: 1_800, default_window: 172_800 },
    Interval { label: "1h", seconds: 3_600, default_window: 604_800 },
    Interval { label: "1d", seconds: 86_400, default_window: 2_592_000 },
];

#[derive(Clone, Copy, PartialEq)]
enum OrderBy {
    Time,
    Value,
}

#[derive(Clone, Copy, PartialEq)]
enum Direction {
    Asc,
    Desc,
}

struct Params {
    metrics: Vec<String>,
    filters: Vec<Filter>,
    interval: Option<Interval>,
    dimensions: Vec<&'static str>,
    start_ms: i64,
    end_ms: i64,
    order_by: OrderBy,
    direction: Direction,
    limit: i64,
    offset: i64,
    aggregate_max: bool,
}

impl Params {
    fn parse(request: &Request, endpoint: Endpoint) -> Result<std::result::Result<Self, Response>> {
        let url = request.url()?;
        let metrics_raw = collect(&url, "metrics");
        if metrics_raw.len() > 10 {
            return Ok(Err(invalid_parameter("metrics", "Value must be an array with no more than 10 items")?));
        }
        let metrics = dedupe(metrics_raw);
        if metrics.iter().any(|metric| metric.chars().count() > 255) {
            return Ok(Err(invalid_parameter("metrics", "Value must be a valid string no longer than 255 chars")?));
        }
        let interval = match single(&url, "interval") {
            Some(value) => match parse_interval(&value) {
                Some(interval) => Some(interval),
                None => {
                    return Ok(Err(invalid_parameter("interval", "Value must be one of (1m, 15m, 30m, 1h, 1d)")?));
                }
            },
            None => match single(&url, "period") {
                Some(value) => match parse_interval(&value) {
                    Some(interval) => Some(interval),
                    None => {
                        return Ok(Err(invalid_parameter("period", "Value must be one of (1m, 15m, 30m, 1h, 1d)")?));
                    }
                },
                None => None,
            },
        };
        let dimensions_raw = collect(&url, "dimensions");
        if dimensions_raw.len() > endpoint.max_dimensions() {
            return Ok(Err(invalid_parameter(
                "dimensions",
                &format!("Value must be an array with no more than {} items", endpoint.max_dimensions()),
            )?));
        }
        let mut dimensions = Vec::new();
        for dimension in dimensions_raw.iter().filter(|value| !value.is_empty()) {
            let Some(dimension) = endpoint.dimensions().iter().copied().find(|name| *name == dimension.as_str()) else {
                return Ok(Err(invalid_parameter(
                    "dimensions",
                    &format!("Value must be one of ({})", endpoint.dimensions().join(", ")),
                )?));
            };
            if !dimensions.contains(&dimension) {
                dimensions.push(dimension);
            }
        }
        let queries = collect(&url, "queries");
        if queries.len() > MAX_FILTERS || queries.iter().any(|value| value.chars().count() > MAX_FILTER_LENGTH) {
            return Ok(Err(http::error(
                400,
                "general_query_invalid",
                "Invalid query: too many or too long filter queries",
            )?));
        }
        let filters = match parse_filters(&queries, endpoint) {
            Ok(filters) => filters,
            Err(detail) => return Ok(Err(http::error(400, "general_query_invalid", &detail)?)),
        };
        let end_ms = match single(&url, "endAt").filter(|value| !value.is_empty()) {
            Some(value) => match parse_time(&value) {
                Some(time) => time,
                None => {
                    return Ok(Err(invalid_parameter(
                        "endAt",
                        "Value must be valid date between 0000-01-01 00:00:00 and 9999-12-31 00:00:00.",
                    )?));
                }
            },
            None => Date::now().as_millis() as i64,
        };
        let start_ms = match single(&url, "startAt").filter(|value| !value.is_empty()) {
            Some(value) => match parse_time(&value) {
                Some(time) => time,
                None => {
                    return Ok(Err(invalid_parameter(
                        "startAt",
                        "Value must be valid date between 0000-01-01 00:00:00 and 9999-12-31 00:00:00.",
                    )?));
                }
            },
            None => match single(&url, "range").filter(|value| !value.is_empty()) {
                Some(value) => match parse_duration(&value) {
                    Some(seconds) => end_ms.saturating_sub(seconds.saturating_mul(1000)),
                    None => {
                        return Ok(Err(invalid_parameter(
                            "range",
                            "Value must be a duration such as 24h, 7d, 30d or 90d",
                        )?));
                    }
                },
                None => {
                    let window = interval.map_or(DEFAULT_WINDOW_SECONDS, |interval| interval.default_window);
                    end_ms.saturating_sub(window * 1000)
                }
            },
        };
        if let Some(interval) = interval {
            let buckets =
                (end_ms.saturating_sub(start_ms).max(0) as f64 / (interval.seconds * 1000) as f64).ceil() as i64;
            if buckets > MAX_BUCKETS {
                return Ok(Err(http::error(
                    400,
                    "general_argument_invalid",
                    &format!(
                        "Time range × interval would produce {buckets} buckets (max {MAX_BUCKETS}). Use a coarser interval or narrow the range."
                    ),
                )?));
            }
        }
        let order_by = match single(&url, "orderBy").as_deref() {
            None | Some("time") => OrderBy::Time,
            Some("value") => OrderBy::Value,
            Some(_) => return Ok(Err(invalid_parameter("orderBy", "Value must be one of (time, value)")?)),
        };
        let direction = match single(&url, "orderDir").as_deref() {
            None | Some("desc") => Direction::Desc,
            Some("asc") => Direction::Asc,
            Some(_) => return Ok(Err(invalid_parameter("orderDir", "Value must be one of (asc, desc)")?)),
        };
        let limit = match single(&url, "limit") {
            Some(value) => match value.parse::<i64>() {
                Ok(limit) if (1..=MAX_LIMIT).contains(&limit) => limit,
                _ => {
                    return Ok(Err(invalid_parameter(
                        "limit",
                        &format!("Value must be a valid range between 1 and {}", MAX_LIMIT),
                    )?));
                }
            },
            None => DEFAULT_LIMIT,
        };
        let offset = match single(&url, "offset") {
            Some(value) => match value.parse::<i64>() {
                Ok(offset) if (0..=MAX_OFFSET).contains(&offset) => offset,
                _ => {
                    return Ok(Err(invalid_parameter(
                        "offset",
                        &format!("Value must be a valid range between 0 and {}", MAX_OFFSET),
                    )?));
                }
            },
            None => 0,
        };
        let aggregate_max = match single(&url, "aggregate").as_deref() {
            None | Some("last") => false,
            Some("max") => true,
            Some(_) => return Ok(Err(invalid_parameter("aggregate", "Value must be one of (last, max)")?)),
        };
        if matches!(endpoint, Endpoint::Events)
            && (metrics.iter().any(|metric| metric.as_str() == "realtime.connections"))
        {
            return Ok(Err(http::error(
                400,
                "general_argument_invalid",
                "Metric `realtime.connections` is only available from GET /v1/usage/gauges, which reports the concurrent level. Pair it with `aggregate=max` for the peak over a window.",
            )?));
        }
        Ok(Ok(Self {
            metrics,
            filters,
            interval,
            dimensions,
            start_ms,
            end_ms,
            order_by,
            direction,
            limit,
            offset,
            aggregate_max,
        }))
    }

    /// Compile the filters against a subquery exposing `dimensions`. Returns
    /// the SQL fragment and appends bindings to `values` (indices are 1-based).
    fn filter_sql(&self, values: &mut Vec<Val>) -> String {
        if self.filters.is_empty() {
            return "1".to_owned();
        }
        self.filters.iter().map(|filter| filter.sql(values)).collect::<Vec<_>>().join(" AND ")
    }
}

fn dedupe(values: Vec<String>) -> Vec<String> {
    let mut unique = Vec::new();
    for value in values.into_iter().filter(|value| !value.is_empty()) {
        if !unique.contains(&value) {
            unique.push(value);
        }
    }
    unique
}

fn collect(url: &Url, name: &str) -> Vec<String> {
    let prefixed = format!("{name}[");
    url.query_pairs()
        .filter(|(key, _)| key.as_ref() == name || (key.starts_with(&prefixed) && key.ends_with(']')))
        .map(|(_, value)| value.into_owned())
        .collect()
}

fn single(url: &Url, name: &str) -> Option<String> {
    url.query_pairs().filter(|(key, _)| key.as_ref() == name).last().map(|(_, value)| value.into_owned())
}

fn parse_interval(value: &str) -> Option<Interval> {
    INTERVALS.iter().find(|interval| interval.label == value).copied()
}

fn parse_time(value: &str) -> Option<i64> {
    if let Ok(value) = chrono::DateTime::parse_from_rfc3339(value) {
        return Some(value.timestamp_millis());
    }
    for format in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M:%S"] {
        if let Ok(value) = chrono::NaiveDateTime::parse_from_str(value, format) {
            return Some(value.and_utc().timestamp_millis());
        }
    }
    chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .ok()
        .and_then(|value| value.and_hms_opt(0, 0, 0))
        .map(|value| value.and_utc().timestamp_millis())
}

fn parse_duration(value: &str) -> Option<i64> {
    for (suffix, factor) in [("s", 1), ("m", 60), ("h", 3_600), ("d", 86_400), ("w", 604_800)] {
        if let Some(number) = value.strip_suffix(suffix)
            && let Ok(number) = number.parse::<i64>()
            && number > 0
        {
            return number.checked_mul(factor);
        }
    }
    None
}

struct Filter {
    attribute: &'static str,
    method: FilterMethod,
    values: Vec<String>,
}

#[derive(Clone, Copy)]
enum FilterMethod {
    Equal,
    NotEqual,
    Contains,
    StartsWith,
    EndsWith,
    IsNull,
    IsNotNull,
}

impl Filter {
    fn sql(&self, values: &mut Vec<Val>) -> String {
        let column = format!("CAST(json_extract(dimensions, '$.{}') AS TEXT)", self.attribute);
        match self.method {
            FilterMethod::Equal | FilterMethod::NotEqual => {
                values.push(Val::Text(serde_json::to_string(&self.values).expect("filter values")));
                let parameter = values.len();
                let operator = if matches!(self.method, FilterMethod::Equal) { "IN" } else { "NOT IN" };
                format!("{column} {operator} (SELECT value FROM json_each(?{parameter}))")
            }
            FilterMethod::Contains | FilterMethod::StartsWith | FilterMethod::EndsWith => {
                values.push(Val::Text(serde_json::to_string(&self.values).expect("filter values")));
                let parameter = values.len();
                let needle = match self.method {
                    FilterMethod::StartsWith => {
                        format!("substr({column},1,length(needle.value))=needle.value")
                    }
                    FilterMethod::EndsWith => format!(
                        "length({column})>=length(needle.value) AND substr({column},length({column})-length(needle.value)+1)=needle.value"
                    ),
                    _ => format!("instr({column},needle.value)>0"),
                };
                format!(
                    "{column} IS NOT NULL AND EXISTS (SELECT 1 FROM json_each(?{parameter}) AS needle WHERE {needle})"
                )
            }
            FilterMethod::IsNull | FilterMethod::IsNotNull => {
                format!("{column} IS {}NULL", if matches!(self.method, FilterMethod::IsNull) { "" } else { "NOT " })
            }
        }
    }
}

#[derive(Deserialize)]
struct Wire {
    method: String,
    #[serde(default)]
    attribute: String,
    #[serde(default)]
    values: Vec<Value>,
}

fn parse_filters(queries: &[String], endpoint: Endpoint) -> std::result::Result<Vec<Filter>, String> {
    let mut filters = Vec::new();
    for query in queries {
        let wire = parse_wire(query).ok_or_else(|| "Invalid query".to_owned())?;
        if wire.attribute.is_empty() {
            return Err(format!(
                "Structural queries (limit, offset, order, select, …) are not allowed in queries[]. Allowed methods: {}",
                endpoint.methods().join(", ")
            ));
        }
        let Some(attribute) = endpoint.filters().iter().copied().find(|name| *name == wire.attribute.as_str()) else {
            return Err(format!(
                "Filtering on attribute '{}' is not supported. Allowed: {}",
                wire.attribute,
                endpoint.filters().join(", ")
            ));
        };
        let Some(method) = filter_method(&wire.method, endpoint) else {
            return Err(format!(
                "Query method '{}' is not supported. Allowed: {}",
                wire.method,
                endpoint.methods().join(", ")
            ));
        };
        if wire.values.len() > MAX_VALUES {
            return Err("Invalid query: too many values".to_owned());
        }
        let values = wire
            .values
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| "Invalid query: usage filter values must be strings".to_owned())
            })
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if matches!(method, FilterMethod::IsNull | FilterMethod::IsNotNull) && !values.is_empty() {
            return Err("Invalid query".to_owned());
        }
        if !matches!(method, FilterMethod::IsNull | FilterMethod::IsNotNull) && values.is_empty() {
            return Err("Invalid query".to_owned());
        }
        filters.push(Filter { attribute, method, values });
    }
    Ok(filters)
}

fn filter_method(method: &str, endpoint: Endpoint) -> Option<FilterMethod> {
    if !endpoint.methods().contains(&method) {
        return None;
    }
    Some(match method {
        "equal" => FilterMethod::Equal,
        "notEqual" => FilterMethod::NotEqual,
        "contains" => FilterMethod::Contains,
        "startsWith" => FilterMethod::StartsWith,
        "endsWith" => FilterMethod::EndsWith,
        "isNull" => FilterMethod::IsNull,
        _ => FilterMethod::IsNotNull,
    })
}

/// Accept the SDK wire form (`{"method":…}`) and the string form shown in the
/// endpoint description (`equal("resourceType", ["bucket"])`).
fn parse_wire(value: &str) -> Option<Wire> {
    if let Ok(wire) = serde_json::from_str::<Wire>(value) {
        return Some(wire);
    }
    let (method, rest) = value.trim().split_once('(')?;
    let rest = rest.strip_suffix(')')?.trim();
    let method = method.trim().to_owned();
    if matches!(method.as_str(), "isNull" | "isNotNull") {
        let attribute: String = serde_json::from_str(rest).ok()?;
        return Some(Wire { method, attribute, values: Vec::new() });
    }
    let (attribute, values) = rest.split_once(',')?;
    let attribute: String = serde_json::from_str(attribute.trim()).ok()?;
    let values: Vec<Value> = serde_json::from_str(values.trim()).ok()?;
    Some(Wire { method, attribute, values })
}

#[derive(Clone)]
enum Val {
    Text(String),
    Real(f64),
}

fn binding(value: &Val) -> D1Type<'_> {
    match value {
        Val::Text(value) => D1Type::Text(value),
        Val::Real(value) => D1Type::Real(*value),
    }
}

fn bindings(values: &[Val]) -> Vec<D1Type<'_>> {
    values.iter().map(binding).collect()
}

fn base_values(project: &str, metric: &str, params: &Params) -> Vec<Val> {
    vec![
        Val::Text(project.to_owned()),
        Val::Text(metric.to_owned()),
        Val::Real(params.start_ms as f64),
        Val::Real(params.end_ms as f64),
    ]
}

fn timestamp(ms: i64) -> Result<String> {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|date| date.to_rfc3339_opts(chrono::SecondsFormat::Millis, false))
        .ok_or_else(|| worker::Error::RustError("invalid usage bucket time".into()))
}

#[derive(Clone)]
struct Point {
    metric: String,
    time: Option<i64>,
    value: f64,
    dimensions: Vec<(&'static str, String)>,
}

async fn aggregate(db: &D1Database, project: &str, endpoint: Endpoint, params: &Params) -> Result<Vec<Value>> {
    if matches!(endpoint, Endpoint::Events) && params.interval.is_none() && params.dimensions.is_empty() {
        let mut series = Vec::new();
        for metric in &params.metrics {
            let value = events_total(db, project, metric, params).await?;
            series.push(json!({
                "metric": metric,
                "points": [data_point(json!(timestamp(params.end_ms)?), json!(value), &[])],
            }));
        }
        return Ok(series);
    }
    if matches!(endpoint, Endpoint::Gauges) && params.interval.is_none() && params.dimensions.is_empty() {
        let mut series = Vec::new();
        for metric in &params.metrics {
            series.push(json!({
                "metric": metric,
                "points": gauge_snapshot(db, project, metric, params).await?,
            }));
        }
        return Ok(series);
    }
    let mut grouped: HashMap<String, Vec<Point>> = HashMap::new();
    let cap = params.limit.saturating_add(params.offset);
    for metric in &params.metrics {
        let points = match endpoint {
            Endpoint::Events => events_groups(db, project, metric, params, cap).await?,
            Endpoint::Gauges => gauge_groups(db, project, metric, params, cap).await?,
        };
        grouped.insert(metric.clone(), points);
    }
    let mut all: Vec<Point> = grouped.values().flatten().cloned().collect();
    let time_order = params.interval.is_some() && params.order_by == OrderBy::Time;
    all.sort_by(|left, right| {
        let ordering = if time_order {
            left.time.cmp(&right.time)
        } else {
            left.value.partial_cmp(&right.value).unwrap_or(std::cmp::Ordering::Equal)
        };
        let ordering = match params.direction {
            Direction::Asc => ordering,
            Direction::Desc => ordering.reverse(),
        };
        ordering.then_with(|| left.metric.cmp(&right.metric)).then_with(|| left.dimensions.cmp(&right.dimensions))
    });
    let offset = params.offset.max(0) as usize;
    let limit = params.limit.max(0) as usize;
    let page = all.into_iter().skip(offset).take(limit);
    let mut selected: HashMap<String, Vec<Point>> = HashMap::new();
    for point in page {
        selected.entry(point.metric.clone()).or_default().push(point);
    }
    let mut series = Vec::new();
    for metric in &params.metrics {
        let points = selected.remove(metric).unwrap_or_default();
        let points = points
            .iter()
            .map(|point| point_json(endpoint, point, params.interval.is_some()))
            .collect::<Result<Vec<_>>>()?;
        series.push(json!({"metric": metric, "points": points}));
    }
    Ok(series)
}

fn point_json(endpoint: Endpoint, point: &Point, interval: bool) -> Result<Value> {
    let (value, time) = match endpoint {
        // Event groups are summed counts; a flat breakdown has no time axis.
        Endpoint::Events => (json!(point.value as i64), point.time.filter(|_| interval)),
        Endpoint::Gauges => (json!(point.value), point.time),
    };
    let time = match time {
        Some(time) => json!(timestamp(time)?),
        None => Value::Null,
    };
    Ok(data_point(time, value, &point.dimensions))
}

/// Every rule of the reference `UsageDataPoint` model, in its order, after
/// `time` and `value`; a rule the point is not broken down by answers null.
const POINT_DIMENSIONS: &[&str] = &[
    "path",
    "method",
    "status",
    "service",
    "country",
    "region",
    "hostname",
    "ip",
    "protocol",
    "accept",
    "acceptLanguage",
    "queryKeys",
    "osName",
    "clientType",
    "clientName",
    "sdk",
    "sdkVersion",
    "deviceName",
    "resourceId",
    "resourceType",
    "ordinal",
];

fn data_point(time: Value, value: Value, dimensions: &[(&'static str, String)]) -> Value {
    let mut model = Map::new();
    model.insert("time".to_owned(), time);
    model.insert("value".to_owned(), php_float(value));
    for name in POINT_DIMENSIONS {
        let found = dimensions.iter().find(|(dimension, _)| dimension == name);
        model.insert((*name).to_owned(), found.map_or(Value::Null, |(_, value)| json!(value)));
    }
    Value::Object(model)
}

/// `UsageDataPoint.value` is a `TYPE_FLOAT` rule and `Response::send()` encodes
/// without `JSON_PRESERVE_ZERO_FRACTION`, so an integral gauge reads `4096`, not
/// `4096.0`; a fractional value keeps its fraction.
fn php_float(value: Value) -> Value {
    match value.as_f64() {
        Some(number)
            if value.is_f64()
                && number.is_finite()
                && number.fract() == 0.0
                && number.abs() < 9_007_199_254_740_992.0 =>
        {
            json!(number as i64)
        }
        _ => value,
    }
}

async fn events_total(db: &D1Database, project: &str, metric: &str, params: &Params) -> Result<i64> {
    let mut values = base_values(project, metric, params);
    let filters = params.filter_sql(&mut values);
    let source = event_source(db, project, metric, params).await?;
    let sql = format!("SELECT COALESCE(SUM(value),0) AS value FROM ({source}) WHERE {filters}");
    let value = db.prepare(sql).bind_refs(bindings(&values).iter())?.first::<f64>(Some("value")).await?.unwrap_or(0.0);
    Ok(value as i64)
}

async fn events_groups(db: &D1Database, project: &str, metric: &str, params: &Params, cap: i64) -> Result<Vec<Point>> {
    let mut values = base_values(project, metric, params);
    let filters = params.filter_sql(&mut values);
    let source = event_source(db, project, metric, params).await?;
    let bucket = params.interval.map(|interval| {
        let step = interval.seconds * 1000;
        let parameter = values.len() + 1;
        values.push(Val::Real(step as f64));
        (format!("time_ms - (time_ms % ?{parameter})"), step)
    });
    let dims = dimension_columns(&params.dimensions);
    let mut select = Vec::new();
    if bucket.is_some() {
        select.push(format!("{} AS bucket", bucket.as_ref().expect("bucket").0));
    }
    select.extend(dims.iter().map(|(expression, alias)| format!("{expression} AS {alias}")));
    select.push("SUM(value) AS value".to_owned());
    let mut group = Vec::new();
    if bucket.is_some() {
        group.push("bucket".to_owned());
    }
    group.extend(dims.iter().map(|(_, alias)| alias.clone()));
    let order = match (params.direction, params.order_by) {
        (Direction::Asc, OrderBy::Time) if bucket.is_some() => "bucket ASC",
        (Direction::Desc, OrderBy::Time) if bucket.is_some() => "bucket DESC",
        (Direction::Asc, _) => "value ASC",
        (Direction::Desc, _) => "value DESC",
    };
    let limit = values.len() + 1;
    values.push(Val::Real(cap.max(1) as f64));
    let offset = values.len() + 1;
    values.push(Val::Real(0.0));
    let sql = format!(
        "SELECT {} FROM ({source}) WHERE {filters} GROUP BY {} ORDER BY {order} LIMIT ?{limit} OFFSET ?{offset}",
        select.join(", "),
        if group.is_empty() { "1".to_owned() } else { group.join(", ") },
    );
    let rows = db.prepare(sql).bind_refs(bindings(&values).iter())?.all().await?;
    let mut points = Vec::new();
    for row in rows.results::<Value>()? {
        points.push(Point {
            metric: metric.to_owned(),
            time: bucket.as_ref().and_then(|_| row.get("bucket").and_then(Value::as_i64)),
            value: row.get("value").and_then(Value::as_f64).unwrap_or(0.0),
            dimensions: extract_dimensions(&row, &params.dimensions),
        });
    }
    Ok(points)
}

async fn gauge_snapshot(db: &D1Database, project: &str, metric: &str, params: &Params) -> Result<Vec<Value>> {
    let points = gauge_pipeline_snapshot(db, project, metric, params).await?;
    if points.is_empty() && is_live_gauge(metric) {
        return storage_snapshot(db, project, metric, params).await;
    }
    Ok(points)
}

async fn gauge_pipeline_snapshot(db: &D1Database, project: &str, metric: &str, params: &Params) -> Result<Vec<Value>> {
    let source = GAUGE_SOURCE;
    let time = params.interval.map_or(params.end_ms, |interval| bucket_start(params.end_ms, interval));
    if params.aggregate_max {
        let mut values = base_values(project, metric, params);
        let filters = params.filter_sql(&mut values);
        let max: Option<f64> = db
            .prepare(format!("SELECT MAX(value) AS value FROM ({source}) WHERE {filters}"))
            .bind_refs(bindings(&values).iter())?
            .first::<Option<f64>>(Some("value"))
            .await?
            .flatten();
        let mut seed_values = vec![Val::Text(project.to_owned()), Val::Text(metric.to_owned())];
        let seed_filters = params.filter_sql(&mut seed_values);
        let start_parameter = seed_values.len() + 1;
        seed_values.push(Val::Real(params.start_ms as f64));
        let seed: Option<f64> = db
            .prepare(format!(
                "SELECT value FROM (
                   SELECT metric,time_ms,value,dimensions FROM platform_usage_gauges
                   WHERE project_id=?1 AND metric=?2
                 ) WHERE {seed_filters} AND time_ms<?{start_parameter} ORDER BY time_ms DESC LIMIT 1"
            ))
            .bind_refs(bindings(&seed_values).iter())?
            .first::<Option<f64>>(Some("value"))
            .await?
            .flatten();
        let value = match (max, seed) {
            (None, None) => return Ok(Vec::new()),
            (Some(max), Some(seed)) => max.max(seed),
            (Some(max), None) => max,
            (None, Some(seed)) => seed,
        };
        return Ok(vec![data_point(json!(timestamp(time)?), json!(value), &[])]);
    }
    let mut values = base_values(project, metric, params);
    let filters = params.filter_sql(&mut values);
    let row = db
        .prepare(format!("SELECT value,time_ms FROM ({source}) WHERE {filters} ORDER BY time_ms DESC LIMIT 1"))
        .bind_refs(bindings(&values).iter())?
        .first::<Snapshot>(None)
        .await?;
    match row {
        Some(row) => Ok(vec![data_point(json!(timestamp(row.time_ms)?), json!(row.value), &[])]),
        None => Ok(Vec::new()),
    }
}

#[derive(Deserialize)]
struct Snapshot {
    value: f64,
    time_ms: i64,
}

async fn storage_snapshot(db: &D1Database, project: &str, _metric: &str, params: &Params) -> Result<Vec<Value>> {
    // A live total is only a valid gauge for a window that includes now.
    let now = Date::now().as_millis() as i64;
    if !params.filters.is_empty() || params.start_ms > now || params.end_ms < now - 300_000 {
        return Ok(Vec::new());
    }
    let value: f64 = db
        .prepare(
            "SELECT COALESCE(SUM(CAST(json_extract(response,'$.sizeActual') AS REAL)),0) AS value
             FROM platform_storage_files WHERE project_id=?1 AND state='ready'",
        )
        .bind_refs([D1Type::Text(project)].iter())?
        .first::<f64>(Some("value"))
        .await?
        .unwrap_or(0.0);
    let time = params.interval.map_or(params.end_ms, |interval| bucket_start(params.end_ms, interval));
    Ok(vec![data_point(json!(timestamp(time)?), json!(value), &[])])
}

async fn gauge_groups(db: &D1Database, project: &str, metric: &str, params: &Params, cap: i64) -> Result<Vec<Point>> {
    let mut values = base_values(project, metric, params);
    let filters = params.filter_sql(&mut values);
    let bucket = params.interval.map(|interval| {
        let step = interval.seconds * 1000;
        let parameter = values.len() + 1;
        values.push(Val::Real(step as f64));
        (format!("time_ms - (time_ms % ?{parameter})"), step)
    });
    let dims = dimension_columns(&params.dimensions);
    let time_order = params.interval.is_some() && params.order_by == OrderBy::Time;
    let order = match (params.direction, time_order) {
        (Direction::Asc, true) => "bucket ASC",
        (Direction::Desc, true) => "bucket DESC",
        (Direction::Asc, false) => "value ASC",
        (Direction::Desc, false) => "value DESC",
    };
    let mut partition = Vec::new();
    let mut grouping = Vec::new();
    if let Some((expression, _)) = &bucket {
        // SQLite does not accept a select alias inside the same query's window
        // PARTITION BY, so the window repeats the expressions.
        partition.push(expression.clone());
        grouping.push("bucket".to_owned());
    }
    partition.extend(dims.iter().map(|(expression, _)| expression.clone()));
    grouping.extend(dims.iter().map(|(_, alias)| alias.clone()));
    let mut select = Vec::new();
    if bucket.is_some() {
        select.push(format!("{} AS bucket", bucket.as_ref().expect("bucket").0));
    }
    select.extend(dims.iter().map(|(expression, alias)| format!("{expression} AS {alias}")));
    select.push(if params.aggregate_max { "MAX(value) AS value".to_owned() } else { "value".to_owned() });
    if !params.aggregate_max {
        select.push("time_ms".to_owned());
        select.push(format!(
            "ROW_NUMBER() OVER (PARTITION BY {} ORDER BY time_ms DESC) AS rn",
            if partition.is_empty() { "1".to_owned() } else { partition.join(", ") }
        ));
    }
    let limit = values.len() + 1;
    values.push(Val::Real(cap.max(1) as f64));
    let offset = values.len() + 1;
    values.push(Val::Real(0.0));
    let sql = if params.aggregate_max {
        format!(
            "SELECT {} FROM ({GAUGE_SOURCE}) WHERE {filters} GROUP BY {} ORDER BY {order} LIMIT ?{limit} OFFSET ?{offset}",
            select.join(", "),
            grouping.join(", "),
        )
    } else {
        // The outer query reads the inner aliases only. Repeating the inner
        // expressions would reference `dimensions` and `time_ms` through a
        // subquery that exposes neither.
        let mut outer = Vec::new();
        if bucket.is_some() {
            outer.push("bucket".to_owned());
        }
        outer.extend(dims.iter().map(|(_, alias)| alias.clone()));
        outer.push("value".to_owned());
        format!(
            "SELECT {} FROM (
               SELECT {} FROM ({GAUGE_SOURCE}) WHERE {filters}
             ) WHERE rn=1 ORDER BY {order} LIMIT ?{limit} OFFSET ?{offset}",
            outer.join(", "),
            select.join(", "),
        )
    };
    let rows = db.prepare(sql).bind_refs(bindings(&values).iter())?.all().await?;
    let mut points = Vec::new();
    for row in rows.results::<Value>()? {
        let time = if bucket.is_some() { row.get("bucket").and_then(Value::as_i64) } else { Some(params.end_ms) };
        points.push(Point {
            metric: metric.to_owned(),
            time,
            value: row.get("value").and_then(Value::as_f64).unwrap_or(0.0),
            dimensions: extract_dimensions(&row, &params.dimensions),
        });
    }
    Ok(points)
}

fn bucket_start(ms: i64, interval: Interval) -> i64 {
    let step = interval.seconds * 1000;
    ms - ms.rem_euclid(step)
}

/// The `(expression, alias)` pair of each requested dimension. The names come
/// from the closed `*_DIMENSIONS` lists, so the JSON path is never caller text.
/// A select list reads `expression AS alias`; GROUP BY and an outer query name
/// the alias alone.
fn dimension_columns(dimensions: &[&'static str]) -> Vec<(String, String)> {
    dimensions
        .iter()
        .enumerate()
        .map(|(index, name)| (format!("CAST(json_extract(dimensions, '$.{name}') AS TEXT)"), format!("d{index}")))
        .collect()
}

fn extract_dimensions(row: &Value, dimensions: &[&'static str]) -> Vec<(&'static str, String)> {
    dimensions
        .iter()
        .enumerate()
        .map(|(index, name)| (*name, row.get(format!("d{index}")).and_then(Value::as_str).unwrap_or("").to_owned()))
        .collect()
}

fn is_live_gauge(metric: &str) -> bool {
    matches!(metric, "files.storage" | "storage")
}

async fn event_source(db: &D1Database, project: &str, metric: &str, params: &Params) -> Result<String> {
    if matches!(metric, "network.requests" | "sites.requests" | "executions") {
        // The pipeline wins when it has rows for the metric; otherwise the
        // request table the Worker writes is the live source.
        let present = db
            .prepare(
                "SELECT 1 AS present FROM platform_usage_events
                 WHERE project_id=?1 AND metric=?2 AND time_ms>=?3 AND time_ms<=?4 LIMIT 1",
            )
            .bind_refs(
                [
                    D1Type::Text(project),
                    D1Type::Text(metric),
                    D1Type::Real(params.start_ms as f64),
                    D1Type::Real(params.end_ms as f64),
                ]
                .iter(),
            )?
            .first::<u8>(Some("present"))
            .await?;
        if present.is_some() {
            return Ok(pipeline_event_source());
        }
    }
    Ok(match metric {
        "network.requests" | "sites.requests" => "SELECT ?2 AS metric, created_at_ms AS time_ms, 1.0 AS value,
                    json_object(
                      'path', json_extract(response, '$.requestPath'),
                      'method', json_extract(response, '$.requestMethod'),
                      'status', CAST(json_extract(response, '$.responseStatusCode') AS TEXT),
                      'resourceId', site_id,
                      'resourceType', 'sites',
                      'service', 'sites'
                    ) AS dimensions
             FROM platform_site_logs WHERE project_id=?1 AND created_at_ms>=?3 AND created_at_ms<=?4"
            .to_owned(),
        "executions" => "SELECT ?2 AS metric, created_at_ms AS time_ms, 1.0 AS value,
                    json_object(
                      'resourceId', function_id,
                      'resourceType', 'functions',
                      'service', 'functions',
                      'status', json_extract(response, '$.status')
                    ) AS dimensions
             FROM platform_function_executions WHERE project_id=?1 AND created_at_ms>=?3 AND created_at_ms<=?4"
            .to_owned(),
        _ => pipeline_event_source(),
    })
}

fn pipeline_event_source() -> String {
    "SELECT metric, time_ms, value, dimensions FROM platform_usage_events
     WHERE project_id=?1 AND metric=?2 AND time_ms>=?3 AND time_ms<=?4"
        .to_owned()
}

const GAUGE_SOURCE: &str = "SELECT metric, time_ms, value, dimensions FROM platform_usage_gauges
                            WHERE project_id=?1 AND metric=?2 AND time_ms>=?3 AND time_ms<=?4";
