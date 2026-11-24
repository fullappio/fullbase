# Error and status consistency: PHP reference → Rust Worker

Read-only audit of the error surface: HTTP status, `code`, `type`, `message`, echoed
parameters, and the error wrapper used by REST, GraphQL, WebSocket (realtime), MQTT and
S3. No code, configuration, RFC or existing document was changed; this file is the only
artifact.

- **Reference:** `src/Appwrite/Extend/Exception.php`, `app/config/errors.php`,
  `app/controllers/general.php`, `app/controllers/shared/api.php`, the response model and
  the per-module `throw` sites under `src/Appwrite/Platform/Modules/**` at the working
  tree of `b471b11cb4` (2026-11-24T22:06Z).
- **Candidate:** `crates/fullboard/worker/src/**` in the same working tree (uncommitted,
  in-flight migration changes are present; the Worker sources themselves were read as-is).
- **Method:** static analysis only; no route was executed and no build was used as
  evidence. Counts are produced by matching `throw new (Exception|AppwriteException)(…)`
  in PHP and `http::error(`/`error(` call sites in Rust, then normalising the error
  `type` to the wire value of the `Exception` constant. Dynamic builders are counted
  separately (§9).
- **Out of scope:** authorization *decisions* (only their error envelope is compared),
  worker/CLI/queue jobs that never answer a client, and HTML error pages
  (`app/views/general/error.phtml`) — the API JSON contract is the subject.

Related documents: `docs/api-mapping.md` (endpoint inventory), `docs/architecture.md`
(Worker request pipeline, §2.2 for the 426 on non-upgrade protocol requests),
`docs/security-review.md` (authorization defects, not error shape).

---

## 1. What the reference emits

### 1.1 Catalogue

`app/config/errors.php` declares one entry per `Appwrite\Extend\Exception` constant:
`name`, `description`, `code`, and optionally `publish`. 348 types are declared; 326 are
referenced outside the catalogue and 22 are declared but never used (2,100 `throw` sites
across 269 distinct types).

| Status | Declared types | Examples |
|--------|---------------|----------|
| 400 | 125 | `general_argument_invalid`, `general_query_invalid`, `storage_invalid_file_size` |
| 401 | 28 | `user_unauthorized`, `general_unauthorized_scope`, `general_access_forbidden` |
| 403 | 21 | `user_blocked`, `project_id_missing`, `general_service_disabled` |
| 404 | 80 | `user_not_found`, `document_not_found`, `general_route_not_found` |
| 405 | 2 | `general_not_implemented`, `graphql_method_unsupported` |
| 408 | 4 | `function_synchronous_timeout`, `build_timeout`, `database_timeout` |
| 409 | 60 | `document_already_exists`, `general_resource_locked`, `*_in_progress` |
| 410 | 2 | `transaction_expired`, `transfer_expired` |
| 412 | 2 | `project_provider_disabled`, `user_password_reset_required` |
| 413 | **0** | — (no reference type, and 413 is absent from the public allowlist) |
| 416 | 1 | `storage_invalid_range` |
| 424 | 3 | `user_oauth2_provider_error`, `user_ldap_directory_error` |
| 426 | 1 | `general_protocol_unsupported` |
| 429 | 1 | `general_rate_limit_exceeded` |
| 451 | 1 | `general_region_access_denied` |
| 500 | 4 | `general_unknown`, `general_server_error`, `general_codes_disabled` |
| 501 | 2 | `user_auth_method_unsupported`, `user_console_count_exceeded` |
| 502 | 1 | `webhook_delivery_failed` (thrown only from a worker) |
| 503 | 7 | `general_cache_unavailable`, `general_smtp_disabled`, `general_phone_disabled` |
| 1003 / 1008 / 1013 | 1 each | realtime close codes, **not HTTP statuses** |

### 1.2 Runtime pipeline (`app/controllers/general.php`)

1. Non-`Appwrite\Extend\Exception` throwables are wrapped as
   `GENERAL_UNKNOWN` with their original message and code (~1490).
2. `Utopia\Http\Exception` is remapped by code: 400 → `general_argument_invalid`,
   404 → `general_route_not_found` (1421–1432). A router miss is created as
   `new Exception('Not Found', 404)` in `packages/http/src/Http.php:623`, so the
   **message of a reference 404 is `Not Found`**, not the catalogue description.
3. **Public allowlist** (1505–1526): only 400, 401, 402, 403, 404, 405, 408, 409, 410,
   412, 416, 422, 424, 429, 451, 501, 503 keep their status and message. Everything
   else — including **500 and 502** — is rewritten to `code = 500`,
   `message = "Server Error"`. The `type` is *not* rewritten: it is read after the
   switch (1531), so a thrown `general_server_error` keeps its type but loses its text,
   while a wrapped non-Appwrite error keeps `type = general_unknown`.
4. Body (production): `{message, code, version, type}` with `version =
   APP_VERSION_STABLE` (`app/init/constants.php:116`, `2.7.2`). Development adds `file`,
   `line`, `trace`.
5. Headers: `Cache-Control: no-cache, no-store, must-revalidate`, `Expires: 0`,
   `Pragma: no-cache`, CORS headers (best-effort, wrapped in `try/catch`), and
   `Content-Type: application/json; charset=UTF-8` via `Response::dynamic(MODEL_ERROR)`.
6. `Model\Error` (`src/Appwrite/Utopia/Response/Model/Error.php`) declares `message`,
   `code`, `type`, `version`; `code` is declared `TYPE_STRING` but the model has no
   filter, so the wire value stays a JSON number (see §8).

### 1.3 Error vocabulary by category

