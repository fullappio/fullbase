//! Structured log events, log-level controls and the sampling decision.
//!
//! Every event is built from a struct with a fixed field set; no field accepts
//! free text, a header value or a user-controlled parameter. Routes, queue
//! names, methods and ids are sanitized again on the way in, so a direct call
//! cannot bypass the invariant the fetch path relies on.
//!
//! Events:
//!
//! - `http_request` — one access line per request ([`access_log`]).
//! - `http_error` — the 5xx line; fixed seven-field shape ([`error_log`]).
//! - `queue_batch` — one line per consumer batch ([`queue_log`]).
//! - `span` — a trace span for a route or a queue batch ([`http_span`],
//!   [`queue_span`]); only emitted when the trace is sampled.
//! - `metric` — a counter or duration derived from the same fields
//!   ([`metric_log`]).
//!
//! [`error_log`] is deliberately exempt from [`LogConfig`]: a misconfigured
//! level must not hide a 5xx. Access and queue lines follow the configured
//! level; spans follow the sampling decision.

use serde::Serialize;

use super::context::{Sampler, Trace, UNKNOWN_REQUEST_ID, is_safe_request_id, trace_id};
use super::redaction::redact_route;

const MAX_LABEL_LEN: usize = 64;

/// A fixed, closed set of error classes. Using an enum instead of a string is
/// what keeps accidental secrets out of the `error_category` field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCategory {
    /// Unexpected handler failure.
    Internal,
    /// D1 or another database operation failed.
    Database,
    /// R2 or another object-storage operation failed.
    Storage,
    /// Queue production or delivery failed.
    Queue,
    /// A remote provider failed.
    Upstream,
    /// A deadline elapsed.
    Timeout,
}

impl ErrorCategory {
    /// Stable wire value, also used by the JSON serializer.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Internal => "internal",
            Self::Database => "database",
            Self::Storage => "storage",
            Self::Queue => "queue",
            Self::Upstream => "upstream",
            Self::Timeout => "timeout",
        }
    }
}

/// Outcome of one queue batch. Closed set, so an error message cannot reach it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueOutcome {
    /// Every message was acknowledged.
    Ok,
    /// At least one message was retried and the batch may run again.
    Retry,
    /// At least one message was dropped (invalid body or exhausted retries).
    Dropped,
}

impl QueueOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Retry => "retry",
            Self::Dropped => "dropped",
        }
    }
}

/// Log levels, ordered from least to most verbose.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    /// Emit nothing, not even access lines. 5xx lines are exempt.
    Off,
    /// 5xx only.
    Error,
    /// 4xx and 5xx.
    Warn,
    /// Every response.
    #[default]
    Info,
    /// Every response plus diagnostic spans.
    Debug,
}

impl LogLevel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
        }
    }

    /// Parses `off`, `error`, `warn`, `info` or `debug`, case-insensitively.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "silent" => Some(Self::Off),
            "error" => Some(Self::Error),
            "warn" | "warning" => Some(Self::Warn),
            "info" => Some(Self::Info),
            "debug" | "trace" => Some(Self::Debug),
            _ => None,
        }
    }

    /// True when a record at `level` should be emitted under `self`.
    pub const fn allows(self, level: Self) -> bool {
        (level as u8) <= (self as u8)
    }
}

/// The level a response status is logged at.
pub const fn level_for_status(status: u16) -> LogLevel {
    if status >= 500 {
        LogLevel::Error
    } else if status >= 400 {
        LogLevel::Warn
    } else {
        LogLevel::Info
    }
}

/// Runtime controls: a log level and the head-sampling rate for spans.
///
/// Read once per isolate from `APP_LOG_LEVEL` / `_APP_LOG_LEVEL` and
/// `APP_TRACE_SAMPLE_RATE` / `_APP_TRACE_SAMPLE_RATE`. Invalid values fall back
/// to the defaults (info, 10 %) instead of failing the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LogConfig {
    level: LogLevel,
    trace_sample: Sampler,
}

impl LogConfig {
    /// The deployed defaults: info logs, 10 % traces.
    pub const DEFAULT: Self = Self { level: LogLevel::Info, trace_sample: Sampler::DEFAULT_HEAD };

