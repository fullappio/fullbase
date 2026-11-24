# Request correlation and redacted 5xx logs: code integration guide

| | |
|---|---|
| Scope | The Rust Worker in `crates/fullboard/worker`, not the PHP/self-hosted stack |
| Status | **Helper and unit tests landed. Wiring not applied.** `lib.rs`, `http.rs` and `cors.rs` are owned by other changes, so this document is the hand-off |
| Snapshot | Working tree at 2026-11-24, branch `work/migration-rust-cloudflare` |
| New code | [`crates/fullboard/worker/src/observability.rs`](../crates/fullboard/worker/src/observability.rs) |
| Configuration | [`docs/observability.md`](observability.md) covers Workers Logs, traces and the queue DLQ; this document covers only application code |
| Toolchain | Rust 1.99.1, `worker` 0.8.7, `serde_json` 1, `getrandom` 0.3 |

This change adds one module that uses only existing dependencies and one
document. It changes no existing Rust file, `Cargo.toml`, `wrangler.toml`, RFC or
document.

The goal is narrow: one correlation id per fetch request, one structured JSON
line for a 5xx response, and no path by which a query value, header, token,
email, phone number, cookie, body or free-text error message reaches that line.
4xx responses are not logged by this helper.

---

## 1. API

All types are plain data; no `worker` runtime type is imported, so the module
compiles for wasm32 and for host-side tests.

| Item | Signature | Purpose |
|---|---|---|
| `REQUEST_ID_HEADER` | `&str = "x-request-id"` | Incoming and outgoing correlation header name |
| `CF_RAY_HEADER` | `&str = "cf-ray"` | Edge fallback header name |
| `UNKNOWN_REQUEST_ID` | `&str = "req_unknown"` | Fallback when no safe id exists and generation fails |
| `request_id` | `fn(Option<&str>, Option<&str>) -> String` | Reads `X-Request-Id`, then `CF-Ray`, else generates one |
| `incoming_request_id` | `fn(Option<&str>, Option<&str>) -> Option<String>` | Read-only variant, returns `None` when both are invalid |
| `is_safe_request_id` | `fn(&str) -> bool` | 1–128 bytes, ASCII alphanumeric plus `- _ . :` |
| `is_safe_cf_ray` | `fn(&str) -> bool` | 16 hex digits, `-`, 3 uppercase alphanumeric colo characters |
| `new_request_id` | `fn() -> String` | `req_` plus 32 hex characters from `getrandom` |
| `Timer::start` | `const fn(u64) -> Timer` | Records `worker::Date::now().as_millis()` |
| `Timer::elapsed_ms` | `const fn(Timer, u64) -> u64` | Saturating duration, `0` if the clock moved backwards |
| `is_server_error` | `fn(u16) -> bool` | `500..=599` |
| `ErrorCategory` | enum | `internal`, `database`, `storage`, `queue`, `upstream`, `timeout` |
| `error_log` | `fn(&str, &str, u16, &str, u64, ErrorCategory) -> Option<String>` | JSON line for 5xx, `None` otherwise |
| `redact_route` | `fn(&str) -> String` | Drops query/fragment, token-shaped path segments, unsafe characters |
| `redact_url` | `fn(&str) -> String` | Drops query/fragment and userinfo; token-shaped path segments |
| `redact_text` | `fn(&str) -> String` | Best-effort redaction for free text that must be logged |
| `redact_token` | `fn(&str) -> String` | Returns `[redacted-token]` for non-empty input |
| `redact_email` | `fn(&str) -> String` | Returns `[redacted-email]` for non-empty input |
| `redact_phone` | `fn(&str) -> String` | Returns `[redacted-phone]` for non-empty input |

`redact_text` splits on whitespace, so it also removes newlines and tabs (log
injection). It replaces URLs, `key=value` credential assignments,
`Authorization`/`Bearer`/`Basic` values, emails, phone numbers (contiguous or
spaced) and token-shaped words. Use `error_log` for the structured line;
`redact_text` is for the existing free-text `worker::console_*!` call sites where
a raw message would otherwise be logged.

