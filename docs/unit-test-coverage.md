# Unit-test coverage: reference `tests/unit` → Rust crates

**Status: read-only static audit, 2026-11-24 22:13 UTC.** This report maps the reference PHP unit
suite under `tests/unit/` to the Rust unit tests that actually exist in
`crates/utopia/**`, `crates/support/php-std/**` and the testable helper modules of
`crates/fullboard/worker/**`. It is a path/feature map, not a line-coverage claim, and
no test was executed. One `cargo test --no-run` compile check was attempted for the
Worker and failed on the uncommitted working tree (see §6); all counts below are static.
No Rust file, test, configuration, scenario, or RFC was modified to produce it; this
document is the only added file.

The working tree was under active edit during the audit (see `docs/deployment.md`, which
records the same condition), so counts are a snapshot. Re-grep the cited paths if a
symbol has moved.

## How coverage is defined here

A reference area is **unit-covered** only when a Rust test was found (a `#[cfg(test)]`
module or a file under `tests/`) and its assertions exercise the same contract as the
cited reference class. Otherwise it is marked one of:

| Status | Meaning |
|---|---|
| **Covered** | A Rust unit test covers the reference area's behavior; the test path is cited. |
| **Partial** | At least one Rust unit test covers part of the area; named reference cases remain without a Rust test. |
| **Missing** | The Rust implementation exists (or was located) but no Rust unit test was found in the module. |
| **Proof only** | No Rust unit test; a migration scenario or proof artifact covers part of the behavior. This is still a unit-test gap. |
| **N/A** | No Rust counterpart was located, or the reference tests PHP-only infrastructure (installer, Docker/Swoole, SDK generator, external tools) or a layer replaced by D1/Workers/Miniflare. |

**Counts.** `tests/unit` method counts come from
`grep -rhoE 'function test[A-Za-z0-9_]+' tests/unit --include='*.php'`; Rust counts come
from `grep -rhE '^\s*#\[(tokio::)?test\]'` over each crate. PHPUnit data providers count
as one method even though they run many cases (for example
`tests/unit/Databases/NestedPermissionsTest.php` has one test method and 37 provider
cases). Doctests are not counted. The figures therefore understate executed cases and
are not a coverage percentage.

**Reference context.** `tests/unit` is the PHP server suite. The Utopia crates'
primary PHP contracts are `packages/<name>/tests`, run against the extension by
`crates/extension/tests/run.sh`; a reference area that has no `tests/unit` class is not
automatically a Rust gap. Where the contract lives in `packages/`, the table says so.
Conversely, a reference class under `tests/unit` can test a PHP library that the Worker
replaces with D1, Workers APIs or Miniflare; those are marked N/A rather than missing.

**Working-tree proofs.** Several Miniflare/SQLite proofs were being written while this
audit ran and are untracked in the snapshot (`abuse-proof.mjs`, `access-proof.mjs`,
`alerts-proof.mjs`, `compute-execution-proof.mjs`, `database-query-operators-proof.mjs`,
`database-transaction-lifecycle-proof.mjs`, `migrations-api-proof.mjs`,
`notifications-usage-proof.mjs`, `reviews-proof.mjs`, `s3-gateway-proof.mjs`,
`vcs-proof.mjs`, `videos-api-proof.mjs`, plus new account/realtime scenarios). They are
cited below as **working-tree proof** and are not counted as unit tests or as registered
parity manifests. Their presence changes the compensating-coverage column, not the fact
that the corresponding Rust module has no `#[cfg(test)]`. Where `docs/e2e-coverage.md`
still says an area is not covered, treat that as the earlier audit's snapshot; these
working-tree proofs are newer but unregistered.

## Summary counts

| Metric | Count |
|---|---:|
| Reference directories under `tests/unit/` | 52 |
| PHP files under `tests/unit/` | 336 |
| Classes named `*Test` (including helper/fake classes in the same tree) | 289 |
| PHP files named `*Test.php` | 283 |
| Reference test methods | 2,000 |
| Rust packages in scope | 11 (`utopia-*` ×8, `php-std`, `fullboard-worker`, `fullboard-migration`) |
| Rust packages with at least one test | 10 |
| Rust test functions | 383 |
| Rust files containing tests | 88 |
| Worker source files / files with tests | 266 / 9 |
| Worker source lines / test functions | 101,915 / 31 |
| Reference areas by status: covered / partial / missing / proof-only / N/A | 3 / 8 / 27 / 1 / 13 |
| Reference methods in those areas: covered / partial / missing / proof-only / N/A | 9 / 1,114 / 704 / 26 / 147 |

The headline is uneven: the Utopia libraries and `php-std` have dense unit suites, while
the Worker, which carries almost all server behavior, has 31 test functions in 9 of its
266 source files. Most Worker behavior is covered, if at all, by scenario manifests and
Miniflare/D1 proofs; those are not unit tests and, per `docs/e2e-coverage.md`, the final
A/B campaign has not run.

The 9 methods in *covered* areas understate Rust coverage: much of the 1,114-method
*partial* cluster has direct Rust tests (notably the Auth password/OTP/jobs/PKCE slice and
the database ID/query validators). The area status is conservative because those same
areas also contain untested surfaces (OAuth2/OIDC/passkeys, runtime queries, hooks).

### Rust tests by crate

| Crate | Rust source files | Test files | Test functions | Reference anchor |
|---|---:|---:|---:|---|
| `crates/utopia/auth` | 11 | 11 | 59 | `tests/unit/Auth/Validator/*` (password, phone), `OTPTokenTest`, `JobsSecretTest`, `OAuth2/PKCETest`, `EncryptionKeyTest`; `packages/auth/tests` for scrypt/phpass/token |
| `crates/utopia/domains` | 4 | 2 | 13 | `tests/unit/Network/Validators/DeploymentHostnameTest`, `PublicHostnameTest`, `PublicURLTest` (partial); `packages/domains/tests` |
| `crates/utopia/dsn` | 2 | 2 | 14 | None: `packages/dsn` was removed; the Rust API is the contract |
| `crates/utopia/emails` | 8 | 4 | 14 | `tests/unit/Auth/Validator/EmailWhitelistTest` (only adjacent); `packages/emails/tests` |
| `crates/utopia/image` | 19 | 9 | 50 | `tests/unit/Transformation/TransformationTest`; `packages/image/tests`; AvatarPhotos lives in the Worker |
| `crates/utopia/locale` | 2 | 2 | 14 | `tests/unit/Locale/FallbackTest`; `app/config/locale/translations` |
| `crates/utopia/user-agent` | 14 | 6 | 22 | `tests/unit/Detector/DetectorTest`; `packages/user-agent/tests` |
| `crates/utopia/validators` | 9 | 8 | 38 | `tests/unit/Utopia/Database/Validator/**` (IDs/queries), `Auth/Validator/PhoneTest`; `packages/validators/tests` |
| `crates/support/php-std` | 52 | 35 | 128 | No direct `tests/unit` anchor; the contract is PHP itself and the extension parity corpus |
| `crates/fullboard/worker` | 266 | 9 | 31 | Console/template, S3 parsing/auth, origin/CORS, webhook event names/signature, alerts, embeddings (§3.4) |
| `crates/fullboard/migration` | 42 | 0 | 0 | No unit contract; scenarios/proofs via `parity-http` / `parity-realtime` |