    pub const fn new(level: LogLevel, trace_sample: Sampler) -> Self {
        Self { level, trace_sample }
    }

    /// Reads the two controls through `var`, which keeps the parser testable
    /// without touching the runtime environment.
    pub fn from_env(var: impl Fn(&str) -> Option<String>) -> Self {
        let level = ["APP_LOG_LEVEL", "_APP_LOG_LEVEL"]
            .into_iter()
            .filter_map(&var)
            .find_map(|value| LogLevel::parse(&value))
            .unwrap_or(LogLevel::Info);
        let trace_sample = ["APP_TRACE_SAMPLE_RATE", "_APP_TRACE_SAMPLE_RATE"]
            .into_iter()
            .filter_map(&var)
            .find_map(|value| Sampler::from_percent(&value))
            .unwrap_or(Sampler::DEFAULT_HEAD);
        Self { level, trace_sample }
    }

    pub const fn level(self) -> LogLevel {
        self.level
    }

    pub const fn trace_sample(self) -> Sampler {
        self.trace_sample
    }

    pub const fn enabled(self, level: LogLevel) -> bool {
        self.level.allows(level)
    }
}

impl Default for LogConfig {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// True for the only statuses that get the dedicated error line: 5xx.
pub fn is_server_error(status: u16) -> bool {
    (500..=599).contains(&status)
}

/// Builds the `http_request` access line, or `None` when the configured level
/// suppresses it. A 5xx gets both this line and the [`error_log`] line; the
/// access line carries the timing, the error line the category.
pub fn access_log(
    config: &LogConfig,
    route: &str,
    method: &str,
    status: u16,
    request_id: &str,
    duration_ms: u64,
) -> Option<String> {
    if !config.enabled(level_for_status(status)) {
        return None;
    }
    let route = redact_route(route);
    let method = safe_method(method);
    let request_id = safe_request_id(request_id);
    let trace = trace_id(request_id);
    let event = HttpRequestEvent {
        event: "http_request",
        route: &route,
        method,
        status,
        request_id,
        duration_ms,
        trace_id: &trace,
    };
    serde_json::to_string(&event).ok()
}

/// Builds the structured error line, or `None` when the status is not 5xx.
///
/// The field order is part of the contract and is asserted by the unit tests:
///
/// ```json
/// {"event":"http_error","route":"/v1/health","method":"GET","status":503,"request_id":"req_0123","duration_ms":42,"error_category":"upstream"}
/// ```
///
/// Inputs are sanitized again here, even when the caller already used
/// [`super::redaction::redact_route`] and [`super::context::request_id`], so a
/// direct call cannot leak a query string, a malformed id or an unsafe method.
pub fn error_log(
    route: &str,
    method: &str,
    status: u16,
    request_id: &str,
    duration_ms: u64,
    category: ErrorCategory,
) -> Option<String> {
    if !is_server_error(status) {
        return None;
    }
    let route = redact_route(route);
    let method = safe_method(method);
    let request_id = safe_request_id(request_id);
    let event = ErrorEvent {
        event: "http_error",
        route: &route,
        method,
        status,
        request_id,
        duration_ms,
        error_category: category,
    };
    serde_json::to_string(&event).ok()
}

/// Builds one `queue_batch` line, or `None` when the configured level
/// suppresses it. The queue name is allowlisted, so a binding name cannot carry
/// a secret into the line; message bodies, ids and error text never enter it.
pub fn queue_log(
    config: &LogConfig,
    queue: &str,
    messages: usize,
    duration_ms: u64,
    outcome: QueueOutcome,
    category: Option<ErrorCategory>,
    correlation: &str,
) -> Option<String> {
    let level = match outcome {
        QueueOutcome::Ok => LogLevel::Info,
        QueueOutcome::Retry => LogLevel::Warn,
        QueueOutcome::Dropped => LogLevel::Error,
    };
    if !config.enabled(level) {
        return None;
    }
    let queue = safe_label(queue);
    let trace = trace_id(correlation);
    let event = QueueEvent {
        event: "queue_batch",
        queue: &queue,
        messages,
        duration_ms,
        outcome,
        error_category: category,
        trace_id: &trace,
    };
    serde_json::to_string(&event).ok()
}

/// One `span` line for an HTTP route, or `None` when the trace is not sampled.
pub fn http_span(trace: &Trace, route: &str, method: &str, status: u16, duration_ms: u64) -> Option<String> {
    if !trace.sampled() {
        return None;
    }
    let route = redact_route(route);
    let event = HttpSpanEvent {
        event: "span",
        name: "http.request",
        trace_id: trace.trace_id(),
        span_id: trace.span_id(),
        parent_span_id: trace.parent_span_id(),
        route: &route,
        method: safe_method(method),
        status,
        duration_ms,
        sampled: true,
    };
    serde_json::to_string(&event).ok()
}

/// One `span` line for a queue batch, or `None` when the trace is not sampled.
pub fn queue_span(trace: &Trace, queue: &str, messages: usize, duration_ms: u64) -> Option<String> {
    if !trace.sampled() {
        return None;
    }
    let queue = safe_label(queue);
    let event = QueueSpanEvent {
        event: "span",
        name: "queue.consume",
        trace_id: trace.trace_id(),
        span_id: trace.span_id(),
        parent_span_id: trace.parent_span_id(),
        queue: &queue,
        messages,
        duration_ms,
        sampled: true,
    };
    serde_json::to_string(&event).ok()
}

/// Metric families this module emits. Closed set: a metric name is never a
/// caller-supplied string.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MetricName {
    HttpRequests,
    HttpDuration,
    QueueMessages,
    QueueFailures,
}