| Category | Reference types (status) |
|---|---|
| Authentication | `user_unauthorized` 401, `user_jwt_invalid` 401, `project_key_expired` 401, `user_invalid_credentials` 401 |
| Authorization | `general_unauthorized_scope` 401, `general_access_forbidden` 401, `user_blocked` 403, `project_id_missing` 403, `user_jwt_and_cookie_set` 403 |
| Validation | `general_argument_invalid` 400 (`Invalid <field> param: …`), `general_query_invalid` 400, `database_query_order_null` 400 |
| Not found | `*_not_found` 404, `general_route_not_found` 404, `general_cursor_not_found` **400** |
| Conflict | `*_already_exists` / `*_in_progress` 409, `general_resource_locked` 409 |
| Rate limit | `general_rate_limit_exceeded` 429 + `X-RateLimit-*` |
| Unsupported | `general_feature_unsupported` 501, `general_not_implemented` 405, `user_auth_method_unsupported` 501 |
| Server | `general_server_error` 500 (masked), `general_cache_unavailable` 503, `database_timeout` 408 |
| Protocol | `general_protocol_unsupported` 426; `realtime_policy_violation` 1008 (WS close) |

---

## 2. What the Worker emits

### 2.1 `http::error` (`crates/fullboard/worker/src/http.rs:56`)

```rust
pub fn error(status: u16, kind: &str, message: &str) -> Result<Response>
```

- Body: the four reference keys `{message, code, type, version}`; only `type` and
  `version` are ordered differently from the reference's `{message, code, version, type}`;
  `code` is the numeric status; `version = API_VERSION` (`http.rs:5`, `2.7.2`, identical
  to the reference).
- `status` is clamped to `400..=599`, otherwise 500 (a wrong internal status cannot
  produce a 2xx body).
- Headers: the same three cache headers as the reference. CORS is applied afterwards by
  `cors::Cors::apply` for every response (`lib.rs:101`), including errors.
- `route_not_found()` (`http.rs:48`) returns 404 `general_route_not_found` with the
  catalogue description.

### 2.2 `Denial` (`crates/fullboard/worker/src/access.rs:209`)

Thirteen variants map to `http::error`:

| Variant | Status | Type |
|---|---|---|
| `ProjectNotFound` | 404 | `project_not_found` |
| `Unauthorized` | 401 | `user_unauthorized` |
| `UnsupportedCredentials` | **501** | `user_auth_method_unsupported` |
| `JwtInvalid` | 401 | `user_jwt_invalid` |
| `JwtAndSession` | 403 | `user_jwt_and_cookie_set` |
| `KeyExpired` | 401 | `project_key_expired` |
| `ProjectHeaderRequired` | 403 | `project_id_missing` |
| `ApiDisabled` | 403 | `general_api_disabled` |
| `ServiceDisabled` | 403 | `general_service_disabled` |
| `Blocked` | 403 | `user_blocked` |
| `PasswordResetRequired` | 412 | `user_password_reset_required` |
| `MoreFactorsRequired` | 401 | `user_more_factors_required` |
| `Scope` | 401 | `general_unauthorized_scope`, message `User (role: {role}) missing scopes ([…])` |

### 2.3 `invalid_parameter` (`crates/fullboard/worker/src/account.rs:289`)

```rust
http::error(400, "general_argument_invalid", "Invalid `{field}` param: {description}")
```

Same status, type and format as `packages/http/src/Http.php:912`, including the echoed
field name in backticks. 46 literal call sites use this canonical shape; 59 sites use
`Param "…"` phrasings, 24 of them the reference's own `Param "x" is not optional.` (the
rest are module-specific, see F-07).

### 2.4 Other surfaces

| Surface | Where | Shape |
|---|---|---|
| REST | `http.rs:56` | JSON `{message, code, type, version}` |
| GraphQL | `graphql.rs:131` + `graphql/transport.rs` | `{errors:[{message, locations, path}]}` (200), REST JSON for pre-execution failures |
| WebSocket | `realtime/protocol.rs:320` | `{"type":"error","data":{"code","message"}}`, close 1008/1013 |
| MQTT | `mqtt.rs:82` | REST JSON 426 for a non-upgrade request; protocol refusals inside the Durable Object |
| S3 | `s3.rs:100` + `s3/xml.rs:24` | XML `<Error><Code/><Message/><Resource/><RequestId/></Error>`, `application/xml` |

### 2.5 Surface size

| Measure | Reference | Worker |
|---|---|---|
| Declared types | 348 | 243 distinct strings in `error()` calls |
| Throw/emit sites | 2,100 | 815 `error()` calls + 5 helper-built schema types |
| Types actually used | 269 | 243 |
| Types unknown to the reference | — | 7 |

The 7 unknown types: `general_conflict` (32 sites), `general_payload_too_large` (14),
`general_query_unsupported` (11), `general_service_unavailable` (10, split 5×501 /
5×503), `general_service_unsupported` (6), `user_password_recently_used` (2),
`user_password_personal_data` (1).

---

## 3. Error-count matrix

Sites, not types, for the Worker; declared types for the reference.