## 1. Reference inventory

The reference suite is concentrated in a few clusters:

| Cluster | Methods | Notes |
|---|---:|---|
| `tests/unit/Utopia/` | 419 | PHP Utopia internals: Database 236, Response 91, Request 57, Messaging 15, Fetch 11, Cache 9. |
| `tests/unit/Platform/` | 338 | Installer 176, S3 41, Workers 69, Compute 15, Databases 9, Proxy 9, Videos 6, Functions 6, Permission 2, Tasks 5. |
| `tests/unit/Auth/` | 201 | OAuth2 62, Validator 50, OIDC 27, LDAP 17, EncryptionKey 17, Key 14, JobsSecret 6, OTP 4, Passkey 4. |
| `tests/unit/Mqtt/` | 93 | Session authorization, revocation, replay, limits, unsubscribe. |
| `tests/unit/Vcs/` | 90 | State, installation tokens, delivery claims, factory, webhooks. |
| `tests/unit/Messaging/` | 71 | Channel union, permissions, limits, query conversion. |
| `tests/unit/Network/` | 60 | DNS, origin, public host/URL, CORS, trusted proxies, fingerprint. |
| `tests/unit/General/` | 26 | Config catalogues, scopes, PHP extensions, OAuth provider profiles. |

The remaining 44 directories are smaller: 1–52 methods each. The 52-row table in §2
lists every one.

## 2. Every reference area: status and Rust counterpart

The three large split areas (`Auth`, `Platform`, `Utopia`) are expanded in §3.1–§3.3.
All paths are repository-relative.