impl MetricName {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HttpRequests => "http_requests",
            Self::HttpDuration => "http_duration",
            Self::QueueMessages => "queue_messages",
            Self::QueueFailures => "queue_failures",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum MetricUnit {
    #[serde(rename = "count")]
    Count,
    #[serde(rename = "ms")]
    Milliseconds,
}

impl MetricUnit {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Count => "count",
            Self::Milliseconds => "ms",
        }
    }
}

/// Sanitized, optional labels for a metric line. Every field is already a
/// closed value or passes the same route/queue sanitizer as a log line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MetricLabels<'a> {
    pub route: Option<&'a str>,
    pub method: Option<&'a str>,
    pub status: Option<u16>,
    pub queue: Option<&'a str>,
    pub outcome: Option<QueueOutcome>,
}

/// Builds one `metric` line. Metrics are not filtered by [`LogConfig`]: they are
/// cheap, and a consumer samples or aggregates them on its side.
pub fn metric_log(name: MetricName, value: u64, unit: MetricUnit, labels: MetricLabels<'_>) -> String {
    let route = labels.route.map(redact_route);
    let queue = labels.queue.map(safe_label);
    let event = MetricEvent {
        event: "metric",
        name,
        value,
        unit,
        route: route.as_deref(),
        method: labels.method.map(safe_method),
        status: labels.status,
        queue: queue.as_deref(),
        outcome: labels.outcome,
    };
    serde_json::to_string(&event)
        .unwrap_or_else(|_| String::from(r#"{"event":"metric","name":"http_requests","value":0,"unit":"count"}"#))
}

/// A bounded, allowlisted label. Used for queue/binding names, which come from
/// configuration but must still never carry a secret into a line.
pub fn safe_label(value: &str) -> String {
    let value = value.trim();
    let mut label = String::with_capacity(value.len().min(MAX_LABEL_LEN));
    for character in value.chars() {
        if label.chars().count() >= MAX_LABEL_LEN {
            break;
        }
        if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.' | ':') {
            label.push(character);
        }
    }
    if label.is_empty() { String::from("unknown") } else { label }
}

fn safe_method(value: &str) -> &'static str {
    for method in ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "CONNECT", "TRACE", "REPORT"] {
        if value.trim().eq_ignore_ascii_case(method) {
            return method;
        }
    }
    "UNKNOWN"
}

fn safe_request_id(value: &str) -> &str {
    let value = value.trim();
    if is_safe_request_id(value) { value } else { UNKNOWN_REQUEST_ID }
}

#[derive(Debug, Serialize)]
struct HttpRequestEvent<'a> {
    event: &'static str,
    route: &'a str,
    method: &'a str,
    status: u16,
    request_id: &'a str,
    duration_ms: u64,
    trace_id: &'a str,
}

