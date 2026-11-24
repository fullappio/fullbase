# E2E reference coverage → Rust migration parity

**Status: read-only audit, 2026-11-24.** This report maps the reference E2E suites under
`tests/e2e/` to the Rust migration parity artifacts under
`crates/fullboard/migration/`. It does **not** claim measured parity: the final A/B campaign
described in `rfc/migration-rust-cloudflare.md` §3 has not run (PHP/Docker are absent from the
reference machine), so the scenario manifests are candidate-side comparison inputs, not results.
No Rust file, scenario, fixture, configuration, or RFC text was modified to produce this report.

## How coverage is defined here

A reference suite is **covered** only when at least one scenario manifest is registered in the
migration's test-ID registry, which is what `fullboard-migration files` uses to attach Rust test
IDs to reference contracts:

- HTTP: `parity_http::append_scenario_ids()` in
  `crates/fullboard/migration/src/parity_http.rs`
- Realtime: `scenario_ids()` in
  `crates/fullboard/migration/src/parity_realtime.rs`

The `parity-http` / `parity-realtime` commands can execute **any** manifest passed on the command
line; registration is not an execution allowlist. It is the difference between a scenario that is
part of the migration registry and one that only exists as a local candidate file.

A JSON file under `crates/fullboard/migration/scenarios/` that is **not** in those lists is
**candidate-only**, even if it contains assertions. A fixture under
`crates/fullboard/migration/fixtures/*proof*` is evidence, not a parity scenario. This distinction
matters for `database-spatial.json`, `storage-compression.json`,
`realtime-admin-impersonation-proof.json`, and `realtime-relationship-peer-events.json`.

This is a **path/feature mapping**, not a line-coverage claim. A service marked *Partial* can have
very broad coverage; the note states what is missing. A service marked *Not covered* may still have
a Rust implementation — the report says so explicitly rather than implying the surface is absent.

## Summary counts

| Metric | Count |
|---|---:|
| Reference service directories under `tests/e2e/Services/` | 36 |
| Concrete E2E suite classes in those directories | 222 |
| Unique test-method names per service directory (shared traits counted once per directory) | 2,973 |
| Test files carrying those methods | 215 |
| General suites under `tests/e2e/General/` | 9 classes / 66 methods |
| Security suite (`tests/e2e/Security/`) | 1 class / 10 probes / 8 attack classes |
| Rust scenario manifests under `crates/fullboard/migration/scenarios/` | 134 |
| Scenarios in those manifests | 2,870 |
| Manifests registered for test-ID attribution | 130 (108 HTTP + 22 realtime) |
| Registered scenarios | 2,835 |
| Candidate-only manifests | 4 (`database-spatial`, `storage-compression`, `realtime-admin-impersonation-proof`, `realtime-relationship-peer-events`) |
| Candidate-only scenarios | 35 |
| `fixtures/*proof*` artifacts | 81 (10 `.mjs`, 8 `.md`, 63 `.sql`) |

Service status distribution:

| Status | Services |
|---|---:|
| Covered | 1 (Proxy) |
| Partial | 18 |
| Proof only | 4 (Health, Mqtt, ProjectWebhooks, Webhooks) |
| Not covered | 13 |

The highest-risk gaps are impersonation authorization, the MFA lifecycle, OAuth account-linking,
storage ACL/encryption, join-query permissions, project transfers, migration idempotence, realtime
connection limits and console tail, MQTT session revocation, and usage metering. See §5.

## 1. Reference suite inventory

### 1.1 Services

Counts are unique test-method names per directory; shared traits (`DatabasesBase`,
`TransactionsBase`, `MessagingBase`, `KeysBase`, etc.) are counted once per directory and may be
used by more than one concrete suite class. Files with zero own methods but a `use {Trait}` still
run the trait's tests; the class is listed. Method names stay in the files; §4 and §5 cite the
methods that establish each gap rather than reproducing all 2,973 names.

| Service | Suite classes | Methods | Files |
|---|---|---:|---:|
| Account | AccountConsoleClientTest, AccountConsolePasskeysTest, AccountCustomClientTest, AccountCustomServerTest, AccountDevicesCustomClientTest, PasskeysCustomClientTest | 197 | 7 |
| Advisor | AdvisorCustomServerTest | 8 | 2 |
| Alerts | EvaluationCustomServerTest, MonitorsConsoleClientTest, MonitorsCustomServerTest | 29 | 4 |
| Avatars | AvatarsConsoleClientTest, AvatarsCustomClientTest, AvatarsCustomServerTest | 35 | 4 |
| Console | ConsoleConsoleClientTest, ConsoleCustomClientTest, ConsoleCustomServerTest, ModeTest | 7 | 4 |
| Databases | 40 classes (DocumentsDB, Legacy/Databases, VectorsDB, permissions, transactions, queries, embeddings) | 462 | 44 |
| Functions | FunctionsConsoleClientTest, FunctionsCustomClientTest, FunctionsCustomServerTest | 95 | 3 |
| FunctionsSchedule | FunctionsScheduleTest | 10 | 1 |
| GraphQL | 24 classes (Account, Avatars, Batch, ContentType, Database, Functions, Messaging, Presence, Storage, Teams, Users, Queries; Legacy and TablesDB namespaces repeat four names) | 304 | 26 |
| Health | AntiVirusTest, CacheTest, CertificateTest, DBTest, HTTPTest, PubSubTest, StorageLocalTest, StorageTest, TimeTest | 10 | 9 |
| Locale | LocaleConsoleClientTest, LocaleCustomClientTest, LocaleCustomServerTest | 11 | 2 |
| Messaging | MessagingConsoleClientTest, MessagingCustomClientTest, MessagingCustomServerTest | 64 | 2 |
| Migrations | MigrationsConsoleClientTest (uses `MigrationsBase`) | 90 | 1 |
| Mqtt | MqttServerTest | 48 | 1 |
| Notifications | NotificationsCustomConsoleTest, NotificationsCustomServerTest | 11 | 1 |
| Organization | KeysConsoleClientTest, KeysCustomServerTest, KeysIntegrationTest, ProjectsConsoleClientTest, ProjectsCustomClientTest, TransfersConsoleClientTest | 67 | 5 |
| Presences | PresenceConsoleClientTest, PresenceCustomClientTest, PresenceCustomServerTest, PresenceExpiryTest, PresenceRealtimeClientTest | 38 | 4 |
| Project | 52 classes (auth methods, keys, LDAP, labels, OAuth2, passwords, platforms, policies, prefs, protocols, SMTP, services, sessions, stages, templates, variables) | 612 | 41 |
| ProjectWebhooks | WebhooksCustomClientTest, WebhooksCustomServerTest | 57 | 3 |
| Projects | ProjectMaintenanceTest, ProjectsConsoleClientTest, ProjectsCustomServerTest, SchedulesConsoleClientTest | 73 | 4 |
| Proxy | ProxyConsoleClientTest, ProxyCustomServerTest | 25 | 1 |
| Realtime | RealtimeConsoleClientTest, RealtimeConsoleMigrationsTest, RealtimeConsoleTailTest, RealtimeCustomClientQueryTest, RealtimeCustomClientQueryTestWithMessage, RealtimeCustomClientTest | 105 | 8 |
| Reviews | ReviewsConsoleClientTest | 11 | 1 |
| Sites | SitesConsoleClientTest, SitesCustomClientTest, SitesCustomServerTest | 84 | 3 |
| Storage | S3CustomServerTest, StorageConsoleClientTest, StorageCustomClientTest, StorageCustomServerTest | 90 | 5 |
| TablesDB | DatabasesNumericTypesTest, DatabasesStringTypesTest, TablesDBPermissionsGuestTest, TablesDBPermissionsMemberTest, TablesDBPermissionsTeamTest, TablesDBConsoleClientTest, TablesDBCustomClientTest, TablesDBCustomServerTest, TablesDBACIDTest, TablesDBTransactionPermissionsCustomClientTest, TablesDBTransactionsConsoleClientTest, TablesDBTransactionsCustomClientTest, TablesDBTransactionsCustomServerTest | 32 | 5 |
| Teams | TeamsConsoleClientTest, TeamsCustomClientTest, TeamsCustomServerTest | 44 | 6 |
| Tokens | TokensConsoleClientTest, TokensCustomClientTest, TokensCustomServerTest | 12 | 3 |
| Usage | UsageCustomServerTest, UsageDeploymentsCustomServerTest | 17 | 2 |
| Users | UsersConsoleClientTest, UsersCustomServerTest (uses `UsersBase`) | 73 | 3 |
| VCSEntire | VCSEntireConsoleClientTest | 8 | 1 |
| VCSGitHub | VCSGitHubConsoleClientTest, VCSGitHubCustomClientTest, VCSGitHubCustomServerTest | 22 | 3 |
| VCSGitea | VCSGiteaConsoleClientTest | 34 | 1 |
| VCSOrigin | VCSOriginConsoleClientTest | 5 | 1 |
| Videos | VideosCustomClientTest, VideosCustomServerTest | 108 | 2 |
| Webhooks | WebhooksConsoleClientTest, WebhooksCustomServerTest | 75 | 2 |