| Reference area (`tests/unit/…`) | Methods | Status | Rust counterpart / evidence |
|---|---:|---|---|
| `Abuse` | 10 | Missing | `crates/fullboard/worker/src/account/abuse.rs` implements the limits; no `#[cfg(test)]`. Working-tree `abuse-proof.mjs` exercises the limits end to end. |
| `Advisor` | 18 | Missing | `/v1/reports` lives in `crates/fullboard/worker/src/reviews.rs` and `reviews/report.rs`; no unit test. Working-tree `reviews-proof.mjs` covers reports/insights import and reads. |
| `Alert` | 25 | Partial | `crates/fullboard/worker/src/console/alerts.rs` has 2 tests (`only_usage_allows_type_wide_opt_out`, `form_fields_decode_php_style`). Comparator/meter/evaluator (`worker/src/alerts.rs`) have no tests; working-tree `alerts-proof.mjs` covers the SQL lifecycle. |
| `Appwrite` | 20 | Missing | `crates/fullboard/worker/src/messaging/dispatch/mqtt.rs` and `notifications.rs`; no unit tests. Messaging has scenarios/proofs, MQTT has proofs only. |
| `Auth` | 201 | Partial | See §3.1. |
| `Autogravity` | 10 | N/A | The service is not migrated: `crates/fullboard/worker/src/storage/files/preview.rs` returns an explicit error when `_APP_AUTOGRAVITY_HOST` is absent. No Rust client to test. |
| `AvatarPhotos` | 18 | Missing | `crates/fullboard/worker/src/avatars/generated.rs`, `avatars/photo.rs`; no unit test. `docs/e2e-coverage.md` marks Avatars not covered. |
| `Bus` | 3 | N/A | The in-process bus is replaced by the D1 outbox (`crates/fullboard/worker/src/events.rs`, `platform_outbox` tables). No direct unit contract remained. |
| `Certificates` | 4 | Missing | `crates/fullboard/worker/src/workers/certificates.rs`; no unit test. |
| `Database` | 13 | Missing | `crates/fullboard/worker/src/databases.rs`; the PHP factory/provisioning is replaced by D1. No unit test; working-tree `catalog-schema-proof.mjs` covers the catalogue/schema surface. |
| `Databases` | 29 | Missing | `crates/fullboard/worker/src/records.rs` and `records/writes/**`; no unit test. Database scenarios cover records, transactions, relationships and schema; working-tree `database-query-operators-proof.mjs` adds search/spatial operators. |
| `Deletes` | 8 | Missing | `crates/fullboard/worker/src/workers/deletes.rs`; no unit test. `database-collection-deletes` / `database-schema-deletes` scenarios. |
| `Deployment` | 46 | Missing | `crates/fullboard/worker/src/compute_builds/**`, `project/compute/**`; no unit test. `deployment-*` and `native-build-*` scenarios/proofs. |
| `Detector` | 6 | Covered | `crates/utopia/user-agent` has 22 tests, including `tests/reference.rs` browser/platform/bot vectors and `tests/user_agent.rs`. |
| `Docker` | 28 | N/A | PHP Docker Compose generator (`app/config` + Docker controllers); the Worker is deployed by Wrangler, not generated. |
| `Event` | 48 | Partial | `crates/fullboard/worker/src/webhooks/catalogue.rs` has 3 tests for event names/variants; `webhooks/delivery.rs` has 1 HMAC test. `events.rs`, redelivery and queue-message shape have no unit tests; `webhooks-proof.mjs` covers delivery only. |
| `Execution` | 22 | Missing | `crates/fullboard/worker/src/project/function_executions/**`; no unit test. `function-executions` / `function-async` scenarios. |
| `Executor` | 4 | N/A | The Open Runtimes HTTP client is replaced by Cloudflare Worker Loader (`crates/fullboard/worker/src/compute_runtime.rs`). |
| `Exiftool` | 5 | N/A | The external `exiftool` client is not migrated; image metadata handling is in `storage/files/upload.rs` and its proof. |
| `Filter` | 4 | Missing | No Rust `BranchDomain` filter was located; branch handling is in `crates/fullboard/worker/src/project/proxy/mutation.rs`. No unit test. |
| `Functions` | 3 | Missing | `crates/fullboard/worker/src/compute_builds/**` and function execution modules; no unit test. `function-*` scenarios. |
| `General` | 26 | Proof only | Catalogues are checked by `crates/fullboard/migration/fixtures/config-coverage-proof.mjs` and documented in `docs/config-coverage.md`; there are no Rust unit tests for them. |
| `Geo` | 1 | N/A | MaxMind GeoIP lookup is not in the Worker; `crates/fullboard/worker/src/locale.rs` only serves locale data. |
| `GraphQL` | 7 | Missing | `crates/fullboard/worker/src/graphql.rs`, `graphql/**`; no unit test. `graphql.json` scenario and `graphql-proof.md`. |
| `Installer` | 4 | N/A | PHP installer (`app/views/installer`, runtime state/config); the Worker does not ship it. |
| `Locale` | 2 | Covered | `crates/utopia/locale` has 14 tests, including `tests/app_catalogs.rs` English fallback over `app/config/locale/translations`. |
| `Locking` | 19 | Missing | `crates/fullboard/worker/src/transactions/**`; no unit test. `database-transaction-*` scenarios and working-tree `database-transaction-lifecycle-proof.mjs`. |
| `Logs` | 15 | N/A | The ClickHouse logs adapter is not migrated; `crates/fullboard/worker/src/project/site_logs.rs` covers site build logs only. |
| `Maintenance` | 21 | Missing | `crates/fullboard/worker/src/workers/maintenance.rs`; no unit test. `worker-scheduler-proof.mjs`. |
| `Messaging` | 71 | Missing | `crates/fullboard/worker/src/messaging/**`; no unit test. `messaging-*` scenarios and `messaging-dispatch-proof.mjs` / `messaging-target-sequence-proof.mjs`. |
| `Migration` | 38 | Missing | `crates/fullboard/worker/src/migrations/**`; no unit test. `migrations-api.json` scenario and working-tree `migrations-api-proof.mjs`; `docs/migration-status.md` tracks it. |
| `Mqtt` | 93 | Missing | `crates/fullboard/worker/src/mqtt/**`; no unit test. `docs/e2e-coverage.md` marks MQTT proof only (`presences-mqtt-proof.mjs`, `messaging-dispatch-proof.mjs`). |
| `Network` | 60 | Partial | `crates/utopia/validators/src/network.rs` has 3 tests (phone, hostname, URL ASCII encoding) and `worker/src/origin.rs` has 8 origin/CORS tests. DNS/SSRF/public-host checks and `cors.rs` remain untested; working-tree `http-core-proof.mjs` and `origin-proof.mjs` cover parts. |
| `OpenSSL` | 1 | N/A | The PHP OpenSSL wrapper is replaced by Rust crates (`aes`, `hmac`, `sha2`, `utopia-auth`); no PHP-level unit remains. |
| `Platform` | 338 | Partial | See §3.3. |
| `Presences` | 31 | Missing | `crates/fullboard/worker/src/presences.rs`; no unit test. `presences.json` scenario and `presences-mqtt-proof.mjs`. |
| `Realtime` | 47 | Missing | `crates/fullboard/worker/src/realtime/protocol.rs`, `realtime/delivery.rs`; no unit test. `realtime-*` scenarios; `docs/e2e-coverage.md` says limits/console tail are absent. |
| `Reference` | 5 | N/A | `Appwrite\Reference\Renderer` generates docs/reference material; no Worker counterpart. |
| `SDK` | 52 | N/A | PHP SDK generator (`src/Appwrite/SDK`, `app/config/sdks.php`); the Worker does not generate SDKs. |
| `SMTP` | 14 | Missing | `crates/fullboard/worker/src/messaging/providers/smtp.rs`; no unit test. `messaging-providers.json` and `messaging-provider` proof. |
| `Schedule` | 10 | Missing | `crates/fullboard/worker/src/workers/maintenance.rs`, `project/directory/schedules.rs`; no unit test. `function-recurring.json`, `worker-scheduler-proof.mjs`. |
| `Screenshots` | 6 | N/A | The external screenshot client is not migrated. |
| `Security` | 13 | N/A | The PHP security probe/catalogue tooling is not Worker code; the reference E2E security suite is separate (`tests/e2e/Security`). |
| `Task` | 2 | Missing | `crates/fullboard/worker/src/project/compute/cron.rs` and the schedule evaluator; no unit test. `worker-scheduler-proof.mjs`. |
| `Template` | 8 | Partial | `crates/fullboard/worker/src/console/templates.rs` has 3 tests (`escapes_like_php`, placeholder rendering). `console.rs` covers query-string encoding; no test for all template branches. |
| `Transformation` | 1 | Covered | `crates/utopia/image` has 50 tests (transform primitives, JPEG source, draw, budget, a 23-test conformance matrix) and `packages/image/tests` runs on the extension. |
| `URL` | 15 | Partial | `crates/support/php-std/src/url.rs` has 2 `parse_url` tests; there is no Rust counterpart to the Appwrite URL unparse/resolveLocation helpers. |
| `Usage` | 36 | Missing | `crates/fullboard/worker/src/usage.rs`; no unit test. Working-tree `notifications-usage-proof.mjs` covers `/v1/usage/events` and gauges; no dedicated usage parity scenario. |
| `Utopia` | 419 | Partial | See §3.2. |
| `Vcs` | 90 | Missing | `crates/fullboard/worker/src/vcs.rs` (the largest Worker module); no unit test. Working-tree `vcs-proof.mjs` covers installation CRUD, repository browsing, webhook verification and cross-project isolation; `docs/e2e-coverage.md` still lists the VCS services as not covered. |
| `Video` | 17 | Missing | `crates/fullboard/worker/src/videos/**`; no unit test. Working-tree `videos-api-proof.mjs` covers the API; `docs/e2e-coverage.md` still lists Videos as not covered. |
| `Workers` | 13 | Missing | `crates/fullboard/worker/src/workers/**`; no unit test. `worker-scheduler-proof.mjs` covers maintenance scheduling only. |