| Status | Reference types | Worker sites | Verdict |
|--------|-----------------|--------------|---------|
| 400 | 125 | 363 | Aligned vocabulary; three type/status exceptions (F-09, F-10, F-11) and message drift |
| 401 | 28 | 59 | Aligned (auth kinds and statuses match one-for-one) |
| 403 | 21 | 17 | Aligned |
| 404 | 80 | 164 | Aligned, except 9 `general_cursor_not_found` sites (F-09) |
| 405 | 2 | 2 | Aligned (`graphql_method_unsupported`, `general_not_implemented`) |
| 408 | 4 | 1 | `database_timeout` never emitted by the Worker (F-16) |
| 409 | 60 | 94 | **32 of 94 sites use the undefined `general_conflict`** (F-08) |
| 410 | 2 | 2 | Aligned |
| 412 | 2 | 5 | Aligned (`project_provider_disabled`, `user_password_reset_required`) |
| 413 | **0** | **14** | **Status and type do not exist in the reference** (F-06) |
| 416 | 1 | 3 | Aligned |
| 424 | 3 | 3 | Aligned |
| 426 | 1 | 3 | 1 aligned, 2 non-catalogue combinations (F-18, F-19) |
| 429 | 1 | 5 | Type and message aligned; headers differ (F-12) |
| 451 | 1 | 2 | Aligned |
| 500 | 4 | 31 | **Message masking and `general_unknown` missing** (F-04, F-05) |
| 501 | 2 | 32 | **22 of 32 sites use types that do not exist** (F-13, F-14) |
| 502 | 1 | 0 | Reference type is worker-only and unreachable over HTTP (§8) |
| 503 | 7 | 15 | `general_service_unavailable` is undefined; `general_cache_unavailable` missing (F-13, F-16) |
| 1003/1008/1013 | 3 | 0 | WS close codes; the HTTP path uses 426 instead (F-18) |

112 of the 348 reference types are never emitted by the Worker. Most are unavailable
because the endpoint is not ported; the ones that matter for a *common* failure path are
`general_unknown`, `general_resource_locked`, `general_feature_unsupported`,
`general_cache_unavailable`, `database_timeout`, `general_not_implemented`,
`general_resource_blocked`, `password_recently_used`, `password_personal_data`.

---

## 4. Findings

Each finding states the reference behaviour, the Worker behaviour, the client-visible
impact and a fix. Severity is about what an SDK, the Console or a protocol client can
observe, not about internal code quality.

### 4.1 Authentication and permission

#### F-01 — Any `Authorization` header turns into 501 `user_auth_method_unsupported`

- **Reference:** `app/controllers/shared/api.php` never reads the `Authorization` header;
  only `src/Appwrite/Platform/Modules/S3/Auth/SignatureV4.php:22` does. An API request
  carrying `Authorization: Bearer …` is processed normally.
- **Worker:** `crates/fullboard/worker/src/access.rs:330` —
  `if admin_mode(...) || headers.get("authorization")?.is_some_and(|v| !v.is_empty())`
  returns `Denial::UnsupportedCredentials` → 501 `user_auth_method_unsupported` on every
  route that calls `access::require`/`require_project`.
- **Impact:** clients behind a gateway or SDK that adds `Authorization`, and tools that
  send Basic auth, get 501 instead of a normal response or a 401. This is a status no
  reference endpoint returns for that condition, so retry/reauth logic misbehaves.
- **Fix:** ignore the header as the reference does (and keep only the S3 SigV4 use), or
  return 401 `user_unauthorized` for an unusable credential. If the 501 is intentional,
  document it in `docs/architecture.md` §2.4.

#### F-02 — `mode=admin` / `X-Appwrite-Mode: admin` returns 501 on non-admin routes

- **Reference:** admin mode is a supported credential mode on the full API
  (`app/controllers/shared/api.php:301,404,423,460` branch on `APP_MODE_ADMIN` throughout
  the authorization path).
- **Worker:** the same guard at `access.rs:330` returns 501 for `admin_mode == true`,
  i.e. for `mode=admin` and for a project named in the query that differs from the
  target. Admin-capable modules bypass it through `admin_mode` + `console_proof`
  (`project.rs`, `vcs.rs`, `migrations.rs`), so the behaviour is route-dependent.
- **Impact:** a request that works on the reference returns 501 on the Worker for routes
  that use `access::require_project`, with a type (“authentication method unsupported”)
  that misdescribes the cause.
- **Fix:** decide per route: either support the credential (preferred for parity) or
  return the reference's 403 `general_access_forbidden`; at minimum use one documented
  type/message for “admin mode not available on this route”.

#### F-03 — Scope-denial message does not echo the caller identity

- **Reference:** `app/controllers/shared/api.php:560` —
  `{email or "User"} (role: {label}) missing scopes (["x"])`.
- **Worker:** `access.rs:284` — `User (role: {role}) missing scopes (["x"])`.
- **Impact:** type (401 `general_unauthorized_scope`) and status match; only `message`
  differs. The Console shows this text, and log-based assertions/tests that look for the
  account identifier break. The Worker's version leaks less PII, so this is a deliberate
  improvement that should be documented rather than silently drifted.
- **Fix:** keep the redaction but state it as an intentional divergence, or reproduce the
  reference prefix for parity. Do not mix both across modules.

### 4.2 Validation, request limits and server error text

#### F-04 — 500 responses leak internal messages the reference masks

- **Reference:** `app/controllers/general.php:1505-1526`; every non-allowlisted status
  (including 500) is rewritten to `message = "Server Error"`.
- **Worker:** 31 sites return `general_server_error`; several embed the underlying detail,
  e.g. `health.rs:175` `"Cache failure on: cache"`, `storage/files/delivery.rs`
  `"The stored file does not decrypt to its recorded size."`, while `lib.rs:75` returns a
  generic `"An internal server error occurred."`.
- **Impact:** internal state (storage layout, cache, crypto) is disclosed to unauthenticated
  callers; message-level tests and support runbooks written against “Server Error” no
  longer match. GraphQL propagates the same text (`graphql.rs:272`) because the reference
  GraphQL resolver also forwards REST messages (`src/Appwrite/GraphQL/Resolvers.php:380`),
  so GraphQL parity is preserved — REST parity is not.
- **Fix:** mask 5xx messages at the `http::error` boundary (or in a response wrapper) to
  `Server Error`, keeping the type; log the detail server-side.

#### F-05 — 500s always claim `general_server_error`; `general_unknown` is never emitted