#[derive(Debug, Serialize)]
struct ErrorEvent<'a> {
    event: &'static str,
    route: &'a str,
    method: &'a str,
    status: u16,
    request_id: &'a str,
    duration_ms: u64,
    error_category: ErrorCategory,
}

#[derive(Debug, Serialize)]
struct QueueEvent<'a> {
    event: &'static str,
    queue: &'a str,
    messages: usize,
    duration_ms: u64,
    outcome: QueueOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    error_category: Option<ErrorCategory>,
    trace_id: &'a str,
}

#[derive(Debug, Serialize)]
struct HttpSpanEvent<'a> {
    event: &'static str,
    name: &'static str,
    trace_id: &'a str,
    span_id: &'a str,
    parent_span_id: Option<&'a str>,
    route: &'a str,
    method: &'a str,
    status: u16,
    duration_ms: u64,
    sampled: bool,
}

#[derive(Debug, Serialize)]
struct QueueSpanEvent<'a> {
    event: &'static str,
    name: &'static str,
    trace_id: &'a str,
    span_id: &'a str,
    parent_span_id: Option<&'a str>,
    queue: &'a str,
    messages: usize,
    duration_ms: u64,
    sampled: bool,
}

#[derive(Debug, Serialize)]
struct MetricEvent<'a> {
    event: &'static str,
    name: MetricName,
    value: u64,
    unit: MetricUnit,
    #[serde(skip_serializing_if = "Option::is_none")]
    route: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    method: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    queue: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome: Option<QueueOutcome>,
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "req_0123456789abcdef0123456789abcdef";

    fn parse(line: &str) -> serde_json::Value {
        serde_json::from_str(line).expect("valid JSON")
    }

    #[test]
    fn server_error_log_is_emitted_only_for_5xx() {
        assert!(is_server_error(500));
        assert!(is_server_error(599));
        assert!(!is_server_error(499));
        assert!(!is_server_error(600));
        assert_eq!(error_log("/v1/health", "GET", 404, ID, 12, ErrorCategory::Internal), None);
        assert!(error_log("/v1/health", "GET", 500, ID, 12, ErrorCategory::Internal).is_some());
    }

    #[test]
    fn error_log_has_a_stable_json_shape() {
        let line = error_log("/v1/health", "get", 503, ID, 42, ErrorCategory::Upstream).expect("5xx");
        assert_eq!(
            line,
            r#"{"event":"http_error","route":"/v1/health","method":"GET","status":503,"request_id":"req_0123456789abcdef0123456789abcdef","duration_ms":42,"error_category":"upstream"}"#
        );
        let value = parse(&line);
        assert_eq!(value["event"], "http_error");
        assert_eq!(value["route"], "/v1/health");
        assert_eq!(value["method"], "GET");
        assert_eq!(value["status"], 503);
        assert_eq!(value["request_id"], ID);
        assert_eq!(value["duration_ms"], 42);
        assert_eq!(value["error_category"], "upstream");
        assert_eq!(value.as_object().expect("object").len(), 7);
    }

    #[test]
    fn error_log_sanitizes_every_field_it_echoes() {
        let line = error_log(
            "/v1/users?token=secret#frag",
            "GET\ninjected",
            500,
            "bad id with spaces",
            0,
            ErrorCategory::Internal,
        )
        .expect("5xx");
        let value = parse(&line);
        assert_eq!(value["route"], "/v1/users");
        assert_eq!(value["method"], "UNKNOWN");
        assert_eq!(value["request_id"], UNKNOWN_REQUEST_ID);
        assert_eq!(value.as_object().expect("object").len(), 7);
        assert!(!line.contains("secret"));
        assert!(!line.contains("injected"));
    }

    #[test]
    fn access_log_has_a_stable_json_shape() {
        let line = access_log(&LogConfig::DEFAULT, "/v1/health/version", "get", 200, ID, 3).expect("info");
        assert_eq!(
            line,
            format!(
                concat!(
                    r#"{{"event":"http_request","route":"/v1/health/version","method":"GET","status":200,"#,
                    r#""request_id":"{}","duration_ms":3,"trace_id":"{}"}}"#
                ),
                ID,
                trace_id(ID)
            )
        );
        let value = parse(&line);
        assert_eq!(value.as_object().expect("object").len(), 7);
        assert_eq!(value["event"], "http_request");
        assert_eq!(value["trace_id"], trace_id(ID));
    }

    #[test]
    fn access_log_drops_the_query_and_unsafe_values() {
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.signature";
        let line = access_log(
            &LogConfig::DEFAULT,
            &format!("/v1/account/sessions?token=synthetic-secret&email=proof%40example.test#frag/{jwt}"),
            "POST\nGET",
            401,
            "bad id with spaces",
            0,
        )
        .expect("warn");
        let value = parse(&line);
        assert_eq!(value["route"], "/v1/account/sessions");
        assert_eq!(value["method"], "UNKNOWN");
        assert_eq!(value["request_id"], UNKNOWN_REQUEST_ID);
        for raw in ["synthetic-secret", "proof%40example.test", "bad id with spaces", jwt, "?"] {
            assert!(!line.contains(raw), "{raw:?} leaked in {line:?}");
        }
    }

    #[test]
    fn access_log_follows_the_configured_level() {
        let off = LogConfig::new(LogLevel::Off, Sampler::NEVER);
        let errors = LogConfig::new(LogLevel::Error, Sampler::NEVER);
        let warnings = LogConfig::new(LogLevel::Warn, Sampler::NEVER);
        let info = LogConfig::new(LogLevel::Info, Sampler::NEVER);
        for status in [200, 204, 301, 400, 404, 429, 500, 503] {
            assert!(access_log(&off, "/v1/health", "GET", status, ID, 1).is_none(), "{status}");
        }
        assert!(access_log(&errors, "/v1/health", "GET", 404, ID, 1).is_none());
        assert!(access_log(&errors, "/v1/health", "GET", 500, ID, 1).is_some());
        assert!(access_log(&warnings, "/v1/health", "GET", 404, ID, 1).is_some());
        assert!(access_log(&warnings, "/v1/health", "GET", 200, ID, 1).is_none());
        assert!(access_log(&info, "/v1/health", "GET", 200, ID, 1).is_some());
    }

    #[test]
    fn levels_and_status_mapping_are_stable() {
        assert_eq!(level_for_status(100), LogLevel::Info);
        assert_eq!(level_for_status(302), LogLevel::Info);
        assert_eq!(level_for_status(400), LogLevel::Warn);
        assert_eq!(level_for_status(499), LogLevel::Warn);
        assert_eq!(level_for_status(500), LogLevel::Error);
        assert!(LogLevel::Info.allows(LogLevel::Warn));
        assert!(!LogLevel::Warn.allows(LogLevel::Info));
        assert!(LogLevel::Debug.allows(LogLevel::Info));
        assert!(!LogLevel::Off.allows(LogLevel::Error));
        for (value, level) in [
            ("off", LogLevel::Off),
            ("ERROR", LogLevel::Error),
            ("warning", LogLevel::Warn),
            ("info", LogLevel::Info),
            (" trace ", LogLevel::Debug),
        ] {
            assert_eq!(LogLevel::parse(value), Some(level), "{value}");
        }
        assert_eq!(LogLevel::parse("verbose"), None);
    }

    #[test]
    fn config_reads_the_environment_and_falls_back() {
        let config = LogConfig::from_env(|name| match name {
            "APP_LOG_LEVEL" => Some("warn".to_owned()),
            "APP_TRACE_SAMPLE_RATE" => Some("0.5".to_owned()),
            _ => None,
        });
        assert_eq!(config.level(), LogLevel::Warn);
        assert_eq!(config.trace_sample().basis_points(), 50);

        let alias = LogConfig::from_env(|name| match name {
            "_APP_LOG_LEVEL" => Some("debug".to_owned()),
            "_APP_TRACE_SAMPLE_RATE" => Some("100".to_owned()),
            _ => None,
        });
        assert_eq!(alias.level(), LogLevel::Debug);
        assert_eq!(alias.trace_sample(), Sampler::ALWAYS);

        let invalid = LogConfig::from_env(|name| match name {
            "APP_LOG_LEVEL" => Some("loud".to_owned()),
            "APP_TRACE_SAMPLE_RATE" => Some("1e2".to_owned()),
            _ => None,
        });
        assert_eq!(invalid, LogConfig::DEFAULT);

        let salvaged = LogConfig::from_env(|name| match name {
            "APP_LOG_LEVEL" => Some("loud".to_owned()),
            "_APP_LOG_LEVEL" => Some("debug".to_owned()),
            "APP_TRACE_SAMPLE_RATE" => Some("1e2".to_owned()),
            "_APP_TRACE_SAMPLE_RATE" => Some("0.05".to_owned()),
            _ => None,
        });
        assert_eq!(salvaged.level(), LogLevel::Debug);
        assert_eq!(salvaged.trace_sample().basis_points(), 5);
    }

    #[test]
    fn queue_log_has_a_stable_shape_and_sanitizes_the_name() {
        let line = queue_log(
            &LogConfig::DEFAULT,
            "fullboard-events-local",
            20,
            42,
            QueueOutcome::Retry,
            Some(ErrorCategory::Database),
            ID,
        )
        .expect("warn");
        let value = parse(&line);
        assert_eq!(value["event"], "queue_batch");
        assert_eq!(value["queue"], "fullboard-events-local");
        assert_eq!(value["messages"], 20);
        assert_eq!(value["duration_ms"], 42);
        assert_eq!(value["outcome"], "retry");
        assert_eq!(value["error_category"], "database");
        assert_eq!(value["trace_id"], trace_id(ID));

        let hostile = queue_log(
            &LogConfig::DEFAULT,
            "queue?token=secret<script>",
            0,
            0,
            QueueOutcome::Ok,
            None,
            "bad correlation id",
        )
        .expect("info");
        assert!(!hostile.contains(['?', '=', '<', '>']), "{hostile}");
        let value = parse(&hostile);
        assert_eq!(value["queue"], "queuetokensecretscript");
        assert_eq!(value["outcome"], "ok");
        assert!(value.get("error_category").is_none());
    }

    #[test]
    fn queue_log_respects_the_level() {
        let off = LogConfig::new(LogLevel::Off, Sampler::NEVER);
        assert_eq!(queue_log(&off, "q", 1, 1, QueueOutcome::Retry, None, ID), None);
        let errors = LogConfig::new(LogLevel::Error, Sampler::NEVER);
        assert!(queue_log(&errors, "q", 1, 1, QueueOutcome::Ok, None, ID).is_none());
        assert!(queue_log(&errors, "q", 1, 1, QueueOutcome::Dropped, None, ID).is_some());
    }

    #[test]
    fn spans_are_emitted_only_when_sampled() {
        let sampled = Trace::root(ID, Sampler::ALWAYS);
        let line = http_span(&sampled, "/v1/health/db", "get", 503, 7).expect("sampled");
        let value = parse(&line);
        assert_eq!(value["event"], "span");
        assert_eq!(value["name"], "http.request");
        assert_eq!(value["trace_id"], trace_id(ID));
        assert_eq!(value["span_id"], sampled.span_id());
        assert!(value["parent_span_id"].is_null());
        assert_eq!(value["route"], "/v1/health/db");
        assert_eq!(value["method"], "GET");
        assert_eq!(value["status"], 503);
        assert_eq!(value["duration_ms"], 7);
        assert_eq!(value["sampled"], true);
        assert_eq!(value.as_object().expect("object").len(), 10);

        let queue = sampled.child("queue.consume");
        let line = queue_span(&queue, "fullboard-events-local", 20, 9).expect("sampled");
        let value = parse(&line);
        assert_eq!(value["name"], "queue.consume");
        assert_eq!(value["parent_span_id"], sampled.span_id());
        assert_eq!(value["queue"], "fullboard-events-local");
        assert_eq!(value["messages"], 20);
        assert_eq!(value.as_object().expect("object").len(), 9);

        let unsampled = Trace::root(ID, Sampler::NEVER);
        assert_eq!(http_span(&unsampled, "/v1/health", "GET", 500, 1), None);
        assert_eq!(queue_span(&unsampled, "q", 1, 1), None);
    }

    #[test]
    fn metric_log_has_a_stable_shape_and_closed_labels() {
        let line = metric_log(
            MetricName::HttpDuration,
            42,
            MetricUnit::Milliseconds,
            MetricLabels {
                route: Some("/v1/health?token=secret"),
                method: Some("get"),
                status: Some(200),
                ..MetricLabels::default()
            },
        );
        let value = parse(&line);
        assert_eq!(value["event"], "metric");
        assert_eq!(value["name"], "http_duration");
        assert_eq!(value["value"], 42);
        assert_eq!(value["unit"], "ms");
        assert_eq!(value["route"], "/v1/health");
        assert_eq!(value["method"], "GET");
        assert_eq!(value["status"], 200);
        assert!(!line.contains("secret"), "{line}");

        let queue = metric_log(
            MetricName::QueueFailures,
            1,
            MetricUnit::Count,
            MetricLabels {
                queue: Some("fullboard-events-local"),
                outcome: Some(QueueOutcome::Dropped),
                ..MetricLabels::default()
            },
        );
        let value = parse(&queue);
        assert_eq!(value["name"], "queue_failures");
        assert_eq!(value["queue"], "fullboard-events-local");
        assert_eq!(value["outcome"], "dropped");
    }

    #[test]
    fn safe_labels_are_bounded_and_never_accepted_raw() {
        assert_eq!(safe_label("fullboard-events-local"), "fullboard-events-local");
        assert_eq!(safe_label(""), "unknown");
        assert_eq!(safe_label("a b\tc"), "abc");
        assert_eq!(safe_label(&"x".repeat(100)).len(), MAX_LABEL_LEN);
        assert_eq!(safe_label("token=secret&x"), "tokensecretx");
    }

    #[test]
    fn all_error_categories_have_stable_wire_values() {
        for (category, expected) in [
            (ErrorCategory::Internal, "internal"),
            (ErrorCategory::Database, "database"),
            (ErrorCategory::Storage, "storage"),
            (ErrorCategory::Queue, "queue"),
            (ErrorCategory::Upstream, "upstream"),
            (ErrorCategory::Timeout, "timeout"),
        ] {
            assert_eq!(category.as_str(), expected);
            assert_eq!(serde_json::to_string(&category).expect("category"), format!("\"{expected}\""));
        }
        for (outcome, expected) in
            [(QueueOutcome::Ok, "ok"), (QueueOutcome::Retry, "retry"), (QueueOutcome::Dropped, "dropped")]
        {
            assert_eq!(outcome.as_str(), expected);
        }
    }

    #[test]
    fn every_builder_refuses_to_reproduce_a_secret() {
        let secrets = ["synthetic-secret", "1f2e3d4c5b6a", "eyJhbGciOiJIUzI1NiJ9"];
        let route = "/v1/account/sessions?token=synthetic-secret&code=1f2e3d4c5b6a#frag";
        let method = "POST\nX-Injected";
        let request_id = "req_0123456789abcdef0123456789abcdef";
        let mut lines = vec![
            access_log(&LogConfig::DEFAULT, route, method, 500, request_id, 1).expect("access"),
            error_log(route, method, 500, request_id, 1, ErrorCategory::Internal).expect("error"),
            queue_log(
                &LogConfig::DEFAULT,
                "fullboard-events-local",
                1,
                1,
                QueueOutcome::Retry,
                Some(ErrorCategory::Queue),
                request_id,
            )
            .expect("queue"),
            metric_log(
                MetricName::HttpRequests,
                1,
                MetricUnit::Count,
                MetricLabels { route: Some(route), method: Some(method), status: Some(500), ..MetricLabels::default() },
            ),
        ];
        let trace = Trace::root(request_id, Sampler::ALWAYS);
        lines.push(http_span(&trace, route, method, 500, 1).expect("span"));
        lines.push(queue_span(&trace, "fullboard-events-local", 1, 1).expect("queue span"));
        for line in lines {
            for secret in secrets {
                assert!(!line.contains(secret), "{secret:?} leaked in {line:?}");
            }
            assert!(!line.contains("token="), "{line:?}");
            assert!(!line.contains('\n'), "{line:?}");
        }
    }

    #[test]
    fn free_text_is_sanitized_before_it_can_be_logged() {
        let redacted =
            crate::observability::redaction::redact_text("Cookie: a_session=secret-cookie; Path=/; HttpOnly");
        assert!(!redacted.contains("secret-cookie"), "{redacted}");
        assert!(redacted.contains("Cookie:"), "{redacted}");
    }
}