## 3. Split areas in detail

### 3.1 `tests/unit/Auth/` (201 methods)

| Reference subarea | Methods | Status | Rust evidence / gap |
|---|---:|---|---|
| `Auth/Validator/PasswordTest`, `PasswordStrengthTest`, `PasswordDictionaryTest`, `PersonalDataTest` | 11 | Covered | `crates/utopia/auth/src/password.rs` — 9 tests: byte length, strength classes/messages, dictionary, personal data, history, minimum. |
| `Auth/Validator/PhoneTest` | 3 | Covered | `crates/utopia/validators/src/network.rs` — `phone`/`phone_normalize`, including `%2B` recovery. |
| `Auth/Validator/EmailWhitelistTest` | 2 | Missing | Whitelist policy is in `crates/fullboard/worker/src/account/authenticate.rs` (`whitelisted_email`); no unit test. |
| `Auth/Validator/PasswordPwned*` | 34 | Missing | No pwned-password client in `utopia-auth`; policy is in `worker/src/account/password_change.rs` / `account/policy.rs`; no unit test. |
| `Auth/OTPTokenTest` | 4 | Covered | `crates/utopia/auth/src/otp.rs` — 4 tests (headers, origin canonicalization, refusals, `addcslashes` quoting). |
| `Auth/JobsSecretTest` | 6 | Covered | `crates/utopia/auth/src/jobs.rs` — 4 tests (HMAC-SHA256 vectors, long keys, constant-time verify, insecure replacement). |
| `Auth/OAuth2/PKCETest` | 8 | Covered | `crates/utopia/auth/src/pkce.rs` — 4 tests (RFC 7636 vectors, generated verifiers, validation, size). |
| `Auth/OAuth2/*` providers | 54 | Missing | `crates/fullboard/worker/src/account/oauth2/**`; no unit tests. `oauth2-*` scenarios and working-tree `account-flow-proof.mjs` cover start/callback/login/linking. |
| `Auth/OIDC/*` | 27 | Missing | `crates/fullboard/worker/src/account/authenticate/native_oidc/**`, `oidc_mock.rs`; no unit tests. `native-oidc` scenario. |
| `Auth/Passkey/*` | 4 | Missing | `crates/fullboard/worker/src/account/passkeys/**` (`cbor.rs`, `webauthn.rs`, registration/signin); no unit tests. `passkeys` scenario and working-tree `users-admin-proof.mjs`. |
| `Auth/EncryptionKeyTest` | 17 | Partial | `crates/utopia/auth/src/secrets.rs` — 11 envelope/known-answer/tamper tests. The version lifecycle (`CURRENT`, `OLDEST`, accepted keys) is in `crates/fullboard/worker/src/auth_secrets.rs` (current version only) and `vcs.rs` (`accepted_instance_keys`); no unit test covers it. |
| `Auth/KeyTest` | 14 | Missing | `crates/fullboard/worker/src/project/keys.rs`, `jwt.rs`; no unit tests. `project-keys` scenario and working-tree `access-proof.mjs` (lifecycle/scope/ephemeral). |
| `Auth/LDAP/ClientTest` | 17 | Missing | `crates/fullboard/worker/src/account/ldap.rs`; no unit test. |

Overall `Auth` is **partial**: the password/OTP/jobs/PKCE/envelope core is well tested;
the provider, OIDC, passkey, LDAP, project-key and key-rotation surfaces are not.

### 3.2 `tests/unit/Utopia/` (419 methods)

| Reference subarea | Methods | Status | Rust evidence / gap |
|---|---:|---|---|
| `Utopia/Database/Validator/**` | 34 | Partial | `crates/utopia/validators/src/key.rs` (4 ID tests) and `query.rs` (11 query-rule tests) cover the ID and query validators. `AttributesTest`, `IndexesTest`, `FolderTest` have no direct Rust unit; schema validation lives in `crates/fullboard/worker/src/records/schema.rs`. |
| `Utopia/Database/Query/RuntimeQueryTest.php` | 75 | Missing | `crates/fullboard/worker/src/database_queries.rs` compiles filters to SQL; there is no in-memory `RuntimeQuery` equivalent and no unit test for the filter/select matrix. |
| `Utopia/Database/Hook/**` | 85 | Missing | `crates/fullboard/worker/src/records/writes/**`, `schema_writes.rs`, `transactions/**`; no unit tests. Joins, public IDs, nested relationships and usage hooks are only scenario-covered. |
| `Utopia/Database/Documents/**` | 36 | Missing | `crates/fullboard/worker/src/databases.rs`, `project.rs`, `account/users/**`; no unit tests for the User/Project document helpers. |
| `Utopia/Database/AttributeTest.php` | 6 | Missing | Attribute type resolution is in `crates/fullboard/worker/src/records/schema.rs`; no unit test. |
| `Utopia/Response/**` | 91 | Missing | `crates/fullboard/worker/src/http.rs` and response models; no unit tests. |
| `Utopia/Request/**` | 57 | Missing | `crates/fullboard/worker/src/http.rs`, `origin.rs`, `cors.rs`; no unit tests. |
| `Utopia/Messaging/**` | 15 | Missing | `crates/fullboard/worker/src/messaging/**`; no unit tests. |
| `Utopia/Fetch/**` | 11 | N/A | The PHP HTTP client is replaced by the Workers `fetch` API; no PHP-level unit remains. |
| `Utopia/Cache/**` | 9 | Missing | The Worker uses a D1-backed list cache (`crates/fullboard/worker/src/records/cache.rs`); no unit test. |

### 3.3 `tests/unit/Platform/` (338 methods)