- **Reference:** a non-Appwrite throwable becomes `type = general_unknown` (500, masked
  message). `general_unknown` is one of the 4 declared 500 types.
- **Worker:** no code path produces `general_unknown`; unexpected failures are clamped to
  500 `general_server_error` (`http.rs:56`, `lib.rs:75`).
- **Impact:** clients that distinguish “unknown” from “server error” (Console error
  reporting, SDK error typing) cannot; the reference's catch-all type is missing from the
  Worker's vocabulary.
- **Fix:** reserve `general_unknown` for the wrapper path (unexpected `worker::Error`) and
  keep `general_server_error` for the deliberate ones, matching the reference split.

#### F-06 — New status 413 and type `general_payload_too_large` (14 sites)

- **Reference:** no 413 type exists in `app/config/errors.php`, and 413 is absent from the
  public allowlist, so the reference can never emit it (a 413 thrown by a module would be
  rewritten to 500).
- **Worker:** `general_payload_too_large` at 413 in `account.rs:274` (request bodies),
  `graphql/transport.rs:129` (>512 KB GraphQL input), `vcs.rs:4251,4260`, and the record
  write paths (`records.rs:730`, `records/writes/bulk.rs:413`,
  `records/writes/mutations/filtered_operators.rs:116`, `records/schema.rs:78`,
  `transactions/effects*.rs`) with `"Record exceeds D1's row size limit."`.
- **Impact:** a new status/type pair no SDK error map, docs page or Console knows about;
  bodies that the reference accepts (or rejects with 400 `general_argument_invalid`) now
  fail with 413. The messages also name the storage engine (`D1`), which is internal.
- **Fix:** map these to the reference's 400 `general_argument_invalid` (or 400
  `storage_invalid_file_size` for uploads) and drop engine names from client messages; if
  413 is kept, add the type to `Exception`/`errors.php`, the docs catalogue and the SDK
  specs, and add 413 to the reference allowlist so both sides can emit it.

#### F-07 — Non-canonical validation messages

- **Reference:** the HTTP layer produces exactly two shapes:
  `Invalid <field> param: <validator description>` and
  `Param "<field>" is not optional.` (`packages/http/src/Http.php:762,912`).
- **Worker:** mostly canonical, with outliers: `project/platforms.rs:199`
  `Param "hostname" is invalid: …`, `project/proxy.rs:146` and `proxy/mutation.rs:277`
  `Missing required parameter: "domain"` (type `general_bad_request`),
  `project/compute/uploads.rs:332` `Value must be at most {n} characters` (reference
  validator wording is `Value must be a valid string and no longer than {n} chars`),
  `project/smtp.rs:168` `Param "{field}" must be at most {n} characters`.
- **Impact:** clients and tests that parse the field name from the canonical envelope miss
  it; the same invalid input yields a different `type` (400 `general_bad_request` instead
  of 400 `general_argument_invalid`) depending on the module.
- **Fix:** route every parameter failure through `invalid_parameter`, and reuse the
  reference validator descriptions for lengths/booleans/enums.

### 4.3 Not found and conflict

#### F-08 — `general_conflict` (409) is not in the reference catalogue (32 sites)

- **Reference:** 409 types are resource-specific (`document_already_exists`,
  `membership_already_exists`, `storage_bucket_already_exists`, …) plus
  `general_resource_locked` for “modified by another request”. There is no
  `general_conflict` constant or entry.
- **Worker:** `general_conflict` 409 for compare-and-swap losers, e.g.
  `project/compute/mutations.rs:230,253`, `project/compute/activation.rs:185`,
  `project/smtp.rs:148`, `project/platforms.rs:356`, `project.rs:571`,
  `schema_writes.rs:1112`, `storage/files/upload.rs:274`, `account/password_change.rs:166`,
  `account/contact.rs:329`, `messaging/targets/writes.rs:138`.
- **Impact:** the most frequent conflict type in the Worker (32 sites) is invisible to any
  client that switches on the documented `type`; the Console cannot show a targeted
  message, and SDK typed-error helpers do not recognise it. The status (409) is right, the
  type is new.
- **Fix:** use `general_resource_locked` (409, “currently being modified … retry”) for
  concurrency conflicts and the existing `*_already_exists` types for uniqueness; or add
  `GENERAL_CONFLICT` to `Exception`, `errors.php`, the docs catalogue and the SDK specs,
  plus a contract test that locks the type list.

#### F-09 — `general_cursor_not_found` is returned as 404 in 9 places (reference: 400)

- **Reference:** `app/config/errors.php` gives `general_cursor_not_found` **400**
  (“The cursor is invalid…”), and 58 throw sites use it.
- **Worker:** 400 in `alerts.rs:2572`, `videos/query.rs:287`, `vcs.rs:851,3454`; **404** in
  `notifications.rs:147`, `catalog_page.rs:118`, `reviews/query.rs:401`,
  `webhooks/query.rs:372`, `migrations/jobs.rs:662`.
- **Impact:** the same invalid-cursor input returns two different statuses depending on
  the endpoint, and one of them contradicts the documented type. Cursor-pagination retry
  logic that treats 404 as “resource gone” will drop the page.
- **Fix:** use 400 everywhere (or change the catalogue entry and all reference call sites
  if 404 is the desired contract — but one status per type).

### 4.4 Upload and credential validation

#### F-10 — `storage_invalid_file` at 400 instead of 403

- **Reference:** `app/config/errors.php` declares **403**; used by
  `Storage/Http/Buckets/Files/Create.php:283`, `Avatars/Http/…/Photo/Update.php:122`.
- **Worker:** `avatars/photo.rs:338` and `storage/files/upload.rs:440` return **400** with
  the same type (and a shortened message, “The uploaded file is invalid.”).