### 1.2 General suites

| Suite | File | Methods | Parity artifact |
|---|---|---:|---|
| Abuse | `tests/e2e/General/AbuseTest.php` | 41 | none |
| Admin mode origin | `tests/e2e/General/AdminModeOriginTest.php` | 1 | partial via `http-origins.json` |
| Compression | `tests/e2e/General/CompressionTest.php` | 3 | none (storage file compression is a different behavior) |
| HTTP | `tests/e2e/General/HTTPTest.php` | 11 | partial via `http-origins.json`, `site-static.json` |
| Hooks | `tests/e2e/General/HooksTest.php` | 2 | none |
| Key origin | `tests/e2e/General/KeyOriginTest.php` | 1 | partial via `http-origins.json` |
| Ping | `tests/e2e/General/PingTest.php` | 1 | none |
| Reason | `tests/e2e/General/ReasonTest.php` | 1 | none |
| Worker concurrency | `tests/e2e/General/WorkerConcurrencyTest.php` | 5 | none |

### 1.3 Security suite

`tests/e2e/Security/SecurityProbeTest.php` runs 10 probes over the live `/v1` route catalog with
attack classes under `tests/e2e/Security/Attack/` (`ConsoleRole`, `CrossTenant`, `GuestAccess`,
`HeaderSpoof`, `Idor`, `ScopeLeastPrivilege`, `SensitiveFields`, `SsrfUrl`). The baseline is
`tests/e2e/Security/baseline.json`. No parity manifest models this cross-route attack matrix;
individual scenarios cover some of the same properties (cross-tenant keys, guest denial, scope
checks), but not the catalog-wide sweep.

## 2. Rust parity artifact inventory

### 2.1 Registration

`parity_http.rs` registers 108 manifests (2,796 scenarios). `parity_realtime.rs` registers 22
manifests (39 scenarios). Four manifests are **not** registered:

| Manifest | Scenarios | Covered by |
|---|---:|---|
| `scenarios/database-spatial.json` | 28 | `fixtures/database-spatial-proof.sql` (candidate) |
| `scenarios/storage-compression.json` | 3 | `fixtures/storage-compression-proof.mjs` (candidate) |
| `scenarios/realtime-admin-impersonation-proof.json` | 3 | `realtime-proof` command + `fixtures/realtime-admin-proof.md` |
| `scenarios/realtime-relationship-peer-events.json` | 1 | no dedicated proof; candidate-only |

The full 134-manifest inventory is in Appendix A. Proof artifacts are grouped in Appendix B.

### 2.2 Candidate-only proof programs

These are runnable proofs, not manifests; they are the only automated evidence for their area
unless a scenario is also listed:

| Proof | Area | Checks |
|---|---|---:|
| `fixtures/health-proof.mjs` | `/v1/health/*` | 13 |
| `fixtures/webhooks-proof.mjs` | webhook lifecycle, signed delivery, rotation, pause | 11 |
| `fixtures/console-admin-proof.mjs` | console signup/login, organization project read, alert unsubscribe, redirects | 7 |
| `fixtures/presences-mqtt-proof.mjs` | presence HTTP + MQTT broker (QoS, replay, quotas) | 11 |
| `fixtures/messaging-dispatch-proof.mjs` | messaging dispatch + MQTT transports | 8 |
| `fixtures/messaging-target-sequence-proof.mjs` | recipient paging order | — |
| `fixtures/storage-compression-proof.mjs` | gzip upload/download/range/push/multipart | — |
| `fixtures/storage-encryption-proof.mjs` | AES-GCM segmented storage encryption | — |
| `fixtures/storage-upload-policy-proof.mjs` | metadata stripping + SVG sanitization | — |
| `fixtures/worker-scheduler-proof.mjs` | expiry, staging cleanup, gauges, idempotent Cron | 11 |

The `oauth2_provider_proof` and `proxy_edge_proof` Rust modules are runnable commands that
complement registered scenarios (`oauth2-provider-proof`, `proxy-edge-proof`).

## 3. Coverage by service

Legend: **Covered** = primary API surface has registered scenarios; **Partial** = registered
scenarios exist but a significant suite area is absent; **Proof only** = no registered scenario,
only proof artifacts; **Not covered** = no scenario and no proof. The Reference column names one
representative test file; the class/method counts cover the whole service directory. Scenario counts
attribute a scenario to a service by its `/v1/<service>/` path; transport, mock, static-site and
query-string-only paths are not a partition of the 2,870 total.