`redact_token`, `redact_email` and `redact_phone` deliberately do not preserve a
prefix, a suffix, a domain or a digit: the placeholder is the whole output.

While the free-text helpers have no production caller yet, the module carries a
module-level `allow(dead_code)` with an explanatory comment. Remove it when the
last call site lands; the fetch path already uses the id, timer and error-line
functions.

---

## 2. Log contract

`error_log` emits exactly seven fields in this order:

```json
{"event":"http_error","route":"/v1/health","method":"GET","status":503,"request_id":"req_0123456789abcdef0123456789abcdef","duration_ms":42,"error_category":"upstream"}
```

| Field | Type | Source | Sanitization |
|---|---|---|---|
| `event` | string | constant `http_error` | fixed |
| `route` | string | `Request::path()` or a matched route | `redact_route`: query and fragment dropped, token-shaped segments replaced, control/bidi characters, quotes and angle brackets removed, 256-character cap |
| `method` | string | `Request::method()` | allowlist of the ten `worker::Method` values, otherwise `UNKNOWN` |
| `status` | number | `Response::status_code()` | only 500–599; other statuses return `None` |
| `request_id` | string | resolved id | safe-id validation, otherwise `req_unknown` |
| `duration_ms` | number | `Timer` | saturating `u64` |
| `error_category` | string | `ErrorCategory` enum | closed set above |

The line never contains: the request URL query, header values, cookies, the
`Authorization` header, request/response bodies, project or user identifiers
chosen by the caller, an error `Display`/`Debug`, a stack trace, a SQL statement,
a binding value or a free-text message. A category is the only description of
the failure.

`error_log` sanitizes every field again even when the caller already used
`redact_route` and `request_id`. A direct call with a query string, a bad id or
an injected method still produces a safe line; the unit tests assert this.

---

## 3. `lib.rs` integration

Line numbers are from the current file and move with it. The module list is
alphabetical; insert `observability` after `notifications` (line 31):

```rust
mod notifications;
mod observability;
mod oauth2_mock;
```

### 3.1 Start the timer and resolve the id

At the top of `fetch`, before the `internal_error` closure (currently line 75):

```rust
#[event(fetch)]
pub async fn fetch(mut request: Request, env: Env, context: Context) -> Result<Response> {
    let timer = observability::Timer::start(worker::Date::now().as_millis());
    let route = observability::redact_route(&request.path());
    let method = request.method().as_ref();
    let request_id = observability::request_id(
        request.headers().get(observability::REQUEST_ID_HEADER).ok().flatten().as_deref(),
        request.headers().get(observability::CF_RAY_HEADER).ok().flatten().as_deref(),
    );
    let internal_error = || error(500, "general_server_error", "An internal server error occurred.");
    // ... existing proxy, MQTT, OPTIONS and realtime branches ...
```

`headers().get()` returns `Result<Option<String>>`; `.ok().flatten()` reads a
malformed or absent header as "not supplied" instead of failing the request.
The two temporary `String`s live until the end of the `let request_id` statement;
`request_id()` returns an owned `String`.

The `internal_error` closure stays unchanged. Logging happens once at the end of
the response path (§3.2), so a dispatched 500 converted by `or_else` is not
logged twice. Early branches that `return internal_error()` skip that end, as
noted in §3.3.

### 3.2 Log and expose the id on the normal return

Before `Ok(response)` (currently line 118), after `cors.apply(...)`:

```rust
    cors.apply(&mut response, &request, false)?;
    // ... existing 2xx platform-event block ...

    http::log_server_error(
        &route,
        method,
        response.status_code(),
        &request_id,
        timer,
        observability::ErrorCategory::Internal,
    );
    response.headers_mut().set(observability::REQUEST_ID_HEADER, &request_id)?;
    Ok(response)
}
```

The log call is a no-op for non-5xx statuses: `error_log` returns `None`, so
`log_server_error` prints nothing. The set happens after `cors.apply`; the CORS
helper does not delete `x-request-id`.

### 3.3 Optional: cover every early return with one wrapper