- **Impact:** status/type pair differs from the catalogue; clients that branch on 403 for
  “file rejected” (and SDKs that type `storage_invalid_file` as a 403) mis-handle it.
- **Fix:** return 403 with the catalogue message for both sites.

#### F-11 — Two password types do not exist under those names

- **Reference:** `password_personal_data` and `password_recently_used` (constants
  `USER_PASSWORD_PERSONAL_DATA` / `USER_PASSWORD_RECENTLY_USED`,
  `src/Appwrite/Extend/Exception.php:89-90`).
- **Worker:** `user_password_recently_used` at `account/users/security.rs:163` and
  `account/password.rs:61`; `user_password_personal_data` at `account/users.rs:233` —
  while `account/authenticate.rs:232` uses the correct `password_personal_data`. All are
  400.
- **Impact:** unknown `type` values for a security-relevant rejection; the Console cannot
  distinguish “reused password” from “personal data” by type, and the Worker is
  internally inconsistent about its own spelling.
- **Fix:** use `password_personal_data` / `password_recently_used` everywhere; add a test
  that every emitted type exists in the catalogue.

### 4.5 Rate limit

#### F-12 — Rate-limit headers differ on 429

- **Reference:** `app/controllers/shared/api.php:631-633` sets `X-RateLimit-Limit`,
  `X-RateLimit-Remaining`, `X-RateLimit-Reset` (no `Retry-After`).
- **Worker:** `account/abuse.rs:141-149` sets `Retry-After`, `X-RateLimit-Remaining`,
  `X-RateLimit-Reset` — **`X-RateLimit-Limit` is missing** on the 429 path; the success
  path (`headers()`, `abuse.rs:157`) does set all three.
- **Impact:** clients that read `X-RateLimit-Limit` to back off proportionally get nothing
  exactly when they are limited; `Retry-After` is extra but harmless.
- **Fix:** add `X-RateLimit-Limit` to the 429 response (the value is already computed) and
  decide whether `Retry-After` is part of the contract (the reference sets it only on
  upload-contention paths: the two deployment creates, the storage file create and the
  site deployment creates, 5 sites in total).

### 4.6 Unsupported and port boundaries

#### F-13 — 501 vocabulary: `general_query_unsupported` (11) and `general_service_unsupported` (6)

- **Reference:** “unsupported” is expressed as `general_feature_unsupported` (501),
  `general_not_implemented` (**405**), `user_auth_method_unsupported` (501) or
  `function_runtime_unsupported` (400). Query methods the DB cannot execute return
  **400 `general_query_invalid`** (`src/Appwrite/Utopia/Request/Filters/V20.php:73`).
- **Worker:** 501 `general_query_unsupported` (`records.rs:366`, `catalog_writes.rs:665`,
  `database_queries.rs:1958`, `catalog_page.rs:200`, `reviews/query.rs:92`,
  `transactions/effects.rs:735`, `vcs.rs:3097,3231,3451`, `records/writes.rs:1624`,
  `records/schema.rs:81`) and 501 `general_service_unsupported` (`avatars.rs:234`,
  `storage.rs:169`, `migrations.rs:245`, `reviews/repository.rs:360`,
  `videos/playback.rs:241,249`).
- **Impact:** a client sending a query the port does not implement gets a 501 with an
  unknown type and a message that names the porting status (“has not been ported to D1”,
  “Thumbnail resizing has not been ported”), instead of the reference's 400/501. 501 tells
  SDKs “server cannot implement this at all”, which is wrong for a temporary port gap.
- **Fix:** for unported query methods return 400 `general_query_invalid` (reference
  behaviour); for unported features return 501 `general_feature_unsupported`. Strip
  “ported/D1” wording from client-facing messages and keep it in logs.

#### F-14 — `general_service_unavailable` is undefined and uses two statuses (10 sites)

- **Reference:** no such type; transient unavailability is `general_cache_unavailable`
  (503), `general_usage_not_ready` (503) or `health_queue_size_exceeded` (503).
- **Worker:** 501 at `project/compute/duplicates.rs:73`, `project/compute/remote.rs:106,216`,
  `compute_runtime.rs:248`; 503 at `compute_runtime.rs:291`, `project/proxy.rs:317,339,521`,
  `static_sites.rs:72`, `static_sites/delivery.rs:88`.
- **Impact:** unknown type, and the same underlying condition (“deployment bundle
  unavailable”) is 501 on one route and 503 on another. 501 is not retryable for most
  clients; 503 is. The reference has no 501 for this case.
- **Fix:** split into a retryable 503 (bundles/assets still being built) and a 501
  `general_feature_unsupported` only for genuinely unimplemented features; add the type to
  the catalogue if it must exist.

#### F-15 — No `general_protocol_unsupported` on the HTTP→HTTPS path

- **Reference:** 426 `general_protocol_unsupported` with the `_APP_OPTIONS_FORCE_HTTPS`
  message.
- **Worker:** 426 `general_protocol_unsupported` exists once (`compute_runtime.rs:134-141`) but
  with the message “Method unsupported over HTTP. Please use HTTPS instead.”, and the
  realtime/MQTT 426s use other types (F-18, F-19).
- **Impact:** message drift only; the type/status pair is correct on that site.
- **Fix:** reuse the catalogue description.

### 4.7 Server-side failures

#### F-16 — Reference 503/408 categories collapse into 500

- **Reference:** `general_cache_unavailable` 503 (mapped from
  `Utopia\Cache\Exception\Unavailable`, `general.php:1436-1437`), `database_timeout` 408
  (mapped from `Utopia\Database\Exception\Timeout`, `general.php:1433-1434`),
  `general_pwned_passwords_unavailable` 503, `general_usage_not_ready` 503.