| Service | Status | Reference | Scenarios (total; registration noted) | Candidate-only proof | Note |
|---|---|---|---|---|---|
| Account | Partial | `tests/e2e/Services/Account/AccountCustomClientTest.php` — 6 classes / 197 methods | 380 across 27 manifests (`account-*`, `email-*`, `session-*`, `oauth2-*`, `identities`, `passkeys`, `native-oidc`) | — | Broad account/session/device/token/passkey/OAuth coverage. Missing MFA lifecycle, OAuth email-linking/revocation, abuse limits. |
| Advisor | Not covered | `tests/e2e/Services/Advisor/AdvisorCustomServerTest.php` — 1 / 8 | 0 | — | `/v1/reports` exists in `crates/fullboard/worker/src/reviews.rs`; no manifest. |
| Alerts | Not covered | `tests/e2e/Services/Alerts/EvaluationCustomServerTest.php` — 3 / 29 | 0 | — | `crates/fullboard/worker/src/alerts.rs`; no manifest. |
| Avatars | Not covered | `tests/e2e/Services/Avatars/AvatarsBase.php` — 3 / 35 | 0 | — | `crates/fullboard/worker/src/avatars.rs`; no manifest. |
| Console | Partial | `tests/e2e/Services/Console/ConsoleConsoleClientTest.php` — 4 / 7 | 8 (`console-bootstrap.json`) | `console-admin-proof.mjs` | Bootstrap variables/scopes/providers/redirects covered; admin mode only proofed. |
| Databases | Partial | `tests/e2e/Services/Databases/DatabasesBase.php` — 40 / 462 | 774 (768 registered; `databases`, `documentsdb`, `vectorsdb`) | `database-spatial-proof.sql` (scenario unregistered) | Records, transactions, relationships, schema, cache, encryption. Missing joins, aggregations, dotted-path query matrix, embeddings. |
| Functions | Partial | `tests/e2e/Services/Functions/FunctionsCustomServerTest.php` — 3 / 95 | 114 (20 manifests; compute/deployment/execution/variable/recurring) | native-build and deployment-upload SQL are companion evidence | Missing templates, deployment retention, execution header/JWT rules. |
| FunctionsSchedule | Partial | `tests/e2e/Services/FunctionsSchedule/FunctionsScheduleTest.php` — 1 / 10 | 4 (`function-recurring.json`) | `worker-scheduler-proof.mjs` (maintenance) | Dispatch covered; `/projects/:id/schedules` CRUD is absent from all scenarios. |
| GraphQL | Partial | `tests/e2e/Services/GraphQL/AccountTest.php` — 24 / 304 | 43 (12 manifests; `graphql.json` plus account/project/proxy) | `graphql-proof.md` | Only a fraction of 304 methods; no route-wide GraphQL matrix. |
| Health | Proof only | `tests/e2e/Services/Health/HTTPTest.php` — 9 / 10 | 0 | `health-proof.mjs` (13 checks) | Covers time/cache/pubsub/certificate/queue/geo/usage/stats/storage-local; anti-virus is only the disabled path. |
| Locale | Partial | `tests/e2e/Services/Locale/LocaleBase.php` — 3 / 11 | 33, all `/v1/locale/countries` used by origin/project tests | — | Countries is exercised; continents, currencies, languages, phones, fallback, client IP are not. |
| Messaging | Partial | `tests/e2e/Services/Messaging/MessagingBase.php` — 3 / 64 | 118 (5 manifests: providers/topics/targets/message read/write) | `messaging-dispatch-proof.mjs`, `messaging-target-sequence-proof.mjs` | Provider/topic/target/message CRUD covered; provider delivery only proofed. |
| Migrations | Not covered | `tests/e2e/Services/Migrations/MigrationsBase.php` — 1 / 90 | 0 | — | `crates/fullboard/worker/src/migrations.rs`; no manifest. |
| Mqtt | Proof only | `tests/e2e/Services/Mqtt/MqttServerTest.php` — 1 / 48 | 0 | `presences-mqtt-proof.mjs` (6 MQTT + 5 presence), `messaging-dispatch-proof.mjs` (6 MQTT + 2 dispatch) | Transport, QoS, replay, quotas proofed; no parity manifest. |
| Notifications | Not covered | `tests/e2e/Services/Notifications/NotificationsBase.php` — 2 / 11 | 0 | — | `crates/fullboard/worker/src/notifications.rs`; no manifest. |
| Organization | Partial | `tests/e2e/Services/Organization/KeysBase.php` — 6 / 67 | 16 (`catalog-projects.json`, project directory only) | — | Organization keys (50 methods) and project transfers (8 methods) have no scenario. |
| Presences | Partial | `tests/e2e/Services/Presences/PresenceBase.php` — 5 / 38 | 10 (`presences.json`, `account-lifecycle.json`) | `presences-mqtt-proof.mjs` | HTTP CRUD covered; expiry, permission audience, realtime lease only proofed. |
| Project | Partial | `tests/e2e/Services/Project/PoliciesBase.php` — 52 / 612 | 220 (8 manifests: policies/platforms/keys/oauth2/controls/prefs/variables) | OAuth2 SQL is companion evidence | LDAP, SMTP, templates, stages, and integration suites absent. |
| ProjectWebhooks | Proof only | `tests/e2e/Services/ProjectWebhooks/WebhooksBase.php` — 2 / 57 | 0 | `webhooks-proof.mjs` (delivery only) | Event emission from databases/storage/teams/accounts/functions/sites is unproven. |
| Projects | Partial | `tests/e2e/Services/Projects/ProjectsConsoleClientTest.php` — 4 / 73 | 26 (7 manifests; directory/create/rename) | `catalog-projects-proof.sql` | Transfer, multi-DB deletion, pending imports, webhooks, SMTP, maintenance absent. |
| Proxy | Covered | `tests/e2e/Services/Proxy/ProxyBase.php` — 2 / 25 | 50 (5 manifests + edge/compute) | `proxy-edge-proof` command | Rule lifecycle, verification, redirect/site/function/API rules. Residual: VCS-rule creation, apex/orphan-delete and same-data verification timestamp edge cases. |
| Realtime | Partial | `tests/e2e/Services/Realtime/RealtimeCustomClientTest.php` — 6 / 105 | 38 registered of 42 (23 manifests) | `realtime-admin-proof.md` + `realtime-admin-impersonation-proof.json` | Events/query/perms/admin covered; limits, console tail, connection edge cases absent. |
| Reviews | Not covered | `tests/e2e/Services/Reviews/ReviewsConsoleClientTest.php` — 1 / 11 | 0 | — | `crates/fullboard/worker/src/reviews.rs`; no manifest. |
| Sites | Partial | `tests/e2e/Services/Sites/SitesCustomServerTest.php` — 3 / 84 | 47 (15 manifests; catalog/deployments/logs) | native-build SQL is companion evidence | Screenshots, templates, SSR streaming, adapter detection, retention absent. |
| Storage | Partial | `tests/e2e/Services/Storage/StorageBase.php` — 4 / 90 | 19 registered of 22 (upload policy, team ACL, messaging images; compression unregistered) | `storage-encryption-proof.mjs`; compression scenario unregistered | Most bucket/file/preview/S3 surface has no scenario. |
| TablesDB | Partial | `tests/e2e/Services/TablesDB/DatabasesStringTypesTest.php` — 13 / 32 | 787 (765 registered; 37 manifests) | `database-spatial.json` + proof (candidate) | Tables, rows, relationships, transactions covered. The dedicated string/numeric column-type suite and spatial query execution are absent. |
| Teams | Partial | `tests/e2e/Services/Teams/TeamsBase.php` — 3 / 44 | 21 (3 manifests) | — | CRUD, memberships, invitations, prefs. Missing privacy, concurrency, organization-header rules. |
| Tokens | Not covered | `tests/e2e/Services/Tokens/TokensBase.php` — 3 / 12 | 0 | — | `crates/fullboard/worker/src/storage/tokens.rs`; no manifest. |
| Usage | Not covered | `tests/e2e/Services/Usage/UsageCustomServerTest.php` — 2 / 17 | 0 | — | `crates/fullboard/worker/src/usage.rs`; no manifest. |
| Users | Partial | `tests/e2e/Services/Users/UsersBase.php` — 2 / 73 | 63 (11 manifests) | — | CRUD, targets, identities, sessions, tokens. Missing impersonation, hash variants, MFA challenge listing. |
| VCSEntire | Not covered | `tests/e2e/Services/VCSEntire/VCSEntireConsoleClientTest.php` — 1 / 8 | 0 | — | `crates/fullboard/worker/src/vcs.rs`; no manifest. |
| VCSGitHub | Not covered | `tests/e2e/Services/VCSGitHub/VCSGitHubConsoleClientTest.php` — 3 / 22 | 0 | — | same module; no manifest. |
| VCSGitea | Not covered | `tests/e2e/Services/VCSGitea/VCSGiteaConsoleClientTest.php` — 1 / 34 | 0 | — | same module; no manifest. |
| VCSOrigin | Not covered | `tests/e2e/Services/VCSOrigin/VCSOriginConsoleClientTest.php` — 1 / 5 | 0 | — | same module; no manifest. |
| Videos | Not covered | `tests/e2e/Services/Videos/VideosCustomServerTest.php` — 2 / 108 | 0 | — | `crates/fullboard/worker/src/videos.rs`; no manifest. |
| Webhooks | Proof only | `tests/e2e/Services/Webhooks/WebhooksBase.php` — 2 / 75 | 0 | `webhooks-proof.mjs` (11 checks) | Lifecycle/signed delivery/rotation proofed; filter/cursor/TLS/auth variants not. |