| Reference subarea | Methods | Status | Rust evidence / gap |
|---|---:|---|---|
| `Platform/Modules/Installer/**` | 176 | N/A | PHP installer runtime/state/view; the Worker has no installer. |
| `Platform/Workers/**` | 69 | Missing | `crates/fullboard/worker/src/workers/**` (`deletes`, `database`, `mail`, `certificates`, `maintenance`, `ledger`, `stats`); no unit tests. `worker-scheduler-proof.mjs` covers the maintenance scheduler. |
| `Platform/Modules/S3/**` | 41 | Partial | `crates/fullboard/worker/src/s3.rs` has 6 parsing/format tests and `s3/auth.rs` has 4 AWS SigV4/canonical-query/constant-time tests. Expiry, replay, signed-header scope, chunked framing and `s3/xml.rs` shapes remain untested (§4.1); working-tree `s3-gateway-proof.mjs` exercises the gateway. |
| `Platform/Modules/Compute/**` | 15 | Missing | `crates/fullboard/worker/src/compute_builds/**`, `project/compute/**`; no unit tests. `compute-*` scenarios and working-tree `compute-execution-proof.mjs`. |
| `Platform/Modules/Databases/**` | 9 | Partial | 8 tests cover the PHP connection pool, which D1 replaces (N/A); `IndexesListTest` maps to `crates/fullboard/worker/src/catalog_page.rs` / `collections.rs`, which have no unit test. |
| `Platform/Modules/Proxy/**` | 9 | Missing | `crates/fullboard/worker/src/project/proxy/**`; no unit test. `proxy-*` scenarios cover lifecycle/edge. |
| `Platform/Modules/Functions/**` | 6 | Missing | `crates/fullboard/worker/src/project/function_executions/**`; no unit test. `function-*` scenarios. |
| `Platform/Modules/Videos/**` | 6 | Missing | `crates/fullboard/worker/src/videos/**`; no unit test. Working-tree `videos-api-proof.mjs` covers the API. |
| `Platform/PermissionTest.php` | 2 | Missing | `crates/fullboard/worker/src/access.rs`, `permissions.rs`; no unit tests. Working-tree `access-proof.mjs` covers the permission-role matrix. |
| `Platform/Tasks/EncryptionTest.php`, `Tasks/ScheduleTest.php` | 5 | Partial | File encryption is in `crates/fullboard/worker/src/storage/files/encryption.rs` (no unit test); the schedule task maps to `workers/maintenance.rs` (no unit test). |

### 3.4 Worker helper modules

**Modules with tests (31 functions):**

| Module | Tests | Reference anchor |
|---|---:|---|
| `crates/fullboard/worker/src/console.rs` | 2 | `Template/TemplateTest` (query parsing), Console E2E |
| `crates/fullboard/worker/src/console/alerts.rs` | 2 | `Alert/UnsubscribeTest` (opt-out/form subset) |
| `crates/fullboard/worker/src/console/templates.rs` | 3 | `Template/TemplateTest` (escape/placeholder rendering) |
| `crates/fullboard/worker/src/embeddings.rs` | 2 | No direct `tests/unit` class; vector payload validation |
| `crates/fullboard/worker/src/origin.rs` | 8 | `Network/Validators/OriginTest` (origin/CORS subset) |
| `crates/fullboard/worker/src/s3.rs` | 6 | `Platform/Modules/S3/**` (parsing/format subset) |
| `crates/fullboard/worker/src/s3/auth.rs` | 4 | `Platform/Modules/S3/Auth/SignatureV4Test` (AWS vectors, canonical query, constant-time compare) |
| `crates/fullboard/worker/src/webhooks/catalogue.rs` | 3 | `Event/Validator/EventValidatorTest` |
| `crates/fullboard/worker/src/webhooks/delivery.rs` | 1 | `Event/RedeliveryTest` (signature only) |

**High-value helper modules with no tests:**

| Module | Reference that should anchor a test | Why it matters |
|---|---|---|
| `crates/fullboard/worker/src/mqtt/auth.rs`, `mqtt/subscriptions.rs`, `mqtt/packet.rs` | `tests/unit/Mqtt/SubscribeAuthorizationTest.php`, `RevokeTest.php`, `ReplayExpiryTest.php`, `LimitsTest.php`, `UnsubscribeTest.php` | Cross-tenant subscription, revocation and parser safety |
| `crates/fullboard/worker/src/realtime/protocol.rs`, `realtime/delivery.rs` | `tests/unit/Realtime/Message/Validators/*`, `tests/unit/Messaging/MessagingTest.php` | Channel/permission union, subscription limits, query filters |
| `crates/fullboard/worker/src/s3/xml.rs` (auth edge cases still thin) | `tests/unit/Platform/Modules/S3/Auth/SignatureV4Test.php`, `Responses/S3XmlTest.php`, `Requests/AwsChunkedTest.php` | S3 auth expiry/replay/scope, XML escaping |
| `crates/fullboard/worker/src/project/keys.rs`, `jwt.rs`, `auth_secrets.rs` | `tests/unit/Auth/KeyTest.php`, `EncryptionKeyTest.php` | Scope escalation, key rotation |
| `crates/fullboard/worker/src/access.rs`, `permissions.rs` | `tests/unit/Platform/PermissionTest.php`, `tests/unit/Databases/NestedPermissionsTest.php` | Role parsing and authorization |
| `crates/fullboard/worker/src/vcs.rs` | `tests/unit/Vcs/StateTest.php`, `InstallationTokensTest.php`, `DeliveryClaimsTest.php` | Forged state/receipts, token handling |
| `crates/fullboard/worker/src/database_queries.rs` | `tests/unit/Utopia/Database/Query/RuntimeQueryTest.php` | Filter/select correctness |
| `crates/fullboard/worker/src/records/numbers.rs`, `records/schema/operators.rs` | Numeric scenarios (`record-numeric-changes`, `database-transaction-dependent-numeric`) and `record-attribute-operators` | Arithmetic and operator replay |
| `crates/fullboard/worker/src/webhooks/url.rs` | `tests/unit/Network/Validators/PublicHostnameTest.php`, `PublicURLTest.php` | Webhook SSRF |
| `crates/fullboard/worker/src/storage/files/compression.rs`, `upload.rs`, `multipart.rs`, `encryption.rs` | Storage proofs (`storage-upload-policy-proof.mjs`, `storage-compression-proof.mjs`, `storage-encryption-proof.mjs`; the compression scenario is candidate-only) | Stored XSS, decompression, chunk ordering, encryption |
| `crates/fullboard/worker/src/transactions/effects.rs` | `tests/unit/Databases/TransactionStateTest.php`, `tests/unit/Locking/**` | Lost updates, rollback correctness |
| `crates/fullboard/worker/src/usage.rs` | `tests/unit/Usage/**` | Billing/metering |
| `crates/fullboard/worker/src/compute_builds/archive.rs` | `tests/unit/Deployment/DetectionTest.php`, `RootDirectoryTest.php` | Archive path traversal and root detection |
| `crates/fullboard/worker/src/avatars/generated.rs` | `tests/unit/AvatarPhotos/**` | Avatar rendering/SSRF |
| `crates/fullboard/worker/src/presences.rs` | `tests/unit/Presences/StateTest.php` | Presence lease/expiry |
| `crates/fullboard/worker/src/upload_range.rs` | Storage multipart E2E (`StorageBase.php`) | Chunk range parsing |
| `crates/fullboard/worker/src/graphql/limits.rs` | GraphQL E2E (`tests/e2e/Services/GraphQL`) | Query depth/complexity limits |
| `crates/fullboard/worker/src/workers/ledger.rs`, `workers/stats.rs` | `tests/unit/Platform/Workers/**`, `tests/unit/Usage/**` | Job ledger and stats |