- **Worker:** none of `general_cache_unavailable`, `database_timeout`,
  `general_usage_not_ready` is emitted. A failing cache probe returns 500
  `general_server_error` “Cache failure on: cache” (`health.rs:175`); a slow D1 query
  surfaces as `worker::Error` → 500 `general_server_error` (`lib.rs:75`).
- **Impact:** a transient, retryable condition is reported as a non-retryable 500 with an
  unknown-to-catalogue semantics; clients that back off on 503/408 retry on 500 or give up
  depending on the SDK policy.
- **Fix:** classify infrastructure failures at the boundary: cache unavailable → 503
  `general_cache_unavailable`; statement timeout → 408 `database_timeout`; keep 500 for
  genuine bugs.

### 4.8 Protocol wrappers

#### F-17 — GraphQL remaps unknown REST routes to a different error

- **Reference:** a GraphQL field whose REST route is missing yields the resolver's REST
  error, forwarded verbatim as `{errors:[{message}]}` (the reference's GraphQL schema only
  contains routes that exist).
- **Worker:** `graphql.rs:261-273` special-cases `type == "general_route_not_found"` and
  replaces it with `UNSUPPORTED` (“This feature is not supported with your current
  configuration.”). Every other non-2xx/3xx REST status is forwarded as its message.
- **Impact:** deliberate and documented in code, but it means a client cannot distinguish
  “route not implemented in this build” from “feature disabled by configuration” — both
  produce the same GraphQL error with no `type`/`code` (GraphQL drops them, as the
  reference does too).
- **Fix:** keep the mapping but use a distinct message (“not available in this build”),
  or attach `extensions: {type, code}` so GraphQL clients can branch; note the delta in
  `docs/api-mapping.md` if it is permanent.
- **Also:** PHP/webonyx syntax errors carry `extensions.category = "graphql"`; the Worker's
  `async_graphql` errors carry none. Low impact, schema-tooling only.

#### F-18 — Realtime HTTP upgrade returns 426 with `realtime_policy_violation`

- **Reference:** `realtime_policy_violation` is a **WebSocket close code 1008** in
  `errors.php`; the HTTP 426 type is `general_protocol_unsupported`. A non-upgrade request
  never reaches the API (realtime is a separate Swoole server).
- **Worker:** `realtime.rs:230` returns 426 `realtime_policy_violation` “A WebSocket
  upgrade is required.”; `docs/architecture.md` §2.2 documents the 426 as intentional.
- **Impact:** the `(status, type)` pair does not exist in the catalogue (type says 1008,
  body says 426), so client code that maps realtime failures by type reads a close code
  from an HTTP response.
- **Fix:** use 426 `general_protocol_unsupported` for the HTTP path and keep
  `realtime_policy_violation` (1008) for WebSocket frames.

#### F-19 — MQTT non-upgrade request returns 426 `general_argument_invalid`

- **Reference:** MQTT is a separate Swoole server (`app/mqtt.php`); a non-MQTT request
  there is answered by the protocol server, never by a REST JSON error.
- **Worker:** `mqtt.rs:82-86` returns 426 `general_argument_invalid` “MQTT requires a
  WebSocket upgrade with the mqtt subprotocol.”
- **Impact:** `general_argument_invalid` is declared 400; the 426/400 combination is not
  in the catalogue. Only non-broker clients see it.
- **Fix:** 426 `general_protocol_unsupported` for consistency with F-18.

#### F-20 — S3: transient contention loses `SlowDown` (503)

- **Reference:** `S3/Http/S3/Base.php:105` and `Get.php:320` return `<Code>SlowDown</Code>`
  with status 503 for object/lock contention, which AWS SDKs retry.
- **Worker:** `s3.rs` has no `SlowDown` and no 503 path; `internal_error()`
  (`s3.rs:132`) returns 500 `<Code>InternalError</Code>`.
- **Impact:** S3 clients classify a retryable contention as a non-retryable server error;
  bulk uploads fail instead of backing off.
- **Fix:** add a `SlowDown` failure (503) for the contention paths.

---

## 5. Field-by-field conformance

| Field | Reference | Worker | Verdict |
|---|---|---|---|
| `version` | `2.7.2` (`app/init/constants.php:116`) | `2.7.2` (`http.rs:5`) | **Identical** |
| `type` naming | snake_case catalogue key | Same convention, 236/243 in catalogue | 7 unknown types (F-06, F-08, F-11, F-13, F-14) |
| `type` presence | always set; `general_unknown` catch-all | always set; no `general_unknown` | F-05 |
| `code` | JSON number (model says string, no filter) | JSON number | Identical on the wire; spec mismatch is §8 |
| `code` vs status | equal except allowlist coercion (500/502) | equal except `http::error` clamp to 500 | F-04, §8 |
| `message` | catalogue description or custom | catalogue description or custom | 44 types have at least one literal message that differs from the catalogue; 5 notable ones in F-21 |
| Echoed parameter | ``Invalid `x` param: …`` | Same in 46 call sites; outliers in F-07 | Mostly aligned |
| Body keys | `message, code, version, type` | `message, code, type, version` | Same set (order differs) |
| Dev fields | `file`, `line`, `trace` when development | never | Not reachable on the Worker |
| `Content-Type` | `application/json; charset=UTF-8` | same | **Identical** |
| Cache headers | 3 headers | same 3 headers | **Identical** |
| CORS on errors | best-effort, wrapped in try/catch | always applied | **Identical** |
| GraphQL envelope | `{errors:[{message, locations, path}]}`, 200 | same, `data` removed when null | **Identical** (see F-17) |
| WS frame | `{"type":"error","data":{"code","message"}}` | same | **Identical** |
| S3 XML | `Code/Message/Resource/RequestId`, `application/xml` | same | **Identical** (except F-20) |