## 4. Uncovered and partial detail

### 4.1 Partial services

**Account.** Covered: account CRUD, email/phone/password sessions, OTP and magic URL, recovery,
verification, devices, identities, passkeys, OAuth2 start/callback/token, session JWT/refresh,
lifecycle block/delete. Not covered: the MFA authenticator/recovery-code/challenge lifecycle
(`tests/e2e/Services/Account/AccountCustomClientTest.php`), OAuth verified-email linking and
unverified-credential revocation, and abuse limits (`tests/e2e/General/AbuseTest.php`). Only
`PUT /v1/account/mfa/challenges` appears, twice, as a side effect of contact changes.

**Console.** `console-bootstrap.json` covers variables, provider/scope catalogs, redirects and
domain availability. `console-admin-proof.mjs` covers signup/login and organization project read.
The E2E admin-mode lifecycle in `tests/e2e/Services/Console/ModeTest.php`
(`testConsoleWithAdminMode`) has no manifest.

**Databases.** The registered manifests are strong on records, transactions, relationships, cascades,
schema deletion, list cache and encryption. Missing from every manifest: join queries
(`tests/e2e/Services/Databases/Queries/JoinPermissions.php`, `JoinCombos.php`, `JoinTypes.php`,
`JoinProjection.php`), aggregations (`StatisticalAggregates.php`), dotted-path matrix
(`DottedPaths.php`), and embeddings (`tests/e2e/Services/Databases/Embeddings/GuestEmbeddingsTest.php`).
`database-spatial.json` is candidate-only.

**Functions.** CRUD, deployments, uploads/downloads/duplicates, cancellation, variables, sync/async
executions, recurring dispatch and events are registered. Not covered: templates and template
deployments, retention/maintenance (`tests/e2e/Services/Functions/FunctionsConsoleClientTest.php`),
execution reserved-header and JWT rules
(`tests/e2e/Services/Functions/FunctionsCustomClientTest.php`).

**FunctionsSchedule.** `function-recurring.json` proves dispatch of an already-configured schedule.
The schedule CRUD surface (`/projects/:id/schedules`, create/update/delete/validation) in
`tests/e2e/Services/FunctionsSchedule/FunctionsScheduleTest.php` has no scenario.

**GraphQL.** 43 scenarios across `graphql.json` and account/project/proxy manifests, against 304
reference methods. Batch queries, content types, all database join/aggregation queries, messaging,
storage, teams, users and avatars are largely absent.

**Locale.** All 33 scenarios call `/v1/locale/countries`; they exist to test origins and project
headers. `tests/e2e/Services/Locale/LocaleBase.php` also covers continents, currencies, languages,
countries-phones, total flags, fallback and client IP — none are represented.

**Messaging.** 118 scenarios cover provider CRUD (all provider types), topics/subscribers, targets,
message drafts/schedules/sends and message read/redaction. Provider delivery is only covered by
`messaging-dispatch-proof.mjs`; there is no parity manifest for SMTP/FCM/APNs/Twilio/Bird sends.
MQTT topic settings and MQTT fan-out are only proofed.

**Organization.** Only the organization project directory is registered (`catalog-projects.json`).
`tests/e2e/Services/Organization/KeysBase.php` (50 methods: keys, ephemeral keys, scope narrowing,
cross-organization) and `tests/e2e/Services/Organization/TransfersBase.php` (8 methods) have no
scenario.

**Presences.** 10 scenarios cover create/update/get/list/delete and duplicate-user semantics.
`presences-mqtt-proof.mjs` covers expiry, permission audience, realtime lease and orphan cleanup,
but these are not parity scenarios.

**Project.** 220 scenarios cover policies, platforms, project keys, OAuth2 providers, service/auth/
protocol controls, prefs, labels and variables. Not covered: LDAP
(`tests/e2e/Services/Project/LDAPBase.php`, `tests/e2e/Services/Project/LDAPSessionIntegrationTest.php`),
SMTP (`tests/e2e/Services/Project/SMTPBase.php`), templates
(`tests/e2e/Services/Project/TemplatesBase.php`), stages
(`tests/e2e/Services/Project/StagesBase.php`), mock phones, auth-method integration and OAuth GitHub
integration.

**Projects.** 26 scenarios cover the project directory, creation with team, rename and ACL-visible
listing. Not covered: transfer (`testTransferProjectTeam*`), multi-DB deletion
(`testDeleteProjectWithMultiDB`), pending imports (`testDeleteProjectRemovesPendingImports`),
project webhooks, SMTP and maintenance.

**Realtime.** 38 registered scenarios cover handshake/auth/revocation, subscribe/merge/unsubscribe,
filters, per-resource permissions, presences and record/transaction events. Not covered: connection
limits per user/guest/channel, guest policy, all-factor requirement, console tail authorization and
termination, and the 15 query-with-message tests. `realtime-relationship-peer-events.json` and the
admin impersonation proof manifest are unregistered.

**Sites.** 47 scenarios cover site CRUD, catalog/framework/specs, deployments, downloads,
duplicates, cancellation, native builds and logs. The screenshot fields are exercised when a
deployment is repointed (`compute_activation_site_repoints_with_screenshots`), but the screenshot
lifecycle (capture, move with project team, deletion, failure during capture) and templates, SSR
streaming, adapter detection/mismatch and deployment retention are absent.

**Storage.** Only 19 registered scenarios: upload policy (9), team-role read (2) and messaging
image/attachment uploads (8). Compression has an unregistered 3-scenario manifest plus a proof;
encryption has only a proof. No scenario for bucket CRUD, file permissions (all four ACL scopes),
previews/cache, chunked/multipart uploads, antivirus, S3 multipart/signed copy, or file tokens.

**TablesDB.** 787 scenarios cover tables, rows, relationship columns, cascades, transactions, list
cache and schemas. The dedicated type suite in `tests/e2e/Services/TablesDB` is not represented:
`DatabasesStringTypesTest.php` (varchar/text/mediumtext/longtext) and
`DatabasesNumericTypesTest.php` (integer/bigint/unsigned) exercise type-specific column creation,
update, row defaults and deletion; no scenario path uses those column types. `database-spatial.json`
is candidate-only and its `search`/geo query execution is still 501 per the RFC.