## 4. Missing tests ranked by risk

Risk categories follow `docs/e2e-coverage.md`: **A** auth/account takeover, **P**
permissions/tenant isolation, **D** data loss/corruption, **R** realtime, **B**
billing/metering. Severity is a judgement from the reference assertions and the absence
of unit coverage, plus the coverage limits noted in the last column; it is not a measured
defect.

| # | Missing unit test | Reference evidence | Rust gap | Risk | Compensating coverage |
|---:|---|---|---|---|---|
| 1 | MQTT subscriber authorization, revocation, replay expiry, cursor and per-user limits | `tests/unit/Mqtt/SubscribeAuthorizationTest.php` (8), `RevokeTest.php` (17), `ReplayExpiryTest.php` (12), `LimitsTest.php` (12), `ReplayCursorTest.php` (19), `UnsubscribeTest.php` (7) | `crates/fullboard/worker/src/mqtt/auth.rs`, `mqtt/subscriptions.rs`, `mqtt/packet.rs` — no tests. | A / R / High | Proof only: `presences-mqtt-proof.mjs`, `messaging-dispatch-proof.mjs`; no parity manifest (`docs/e2e-coverage.md` §4.2). |
| 2 | Realtime channel union, permission prefixes, subscription/query limits, action filters | `tests/unit/Realtime/Message/Validators/SubscribePayloadTest.php` (2), `UnsubscribePayloadTest.php` (1), `tests/unit/Messaging/MessagingTest.php` (61), `Realtime/EventTailRegistryTest.php` (30) | `crates/fullboard/worker/src/realtime/protocol.rs`, `realtime/delivery.rs` — no tests. | P / R / High | Realtime scenarios partial; working-tree `realtime-edges-proof.mjs` and new limit/tail scenarios cover more, but unit tests remain absent. |
| 3 | VCS state signature/expiry, installation-token refresh/clear, delivery claims, webhook verification | `tests/unit/Vcs/StateTest.php` (10), `InstallationTokensTest.php` (18), `DeliveryClaimsTest.php` (10), `FactoryTest.php` (16), `RepositoryWebhooksTest.php` (6) | `crates/fullboard/worker/src/vcs.rs` — `State::verify`, `accepted_instance_keys`, `hmac_hex`, `constant_time_eq`, `verify_webhook` have no unit tests. | A / P / High | Working-tree `vcs-proof.mjs` covers installation CRUD, webhook verification and cross-project isolation; no registered `/v1/vcs` parity scenario. |
| 4 | Role/permission parsing, nested-document permissions, collection/document ACLs | `tests/unit/Platform/PermissionTest.php` (2), `tests/unit/Databases/NestedPermissionsTest.php` (1 method / 37 provider cases), `tests/unit/Utopia/Database/Validator/**` (34) | `crates/fullboard/worker/src/access.rs`, `permissions.rs` — no tests. | P / High | Working-tree `access-proof.mjs` covers the permission-role matrix; nested-document cases remain scenario-only. |
| 5 | Project key decode/scope/expiry, ephemeral-key binding, encryption key `CURRENT`/`OLDEST` rotation | `tests/unit/Auth/KeyTest.php` (14), `Auth/EncryptionKeyTest.php` (17) | `crates/fullboard/worker/src/project/keys.rs`, `jwt.rs`, `auth_secrets.rs` — no tests; `utopia-auth/secrets.rs` covers only the envelope. | A / P / High | `project-keys` scenario and working-tree `access-proof.mjs` (lifecycle/scope/ephemeral); no rotation/oldest-key scenario. |
| 6 | OIDC id-token/JWKS validation, OAuth provider parameter/state handling, passkey ceremony, breached-password policy | `tests/unit/Auth/OIDC/**` (27), `Auth/OAuth2/**` (54 providers), `Auth/Passkey/**` (4), `Auth/Validator/PasswordPwned*` (34) | `crates/fullboard/worker/src/account/authenticate/native_oidc/**`, `account/oauth2/**`, `account/passkeys/**`, `account/password_change.rs`, `account/policy.rs` — no tests. | A / High | Account scenarios partial; OIDC/OAuth/passkey manifests and working-tree `account-flow-proof.mjs` / `users-admin-proof.mjs` cover more of the lifecycle. |
| 7 | Query runtime filter/select matrix, joins, public-ID metadata, nested writes, transactions | `tests/unit/Utopia/Database/Query/RuntimeQueryTest.php` (75), `Utopia/Database/Hook/**` (85), `Databases/TransactionStateTest.php` (28), `Databases/NestedPermissionsTest.php` | `crates/fullboard/worker/src/database_queries.rs`, `records/writes/**`, `transactions/effects.rs` — no tests. | P / D / High | 768 registered database scenarios plus working-tree `database-query-operators-proof.mjs` and `database-transaction-lifecycle-proof.mjs`; joins and aggregations remain absent. |
| 8 | S3 SigV4 expiry/scope/replay, signed and unsigned headers, payload hash, HEAD-as-GET; AWS chunked framing; S3 XML | `tests/unit/Platform/Modules/S3/Auth/SignatureV4Test.php` (17), `Requests/AwsChunkedTest.php` (11), `Responses/S3XmlTest.php` (9), `Requests/CompleteMultipartUploadTest.php` (4) | `crates/fullboard/worker/src/s3/auth.rs` now covers 4 tests (AWS header/presigned vectors, canonical query, constant-time compare); expiry, signed-header scope, replay, payload mismatch and `s3/xml.rs` remain untested. | A / P / High | No registered `/s3` scenario; working-tree `s3-gateway-proof.mjs` exercises the gateway. Chunked framing and XML shapes remain unit gaps. |
| 9 | Webhook URL public-host/SSRF rules and delivery retry/pause behavior | `tests/unit/Network/Validators/PublicHostnameTest.php` (8), `PublicURLTest.php` (3), `tests/unit/Event/RedeliveryTest.php` (8) | `crates/fullboard/worker/src/webhooks/url.rs` — no tests; `delivery.rs` has only the HMAC signature test. | P / D / High | `webhooks-proof.mjs` delivery only; URL validation and retries not proofed. |
| 10 | Storage upload policy (SVG strip, metadata strip), gzip compression, multipart/range assembly, encryption, file-token JWT | No direct `tests/unit` Storage directory; reference E2E `tests/e2e/Services/Storage/**` (90) plus proofs | `crates/fullboard/worker/src/storage/files/upload.rs`, `compression.rs`, `multipart.rs`, `encryption.rs`, `storage/tokens/jwt.rs` — no tests. | D / P / High | `storage-upload-policy-proof.mjs`, `storage-compression-proof.mjs` (the `storage-compression` scenario is candidate-only), `storage-encryption-proof.mjs`, plus working-tree `storage-acl-proof.mjs`, `storage-tokens-proof.mjs`, `s3-gateway-proof.mjs`; chunked/multipart ordering remains unproven. |
| 11 | Build archive extraction/path normalization/root detection and artifact retention | `tests/unit/Deployment/DetectionTest.php` (2), `RootDirectoryTest.php` (1), `AdmitTest.php` (1), `RetentionTest.php` (6); `Functions/Workers/BuildsTest.php` (1) | `crates/fullboard/worker/src/compute_builds/archive.rs` (`decode`, `normalize`, `select`), `objects.rs`, `output.rs` — no tests. | D / High | `deployment-*` / `native-build-*` scenarios and proofs, plus working-tree `compute-execution-proof.mjs`; no traversal unit. |
| 12 | Usage series/attribution/operations and video metering | `tests/unit/Usage/OperationsTest.php` (10), `VideoTest.php` (11), `ConcurrencyTest.php` (7), `ConnectionTest.php` (3), `ContextTest.php` (5) | `crates/fullboard/worker/src/usage.rs` — no tests. | B / High | Working-tree `notifications-usage-proof.mjs` covers `/v1/usage/events` and gauges; no dedicated usage parity scenario. |