The minimal patch above logs the response that reaches the end of `fetch`:
dispatched 5xx and a CORS-inspection 500. It does not log the four early
branches (proxy host, MQTT, CORS preflight, realtime upgrade), and it does not
set the response header on them. If `fetch` is being restructured anyway, rename
the current body to an inner function and wrap it:

```rust
#[event(fetch)]
pub async fn fetch(request: Request, env: Env, context: Context) -> Result<Response> {
    let timer = observability::Timer::start(worker::Date::now().as_millis());
    let route = observability::redact_route(&request.path());
    let method = request.method().as_ref();
    let request_id = observability::request_id(
        request.headers().get(observability::REQUEST_ID_HEADER).ok().flatten().as_deref(),
        request.headers().get(observability::CF_RAY_HEADER).ok().flatten().as_deref(),
    );
    let mut response = handle_request(request, env, context).await?;
    http::log_server_error(
        &route,
        method,
        response.status_code(),
        &request_id,
        timer,
        observability::ErrorCategory::Internal,
    );
    response.headers_mut().set(observability::REQUEST_ID_HEADER, &request_id)?;
    Ok(response)
}

async fn handle_request(mut request: Request, env: Env, context: Context) -> Result<Response> {
    // The current body of `fetch`, minus the request-id code above.
}
```

This is the preferred shape when the ownership boundary allows it: one logging
site, one header write, and no branch can bypass either. It does not log an
`Err` return from `handle_request` because the current handler converts its own
`Err`s to responses; an escaping `Err` is already a runtime-level exception that
Workers Logs records.

---

## 4. `http.rs` integration

Add this helper next to `error()` (currently line 56). It is the only place that
calls `worker::console_error!`, keeping the JSON producer testable and free of
runtime types:

```rust
/// Emits one structured JSON line for a 5xx response; other statuses are ignored.
pub fn log_server_error(
    route: &str,
    method: &str,
    status: u16,
    request_id: &str,
    timer: crate::observability::Timer,
    category: crate::observability::ErrorCategory,
) {
    let duration_ms = timer.elapsed_ms(worker::Date::now().as_millis());
    if let Some(line) = crate::observability::error_log(route, method, status, request_id, duration_ms, category) {
        worker::console_error!("{line}");
    }
}
```

No import change is required: `worker::Date` and `worker::console_error!` are
fully qualified. If the function is placed in `lib.rs` instead, replace
`crate::observability` with `observability`.

`worker::console_error!` writes one pre-formatted string; do not pass the JSON as
a format string (`console_error!("{line}")`, not `console_error!(line)`), so a
`{` or `}` in a future field cannot break the macro.

---

## 5. CORS exposure (`cors.rs`, owned elsewhere)

Without these two lines, a browser preflight for `X-Request-Id` is denied, and
the resolved id cannot be read from the response:

```rust
// ALLOWED_HEADERS, line 17
"X-Forwarded-For, X-Forwarded-User-Agent, X-Request-Id",

// Cors::apply, line 77
headers.set("Access-Control-Expose-Headers", "X-Appwrite-Session, X-Fallback-Cookies, X-Request-Id")?;
```

This is optional for server-to-server clients and for the log correlation
itself. It is required for the Console or any browser SDK to echo a client id
and read the resolved one. This change does not edit `cors.rs`.

---

## 6. What the operator sees

A request with a valid client id:

```json
{"event":"http_error","route":"/v1/functions/x/executions","method":"POST","status":500,"request_id":"console-6f1c0d9a","duration_ms":183,"error_category":"internal"}
```

A request without one, using the Cloudflare id:

```json
{"event":"http_error","route":"/v1/health/db","method":"GET","status":503,"request_id":"8c1f2a3b4c5d6e7f-CDG","duration_ms":12,"error_category":"upstream"}
```

A request with an invalid id and no `CF-Ray`:

```json
{"event":"http_error","route":"/v1/health/db","method":"GET","status":500,"request_id":"req_unknown","duration_ms":12,"error_category":"internal"}
```