**Teams.** 21 scenarios cover create/get/list/update/delete, memberships, invitations, prefs, role
changes and storage ACL. Not covered: membership privacy defaults/writes, concurrent last-owner
removal, pending-owner counting, organization-header isolation, console developer restrictions.

**Users.** 63 scenarios cover CRUD, targets, identities, sessions, JWT, labels, prefs and password
changes. Not covered: the impersonation matrix (`testUpdateUserImpersonator`,
`testImpersonateByUserId`, `testImpersonationRequiresCapability`, `testImpersonationRefusesAccountWrites`,
`testImpersonatorUsersReadHidesPasswordHashes`), Argon2/scrypt/modified-hash creation, and MFA
challenge listing.

### 4.2 Proof-only services

- **Health** — `health-proof.mjs` exercises 13 checks across `/v1/health/*`; there is no manifest in
  `parity_http.rs`, so the reference suite is not part of HTTP parity.
- **Mqtt** — `presences-mqtt-proof.mjs` (6 MQTT + 5 presence checks) and
  `messaging-dispatch-proof.mjs` (6 MQTT transport checks plus 2 messaging-dispatch checks) cover
  connect, cross-project denial, QoS 0/1, replay, quotas and client-publish policy.
  The 48-method reference suite also covers blocked/deleted users, session revocation, keep-alive,
  user topics and push campaigns; those are not proofed.
- **Webhooks** — `webhooks-proof.mjs` covers 11 checks (auth/scope, sealed secrets, signed delivery,
  rotation, failure accounting, delete cascade, cross-project, list/query, validation). The 75-method
  reference suite includes redelivery retry, TLS/HTTP auth, secret-length validation, filters and
  cursor pagination beyond the proof.
- **ProjectWebhooks** — the same proof covers delivery, but no manifest covers the per-service event
  emission asserted by `tests/e2e/Services/ProjectWebhooks/WebhooksBase.php` (57 methods).

### 4.3 Not covered

These services have no registered scenario and no proof program. Their Rust modules exist, so this is a
**proof gap, not an absence claim**:

| Service | Rust module | Reference |
|---|---|---|
| Advisor | `crates/fullboard/worker/src/reviews.rs` (`/v1/reports`) | `tests/e2e/Services/Advisor` |
| Alerts | `crates/fullboard/worker/src/alerts.rs` | `tests/e2e/Services/Alerts` |
| Avatars | `crates/fullboard/worker/src/avatars.rs` | `tests/e2e/Services/Avatars` |
| Migrations | `crates/fullboard/worker/src/migrations.rs` | `tests/e2e/Services/Migrations` |
| Notifications | `crates/fullboard/worker/src/notifications.rs` | `tests/e2e/Services/Notifications` |
| Reviews | `crates/fullboard/worker/src/reviews.rs` | `tests/e2e/Services/Reviews` |
| Tokens | `crates/fullboard/worker/src/storage/tokens.rs` | `tests/e2e/Services/Tokens` |
| Usage | `crates/fullboard/worker/src/usage.rs` | `tests/e2e/Services/Usage` |
| VCS (all four) | `crates/fullboard/worker/src/vcs.rs` | `tests/e2e/Services/VCS*` |
| Videos | `crates/fullboard/worker/src/videos.rs` | `tests/e2e/Services/Videos` |

**Explicit porting caveat.** The RFC's consolidated status (24 November 2026) says the recently
mapped modules — avatars, webhooks, videos, migrations, reviews, notifications, usage, VCS, S3,
alerts and mock — are counted *partial until their batch proofs are executed*. This audit confirms
that no parity manifest exists for those reference suites. Such suites **cannot be mapped as
covered** today; they are listed as *Not covered* (or *Proof only* where a proof program exists).
This is not evidence that the Rust endpoints are missing.

There is no payments service or payments E2E suite in this repository. The "payments/billing" risk
lens is represented by Usage metering (`tests/e2e/Services/Usage/UsageCustomServerTest.php`) and
project policies/quotas; no claim of payment-flow coverage is made.

## 5. Top 30 missing scenarios, ranked by risk

Risk categories: **A** auth/account takeover, **P** permissions/tenant isolation, **D** data loss
or corruption, **R** realtime, **B** billing/metering. Severity is the audit's judgement from the
reference assertions and the missing parity surface, not a measured defect.