### Also notable, outside the top 12

- **Alerts evaluation** — `tests/unit/Alert/ComparatorTest.php` (9), `MeterTest.php` (12),
  `UnsubscribeTest.php` (4) have only 2 helper tests in
  `crates/fullboard/worker/src/console/alerts.rs`; `worker/src/alerts.rs` is untested.
  Working-tree `alerts-proof.mjs` covers the SQL lifecycle; no unit test.
- **Avatars** — `tests/unit/AvatarPhotos/**` (18) vs no tests in
  `worker/src/avatars/**`; `docs/e2e-coverage.md` marks Avatars not covered and no
  working-tree avatar proof was located.
- **Migrations** — `tests/unit/Migration/**` (38) vs no tests in
  `worker/src/migrations/**`; working-tree `migrations-api-proof.mjs` covers the API.
- **Advisor** — `tests/unit/Advisor/**` (18) vs no tests in `worker/src/reviews*`;
  working-tree `reviews-proof.mjs` covers reports/insights import and reads.
- **Notifications** — `tests/unit/Platform/Workers/NotificationsTest.php` (28) vs no
  tests in `worker/src/notifications.rs`; working-tree `notifications-usage-proof.mjs`
  covers list/get/update and tracking tokens.
- **Videos** — `tests/unit/Video/**` (17) vs no tests in `worker/src/videos/**`;
  working-tree `videos-api-proof.mjs` covers the API surface.
- **Maintenance/Workers** — `tests/unit/Maintenance/**` (21),
  `tests/unit/Platform/Workers/**` (69) vs no tests in `worker/src/workers/**`;
  `worker-scheduler-proof.mjs` is the only compensation.
- **General config** — `tests/unit/General/` (26) is proof-only via
  `config-coverage-proof.mjs`; note the `rows.read`/`documents.read` scope mismatch and
  the `war` MIME entry already recorded as open in `docs/config-coverage.md`.

## 5. What is already well covered

These are library-level unit suites, not Worker request-path tests:

- `crates/utopia/auth` — 59 tests: RFC 7914 scrypt, PECL scrypt outputs/failures,
  phpBB/portable phpass, Firebase AES-CTR scrypt, RFC 6238 TOTP (six digits), OTP token
  headers/origins, HMAC-SHA256 job secrets with constant-time verification and insecure
  replacement, RFC 7636 PKCE, password dictionary/strength/personal-data/history, and
  AES-GCM database envelopes with known-answer/tamper/empty-key cases
  (`crates/utopia/auth/src/**`).
- `crates/utopia/validators` — 38 tests: query method/arity/attribute/value rules,
  logical queries, pagination/cursors, keys/custom IDs/project IDs/compound UIDs, roles
  and permissions, JSON, text/identifiers/labels, integer/range/port/color, phone,
  hostname and URL ASCII encoding (`crates/utopia/validators/src/**`).
- `crates/utopia/locale` — 14 tests plus the app-catalogue fallback test: placeholder
  `str_replace` equivalence, missing-key modes, exceptions, JSON shapes, empty-text
  fallback (`crates/utopia/locale/src/lib.rs`, `tests/app_catalogs.rs`).
- `crates/utopia/user-agent` — 22 tests plus full browser/platform/bot reference corpora
  (`crates/utopia/user-agent/tests/reference.rs`, `tests/user_agent.rs`).
- `crates/utopia/emails` — 14 tests plus canonical/provider/free-disposable vectors
  (`crates/utopia/emails/tests/reference.rs`).
- `crates/utopia/domains` — 13 tests, including the `packages/domains` reference vectors
  (`crates/utopia/domains/src/domain.rs`, `tests/reference.rs`).
- `crates/utopia/dsn` — 14 tests, including parse/from/getParam/failure vectors
  (`crates/utopia/dsn/src/lib.rs`, `tests/reference.rs`).