Search and group in Workers Logs / `wrangler tail` on `"event":"http_error"`,
then on `request_id` or `status`. The query string is not present even when
Cloudflare's `redact_query_string` is `false`; the module drops it before the
line is built.

---

## 7. Verification

Formatting, on this file only:

```sh
# [repo]
rustfmt +1.99.1 --check --edition 2024 --config-path rustfmt.toml \
  crates/fullboard/worker/src/observability.rs
```

Crate check, with a separate target directory so the shared build cache is not
touched:

```sh
# [repo]
CARGO_TARGET_DIR=/tmp/fullboard-observability-check \
  cargo +1.99.1 check -p fullboard-worker --offline
```

Unit tests, once `mod observability;` is wired into `lib.rs`:

```sh
# [repo]
CARGO_TARGET_DIR=/tmp/fullboard-observability-test \
  cargo +1.99.1 test -p fullboard-worker --lib observability --offline
```

While the module declaration is absent, the file is not part of the crate graph
and that command compiles zero tests for it. For this change the module was
compiled and tested through a scratch crate that includes the file by `#[path]`
(not committed); all 19 tests pass. The helper imports only `serde`,
`serde_json` and `getrandom`, all already in `fullboard-worker`'s dependency
graph, so no `Cargo.toml` change is needed.

The tests cover:

| Area | Tests |
|---|---|
| Id acceptance/rejection | `accepts_safe_request_ids`, `rejects_unsafe_request_ids`, `accepts_only_well_formed_cf_rays`, `incoming_ids_prefer_x_request_id_then_cf_ray`, `request_id_falls_back_to_generated_value` |
| Duration | `timer_saturates_and_ignores_backwards_clock` |
| Redaction | `redacts_url_query_fragment_and_userinfo`, `redacts_token_shaped_path_segments`, `redacts_free_text_secrets`, `redacts_json_pairs_and_unicode_emails`, `redacts_known_secret_values_without_reproducing_them`, `phone_like_values_are_bounded_to_real_numbers`, `redacts_spaced_phone_formats_and_preserves_dates`, `long_unrecognized_words_are_not_partially_logged`, `redaction_removes_log_injection_characters` |
| JSON contract | `server_error_log_is_emitted_only_for_5xx`, `error_log_has_a_stable_json_shape`, `error_log_sanitizes_every_field_it_echoes`, `all_error_categories_have_stable_wire_values` |

After wiring, send a request that reaches a 500 and check:

1. The response carries `x-request-id`, and it equals the `request_id` in the
   JSON line.
2. The line parses as JSON and has exactly the seven fields in §2.
3. `route` has no `?`, no `#`, and no 32+ character token-shaped segment.
4. Send `X-Request-Id: value with spaces`; the line says `req_unknown` unless a
   `CF-Ray` was present, in which case it carries the ray.
5. Send an unauthenticated request to a 404 route; no `http_error` line is
   emitted.

---

## 8. Limits

- **Correlation, not identity.** A client-supplied id is not authentication and
  must never be used for authorization, rate limiting or idempotency. It is only
  echoed when it matches the restricted shape.
- **5xx only.** The helper intentionally ignores 4xx. A 403 or 429 audit belongs
  in a separate signal, not in this error line.
- **No trace id.** The line is a Workers Log entry, not an OpenTelemetry span.
  Matching it to a `[observability.traces]` trace id remains manual
  ([`docs/observability.md`](observability.md) §4).
- **No log shipping or paging.** This only shapes the line. Cloudflare Logpush,
  `[observability.logs] destinations` and notification policies are not added.
- **Route detail.** Pass a matched route template when one is available. If a
  raw path is passed, token-shaped segments are replaced, but ordinary
  user-chosen ids (project ids, record ids) remain, because they are needed to
  locate the failing request.
- **CSPRNG failure.** `new_request_id` degrades to `req_unknown` rather than
  panicking. Correlation is lost for that request; the response is still served.
- **Queue and cron paths.** This module is fetch-oriented. The queue consumer
  and scheduled handler keep their existing free-text lines; adding structured
  lines there needs a separate message/job id design.