| # | Missing scenario | Risk | Reference evidence | Why it is missing |
|---:|---|---|---|---|
| 1 | Impersonation authorization matrix (capability, target factors, discovery-only, write/delete refusal) | A / High | `tests/e2e/Services/Users/UsersBase.php`: `testUpdateUserImpersonator`, `testImpersonateByUserId`, `testImpersonationRequiresCapability`, `testImpersonationRefusesAccountWrites`, `testImpersonatorUsersReadHidesPasswordHashes` | No scenario path contains `/impersonator`; only an impersonator session appears in `identities.json`. |
| 2 | MFA authenticator/recovery-code/challenge lifecycle | A / High | `tests/e2e/Services/Account/AccountCustomClientTest.php`: `testMFAAuthenticatorLifecycle`, `testMFARecoveryCodeChallenge`, `testRegenerateMFARecoveryCodesRequiresRecentChallenge`, `testUpdateMFADisableWithoutSecondFactor`, `testMFATOTPCodeIsSingleUse` | On the account surface, only `PUT /v1/account/mfa/challenges` appears (twice); project MFA policy read/write exists, but no authenticators/recovery-codes lifecycle. |
| 3 | OAuth verified-email linking and unverified-credential revocation | A / High | `tests/e2e/Services/Account/AccountCustomClientTest.php`: `testOAuthVerifiedEmailCanLinkToExistingAccount`, `testOAuthVerifiedEmailRevokesUnverifiedAccountCredentials`, `testOAuthUnverifiedEmailCannotLinkToExistingAccount`, `testCreateOAuth2SessionLinkOnlyProviderNeverSignsIn` | OAuth start/callback/login scenarios exist; no linking/revocation transition. |
| 4 | Session invalidation across JWT, recovery and MFA | A / High | `tests/e2e/Services/Account/AccountCustomClientTest.php`: `testUpdatePasswordInvalidatesOtherSessionsUnderJWT`, `testUpdatePasswordInvalidatesSessionsAndMFAChallenges`, `testUpdateRecoveryInvalidatesSessionsAndMFAChallenges`, `testUpdateUserPasswordInvalidatesSessionsAndMFAChallenges` | `email-tokens.json` covers peer-session end on password change; no JWT/MFA matrix. |
| 5 | Realtime connection limits, guest policy and all-factor requirement | R / A / High | `tests/e2e/Services/Realtime/RealtimeCustomClientTest.php`: `testConnectionLimitPerUser`, `testConnectionLimitPerGuest`, `testConnectionChannelLimit`, `testDenyRealtimeGuestsPolicy`, `testConnectionRequiresAllFactors` | `realtime.json` has 10 scenarios; no limit/policy configuration or assertion. |
| 6 | Realtime console tail authorization and termination | R / P / High | `tests/e2e/Services/Realtime/RealtimeConsoleTailTest.php`: 5 tests (`testTailRequiresProjectAccess`, `testTailEndsWhenMembershipIsRemoved`, `testTailEndsWhenProjectIsTransferred`, `testTailEndsWhenProjectIsClaimed`, `testTailEndsWhenConnectionAuthenticatesAsAnotherUser`) | No `/v1/realtime/tail` route or tail-specific scenario exists; the `tail` text matches in scenarios are `details` fields and array values. |
| 7 | Realtime subscription query semantics (invalid query, limits, per-message filters) | R / High | `tests/e2e/Services/Realtime/RealtimeCustomClientQueryTestWithMessage.php` (15 methods), `RealtimeCustomClientQueryTest.php` (2) | `realtime.json` has one filter/tenant scenario; no query validation/limit matrix. |
| 8 | Abuse/rate-limit matrix for auth, recovery, storage, databases and GraphQL | A / High | `tests/e2e/General/AbuseTest.php` (41 methods) | No scenario mentions abuse or rate limits. |
| 9 | Storage bucket/file ACL matrix (`any`, `users`, `user`, `team`) | P / High | `tests/e2e/Services/Storage/StorageCustomClientTest.php`: `testBucketAnyPermissions`, `testBucketUsersPermissions`, `testBucketUserPermissions`, `testBucketTeamPermissions`, `testFileAnyPermissions`, `testFileUsersPermissions`, `testFileUserPermissions`, `testFileTeamPermissions` | Scenarios only test one team-role read and messaging uploads. |
| 10 | Storage encryption at rest (segmented AES-GCM, range, multipart, policy change) | D / High | `tests/e2e/Services/Storage/StorageCustomClientTest.php`: `testFileEncryptionAndCompression`; `StorageBase.php`: `testBucketFileCompressionAndEncryptionAreNeverNull` | Only `storage-encryption-proof.mjs`; no scenario. |
| 11 | Storage multipart/chunked upload ordering, resume and short-total rejection | D / High | `tests/e2e/Services/Storage/StorageBase.php`: `testCreateBucketFileOutOfOrder`, `testCreateBucketFileParallelUploads`, `testCreateBucketFileParallelChunksLargeFile`; `StorageCustomServerTest.php`: `testChunkedUploadRejectsChangedTotal`, `testChunkedUploadRejectsShortChunk` | No chunked or `Content-Range` upload path in any storage scenario; the only multipart fixtures are small messaging image/attachment uploads. |
| 12 | Storage antivirus/quarantine and read-during-overwrite | D / High | `tests/e2e/Services/Storage/S3CustomServerTest.php`: `testWriteAntivirusBucket`, `testNativeReadDuringOverwrite`; `StorageCustomServerTest.php`: `testCreateBucketFileChunkedUploadWithAntivirus` | Storage manifests only set `"antivirus": false` on a bucket fixture; no positive quarantine assertion. `health-proof.mjs` only proves the disabled path. |
| 13 | Storage S3 API: multipart, signed copy source, part limits, overwrite cache invalidation | D / High | `tests/e2e/Services/Storage/S3CustomServerTest.php` (14 methods) | No `/s3` path or S3 semantics in scenarios. |
| 14 | Webhook signed delivery, secret rotation and redelivery retry | D / High | `tests/e2e/Services/Webhooks/WebhooksBase.php`: `testSecretRotationZeroDowntime`, `testRedeliveryRetriesOnlyTheWebhookThatFailed`, `testWebhookSecretNotExposedInResponses` | `webhooks-proof.mjs` only; no manifest. |
| 15 | Project webhook event emission across databases, storage, teams, accounts, functions and sites | D / High | `tests/e2e/Services/ProjectWebhooks/WebhooksBase.php` (25 methods) + `WebhooksCustomServerTest.php` (32) | No `/webhooks` scenario; proof covers delivery only. |
| 16 | Migration import idempotence, overwrite/skip drift and orphan-column cleanup | D / High | `tests/e2e/Services/Migrations/MigrationsBase.php`: `testAppwriteMigrationReRunIsIdempotent`, `testAppwriteMigrationOverwriteUpdatesContainerMetadata`, `testAppwriteMigrationSkipPreservesContainerDrift`, `testAppwriteMigrationOverwriteDropsOrphanColumn` | No `/migrations` scenario. |
| 17 | Organization API keys: scope narrowing, ephemeral keys, cross-organization isolation | A / High | `tests/e2e/Services/Organization/KeysBase.php` (50 methods) | No `/v1/organization/keys` path. |
| 18 | Organization project transfers (ownership, expiry, recipient, status) | P / D / High | `tests/e2e/Services/Organization/TransfersBase.php` (8 methods) | No transfer path in any manifest. |
| 19 | Project transfer, multi-DB deletion and pending-import cleanup | D / High | `tests/e2e/Services/Projects/ProjectsConsoleClientTest.php`: `testTransferProjectTeam`, `testTransferProjectTeamRequiresOwnership`, `testDeleteProjectWithMultiDB`, `testDeleteProjectRemovesPendingImports` | Scenarios only create/rename/delete a simple project. |
| 20 | Teams concurrent last-owner removal and pending-owner counting | P / D / High | `tests/e2e/Services/Teams/TeamsConsoleClientTest.php`: `testConcurrentOwnerRemovalsKeepAnOwner`, `testPendingOwnerInviteDoesNotCountAsAnOwner` | No concurrent membership scenario. |
| 21 | Team membership privacy defaults and write enforcement | P / High | `tests/e2e/Services/Teams/TeamsConsoleClientTest.php`: `testConsoleMembershipPrivacyDefaults`; `TeamsCustomClientTest.php`: `testMembershipWritesFollowPrivacy` | Project policy read/write scenarios exist; team-level privacy behavior does not. |
| 22 | VCS installation state/receipt forgery and cross-project authorization | A / High | `tests/e2e/Services/VCSOrigin/VCSOriginConsoleClientTest.php`, `VCSGitea/VCSGiteaConsoleClientTest.php` (34 methods), `VCSGitHub/VCSGitHubConsoleClientTest.php` | No `/v1/vcs` path in scenarios. |
| 23 | MQTT session isolation, revocation, blocked/deleted users and push fan-out | A / R / High | `tests/e2e/Services/Mqtt/MqttServerTest.php` (48 methods) | Proofs cover transport/QoS/replay; no parity manifest, no revocation/user-topic matrix. |
| 24 | Notifications failure fan-out, read state and logo token security | D / High | `tests/e2e/Services/Notifications/NotificationsBase.php` (11 methods) | No `/v1/notifications` path. |
| 25 | Usage metering series, attribution and billing aggregation | B / High | `tests/e2e/Services/Usage/UsageCustomServerTest.php` (16), `UsageDeploymentsCustomServerTest.php` | No `/v1/usage` path. |
| 26 | Videos ACL/playback/rendition and deletion-while-encoding | P / D / High | `tests/e2e/Services/Videos/VideosCustomClientTest.php`, `VideosCustomServerTest.php` (108 methods) | No `/v1/videos` path. |
| 27 | Project LDAP/SMTP authentication configuration and session integration | A / High | `tests/e2e/Services/Project/LDAPBase.php` (24), `LDAPSessionIntegrationTest.php` (38), `SMTPBase.php` (59) | Only a single LDAP "requires configuration" control scenario; no SMTP project scenarios. |
| 28 | Functions deployment retention and execution header/JWT rules | D / A / High | `tests/e2e/Services/Functions/FunctionsConsoleClientTest.php`: `testFunctionDeploymentRetentionWithMaintenance`; `tests/e2e/Services/Functions/FunctionsCustomClientTest.php`: `testCreateExecutionReservedHeaderSpoof`, `testCreateExecutionWithJWT`, `testNonOverrideOfHeaders` | Retention and execution-header rules absent. |
| 29 | Database join queries under permissions (inner/left, aliases, projection, cursor) | P / High | `tests/e2e/Services/Databases/Queries/JoinPermissions.php` (27), `JoinCombos.php` (23), `JoinTypes.php` (20), `JoinProjection.php` (9) | No join query appears in any manifest. |
| 30 | Console admin-mode lifecycle (end on access loss, role change, org deletion, reauth) | A / High | `tests/e2e/Services/Console/ModeTest.php`: `testConsoleWithAdminMode`; `tests/e2e/Services/Realtime/RealtimeConsoleClientTest.php`: `testAdminModeEndsWithConsoleAccess`, `testAdminModeEndsWithRoleChange`, `testAdminModeEndsWithOrganizationDeletion` | `console-admin-proof.mjs` covers denials, not termination; `console-bootstrap.json` has no admin-mode scenario. |