#### F-21 — Message drift on catalogue types (sample of five)

| Type | Reference message | Worker message | Site |
|---|---|---|---|
| `general_service_disabled` | “… from the Appwrite console.” | “… from the **appwrite** console.” | `embeddings.rs:82` |
| `general_smtp_disabled` | Full HTML sentence with docs link | `SMTP disabled` / `SMTP Disabled` | `login_tokens.rs:211`, `email_tokens.rs:148` |
| `general_route_not_found` | `Not Found` (router) / full catalogue text | `Route not found.` (GraphQL path only) | `graphql.rs:42` |
| `document_already_exists` | `Document with the requested ID '%s' already exists. Try again…` | `Document with the requested ID already exists.` | `project/directory/schedules.rs`, `transfers.rs` |
| `database_query_order_null` | `The order attribute/column had a null value. Cursor pagination requires…` | `Cursor pagination requires non-null order values.` | `catalog_page.rs`, `migrations/jobs.rs`, `reviews/query.rs` |

Impact is message-level only (type/status unchanged); it matters for the Console, support
scripts and any message-based test. Fix: copy the catalogue strings into the Worker, or
update the catalogue and every reference call site in one change. Do not “fix” the
reference-side `document_already_exists` `%s` leak by copying it (see §8).

---

## 6. Top 15 observable mismatches

Ranked by breadth (sites/clients affected) and by whether a client branches on the value.

| # | Finding | Mismatch | Sites | Client effect |
|---|---------|----------|-------|---------------|
| 1 | F-08 | 409 with unknown type `general_conflict` | 32 | Type switches and Console mapping miss the most common conflict |
| 2 | F-04 | 500 returns internal detail instead of `Server Error` | 31 | Information disclosure; message contract broken |
| 3 | F-06 | New status 413 + unknown `general_payload_too_large`; messages name D1 | 14 | Undocumented status; backend disclosure |
| 4 | F-01 | Any `Authorization` header → 501 `user_auth_method_unsupported` | all `access::require` routes | Normal requests fail under proxies/SDKs |
| 5 | F-09 | `general_cursor_not_found` at 404 (and 400 elsewhere) | 9 | Pagination retry logic drops pages |
| 6 | F-13 | 501 `general_query_unsupported` / `general_service_unsupported` (unknown) vs 400/501 reference | 17 | “Not implemented” instead of “invalid query”; port wording leaks |
| 7 | F-14 | `general_service_unavailable` unknown, split 501/503 | 10 | Retry classification differs per route |
| 8 | F-16 | Cache unavailable / DB timeout collapse to 500 | ≥2 classes | Transient failures treated as fatal |
| 9 | F-03 | Scope denial message omits caller e-mail | 8 | Console text and log assertions differ |
| 10 | F-10 | `storage_invalid_file` 400 instead of 403 | 2 | Wrong status for a catalogued type |
| 11 | F-11 | `user_password_*` type names do not exist | 3 | Unknown types on password policy failures |
| 12 | F-18 | 426 `realtime_policy_violation` on HTTP (catalogue: 1008) | 1 | Type/status pair absent from the catalogue |
| 13 | F-12 | `X-RateLimit-Limit` missing on 429 | 1 site (all limited requests) | Backoff cannot read the cap |
| 14 | F-21 | Five catalogue messages drift (case, wording, truncation) | ≥6 | Console/support text and message-based tests |
| 15 | F-20 | S3 contention returns 500 `InternalError` instead of 503 `SlowDown` | S3 write/read paths | AWS SDKs do not retry |

Additional, lower-impact: F-02 (admin mode 501), F-05 (`general_unknown` absent), F-07
(non-canonical validation shapes), F-15 (`general_protocol_unsupported` message),
F-17 (GraphQL route remap / no `extensions`), F-19 (MQTT 426 type).

---

## 7. No issue found

Areas checked and found consistent, with the evidence:

1. **`version` field** — `2.7.2` on both sides (`app/init/constants.php:116`,
   `http.rs:5`); present in every REST error body.
2. **REST body shape** — exactly `{message, code, type, version}` in production on both
   sides; `code` is a JSON number on both; no extra/missing keys.
3. **`Content-Type` and cache headers on errors** — identical, including
   `no-cache, no-store, must-revalidate`, `Expires: 0`, `Pragma: no-cache`.
4. **CORS on error responses** — the reference sets CORS best-effort inside `try/catch`
   (`general.php:1546-1556`), the Worker applies `Cors::apply` to every response including
   errors (`lib.rs:101`); a browser can read the error body on both.
5. **Unknown route** — 404 `general_route_not_found` on both (message differs, F-21).
6. **Unauthenticated request** — 401 `user_unauthorized` on both, same message.
7. **Missing scope** — 401 `general_unauthorized_scope` on both (message prefix F-03);
   API keys are labelled `applications`, users `users`, guests `guests`, matching
   `app/config/roles.php` labels lower-cased.
8. **Auth state denials** — `user_blocked` 403, `user_password_reset_required` 412,
   `user_more_factors_required` 401, `user_jwt_invalid` 401, `user_jwt_and_cookie_set` 403,
   `project_key_expired` 401, `project_id_missing` 403, `general_api_disabled` 403,
   `general_service_disabled` 403: status and type identical to the catalogue.
9. **`project_not_found` ordering** — both return 404 `project_not_found` for an unknown
   project before evaluating credentials, so the status does not depend on the caller's
   authentication state.
10. **Validation envelope** — `invalid_parameter` produces the reference's
    ``Invalid `field` param: …`` string and `400 general_argument_invalid`; 46 literal
    sites follow it (outliers are F-07).
11. **`Param "x" is not optional.`** — used for missing required params on both sides;
    the GraphQL path uses type `graphql_no_query` with exactly that catalogue description
    (`graphql/transport.rs:142`).