- `crates/utopia/image` — 50 tests: colour parsing, draw/preview primitives, JPEG source
  metadata, a 23-test conformance matrix, animation/budget limits
  (`crates/utopia/image/src/**`, `tests/*.rs`).
- `crates/support/php-std` — 128 tests across 35 files: PHP value juggling/comparison,
  arrays, strings/multibyte, numbers, JSON, serialize/igbinary, sorting, PCRE, filter,
  URL/RFC 3986, datetime, YAML, CSV, glob, system/random/argon2
  (`crates/support/php-std/src/**`, `tests/codecs.rs`, `tests/juggling.rs`).
- `crates/fullboard/worker` — 31 tests: S3 path/query/range/content-type/format parsing
  and SigV4 vectors (`s3.rs`, `s3/auth.rs`), origin/CORS rules (`origin.rs`), webhook
  event-name validation and HMAC-SHA1 signing (`webhooks/catalogue.rs`,
  `webhooks/delivery.rs`), console query/template escaping (`console.rs`,
  `console/templates.rs`), alert opt-out/form decoding (`console/alerts.rs`), and
  embedding payload validation (`embeddings.rs`).

## 6. Exact test commands

The workspace requires Rust 1.97 or newer (`Cargo.toml:23`); the installed default here
is 1.95.0, so every command below pins the worker's documented toolchain, 1.99.1
(`crates/fullboard/worker/wrangler.toml:9`). In CI the whole-workspace command runs inside
the extension build image (`.github/workflows/ci.yml:574`).

| Crate | Command | Tests |
|---|---|---:|
| `utopia-auth` | `cargo +1.99.1 test -p utopia-auth` | 59 |
| `utopia-domains` | `cargo +1.99.1 test -p utopia-domains` | 13 |
| `utopia-dsn` | `cargo +1.99.1 test -p utopia-dsn` | 14 |
| `utopia-emails` | `cargo +1.99.1 test -p utopia-emails` | 14 |
| `utopia-image` | `cargo +1.99.1 test -p utopia-image` | 50 |
| `utopia-image` (all codecs) | `cargo +1.99.1 test -p utopia-image --all-features` | 50; needs libheif/libwebp |
| `utopia-locale` | `cargo +1.99.1 test -p utopia-locale` | 14 |
| `utopia-user-agent` | `cargo +1.99.1 test -p utopia-user-agent` | 22 |
| `utopia-validators` | `cargo +1.99.1 test -p utopia-validators` | 38 |
| `php-std` | `cargo +1.99.1 test -p php-std` | 128 |
| `fullboard-worker` | `cargo +1.99.1 test -p fullboard-worker` | 31 (host-side helper tests) |
| `fullboard-migration` | `cargo +1.99.1 test -p fullboard-migration` | 0 |
| whole workspace (CI) | `cargo +1.99.1 test --locked --workspace --exclude utopia-extension --all-features` | 383 |

Notes:

- **Snapshot caveat:** at audit time the working tree's Worker sources do not compile as a
  test target. `cargo +1.99.1 test -p fullboard-worker --no-run --offline` stopped on 24
  errors (for example `crates/fullboard/worker/src/notifications.rs` and
  `crates/fullboard/worker/src/project/compute/remote.rs`), so the 31 Worker tests were
  counted statically and were not run. The command above is the intended one once the
  tree compiles; the whole-workspace CI command is likewise blocked by that red target.
- The extension crate is excluded from the workspace test because it is a `cdylib` loaded
  by PHP; its PHP parity corpus is `crates/extension/tests/run.sh` (not a Rust unit suite).
- `fullboard-worker` tests are pure host-side helpers. The Worker itself is a `cdylib`
  built for `wasm32-unknown-unknown`; its build check is
  `cargo +1.99.1 check -p fullboard-worker --target wasm32-unknown-unknown` (or
  `worker-build` via Wrangler, `crates/fullboard/worker/wrangler.toml:9`).
- `fullboard-migration` has no `#[test]`; the migration contracts are exercised by
  `parity-http` and `parity-realtime`, for example
  `target/debug/fullboard-migration parity-http <reference> <worker> crates/fullboard/migration/scenarios/<manifest>.json`
  (see `rfc/migration-rust-cloudflare.md:515`). Those are scenario comparisons, not unit
  tests.
- `utopia-image`'s default features enable `ravif`; `--all-features` adds `libwebp` and
  `libheif` and requires the system libraries. The README command is the default-feature
  one (`crates/utopia/image/README.md:81`).
- `utopia-locale`'s `tests/app_catalogs.rs` skips itself when the checkout's
  `app/config/locale/translations` directory is absent (`crates/utopia/locale/tests/app_catalogs.rs`).

## 7. How the counts were produced

```bash
# 52 reference directories, 336 PHP files, 2,000 test methods
find tests/unit -mindepth 1 -maxdepth 1 -type d | wc -l
find tests/unit -name '*.php' | wc -l
grep -rhoE 'function test[A-Za-z0-9_]+' tests/unit --include='*.php' | wc -l

# 383 Rust test functions in 88 files
grep -rhE '^\s*#\[(tokio::)?test\]' \
  crates/utopia crates/support/php-std crates/fullboard/worker \
  --include='*.rs' | wc -l
grep -rlE '^\s*#\[(tokio::)?test\]' \
  crates/utopia crates/support/php-std crates/fullboard/worker \
  --include='*.rs' | wc -l

# Worker concentration
grep -rl '#\[cfg(test)\]' crates/fullboard/worker/src --include='*.rs' | wc -l
find crates/fullboard/worker/src -name '*.rs' | wc -l
find crates/fullboard/worker/src -name '*.rs' -exec cat {} + | wc -l
```

Limits of this audit:

- These are grep counts, not coverage instrumentation. A Rust test can exist and be weak;
  a missing test can be compensated by a scenario. Conversely, a passing scenario does
  not make a unit test exist.
- Data providers and loops inside a single Rust test make executed cases larger than the
  function counts.
- The mapping is by module/domain and named behavior, not an automatic trace from each
  PHP assertion to a Rust assertion. When a Rust test name is broader than a reference
  class (for example one matrix test covering four PHP methods), the area is marked
  covered only where the matrix visibly includes those cases.
- `docs/e2e-coverage.md` and `docs/migration-status.md` record that the final A/B
  campaign has not run; the scenario/proof citations in this report are artifacts, not
  measured parity results.