### Secondary gaps (rank 31–40)

Sites deployment retention/screenshots (`SitesCustomServerTest.php`), TablesDB string/numeric column
types (`DatabasesStringTypesTest.php`, `DatabasesNumericTypesTest.php`), database aggregations
(`StatisticalAggregates.php`), `database-spatial` query execution (unregistered), Avatars remote-URL SSRF
(`AvatarsBase.php`, covered generically by `SecurityProbeTest`), Health parity (proof only),
Locale non-country endpoints, Storage preview/cache and file tokens, Notifications logo token,
Advisor report scopes, and GraphQL batch/content-type matrix.

## 6. Appendices

### Appendix A — Scenario manifests

`Registration` is `http`, `realtime`, or **candidate** when the file is absent from both registry lists.
Manifest names are relative to `crates/fullboard/migration/scenarios/`.

| Manifest | Scenarios | Registration | Modules |
|---|---:|---|---|
| `account-contact.json` | 32 | http | Account, mutation, Teams |
| `account-devices.json` | 46 | http | Account, query, mutation |
| `account-lifecycle.json` | 30 | http | Account, Presences, Teams, mutation |
| `account-tokens.json` | 32 | http | Account, Users, mutation |
| `bulk-records.json` | 20 | http | Databases |
| `catalog-projects.json` | 22 | http | Organization, Projects |
| `collection-families.json` | 23 | http | Databases |
| `compute-activation.json` | 14 | http | Proxy, Functions, Sites |
| `compute-catalog.json` | 13 | http | Functions, Sites |
| `compute-descriptors.json` | 5 | http | Sites, Functions |
| `compute-mutations.json` | 26 | http | Functions, Sites, Proxy |
| `compute-runtime-api.json` | 2 | http | general.php |
| `compute-runtime-metadata.json` | 3 | http | general.php |
| `compute-variables.json` | 19 | http | Functions, Sites |
| `console-bootstrap.json` | 18 | http | Console |
| `database-collection-deletes.json` | 23 | http | Databases |
| `database-encryption.json` | 7 | http | Databases |
| `database-families.json` | 21 | http | Databases |
| `database-list-cache.json` | 15 | http | Databases |
| `database-many-to-many.json` | 11 | http | Databases |
| `database-many-to-one.json` | 9 | http | Databases |
| `database-nested-relationships.json` | 28 | http | Databases |
| `database-relationship-cascades.json` | 115 | http | Databases |
| `database-relationship-deletes.json` | 68 | http | Databases |
| `database-relationship-oneway.json` | 53 | http | Databases |
| `database-relationship-peer-events.json` | 35 | http | Databases |
| `database-relationship-select.json` | 32 | http | Databases |
| `database-relationship-updates.json` | 17 | http | Databases |
| `database-relationships.json` | 10 | http | Databases |
| `database-schema-deletes.json` | 32 | http | Databases |
| `database-spatial.json` | 28 | **candidate** | Databases |
| `database-transaction-bulk-creates.json` | 77 | http | Databases |
| `database-transaction-bulk-upserts.json` | 81 | http | Databases |
| `database-transaction-dependent-numeric.json` | 35 | http | Databases |
| `database-transaction-dependent-upserts.json` | 39 | http | Databases |
| `database-transaction-encryption.json` | 47 | http | Databases |
| `database-transaction-mutations.json` | 57 | http | Databases |
| `database-transaction-nested-relationships.json` | 27 | http | Databases |
| `database-transaction-nested-updates.json` | 43 | http | Databases |
| `database-transaction-operations.json` | 73 | http | Databases |
| `database-transaction-operators.json` | 32 | http | Databases |
| `database-transaction-queries.json` | 72 | http | Databases |
| `database-transaction-relationships.json` | 57 | http | Databases |
| `database-transaction-upsert-operators.json` | 17 | http | Databases |
| `database-transaction-upserts.json` | 75 | http | Databases |
| `database-transactions.json` | 58 | http | Databases |
| `deployment-downloads.json` | 8 | http | Functions, Sites |
| `deployment-duplicates.json` | 9 | http | Functions, Sites |
| `deployment-mutations.json` | 18 | http | Functions, Sites, Proxy |
| `deployment-uploads.json` | 12 | http | Functions, Sites |
| `email-login.json` | 24 | http | Account, mutation |
| `email-tokens.json` | 24 | http | Account |
| `function-async.json` | 5 | http | Functions |
| `function-events.json` | 9 | http | Functions, Users, Databases |
| `function-executions.json` | 8 | http | Functions, general.php |
| `function-recurring.json` | 4 | http | Functions |
| `function-sync.json` | 3 | http | Functions |
| `graphql.json` | 22 | http | GraphQL, query, mutation |
| `http-origins.json` | 37 | http | general.php, Project, Account, GraphQL |
| `identities.json` | 33 | http | Account, Users, query, mutation |
| `legacy-deployment-downloads.json` | 3 | http | Functions, Sites |
| `messaging-message-read.json` | 10 | http | Messaging |
| `messaging-message-write.json` | 35 | http | Messaging, Storage |
| `messaging-providers.json` | 49 | http | Messaging |
| `messaging-targets.json` | 27 | http | Users, Account, Messaging |
| `messaging-topics.json` | 28 | http | Messaging |
| `native-build-cleanup.json` | 4 | http | Functions, Sites |
| `native-build-results.json` | 4 | http | general.php, Functions, Sites |
| `native-build-uploads.json` | 2 | http | Functions, Sites |
| `native-oidc.json` | 30 | http | Account, Mock |
| `oauth2-callback.json` | 2 | http | Account |
| `oauth2-fixed.json` | 2 | http | Account |
| `oauth2-login.json` | 13 | http | Account, Mock |
| `oauth2-mock.json` | 9 | http | Mock |
| `oauth2-pkce-start.json` | 13 | http | Account |
| `oauth2-provider-start.json` | 49 | http | Account |
| `oauth2-return.json` | 5 | http | Account |
| `oauth2-start.json` | 2 | http | Account |
| `oidc-mock.json` | 4 | http | Mock |
| `passkeys.json` | 49 | http | Account, query |
| `presences.json` | 8 | http | Presences |
| `project-controls.json` | 47 | http | Project, Locale, Account, GraphQL |
| `project-keys.json` | 31 | http | Project, Locale |
| `project-oauth2.json` | 38 | http | Project, Projects |
| `project-platforms.json` | 38 | http | Project, Account |
| `project-policies.json` | 92 | http | Project, Account, mutation, Users |
| `project-variables.json` | 21 | http | Project, general.php, Functions, Sites |
| `proxy-compute-mutations.json` | 25 | http | Proxy, general.php, mutation |
| `proxy-rules.json` | 29 | http | Proxy, general.php, mutation, query |
| `realtime-admin-impersonation-proof.json` | 3 | **candidate** | app |
| `realtime-admin-impersonation.json` | 7 | realtime | app |
| `realtime-database-transaction-bulk-creates.json` | 1 | realtime | app |
| `realtime-database-transaction-bulk-upserts.json` | 1 | realtime | app |
| `realtime-database-transaction-dependent-numeric.json` | 1 | realtime | app |
| `realtime-database-transaction-dependent-upserts.json` | 1 | realtime | app |
| `realtime-database-transaction-mutations.json` | 1 | realtime | app |
| `realtime-database-transaction-operations.json` | 1 | realtime | app |
| `realtime-database-transaction-operators.json` | 1 | realtime | app |
| `realtime-database-transaction-queries.json` | 1 | realtime | app |
| `realtime-database-transaction-upserts.json` | 1 | realtime | app |
| `realtime-identities.json` | 1 | realtime | Account |
| `realtime-project-controls.json` | 1 | realtime | app |
| `realtime-project-platforms.json` | 2 | realtime | app |
| `realtime-proxy-rules.json` | 1 | realtime | app |
| `realtime-record-attribute-operators.json` | 1 | realtime | app |
| `realtime-record-bulk-upserts.json` | 1 | realtime | app |
| `realtime-record-filter-mutations.json` | 1 | realtime | app |
| `realtime-record-filter-operators.json` | 1 | realtime | app |
| `realtime-record-numeric-changes.json` | 1 | realtime | app |
| `realtime-record-upserts.json` | 1 | realtime | app |
| `realtime-relationship-peer-events.json` | 1 | **candidate** | app |
| `realtime-typed-records.json` | 2 | realtime | app |
| `realtime.json` | 10 | realtime | src, app |
| `record-attribute-operators.json` | 26 | http | Databases |
| `record-bulk-upserts.json` | 17 | http | Databases |
| `record-filter-mutations.json` | 20 | http | Databases |
| `record-filter-operators.json` | 17 | http | Databases |
| `record-nested-operators.json` | 29 | http | Databases |
| `record-numeric-changes.json` | 70 | http | Databases |
| `record-upserts.json` | 22 | http | Databases |
| `runtime-keys.json` | 4 | http | Users, general.php, Project |
| `runtimes.json` | 2 | http | Functions |
| `session-jwt.json` | 10 | http | Account, Users |
| `session-provider.json` | 5 | http | Account, Users |
| `session-refresh.json` | 7 | http | Account |
| `site-logs.json` | 9 | http | Sites, general.php |
| `site-preview.json` | 9 | http | general.php, Account |
| `site-static.json` | 17 | http | general.php |
| `storage-compression.json` | 3 | **candidate** | Storage |
| `storage-upload-policy.json` | 9 | http | Storage |
| `teams.json` | 22 | http | Teams, Users, Storage, Account |
| `typed-records.json` | 22 | http | Databases |
| `users.json` | 17 | http | Users, Account |
| `worker-runtime.json` | 6 | http | general.php |