12. **GraphQL pre-execution errors** — `graphql_no_query` 400, `graphql_too_many_queries`
    400 and `graphql_method_unsupported` 405 match the catalogue exactly, and are emitted
    as REST-shaped errors (as the reference does when the action throws before execution).
13. **GraphQL result envelope** — 200 with `{errors:[…]}`, `locations`/`path` preserved,
    `data` omitted when null (the Worker removes the null key explicitly, `graphql.rs:137`),
    no `extensions` from resolver errors (neither side attaches them; syntax errors are
    the exception, F-17).
14. **WebSocket frame shape** — `{"type":"error","data":{"code","message"}}` matches
    `app/realtime.php:1200-1206`; policy/invalid/messages codes 1008/1003/1013 are used,
    and unauthorized connections send the same `user_unauthorized` message.
15. **S3 error document** — `<Error>` with `Code`, `Message`, `Resource`, `RequestId` in
    the same order and same `application/xml` type; `NoSuchBucket` 404, `NoSuchKey` 404,
    `AccessDenied` 403, `BucketNotEmpty` 409, `BucketAlreadyOwnedByYou` 409,
    `PreconditionFailed` 412, `InvalidRange` 416, `NotImplemented` 501,
    `InvalidRequest` 400, `InternalError` 500 all line up with the reference's
    `mapError`/`mapStatus` and explicit `S3Xml::error` sites; only `SlowDown` is absent
    (F-20).
16. **416 / 410 / 424 / 451** — where emitted, status and type match
    (`storage_invalid_range`, `transaction_expired`/`transfer_expired`,
    `user_oauth2_provider_error`/`user_ldap_directory_error`, `general_region_access_denied`).
17. **Rate-limit type and message** — 429 `general_rate_limit_exceeded` with the catalogue
    sentence; only the headers differ (F-12).
18. **Duplicate-submission vocabulary** — `user_already_exists`, `user_email_already_exists`,
    `user_phone_already_exists`, `membership_already_exists`,
    `user_passkey_already_exists`, `storage_bucket_already_exists` are used with 409 and
    the catalogue types (messages sometimes shortened).

---

## 8. Reference-side inconsistencies (not Worker defects)

Found while building the catalogue; listed so they are not mistaken for parity targets.

1. **`code` is declared a string, emitted as a number.**
   `src/Appwrite/Utopia/Response/Model/Error.php:14-33` declares `code` as `TYPE_STRING`,
   but the model has no filter and `general.php:1533-1548` puts an integer in the document.
   Generated specs/SDKs that trust the model type the field as `string` while the server
   sends a number.
2. **`document_already_exists` is thrown unformatted in at least one place.**
   `Projects/Http/Schedules/Create.php:161` throws it with no `params`, so the response
   message contains the literal `'%s'`:
   “Document with the requested ID '%s' already exists. …”. The Worker's shortened
   message (F-21) is different but not worse.
3. **`general_not_implemented` is 405**, not 501, despite its name; it is used only by
   mock controllers (`Mock/Http/…`). The Worker keeps the 405 for its one site.
4. **502 is unreachable over HTTP.** `webhook_delivery_failed` is declared 502 but is only
   thrown from `Platform/Workers/Webhooks.php:134`; the HTTP allowlist would coerce 502 to
   500 anyway.
5. **WebSocket close codes live in the HTTP catalogue.**
   `realtime_message_format_invalid` 1003, `realtime_policy_violation` 1008,
   `realtime_too_many_messages` 1013 are close codes, not HTTP statuses; any code that
   maps `type → status` must special-case them (the Worker does not, F-18).

---

## 9. Method, counts and limits

**Counting.**

- Reference: regex `throw new (Exception|AppwriteException)\((Exception|AppwriteException)::([A-Z0-9_]+)`
  over `src/**/*.php` and `app/**/*.php` → 2,100 sites, 269 distinct types; catalogue
  parsed from `app/config/errors.php` and normalised to the constant **value** (the wire
  `type`), 348 entries.
- Worker: regex `http::error\(\s*(\d{3})\s*,\s*"([^"]+)"` and the one bare
  `error(403, "general_unknown_origin", …)` at `lib.rs:93` → 815 sites, 243 distinct
  types. `Self::error(status, suffix, …)` in `schema_writes.rs:461` builds
  `{model}_{suffix}` at runtime (5 sites: `limit_exceeded`, `type_invalid`,
  `not_available`, `not_found`, `already_exists`), all of which resolve to catalogue
  types (`attribute_*` / `column_*`).
- Not counted in 815: S3 `Failure` values (XML), realtime `Error::data` frames (WS),
  MQTT protocol refusals (CONNACK/DISCONNECT), and `Response::error("…", 404)` from the
  MQTT Durable Object.
- The Worker sites include test-only endpoints (`mock.rs`, `oidc_mock.rs`,
  `oauth2_mock.rs`) and port-boundary errors, so the site count overstates production
  traffic.

**Message comparison.** Literal third arguments were unescaped (Rust `\"`, line
continuations) and compared with the catalogue description: 44 catalogue types have at
least one literal Worker message that differs; 5 are listed in F-21, the rest are
endpoint-specific custom messages of the kind the reference also passes to its
constructor (e.g. `user_unauthorized` “Invalid reviews secret.”).

**Limits.**

- Static analysis only: no request was executed, so the *reachability* of each site under
  a given configuration (feature flags, project policy) is not proven.
- The audit compares the `type → status` contract; it does not re-derive each route's
  authorization decision. A route that returns the right type at the wrong moment (e.g.
  404 instead of 401) would only be caught by the spot checks in §7.
- Counts drift with the in-flight migration; rerun the two regexes after a merge rather
  than trusting the numbers above.