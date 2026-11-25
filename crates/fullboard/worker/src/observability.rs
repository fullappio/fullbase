//! Request correlation, redaction and structured logs for the Worker.
//!
//! Everything here is pure: no `worker` runtime type is imported, so the same
//! code compiles for wasm32 and for host-side unit tests. The caller supplies
//! the clock (`worker::Date::now()`), the console sink (`worker::console_*!`)
//! and the header values; see `docs/observability-code.md` for the wiring in
//! `lib.rs`/`http.rs`.
//!
//! Logging rules enforced by this module:
//!
//! - A structured line contains only fixed, sanitized fields: an event name, a
//!   route, a method, a status, a request id, a trace id, a duration, a closed
//!   error category and a closed outcome. It never accepts a message, an error
//!   `Display`, a header value, a body, a query value or a user-controlled
//!   parameter.
//! - A request id is echoed only when it matches the restricted id shape;
//!   otherwise a fresh random id is generated.
//! - Routes lose their query string and fragment, and unsafe characters are
//!   removed before they reach the JSON line.
//! - Header values are default-denied: [`redact_header`] returns a placeholder
//!   for every header that is not a known diagnostic header, including
//!   `Cookie`, `Set-Cookie` and the `X-Fallback-Cookies` fallback cookie set.
//! - Free text must go through [`redact_text`], which removes header values,
//!   URLs, `key=value` credentials, emails, phone numbers and token-shaped
//!   words before the text can reach a console call.
//!
//! # Wiring
//!
//! `lib.rs`/`http.rs` call [`request_id`], [`redact_route`], [`error_log`] and
//! [`Timer`]: every fetch response carries a correlation id and every 5xx emits
//! one `http_error` line. The wire header is `X-Request-Id` because `cors.rs`
//! allows and exposes that name and the response setter in `http.rs` writes it;
//! [`APPWRITE_REQUEST_ID_HEADER`] (`X-Appwrite-Request-Id`) is the product alias
//! accepted first by [`request_id_from`], so a pipeline that can read a second
//! header gets the product name without a CORS change.
//!
//! The remaining entry points are hooks for call sites that the fetch pipeline
//! does not own yet:
//!
//! | Hook | Emits |
//! |---|---|
//! | [`access_log`] | one `http_request` line per request, filtered by [`LogConfig`] |
//! | [`queue_log`] | one `queue_batch` line per consumer batch |
//! | [`http_span`] / [`queue_span`] | sampled `span` lines for a trace collector |
//! | [`metric_log`] | a `metric` line derived from the same fields |
//!
//! The module-level `allow(dead_code)` stays until those call sites land; the
//! unit tests exercise every hook, and the fetch path already uses the id,
//! timer, route and error-line functions.
#![allow(dead_code)]

mod context;
mod logs;
mod redaction;

#[allow(unused_imports)]
pub use context::{
    APPWRITE_REQUEST_ID_HEADER, CF_RAY_HEADER, LEGACY_REQUEST_ID_HEADER, REQUEST_ID_HEADER, REQUEST_ID_MAX_LEN,
    REQUEST_ID_MIN_LEN, REQUEST_ID_PREFIX, RequestContext, Sampler, Timer, Trace, UNKNOWN_REQUEST_ID,
    incoming_request_id, incoming_request_id_from, is_safe_cf_ray, is_safe_request_id, new_request_id, request_id,
    request_id_from, span_id, trace_id,
};
#[allow(unused_imports)]
pub use logs::{
    ErrorCategory, LogConfig, LogLevel, MetricLabels, MetricName, MetricUnit, QueueOutcome, access_log, error_log,
    http_span, is_server_error, level_for_status, metric_log, queue_log, queue_span, safe_label,
};
#[allow(unused_imports)]
pub use redaction::{
    REDACTED, REDACTED_EMAIL, REDACTED_PHONE, REDACTED_TOKEN, REDACTED_URL, is_sensitive_header, loggable_header,
    redact_email, redact_header, redact_headers, redact_phone, redact_route, redact_text, redact_token, redact_url,
};