### Appendix B — Proof artifacts by area

There are 81 `fixtures/*proof*` files: 10 `.mjs`, 8 `.md`, 63 `.sql`. Most `.sql` files are seed or
state evidence for a registered scenario, not standalone parity. Names below are relative to
`crates/fullboard/migration/fixtures/`.

| Area | Files | Artifacts (prefixes) |
|---|---:|---|
| Databases / records / relationships / transactions | 45 | `bulk-records`, `collection-deletes`, `collection-families`, `database-*` (encryption, families, list-cache, many-to-one/many-to-many, nested relationships, relationship cascades/deletes/oneway/peer-events/updates, relationships, schema-deletes, spatial, all `database-transaction-*`, `database-transactions`), `record-*`, `typed-records` |
| Account / sessions / OAuth2 | 10 | `native-oidc`, `oauth2-legacy`, `oauth2-login`, `oauth2-pkce-start`, `oauth2-provider`, `oauth2-return`, `oauth2-start`, `project-oauth2`, `session-provider`, `session-refresh` |
| Messaging / MQTT | 9 | `messaging`, `messaging-dispatch`, `messaging-message-import`, `messaging-message-write`, `messaging-provider`, `messaging-push-ledger-import`, `messaging-target`, `messaging-target-sequence`, `presences-mqtt` |
| Storage | 6 | `storage-compression` (`.md` + `.mjs`), `storage-encryption` (`.md` + `.mjs`), `storage-upload-policy` (`.md` + `.mjs`) |
| Compute / deployments / scheduler | 4 | `deployment-upload`, `native-build`, `native-build-cleanup`, `worker-scheduler` |
| Console | 1 | `console-admin` |
| Health | 1 | `health` |
| Webhooks | 1 | `webhooks` |
| Realtime admin | 2 | `realtime-admin` (`.md` + `.sql`) |
| GraphQL | 1 | `graphql` (`.md`) |
| Projects | 1 | `catalog-projects` |

### Appendix C — Reproducing the counts

All figures were read from the working tree without running services:

```bash
# 36 service directories
ls -d tests/e2e/Services/* | wc -l

# 222 suite classes, 2,973 per-directory unique method names, 215 test files
python3 - <<'PY'
import glob, re

records = []
for path in glob.glob('tests/e2e/Services/**/*.php', recursive=True):
    text = open(path, encoding='utf-8', errors='ignore').read()
    for m in re.finditer(r'^(abstract |final )?class (\w+)(?: extends (\w+))?', text, re.M):
        records.append((m.group(1) == 'abstract ', m.group(2), m.group(3)))

def chain(parent):
    if parent in ('Scope', 'TestCase'):
        return True
    return any(chain(p) for _, n, p in records if n == parent)

classes = sum(1 for abstract, _, parent in records if not abstract and chain(parent))
methods = files = 0
for directory in sorted(glob.glob('tests/e2e/Services/*')):
    seen = set()
    for path in glob.glob(directory + '/**/*.php', recursive=True):
        found = set(re.findall(r'function (test\w+)', open(path, encoding='utf-8', errors='ignore').read()))
        seen |= found
        files += bool(found)
    methods += len(seen)
print(classes, methods, files)
PY

# 134 manifests, 2,870 scenarios
ls crates/fullboard/migration/scenarios/*.json | wc -l
jq -s 'map(.scenarios | length) | add' crates/fullboard/migration/scenarios/*.json

# 108 HTTP + 22 realtime registrations
grep -c 'include_str!("../scenarios/' crates/fullboard/migration/src/parity_http.rs
grep -c 'include_str!("../scenarios/' crates/fullboard/migration/src/parity_realtime.rs

# 81 proof artifacts
ls crates/fullboard/migration/fixtures/*proof* | wc -l
```

The per-service method counts in §1.1 de-duplicate method names within a directory; the same trait
used by several services (for example `TransactionsBase`) is counted in each directory that uses it.
The `222 / 2,973 / 215` figures come from that per-directory aggregation, not from a single global
`sort -u` over all services.