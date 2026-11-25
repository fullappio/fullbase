# E2E reference coverage → Rust migration parity

**Status: read-only audit, refreshed 2026-11-25T00:40Z at `HEAD afde8ac100`; tree in flux.**
This report maps the reference E2E suites under `tests/e2e/` to the Rust migration parity
artifacts under `crates/fullboard/migration/`. It still does **not** claim measured parity:
the final A/B campaign described in `rfc/migration-rust-cloudflare.md` §3 has not run
(PHP/Docker are absent from the reference machine). Registered scenarios are candidate-side
comparison inputs, not results. No Rust file, fixture, configuration, or RFC text was
modified to produce this report; the five new service manifests described below were added
alongside it and are candidate-only until the registry list is extended.

The refresh replaces the 2026-11-24T23:34Z snapshot. Between the two snapshots the tree
gained five candidate service manifests (74 scenarios: health, mock routes, webhooks,
embeddings and storage buckets) and the local-campaign proof index
`scenarios/campaign.json` (79 proof entries, 75 automated). The previous 13-service
"not covered" list remains empty: those services have proof or registered-scenario evidence,
and the genuinely open items are behavioural (see §5).

## How coverage is defined here

A reference suite is **covered by a scenario** only when at least one scenario manifest is
registered in the migration's test-ID registry, which is what `fullboard-migration files`
uses to attach Rust test IDs to reference contracts:

- HTTP: `parity_http::append_scenario_ids()` in
  `crates/fullboard/migration/src/parity_http.rs`
- Realtime: `scenario_ids()` in
  `crates/fullboard/migration/src/parity_realtime.rs`

The `parity-http` / `parity-realtime` commands can execute **any** manifest passed on the
command line; registration is not an execution allowlist. It is the difference between a
scenario that is part of the migration registry and one that only exists as a local
candidate file.

A JSON file under `crates/fullboard/migration/scenarios/` that is **not** in those lists is
**candidate-only**, even if it contains assertions. A fixture under
`crates/fullboard/migration/fixtures/*proof*` is **runnable evidence**, not a parity
scenario. A proof manifest whose name ends in `-proof.json` but which is absent from the
realtime registry (for example `realtime-console-tail-proof.json`) is a candidate scenario,
not a registered one.

Three further distinctions matter:

- **Candidate** — the file exists on disk and can be run manually; it has not been executed
  against the PHP reference in this audit.
- **Unrun** — no request was sent to a Worker instance by this audit. A proof file's
  `passed(...)` labels and SQL assertions describe what the file *will* check, not a result
  obtained here.
- **Recorded pass** — only where `docs/migration-status.md` or the RFC records an executed
  proof count. All other proofs are marked candidate/unrun.

`fixtures/tmp-debug-proof.mjs` existed earlier in the refresh as a debug copy of
`migrations-api-proof.mjs` and was removed from the tree before this snapshot; it is not
counted as independent evidence.

This is a **path/feature mapping**, not a line-coverage claim. A service marked *Partial*
can have very broad coverage; the note states what is missing. A service marked *Proof only*
has runnable evidence but no registered scenario. A service marked *Not covered* has
neither; at this snapshot that set is empty.

## Summary counts

| Metric | Count |
|---|---:|
| Reference service directories under `tests/e2e/Services/` | 36 |
| Concrete E2E suite classes in those directories | 222 |
| Unique test-method names per service directory (shared traits counted once per directory) | 2,973 |
| Test files carrying those methods | 215 |
| General suites under `tests/e2e/General/` | 9 classes / 66 methods |
| Security suite (`tests/e2e/Security/`) | 1 class / 10 probes / 8 attack classes |
| Rust scenario manifests under `crates/fullboard/migration/scenarios/` | 163 (excluding `campaign.json`, which is the proof index) |
| Scenarios in those manifests | 3,197 |
| Manifests registered for test-ID attribution | 149 (124 HTTP + 25 realtime) |
| Registered scenarios | 3,063 (3,017 HTTP + 46 realtime) |
| Candidate-only manifests | 14 |
| Candidate-only scenarios | 134 |
| Campaign proof index entries (`scenarios/campaign.json`) | 79 (75 automated, 3 manual, 1 library) |
| Expected labelled checks recorded by the proof index | 974 (not a measured pass count) |
| Proof-named artifacts under `fixtures/` | 176 at snapshot (20 `.md`, 82 `.mjs`, 71 `.sql`, 1 `.rs`, 2 `.sh`); directory still growing |
| Substantive proof artifacts | 176 at snapshot |
| Services with at least one registered scenario | 29 |
| Services with proof artifacts and/or candidate manifests but no registered scenario | 7 |
| Services with neither a scenario nor a proof | **0** |

Service status distribution:

| Status | Services | Count |
|---|---|---:|
| Covered | Proxy, Users, Notifications, Tokens | 4 |
| Partial | Account, Advisor, Alerts, Avatars, Console, Databases, Functions, FunctionsSchedule, GraphQL, Locale, Messaging, Migrations, Organization, Presences, Project, Projects, Realtime, Reviews, Sites, Storage, TablesDB, Teams, Usage, VCSGitHub, Videos | 25 |
| Proof only | Health, Mqtt, ProjectWebhooks, VCSEntire, VCSGitea, VCSOrigin, Webhooks | 7 |
| Not covered | — | 0 |

### Delta from the 23:34Z snapshot

| Metric | Previous | Current | Delta |
|---|---:|---:|---:|
| Scenario manifests | 158 | 163 | +5 |
| Scenarios | 3,118 | 3,197 | +79 |
| Registered manifests | 149 (124 HTTP + 25 realtime) | 149 (124 HTTP + 25 realtime) | 0 |
| Registered scenarios | 3,063 | 3,063 | 0 |
| Candidate-only manifests | 9 | 14 | +5 |
| Candidate-only scenarios | 55 | 134 | +79 |
| Proof artifacts | 153 at snapshot | 176 at snapshot | +23 |
| Campaign proof index entries | — | 79 (75 automated) | new |
| Services with no scenario and no proof | 0 | 0 | 0 |

The five new manifests are candidate-only service suites: `health` (18), `mock-routes`
(10), `webhooks` (20), `embeddings` (11) and `storage-buckets` (15). They exercise the
real HTTP surface with success responses, expected error shapes, scope/guest refusals and
cross-project isolation; their seed sets are recorded in `scenarios/campaign.json`:

| Manifest | Scenarios | Seeds | Complementary proof |
|---|---:|---|---|
| `health.json` | 18 | `project-keys-{projects,teams,users}.jsonl` for the two console-owner aggregates | `health-proof.mjs` |
| `mock-routes.json` | 10 | none | `mock-routes-proof.mjs`, `oauth2-mock.json` |
| `webhooks.json` | 20 | `project-keys-{projects,teams,users}.jsonl` for the admin key bootstrap | `webhooks-proof.mjs` |
| `embeddings.json` | 11 | `project-keys-{projects,teams,users}.jsonl` for the admin key bootstrap | `embeddings-proof.mjs` |
| `storage-buckets.json` | 15 | `storage-acl-{projects,buckets}.jsonl` | `storage-acl-proof.mjs`, `storage-pagination-proof.mjs` |

The remaining 5 scenarios in that delta came from scenario refreshes already present in the
tree when this snapshot was taken.

## 1. Reference suite inventory

### 1.1 Services

Counts are unique test-method names per directory; shared traits (`DatabasesBase`,
`TransactionsBase`, `MessagingBase`, `KeysBase`, etc.) are counted once per directory and may
be used by more than one concrete suite class. Files with zero own methods but a `use {Trait}`
still run the trait's tests; the class is listed. Method names stay in the files; §4 and §5
cite the methods that establish each gap rather than reproducing all 2,973 names.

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
| Abuse | `tests/e2e/General/AbuseTest.php` | 41 | `abuse-proof.mjs`, `abuse-writes-proof.mjs` (candidate) |
| Admin mode origin | `tests/e2e/General/AdminModeOriginTest.php` | 1 | `console-admin-access-proof.mjs`; `http-origins.json` |
| Compression | `tests/e2e/General/CompressionTest.php` | 3 | `storage-compression-proof.mjs` (different layer: storage file compression) |
| HTTP | `tests/e2e/General/HTTPTest.php` | 11 | `http-core-proof.mjs`, `origin-proof.mjs`; `http-origins.json`, `site-static.json` |
| Hooks | `tests/e2e/General/HooksTest.php` | 2 | none dedicated |
| Key origin | `tests/e2e/General/KeyOriginTest.php` | 1 | `access-proof.mjs`, `origin-proof.mjs`; `http-origins.json` |
| Ping | `tests/e2e/General/PingTest.php` | 1 | none dedicated |
| Reason | `tests/e2e/General/ReasonTest.php` | 1 | `http-core-proof.mjs` |
| Worker concurrency | `tests/e2e/General/WorkerConcurrencyTest.php` | 5 | none dedicated |

### 1.3 Security suite

`tests/e2e/Security/SecurityProbeTest.php` runs 10 probes over the live `/v1` route catalog with
attack classes under `tests/e2e/Security/Attack/` (`ConsoleRole`, `CrossTenant`, `GuestAccess`,
`HeaderSpoof`, `Idor`, `ScopeLeastPrivilege`, `SensitiveFields`, `SsrfUrl`). The baseline is
`tests/e2e/Security/baseline.json`. No parity manifest models this cross-route attack matrix;
individual scenarios cover some of the same properties (cross-tenant keys, guest denial, scope
checks, impersonation refusals, storage ACLs), but not the catalog-wide sweep. `abuse-proof.mjs`
covers the rate-limit matrix separately.

## 2. Rust parity artifact inventory

### 2.1 Registration

`parity_http.rs` registers 124 manifests (3,017 scenarios). `parity_realtime.rs` registers 25
manifests (46 scenarios). Fourteen manifests are **not** registered:

| Manifest | Scenarios | Kind | Covered by |
|---|---:|---|---|
| `scenarios/database-spatial.json` | 28 | candidate HTTP | `fixtures/database-spatial-proof.sql` |
| `scenarios/health.json` | 18 | candidate HTTP | `fixtures/health-proof.mjs` |
| `scenarios/mock-routes.json` | 10 | candidate HTTP | `fixtures/mock-routes-proof.mjs` |
| `scenarios/webhooks.json` | 20 | candidate HTTP | `fixtures/webhooks-proof.mjs` |
| `scenarios/embeddings.json` | 11 | candidate HTTP | `fixtures/embeddings-proof.mjs` |
| `scenarios/storage-buckets.json` | 15 | candidate HTTP | `fixtures/storage-acl-proof.mjs`, `fixtures/storage-pagination-proof.mjs` |
| `scenarios/storage-compression.json` | 3 | candidate HTTP | `fixtures/storage-compression-proof.mjs` |
| `scenarios/realtime-admin-impersonation-proof.json` | 3 | candidate realtime | `realtime-proof` command + `fixtures/realtime-admin-proof.md` |
| `scenarios/realtime-relationship-peer-events.json` | 1 | candidate realtime | no dedicated proof; `realtime-edges-proof.mjs` covers adjacent peer events |
| `scenarios/realtime-console-tail-proof.json` | 3 | candidate realtime | `fixtures/realtime-edges-proof.mjs` (refusals) |
| `scenarios/realtime-frame-limits-proof.json` | 3 | candidate realtime | `fixtures/realtime-edges-proof.mjs` |
| `scenarios/realtime-minimum-factors-proof.json` | 3 | candidate realtime | `fixtures/realtime-edges-proof.mjs` |
| `scenarios/realtime-presence-release-proof.json` | 2 | candidate realtime | `fixtures/realtime-edges-proof.mjs` |
| `scenarios/realtime-subscription-limits-proof.json` | 9 | candidate realtime | `fixtures/realtime-edges-proof.mjs` |

The full 163-manifest inventory is in Appendix A. Proof artifacts are grouped in Appendix B.
The five `realtime-*-proof.json` files are candidate manifests named like proofs; they are not
in the realtime registry. The existing `fixtures/realtime-edges-proof.mjs` covers the same
behaviours directly against a Worker. The five service manifests are candidate-only because
`parity_http.rs` is a Rust source file; the campaign runs them with
`fullboard-migration parity-http` like any other manifest.

### 2.2 Campaign index and how to run

`scenarios/campaign.json` is the local campaign index, not a parity manifest. For every
runnable fixture under `fixtures/` it records the execution mode, the bundle/D1/binary/Wrangler
prerequisites, the expected number of labelled checks and the manifests the fixture complements.
The runner validates the index against its executable inventory on every dry run.

```sh
# Planned counts, prerequisites, exact commands; creates no state and runs nothing.
bash crates/fullboard/migration/run-local-campaign.sh --dry-run

# Run the automated proofs with a built Worker bundle. Missing prerequisites are
# recorded as `skipped` with the reason, and the rest of the campaign continues.
bash crates/fullboard/migration/run-local-campaign.sh \
  crates/fullboard/worker/build /tmp/fullboard-campaign --keep-going

# One proof by filename or unique stem.
bash crates/fullboard/migration/run-local-campaign.sh \
  crates/fullboard/worker/build /tmp/fullboard-campaign --only health-proof

# A candidate parity manifest needs two isolated loopback endpoints.
target/debug/fullboard-migration parity-http \
  http://127.0.0.1:8080 http://127.0.0.1:8081 \
  crates/fullboard/migration/scenarios/health.json
```

The 2026-11-25 dry run reports 163 parity manifests (149 registered, 14 candidate-only),
3,197 scenarios (3,063 registered), 79 campaign proof entries (75 automated) and 974 expected
labelled checks. Those are planned counts; the campaign has not been executed in this audit.

### 2.3 Proof programs added or refreshed in this snapshot

These are runnable proofs, not manifests. In addition, nine service scenarios are now
registered (Alerts, Avatars, Migrations jobs, Notifications, Reviews/reports, Usage, VCS
installations, Videos and file Tokens); their notes in §3 state the residual gaps. Unless a
recorded result is cited, proofs are
**candidate and unrun** in this audit:

| Proof | Area | What it checks |
|---|---|---|
| `fixtures/avatars-proof.mjs` | `/v1/avatars/*`, photo/team photo | bundled art, initials, QR, favicon, screenshot, R2+D1 photo lifecycle, project session/key/admin auth, cross-project denial, SSRF/redirect/rate limit/SVG CSP |
| `fixtures/object-keys-proof.mjs` | Avatars/Storage object keys | project-namespaced R2 keys, legacy `_photos/...` read, cross-project delete isolation |
| `fixtures/webhooks-proof.mjs` | `/v1/webhooks`, `/v1/projects/:id/webhooks` | CRUD, sealed secrets, signed delivery, rotation, retry/pause, redirect/transport failure, project-mutation event, cross-project isolation, retention, delete cascade |
| `fixtures/videos-api-proof.mjs` | `/v1/videos/*` | CRUD, renditions, playback gates, HLS/DASH imported and generated manifests, captions, timeline artifacts, cascade delete |
| `fixtures/migrations-api-proof.mjs` | `/v1/migrations/*` | JSON/CSV import/export, pagination, ownership/isolation, scopes, external-provider 501, idempotence/skip, resume, encrypted round-trip, size bound, scheduler claim |
| `fixtures/migrations-replay-proof.mjs` | D1 migration replay | every migration applies in order, one transaction per file, duplicate-table regression |
| `fixtures/reviews-proof.mjs` | Reviews + Advisor reports | repository CRUD/strength, review lifecycle/events/usage/findings/learnings, pagination, isolation, `/v1/reports` + insights, cascade delete |
| `fixtures/notifications-usage-proof.mjs` | Notifications + Usage | notification list/get/read/ownership/cursor/total cap, logo token, usage events/gauges/producers/empty series/scope |
| `fixtures/vcs-proof.mjs` | VCS (GitHub/Gitea/GitLab/Bitbucket, Entire) | installations, cross-project denial, namespaces, repositories/branches/contents, detection, external-deployment PATCH, webhook signatures, dedupe, cross-project isolation, PKCE/receipt atomicity |
| `fixtures/s3-gateway-proof.mjs` | S3 gateway | SigV4 single PUT/GET/HEAD/DELETE, copy, ranges, error XML; multipart/folder markers remain 501 |
| `fixtures/alerts-proof.mjs` | `/v1/alerts`, `/v1/monitors` | monitor/alert reads, search/pagination/cursor, usage + probe monitor CRUD, audit, ack transition, resolved refusal, usage aggregation |
| `fixtures/mock-routes-proof.mjs` | `/v1/mock/*` | test key, GitHub installation callback, locale probe, malformed avatar fixtures |
| `fixtures/health-proof.mjs` | `/v1/health/*` | time, cache, pubsub, certificate, antivirus (disabled path), usage, stats, storage/local, queue/videos, queue/failed, geo |
| `fixtures/http-core-proof.mjs` | HTTP core | error shape, unknown route, method mismatch, preflight, CORS on error, malformed/oversized body, ranges, HEAD |
| `fixtures/origin-proof.mjs` | CORS/origins | web/Android/Apple/Flutter/React Native platforms, schemes, loopback, console/admin, proxy wildcards, punycode, malformed authorities |
| `fixtures/presences-mqtt-proof.mjs` | Presences + MQTT | presence CRUD/expiry/audience/lease, MQTT connect, QoS 0/1, replay, quotas, cross-project denial, revocation, publish policy |
| `fixtures/worker-scheduler-proof.mjs` | Cron/scheduler | session/token/transaction/export expiry, staging cleanup, orphan R2 GC, outbox retention, certificate reporting, idempotent re-run |
| `fixtures/storage-acl-proof.mjs` | Storage ACL | bucket any/users/user/team/role matrices, file ACL/list/mutation, cross-project denial |
| `fixtures/storage-encryption-proof.mjs` | Storage encryption | AES-GCM segmented envelope, ranges, push, multipart, compression+encryption, policy change, placeholder-key rejection |
| `fixtures/storage-compression-proof.mjs` | Storage compression | gzip sizes/signature, range/push, preview, multipart, zstd 501, antivirus disabled, size accounting |
| `fixtures/storage-pagination-proof.mjs` | Storage lists | bucket/file pagination, search, total and tie-break behaviour |
| `fixtures/storage-tokens-proof.mjs` | `/v1/tokens` | create/read/list/update/access, wrong tenant denial, expiry, revocation, legacy signature, secret never persisted |
| `fixtures/services-proof.mjs` | Importers | users, webhooks, videos, migrations, reviews, notifications, usage, alerts, schedules, avatars, VCS rows, sequences, idempotence, FK rejection, sealed secrets |
| `fixtures/record-relations-proof.mjs` | Relation importer | two-way/one-way `manyToMany`, scalar relations, canonical junction rows from JSONL imports |
| `fixtures/relation-integrity-proof.mjs` | Relation table | `STRICT` table, eight-column PK, project/collection/record FKs, cascade, parent/child indexes |
| `fixtures/project-scoped-ids-proof.mjs` | Project-scoped IDs | key/platform uniqueness moves to `(project_id, id)`; cross-project ID reuse |
| `fixtures/outbox-autoincrement-proof.mjs` | Outbox IDs | `AUTOINCREMENT` rebuild preserves ids and does not reuse them after pruning |
| `fixtures/cleanup-indexes-proof.mjs` | Cleanup indexes | index shape/predicates and no duplicate access paths |
| `fixtures/compat-proof.sh` / `.rs` | Response compatibility | `X-Appwrite-Response-Format` V16/V27/V30, absent/newer/unknown header, unit-test matrix |
| `fixtures/project-transfers-proof.mjs` | Project transfers | `project-transfers-sql` row mapping, idempotent re-import, FK/plaintext refusal, sealed envelope, claim timestamps |
| `fixtures/teams-lifecycle-proof.mjs` | Teams | CRUD, prefs, membership, invitation, privacy, console owner protection, concurrent owner removal |
| `fixtures/impersonation-proof.mjs` | Users/Account impersonation | `X-Appwrite-Impersonate-User-Id/Email/Phone`, account reads, project roles, read-only account writes, unknown/foreign selectors |
| `fixtures/users-admin-proof.mjs` | Users admin | CRUD, labels/prefs/status, hashed password algorithms, password history, contact updates, blocked/MFA, admin MFA/passkeys, impersonation, sessions/targets/tokens/identities, cascades |
| `fixtures/passkey-device-proof.mjs` | Passkeys/devices | WebAuthn registration/assertion, challenge single-use, wrong origin/RP/counter, passkey CRUD, device rotation/switch/revocation |
| `fixtures/account-flow-proof.mjs` | Account lifecycle | sessions, recovery, phone OTP, MFA authenticator/recovery/challenge, OAuth verified-email linking and unverified revocation |
| `fixtures/session-lifecycle-proof.mjs` | Sessions | creation/use across cookies and headers, cookie attributes, rotation, expiry, revocation |
| `fixtures/abuse-proof.mjs`, `fixtures/abuse-writes-proof.mjs` | Abuse/rate limits | per-IP/project/user limits, lockout/release/rollover, key exemption, GraphQL window, 429 headers, shared write counter |
| `fixtures/access-proof.mjs` | Keys/scopes/JWT | key lifecycle, scope/project denial, service gate, scope catalogue, ephemeral keys, session/JWT invalidation |
| `fixtures/config-coverage-proof.mjs` | Config catalogues | reference `app/config` vs generated/mirrored Worker artefacts |
| `fixtures/project-platform-proof.mjs` | Project platforms | web/Android/Apple/Linux/Windows platform matrices and legacy aliases |
| `fixtures/compute-execution-proof.mjs` | Compute | function/site deployment and execution paths, headers/JWT, sync/async, logs |
| `fixtures/compute-deployment-index-proof.mjs` | Compute indexes | deployment list/delete planner uses the per-resource index |
| `fixtures/static-sites-proof.mjs` | Static sites | custom-domain/preview serving, clean URLs, SPA/404 fallback, HEAD/ranges/conditionals, traversal refusal |
| `fixtures/runtimes-proof.mjs` | Runtimes/specs | function runtimes, site frameworks, specifications, pinned catalogue shape |
| `fixtures/graphql-proof.mjs` | GraphQL | introspection, variables/fragments/aliases/directives, partial errors, 204/file passthrough, batching, auth, isolation |
| `fixtures/database-query-operators-proof.mjs` | Records | `search`/`notSearch`, spatial operators, fulltext index maintenance |
| `fixtures/database-relation-join-proof.mjs` | Records joins | `join`/`innerJoin` existence filter, joined-row ACL, API-key bypass |
| `fixtures/record-search-index-proof.mjs` | Records search | fulltext index maintenance across writes and deletes |
| `fixtures/database-pagination-proof.mjs` | Records pagination | document-form cursors, missing-cursor 400, `$sequence` tie-break, catalog search |
| `fixtures/database-bulk-concurrency-proof.mjs` | Bulk writes | filtered bulk-update snapshot guard and retry semantics |
| `fixtures/database-relation-integrity-proof.mjs` | Relation writes | relation-row integrity under create/update/delete paths |
| `fixtures/database-aggregate-vector-proof.mjs` | Aggregates/vectors | aggregate, distinct and VectorsDB cosine/euclidean ordering; bad dimension 400 |
| `fixtures/database-transaction-lifecycle-proof.mjs` | Transactions | create/read/list/delete, staged journal, ordering, commit/rollback, expiry, limits, isolation, encryption |
| `fixtures/catalog-schema-proof.mjs` | Databases catalog | database/collection/attribute/index writes for Legacy, TablesDB, DocumentsDB, VectorsDB |
| `fixtures/embeddings-proof.mjs` | Embeddings | `/v1/embeddings/text` batch, model, vector length, empty input, provider failure |
| `fixtures/operations-proof.mjs` | Ops CLI | queue counts/retry, maintenance, gauges, usage, vars/doctor secret redaction |

The pre-existing proof set (storage upload policy, messaging dispatch/providers, database
transaction/relationship SQL, OAuth2 SQL, native build, deployment upload, console admin,
GraphQL, Worker scheduler, etc.) remains in Appendix B.

## 3. Coverage by service

Legend: **Covered** = primary API surface has registered scenarios and no significant suite
area is unrepresented; **Partial** = registered scenarios exist but a significant suite area
has no registered scenario or is behaviourally degraded; **Proof only** = no registered
scenario, only proof artifacts; **Not covered** = neither. The Reference column names one
representative test file; the class/method counts cover the whole service directory. Scenario
counts attribute a scenario to a service by its `/v1/<service>/` path; transport, mock,
static-site and query-string-only paths are not a partition of the 3,025 total. Proof names
omit the `-proof.mjs`/`.sql`/`.md` suffix. A proof named in the table is candidate/unrun
unless Appendix B marks its area `recorded`.

| Service | Status | Reference | Scenarios (total / registered) | Proof artifacts | Note |
|---|---|---|---|---|---|
| Account | Partial | `tests/e2e/Services/Account/AccountCustomClientTest.php` — 6 / 197 | 436 / 436 | `account-flow`, `session-lifecycle`, `passkey-device`, `access` | MFA (`account-mfa`, 22) and session invalidation (`account-session-invalidation`, 25) are now registered. OAuth verified-email linking/revocation and abuse limits are proof-only. |
| Advisor | Partial | `tests/e2e/Services/Advisor/AdvisorCustomServerTest.php` — 1 / 8 | 4 / 4 | `reviews` | `reviews-reports` covers report list/get/insights (4 scenarios); the full report/type matrix is proof-only. |
| Alerts | Partial | `tests/e2e/Services/Alerts/EvaluationCustomServerTest.php` — 3 / 29 | 12 / 12 | `alerts` | `alerts-monitors` covers alert list/get/ack/unack/refusals plus monitor read and usage create (12); full monitor CRUD is proof-only. |
| Avatars | Partial | `tests/e2e/Services/Avatars/AvatarsBase.php` — 3 / 35 | 10 / 10 | `avatars`, `object-keys` | `avatars` covers browser/flag/initials/QR/team photo and the user-photo session guard (10); the rest of the generated/photo matrix is proof-only. |
| Console | Partial | `tests/e2e/Services/Console/ConsoleConsoleClientTest.php` — 4 / 7 | 8 / 8 | `console-admin`, `console-admin-access`, `console-key` | Bootstrap variables/scopes/providers/redirects registered; admin access and console keys proofed. Admin-mode termination lifecycle has no scenario. |
| Databases | Partial | `tests/e2e/Services/Databases/DatabasesBase.php` — 40 / 462 | 774 / 768 (11 candidate) | 56 DB/record proofs incl. `catalog-schema`, `database-query-operators`, `database-relation-join`, `record-search-index`, `database-pagination`, `database-bulk-concurrency`, `database-relation-integrity`, `database-aggregate-vector`, `database-transaction-lifecycle`, `embeddings` | Records, transactions, relationships, schema, cache and encryption are strong. Inner joins, aggregates and vector similarity are proofed; left/outer joins, joined projection, `Query.regex`, `orderRandom` and `groupByTimeBucket` remain 501; `database-spatial` and the 11-scenario `embeddings.json` are candidate-only. |
| Functions | Partial | `tests/e2e/Services/Functions/FunctionsCustomServerTest.php` — 3 / 95 | 116 / 116 | `compute-execution`, `runtimes`, `deployment-upload`, `native-build`, `native-build-cleanup` | CRUD, deployments, uploads, variables, sync/async, recurring, events registered. Templates are now routed; retention and reserved-header/JWT matrices are proof/partial. |
| FunctionsSchedule | Partial | `tests/e2e/Services/FunctionsSchedule/FunctionsScheduleTest.php` — 1 / 10 | 4 / 4 | `worker-scheduler` | `function-recurring` proves dispatch of a configured schedule. `/projects/:id/schedules` CRUD and consumption are still unproven. |
| GraphQL | Partial | `tests/e2e/Services/GraphQL/AccountTest.php` — 24 / 304 | 48 / 48 | `graphql` | 48 scenarios against 304 reference methods; the adapter proof covers transport/errors. No route-wide field matrix. |
| Health | Proof only | `tests/e2e/Services/Health/HTTPTest.php` — 9 / 10 | 0 (18 candidate) | `health` | `health.json` (18) now exercises every probe, both aggregate auth paths and two failure cases; it is candidate-only. Time/cache/pubsub/certificate/queue/geo/usage/stats/storage-local are proofed; antivirus is only the disabled path. |
| Locale | Partial | `tests/e2e/Services/Locale/LocaleBase.php` — 3 / 11 | 33 / 33 | — | All scenarios use `/v1/locale/countries` for origin/project tests. Continents, currencies, languages, phones, fallback and client IP are unrepresented. |
| Messaging | Partial | `tests/e2e/Services/Messaging/MessagingBase.php` — 3 / 64 | 118 / 118 | `messaging-providers`, `messaging-dispatch`, `messaging-delivery-hardening`, `messaging-target-sequence` | Provider/topic/target/message CRUD registered; provider delivery and MQTT fan-out are proof-only. Network email/SMS/APNs send is absent. |
| Migrations | Partial | `tests/e2e/Services/Migrations/MigrationsBase.php` — 1 / 90 | 11 / 11 | `migrations-api`, `migrations-replay` | `migrations-jobs` covers job list/get/retry/delete/errors (11); import/export, idempotence/skip, resume and replay remain proof-only. |
| Mqtt | Proof only | `tests/e2e/Services/Mqtt/MqttServerTest.php` — 1 / 48 | 0 | `presences-mqtt` | Transport, QoS 0/1, replay, quotas, cross-project denial, session revocation and publish policy proofed. Blocked/deleted users and push campaigns are not. |
| Notifications | Covered | `tests/e2e/Services/Notifications/NotificationsBase.php` — 2 / 11 | 10 / 10 | `notifications-usage` | `notifications` covers list/unread/mark-read/repeat/errors/ownership/cross-project/guest (10). The logo token is proof-only. |
| Organization | Partial | `tests/e2e/Services/Organization/KeysBase.php` — 6 / 67 | 43 / 43 | — | Directory (16), organization keys (9) and transfers (18) are registered. Ephemeral-key breadth and scope narrowing remain unproven. |
| Presences | Partial | `tests/e2e/Services/Presences/PresenceBase.php` — 5 / 38 | 11 / 11 | `presences-mqtt` | HTTP CRUD registered; expiry, permission audience, realtime lease and disconnect/session-revocation release are proof-only. |
| Project | Partial | `tests/e2e/Services/Project/PoliciesBase.php` — 52 / 612 | 221 / 221 | `project-platform`, `config-coverage` | Policies/platforms/keys/OAuth2/controls/prefs/variables registered. SMTP, LDAP, email templates, video profiles and stages have routes but no parity scenario/proof; SMTP/LDAP tests return 501. |
| ProjectWebhooks | Proof only | `tests/e2e/Services/ProjectWebhooks/WebhooksBase.php` — 2 / 57 | 0 | `webhooks` | Signed delivery, rotation, retry/pause, aliases, cross-project isolation and one project-mutation event are proofed. Cross-service event emission (databases/storage/teams/accounts/functions/sites) is not. |
| Projects | Partial | `tests/e2e/Services/Projects/ProjectsConsoleClientTest.php` — 4 / 73 | 28 / 28 | `catalog-projects`, `project-platform` | Directory/create/rename/delete registered. Project transfer, multi-DB deletion and pending-import cleanup remain absent. |
| Proxy | Covered | `tests/e2e/Services/Proxy/ProxyBase.php` — 2 / 25 | 50 / 50 | `proxy-edge` command | Rule lifecycle, verification and redirect/site/function/API rules covered. Residual: VCS-rule creation, apex/orphan-delete and same-data verification timestamp edges. |
| Realtime | Partial | `tests/e2e/Services/Realtime/RealtimeCustomClientTest.php` — 6 / 105 | 70 / 46 | `realtime-edges`, `realtime-admin` | 46 registered scenarios cover handshake/auth/revocation, subscribe/merge/unsubscribe, filters, permissions, presences, records/transactions, connection limits, guest policy and URL/channel limits. 24 candidate scenarios and the edges proof cover min factors, frame limits, subscription validation, presence release and tail refusals. Console tail is still refused. |
| Reviews | Partial | `tests/e2e/Services/Reviews/ReviewsConsoleClientTest.php` — 1 / 11 | 9 / 9 | `reviews` | `reviews-reports` covers review list/get/events/learnings and repository list (9); repository create/update/strength/installation and the full lifecycle are proof-only. External repository token is 501. |
| Sites | Partial | `tests/e2e/Services/Sites/SitesCustomServerTest.php` — 3 / 84 | 48 / 48 | `static-sites`, `compute-execution` | CRUD, catalog/framework/specs, deployments, downloads, duplicates, cancellation, native builds and logs registered. Templates are routed; screenshots, SSR streaming, adapter detection/mismatch and retention are absent. |
| Storage | Partial | `tests/e2e/Services/Storage/StorageBase.php` — 4 / 90 | 52 / 49 (15 candidate) | `storage-acl`, `storage-compression`, `storage-encryption`, `storage-pagination`, `storage-tokens`, `storage-upload-policy`, `s3-gateway`, `object-keys` | ACL (30) and the videos source upload (1) are registered. Upload policy, encryption, compression, pagination, tokens, object keys and the simple S3 gateway are proofed. `storage-buckets.json` (15) adds candidate bucket CRUD, validation, delete and project-scoped isolation. Previews/cache, chunked/multipart ordering, antivirus and S3 multipart/copy/folder markers remain open. |
| TablesDB | Partial | `tests/e2e/Services/TablesDB/DatabasesStringTypesTest.php` — 13 / 32 | 800 / 778 | Shared DB/record proofs incl. `database-relation-permissions`, `database-relation-join` | Tables/rows/relationships/cascades/transactions covered; relation permissions are now registered (13). The dedicated string/numeric type suite is unrepresented; the spatial manifest is candidate-only, though the spatial operators are proofed. |
| Teams | Partial | `tests/e2e/Services/Teams/TeamsBase.php` — 3 / 44 | 22 / 22 | `teams-lifecycle` | CRUD, memberships, invitations, prefs, role changes, storage ACL and the team-photo alias (from `avatars`) are registered. Privacy defaults, concurrent last-owner removal, pending-owner counting and organization-header isolation are proof-only. |
| Tokens | Covered | `tests/e2e/Services/Tokens/TokensBase.php` — 3 / 12 | 11 / 11 | `storage-tokens` | `storage-file-tokens` (10) plus one `storage-acl` token path cover list/get/create/update/delete/expiry/errors; the proof adds revocation and secret non-persistence. |
| Usage | Partial | `tests/e2e/Services/Usage/UsageCustomServerTest.php` — 2 / 17 | 7 / 7 | `notifications-usage` | `usage` covers events/gauges/isolation/scope/invalid dates (7); producers, empty series and the full metric catalogue remain proof-only. Metrics with no local source return an empty series. |
| Users | Covered | `tests/e2e/Services/Users/UsersBase.php` — 2 / 73 | 67 / 67 | `users-admin`, `impersonation`, `users-alerts-unsubscribed` | CRUD, targets, identities, sessions, tokens, labels, prefs, password changes and impersonation are registered. Password-hash variants, MFA challenge listing and admin passkey/MFA operations are proof-only. |
| VCSEntire | Proof only | `tests/e2e/Services/VCSEntire/VCSEntireConsoleClientTest.php` — 1 / 8 | 0 | `vcs` | Entire token/receipt/Installation flow proofed; no manifest. |
| VCSGitHub | Partial | `tests/e2e/Services/VCSGitHub/VCSGitHubConsoleClientTest.php` — 3 / 22 | 8 / 8 | `vcs` | `vcs-installations` covers installation list/get/delete/errors (8); repositories/branches/contents/detection/webhooks and external deployments are proof-only. |
| VCSGitea | Proof only | `tests/e2e/Services/VCSGitea/VCSGiteaConsoleClientTest.php` — 1 / 34 | 0 | `vcs` | Same proof covers Gitea signature and repository pagination; no manifest. |
| VCSOrigin | Proof only | `tests/e2e/Services/VCSOrigin/VCSOriginConsoleClientTest.php` — 1 / 5 | 0 | `vcs` | Authorize/PKCE/receipt hardening and redirect token hygiene proofed; no manifest. |
| Videos | Partial | `tests/e2e/Services/Videos/VideosCustomServerTest.php` — 2 / 108 | 10 / 10 | `videos-api` | `videos` covers list/get/update/create/delete and source upload (10); renditions, captions, playback, HLS/DASH and timeline remain proof-only. No transcoder; renditions stay pending. |
| Webhooks | Proof only | `tests/e2e/Services/Webhooks/WebhooksBase.php` — 2 / 75 | 0 (20 candidate) | `webhooks` | `webhooks.json` (20) now exercises CRUD, secret rotation, masking, aliases, scope/guest/tenant refusals and delete; it is candidate-only. Lifecycle, signed delivery, retry/pause, failure accounting, delete cascade, isolation and retention proofed. Filter/cursor/TLS/basic-auth variants beyond the proof remain. |

## 4. Uncovered and partial detail

### 4.1 Partial services

**Account.** Covered: account CRUD, email/phone/password sessions, OTP/magic URL, recovery,
verification, devices, identities, passkeys, OAuth2 start/callback/token, JWT/refresh,
lifecycle block/delete. `account-mfa.json` (22) now registers authenticator creation/deletion,
factors, recovery codes, challenge creation/verification, replay refusal, policy interaction
and foreign-project denial. `account-session-invalidation.json` (25) registers password and
recovery invalidation across sessions, JWTs and MFA challenges. Still proof-only: the OAuth
verified-email linking / unverified-credential revocation transitions (`account-flow-proof.mjs`)
and the abuse matrix (`abuse-proof.mjs`, `abuse-writes-proof.mjs`).

**Advisor.** `reviews-reports.json` registers report list/get, report insights list/get and
missing/cross-project/read-only refusals (4). The full report type/target matrix and report
delete cascade remain proof-only (`reviews-proof.mjs`).

**Alerts.** `alerts-monitors.json` registers alert list/get, acknowledge/unacknowledge,
resolved-alert refusal, missing/cross-project/read-only denial, monitor read and usage-monitor
create validation (12). The full monitor create/update/delete matrix, audit rows and usage
aggregation remain proof-only (`alerts-proof.mjs`).

**Avatars.** `avatars.json` registers browser/flag/initials/QR generation, team-photo
update/get/alias/delete, invalid-file and cross-project denial, and the user-photo session guard
(10). The rest of the generated set (credit card, favicon, image, screenshot) and the full user
photo lifecycle remain proof-only (`avatars-proof.mjs`, `object-keys-proof.mjs`).

**Console.** `console-bootstrap.json` covers variables, provider/scope catalogues, redirects and
domain availability. `console-admin-proof.mjs` covers signup/login, organization project read,
alert unsubscribe and redirect loop guard; `console-admin-access-proof.mjs` covers admin-mode
project access and denial; `console-key-proof.mjs` covers console project keys. The E2E
admin-mode lifecycle in `tests/e2e/Services/Console/ModeTest.php` (termination on access loss,
role change, organization deletion, reauth) has no scenario.

**Databases.** Registered manifests are strong on records, transactions, relationships,
cascades, schema deletion, list cache, relation permissions and encryption. No registered
scenario covers join, aggregate or dotted-path queries
(`tests/e2e/Services/Databases/Queries/JoinPermissions.php`, `JoinCombos.php`,
`JoinTypes.php`, `JoinProjection.php`, `StatisticalAggregates.php`, `DottedPaths.php`) or the
dedicated string/numeric type suites. The query compiler now supports `join`/`innerJoin`
existence filters (with the joined row's ACL) and `count`/`countDistinct`/`sum`/`avg`/`min`/`max`
with `groupBy`/`having` for record lists; `database-relation-join-proof.mjs` covers the inner
join ACL path. Left/outer/cross joins, joined projection, `Query.regex`, `orderRandom`,
`groupByTimeBucket` and aggregate-with-relation shapes still return 501.
Embeddings now have a proof (`embeddings-proof.mjs`). Spatial operators are implemented and
covered by `database-query-operators-proof.mjs`; the 28-scenario `database-spatial.json` still
is not registered. `database-query-operators-proof.mjs` also covers `search`/`notSearch`.

**Functions.** CRUD, deployments, uploads/downloads/duplicates, cancellation, variables,
sync/async executions, recurring dispatch and events are registered. Function and site template
catalog routes are now dispatched (`project/compute/templates.rs`), and template/VCS deployment
routes exist (`project/compute/remote.rs`); there is no parity scenario or dedicated proof for
them. `compute-execution-proof.mjs` covers execution/header/JWT behaviour. Deployment retention
and screenshot capture remain absent.

**FunctionsSchedule.** `function-recurring.json` proves dispatch of an already-configured
schedule. The schedule CRUD surface (`/projects/:id/schedules`) and the consumer that should
fire scheduled executions/messages have no scenario and no dedicated proof;
`worker-scheduler-proof.mjs` covers maintenance jobs, and `services-proof.mjs` only imports
schedule rows. `final-gaps.md` records that schedules are never consumed.

**GraphQL.** 48 scenarios across `graphql.json`, account/project/proxy and query-string
variants, against 304 reference methods. `graphql-proof.mjs` covers introspection, variables,
fragments, aliases, directives, partial errors, batching limits, auth and isolation. Batch
content-type matrices and route-wide database/messaging/storage/teams/users fields remain
unrepresented.

**Migrations.** `migrations-jobs.json` registers job list/get, retry of a failed job, retry
conflict, delete, missing/cross-project/read-only denial and cursor errors (11). Import/export,
pagination, idempotence/skip, resume, encrypted round-trip and replay remain proof-only
(`migrations-api-proof.mjs`, `migrations-replay-proof.mjs`).

**Locale.** All 33 scenarios call `/v1/locale/countries`; they exist to test origins and project
headers. Continents, currencies, languages, countries-phones, total flags, fallback and client
IP are unrepresented.

**Messaging.** 118 scenarios cover provider CRUD (all provider types), topics/subscribers,
targets, message drafts/schedules/sends and message read/redaction. `messaging-providers-proof.mjs`
and `messaging-delivery-hardening-proof.mjs` cover provider readiness, secret masking and
hardening; `messaging-dispatch-proof.mjs` covers MQTT dispatch and recipient order. There is no
parity manifest for SMTP/FCM/APNs/Twilio/Bird network sends, and the worker has no network
delivery path.

**Notifications.** `notifications.json` covers owner list, unread filter, mark-read and repeat,
invalid read parameter, missing/foreign/cross-project/guest denial (10). The logo token and
total-cap/cursor edge cases are proof-only (`notifications-usage-proof.mjs`).

**Organization.** `catalog-projects.json` covers the project directory; `organization-keys.json`
(9) covers key create/list/get/update/delete, member denial and cross-organization denial;
`organization-transfers.json` (18) covers transfer create/list/get/secret/claim/replay/delete,
wrong-recipient and cross-organization denial. Ephemeral keys, the full 50-method key suite and
scope-narrowing breadth remain unproven.

**Presences.** 11 scenarios cover create/update/get/list/delete, duplicate-user semantics and
account-lifecycle cleanup. `presences-mqtt-proof.mjs` covers expiry, permission audience,
realtime-socket lease, disconnect release and session-revocation release; these are not parity
scenarios.

**Project.** 221 scenarios cover policies, platforms, project keys, OAuth2 providers,
service/auth/protocol controls, prefs, labels, variables and email-template reads/updates.
The current route tables also dispatch SMTP, LDAP and video profiles, but no scenario or
dedicated proof exists for those families. `project-platform-proof.mjs` covers platform
matrices; `config-coverage-proof.mjs` covers catalogues. SMTP and LDAP test routes return 501
because no SMTP/LDAP transport exists. Stages and the auth-method integration suites are also
absent.

**Projects.** 28 scenarios cover the project directory, creation with team, rename and
ACL-visible listing. Not covered: project transfer, multi-DB deletion
(`testDeleteProjectWithMultiDB`), pending imports
(`testDeleteProjectRemovesPendingImports`), project webhooks, SMTP and maintenance.

**Realtime.** 46 registered scenarios cover handshake/auth/revocation, subscribe/merge/
unsubscribe, filters, per-resource permissions, presences and record/transaction events, plus
`realtime-connection-limits` (1), `realtime-guest-policy` (4) and `realtime-limits` (2). The 24
candidate scenarios plus `realtime-edges-proof.mjs` cover subscription query validation, frame
limits, minimum factors, presence release and console-tail refusals. Not covered by a
registered scenario: the 15 query-with-message tests, tail authorization/termination, and the
admin impersonation edge manifest. The worker intentionally rejects `console.tail*`; this is a
remaining functional gap, not a missing test.

**Reviews.** `reviews-reports.json` registers review list/get, events, learnings and repository
list (9). Repository create/update/strength/installation, the full review lifecycle, findings
and `/v1/reports` delete cascade remain proof-only (`reviews-proof.mjs`). External repository
token is 501 and review chats are not stored.

**Sites.** 48 scenarios cover site CRUD, catalog/framework/specs, deployments, downloads,
duplicates, cancellation, native builds, logs and preview serving. `static-sites-proof.mjs`
covers custom-domain/preview resolution and `compute-execution-proof.mjs` covers execution.
Templates and template/VCS deployment routes exist but have no parity scenario; the screenshot
lifecycle (capture, move with project team, deletion, capture failure), SSR streaming, adapter
detection/mismatch and deployment retention are absent.

**Storage.** 49 registered storage scenarios: upload policy (9), storage ACL (29 storage
paths; the 30th ACL scenario creates a `/v1/tokens` file token), team-role reads (2), messaging
uploads (8) and the videos source upload (1). Proofs cover ACL matrices, encryption, gzip compression, pagination, tokens, object-key
namespacing, upload policy and the simple S3 gateway. Compression has an
unregistered 3-scenario manifest. No scenario for bucket CRUD, previews/cache, chunked/multipart
upload ordering/resume, antivirus quarantine, S3 multipart/signed copy/folder markers or the
full file-token CRUD surface. `zstd` and antivirus uploads return 501 by design.

**TablesDB.** 800 scenarios (778 registered) cover tables, rows, relationship columns,
relation permissions (13 new), cascades, transactions, list cache and schemas. The dedicated
type suite is not represented: `DatabasesStringTypesTest.php` (varchar/text/mediumtext/longtext)
and `DatabasesNumericTypesTest.php` (integer/bigint/unsigned) exercise type-specific column
creation, update, row defaults and deletion; no scenario path uses those column types.
`database-spatial.json` is candidate-only.

**Teams.** 22 scenarios cover create/get/list/update/delete, memberships, invitations, prefs,
role changes, storage ACL and the team-photo alias. `teams-lifecycle-proof.mjs` covers privacy defaults/writes,
console owner protection, pending-owner counting and concurrent last-owner removal. Those are
not registered scenarios, and the organization-header isolation matrix is still absent.

**Tokens.** 11 registered scenarios: `storage-acl` contributes the create/download/invalid
path, and `storage-file-tokens.json` adds list/get/create/update/delete, expiry-in-past refusal,
missing/cross-project/read-only denial and deleted-missing (10). `storage-tokens-proof.mjs` adds
revocation, legacy signature verification and secret non-persistence. Console variants are the
main residual.

**Usage.** `usage.json` registers events total/per-path, gauge storage, cross-project isolation,
scope refusal and invalid dates (7). The producer matrix, empty series and the full metric
catalogue remain proof-only (`notifications-usage-proof.mjs`).

**VCSGitHub.** `vcs-installations.json` registers installation list/get/delete, deleted/missing,
cross-project/read-only denial and invalid total (8). Repositories, branches, contents,
detection, webhooks and external deployments remain proof-only (`vcs-proof.mjs`). VCSEntire,
VCSGitea and VCSOrigin remain proof-only.

**Videos.** `videos.json` registers list/get/update, source upload, create validation, missing/
cross-project/read-only denial and delete/deleted-missing (10). Renditions, captions, playback,
HLS/DASH and timeline artifacts remain proof-only (`videos-api-proof.mjs`). No transcoder exists,
so generated renditions stay pending.

### 4.2 Proof-only services

- **Health** — `health-proof.mjs` covers the `/v1/health/*` route matrix. Anti-virus is only the
  disabled path; there is no positive quarantine proof.
- **Mqtt** — `presences-mqtt-proof.mjs` covers connect, cross-project denial, QoS 0/1, replay,
  quotas, revocation and publish policy. The 48-method reference suite also covers
  blocked/deleted users, keep-alive, user topics and push campaigns; those are not proofed.
- **ProjectWebhooks** — `webhooks-proof.mjs` covers delivery, aliases, rotation and one project
  mutation event. Per-service event emission across databases, storage, teams, accounts,
  functions and sites is still unproven.
- **VCSEntire** — `vcs-proof.mjs` covers the Entire token/receipt/installation flow; no manifest.
- **VCSGitea** — `vcs-proof.mjs` covers Gitea signature and repository pagination; no manifest.
- **VCSOrigin** — `vcs-proof.mjs` covers authorize/PKCE/receipt hardening and redirect token
  hygiene; no manifest.
- **Webhooks** — `webhooks-proof.mjs` covers lifecycle, signed delivery, rotation, retry/pause,
  failure accounting, delete cascade, aliases, isolation, retention and project-mutation events.

### 4.3 Genuinely missing surfaces

No reference service is now without either a scenario or a proof. The surfaces below have
**neither** a registered scenario nor a dedicated proof. Their Rust routes may exist; this is
an evidence gap, not an absence claim:

| Area | Surface | Current evidence |
|---|---|---|
| Project settings | SMTP update/test, LDAP update/test, video profiles, email-template writes, stages | Routes in `project/{smtp,ldap,videos,templates}.rs`; SMTP/LDAP tests return 501; no proof |
| Compute | Function/site template catalog and template/VCS deployment behaviour | Routes in `project/compute/templates.rs` and `remote.rs`; connected-repository template deployment returns 501; no parity scenario |
| Schedules | `/projects/:id/schedules` CRUD and consumption | `project/directory/schedules.rs`; `worker-scheduler` proves maintenance only; schedules are not consumed |
| Projects | Project transfer HTTP lifecycle, multi-DB deletion, pending-import cleanup | `project-transfers-proof.mjs` covers transfer import state; `project/directory/transfers.rs` HTTP flow is unproven |
| Sites | Screenshot capture/move/delete, SSR streaming, adapter detection/mismatch, retention | No screenshot service; deployment fields are preserved as imported |
| Storage | Chunked/multipart ordering and resume, antivirus quarantine, S3 multipart/signed copy/folder markers | S3 gateway proof covers simple PUT/GET/HEAD/DELETE/copy; multipart returns 501 |
| Realtime | Console tail authorization/termination, 15 query-with-message tests | `console.tail*` is refused; candidate tail manifest asserts refusal |
| Databases | Left/outer joins, joined projection, aggregate-with-relation shapes, `Query.regex`, `orderRandom`, `groupByTimeBucket` | Inner joins, spatial operators, aggregates and vector similarity are proofed; the remaining shapes return 501; the spatial manifest is candidate-only |
| Locale | Continents, currencies, languages, phones, fallback, client IP | Only `/v1/locale/countries` scenarios |
| GraphQL | Route-wide field matrix, batch/content-type matrix | 48 scenarios against 304 methods; adapter proof only |
| Account | OAuth verified-email linking / unverified-credential revocation | `account-flow-proof.mjs` only; no scenario |
| Users | Password hash variants, MFA challenge listing, admin passkey/MFA operations | `users-admin-proof.mjs` only; no scenario |
| Organization | Ephemeral keys and full scope-narrowing matrix | `organization-keys.json` covers 9 key scenarios |
| Teams | Organization-header isolation | `teams-lifecycle` proof does not cover it |

## 5. Risk-ranked gaps after the refresh

### 5.1 Previously ranked gaps with new evidence (closed or narrowed)

| Previous rank | Gap | Current evidence |
|---:|---|---|
| 1 | Impersonation authorization matrix | `users-impersonation.json` (11) + `impersonation-proof.mjs` |
| 2 | MFA authenticator/recovery/challenge lifecycle | `account-mfa.json` (22) + `account-flow-proof.mjs` |
| 3 | OAuth verified-email linking and unverified revocation | `account-flow-proof.mjs` (still proof-only) |
| 4 | Session invalidation across JWT, recovery and MFA | `account-session-invalidation.json` (25) + `account-flow-proof.mjs` |
| 5 | Realtime connection limits, guest policy, all-factor requirement | `realtime-connection-limits` (1), `realtime-guest-policy` (4), `realtime-minimum-factors-proof` (3, candidate) |
| 7 | Realtime subscription query semantics | `realtime-subscription-limits-proof.json` (9, candidate) + `realtime-edges-proof.mjs` |
| 8 | Abuse/rate-limit matrix | `abuse-proof.mjs` + `abuse-writes-proof.mjs` (still proof-only) |
| 9 | Storage bucket/file ACL matrix | `storage-acl.json` (30) + `storage-acl-proof.mjs` |
| 10 | Storage encryption at rest | `storage-encryption-proof.mjs` (still proof-only) |
| 14 | Webhook signed delivery, rotation, retry | `webhooks-proof.mjs` (still proof-only) |
| 15 | Project webhook event emission | `webhooks-proof.mjs` covers one project mutation; cross-service still open |
| 16 | Migration import idempotence/skip drift | `migrations-jobs.json` (11) + `migrations-api-proof.mjs` for import/idempotence; overwrite/orphan-column cleanup still open |
| 29 | Database join queries under permissions (inner equality) | `database-relation-join-proof.mjs`; left/outer joins and projection remain open |
| 17 | Organization API keys | `organization-keys.json` (9) |
| 18 | Organization transfers | `organization-transfers.json` (18) |
| 20 | Teams concurrent last-owner removal | `teams-lifecycle-proof.mjs` |
| 21 | Team membership privacy defaults/writes | `teams-lifecycle-proof.mjs` |
| 22 | VCS installation state/receipt forgery and cross-project authorization | `vcs-installations.json` (8) + `vcs-proof.mjs`; other providers proof-only |
| 23 | MQTT session isolation/revocation | `presences-mqtt-proof.mjs` (blocked/deleted users still open) |
| 24 | Notifications failure fan-out/read/logo token | `notifications.json` (10) + `notifications-usage-proof.mjs` |
| 25 | Usage metering series/attribution | `usage.json` (7) + `notifications-usage-proof.mjs` |
| 26 | Videos ACL/playback/rendition/delete | `videos.json` (10) + `videos-api-proof.mjs` (no transcoder) |
| 28 | Functions execution header/JWT rules | `compute-execution-proof.mjs`; retention still open |
| 30 | Console admin-mode access | `console-admin-access-proof.mjs`; termination lifecycle still open |
| — | Advisor report list/get/insights | `reviews-reports.json` (4) + `reviews-proof.mjs` |
| — | Alerts alert acknowledgement and monitor read/usage-create | `alerts-monitors.json` (12) + `alerts-proof.mjs` |
| — | Avatars generated/team-photo/user-photo guard | `avatars.json` (10) + `avatars-proof.mjs` |
| — | Reviews list/get/events/learnings/repositories list | `reviews-reports.json` (9) + `reviews-proof.mjs` |
| — | Tokens file-token CRUD | `storage-file-tokens.json` (10) + `storage-acl` (1) + `storage-tokens-proof.mjs` |

### 5.2 Remaining gaps ranked by risk

Risk categories: **A** auth/account takeover, **P** permissions/tenant isolation, **D** data loss
or corruption, **R** realtime, **B** billing/metering. Severity is the audit's judgement from the
reference assertions and the remaining evidence gap, not a measured defect.

| # | Remaining gap | Risk | Reference evidence | Why it remains |
|---:|---|---|---|---|
| 1 | Realtime console tail authorization and termination | R / P / High | `tests/e2e/Services/Realtime/RealtimeConsoleTailTest.php` (5 tests) | `console.tail*` is rejected by policy; the candidate manifest asserts refusal, not implementation |
| 2 | Realtime query-with-message matrix (invalid query, limits, per-message filters) | R / High | `RealtimeCustomClientQueryTestWithMessage.php` (15 methods), `RealtimeCustomClientQueryTest.php` (2) | Candidate `realtime-subscription-limits-proof.json`; no registered scenario |
| 3 | Abuse/rate-limit matrix for auth, recovery, storage, databases and GraphQL | A / High | `tests/e2e/General/AbuseTest.php` (41 methods) | `abuse-proof.mjs`/`abuse-writes-proof.mjs` only; no parity manifest |
| 4 | Storage multipart/chunked ordering, resume and short-total rejection | D / High | `StorageBase.php`: `testCreateBucketFileOutOfOrder`, `testCreateBucketFileParallelUploads`; `StorageCustomServerTest.php`: chunked rejects | Encryption/compression proofs cover assembled multipart, not the ordering/resume matrix |
| 5 | Storage antivirus/quarantine | D / High | `S3CustomServerTest.php`: `testWriteAntivirusBucket`; `StorageCustomServerTest.php`: chunked with antivirus | Antivirus is disabled and 501; no positive quarantine proof |
| 6 | Storage S3 multipart, signed copy source, part limits, folder markers | D / High | `S3CustomServerTest.php` (14 methods) | Simple gateway proof only; multipart/copy-source/folder paths return 501 |
| 7 | Project webhook emission across all services | D / High | `ProjectWebhooks/WebhooksBase.php` (25) + `WebhooksCustomServerTest.php` (32) | Proof covers one project mutation; database/storage/teams/accounts/functions/sites emissions unproven |
| 8 | Project SMTP/LDAP/video profile/template/stage behaviour | A / D / High | `Project/SMTPBase.php` (59), `LDAPBase.php` (24), `TemplatesBase.php`, `StagesBase.php` | Routes exist; tests return 501; no proof or scenario |
| 9 | Schedules CRUD and consumption | D / High | `FunctionsSchedule/FunctionsScheduleTest.php` (10), `SchedulesConsoleClientTest.php` | Routes exist; schedules are never consumed; no proof |
| 10 | Functions/Sites template deployments and deployment retention | D / High | `FunctionsConsoleClientTest.php`: retention; template create views | Connected-repository template deploy 501; retention absent |
| 11 | Left/outer joins, joined projection, aggregate-with-relation shapes, `Query.regex`, `orderRandom` | P / High | `Queries/JoinPermissions.php` (27), `JoinCombos.php` (23), `StatisticalAggregates.php`, `DottedPaths.php` | Inner equality joins and spatial operators are proofed; the remaining shapes return 501 and have no scenario |
| 12 | Project transfer HTTP lifecycle, multi-DB deletion and pending-import cleanup | D / High | `ProjectsConsoleClientTest.php`: `testTransferProjectTeam*`, `testDeleteProjectWithMultiDB`, `testDeleteProjectRemovesPendingImports` | `project-transfers-proof.mjs` covers import state; organization transfers and the HTTP project flow remain separate |
| 13 | Sites screenshots, SSR streaming, adapter detection, retention | D / High | `SitesCustomServerTest.php`; `SitesConsoleClientTest.php` | No screenshot service; fields preserved as imported |
| 14 | Locale non-country endpoints | — / Medium | `LocaleBase.php` | Only countries exercised |
| 15 | Health parity (including antivirus) | D / Medium | `Health/*` (10 methods) | `health-proof.mjs` only; antivirus disabled path |
| 16 | GraphQL route-wide field matrix | — / Medium | `GraphQL/*` (304 methods) | 48 scenarios + adapter proof |
| 17 | Account OAuth linking/revocation transitions | A / High | `AccountCustomClientTest.php`: linking/revocation tests | `account-flow-proof.mjs` only |
| 18 | Users password hash variants and MFA challenge listing | A / High | `UsersBase.php`, `UsersConsoleClientTest.php` | `users-admin-proof.mjs` only |
| 19 | Organization ephemeral keys/scope narrowing | A / High | `Organization/KeysBase.php` (50) | 9 key scenarios |
| 20 | Console admin-mode termination lifecycle | A / High | `Console/ModeTest.php`, `RealtimeConsoleClientTest.php` admin-mode tests | Admin access proof only; termination has no scenario |
| 21 | Sites/function deployment retention and screenshot move/delete | D / Medium | `FunctionsConsoleClientTest.php`, `SitesCustomServerTest.php` | No retention/screenshot code |
| 22 | Team organization-header isolation | P / Medium | `TeamsConsoleClientTest.php` | Not covered by `teams-lifecycle` |
| 23 | Tokens console variants | D / Medium | `TokensConsoleClientTest.php`, `TokensCustomClientTest.php` | 11 registered scenarios + token proof cover the server surface; console variants remain |
| 24 | Docs/catalogue drift after the route wave | — / Medium | `final-gaps.md` §7 | This refresh fixes three reports; other audits still cite pre-22:00 trees |
| 25 | Advisor full report type/target matrix | — / Medium | `Advisor/AdvisorCustomServerTest.php` (8) | 4 registered report scenarios + proof |
| 26 | Alerts monitor create/update/delete and audit rows | D / High | `Alerts/EvaluationCustomServerTest.php`, `MonitorsCustomServerTest.php` (29) | 12 registered alert scenarios; monitor CRUD is proof-only |
| 27 | Avatars remaining generated set and full user-photo lifecycle | D / Medium | `Avatars/AvatarsBase.php` (35) | 10 registered scenarios + proof; credit card/favicon/image/screenshot unregistered |
| 28 | Reviews repository lifecycle and installation handoff | D / High | `Reviews/ReviewsConsoleClientTest.php` (11) | 9 registered list/get scenarios; create/update/strength/installation proof-only |
| 29 | VCS repositories/contents/detection and non-GitHub providers | A / High | `VCSGitHub` (22), `VCSGitea` (34), `VCSOrigin` (5), `VCSEntire` (8) | Installations registered for GitHub (8); rest proof-only |
| 30 | Videos renditions/captions/playback and transcoding | P / D / High | `VideosCustomClientTest.php`, `VideosCustomServerTest.php` (108) | 10 registered CRUD/upload scenarios + proof; no transcoder |
| 31 | Migrations import/export, idempotence/skip and replay | D / High | `Migrations/MigrationsBase.php` (90) | 11 registered job scenarios; import/export/idempotence proof-only |

### 5.3 Secondary residual list

Sites adapter detection/mismatch, Functions reserved-header edge cases, Storage file-token
console/expiry variants, Messages MQTT topic settings, Health antivirus, Advisor report scopes,
mock provider variants, GraphQL batch/content types, VCS provider-specific archive gaps,
organization key ephemeral flows, and project stages. These are narrower than the rows above and
do not change the service status.

## 6. Appendices

### Appendix A — Scenario manifests

| Manifest | Scenarios | Registration | Path prefixes |
|---|---:|---|---|
| `account-contact.json` | 32 | http | /v1/account, /v1/graphql, /v1/teams |
| `account-devices.json` | 46 | http | /v1/account, /v1/graphql |
| `account-lifecycle.json` | 30 | http | /v1/account, /v1/graphql, /v1/presences, /v1/teams, /v1/users |
| `account-mfa.json` | 22 | http | /v1/account, /v1/project |
| `account-session-invalidation.json` | 25 | http | /v1/account |
| `account-tokens.json` | 32 | http | /v1/account, /v1/graphql, /v1/users |
| `alerts-monitors.json` | 12 | http | /v1/alerts, /v1/monitors |
| `avatars.json` | 11 | http | /v1/avatars, /v1/teams |
| `bulk-records.json` | 20 | http | /v1/databases, /v1/documentsdb, /v1/tablesdb, /v1/vectorsdb |
| `catalog-projects.json` | 22 | http | /v1/organization, /v1/projects |
| `collection-families.json` | 23 | http | /v1/documentsdb, /v1/vectorsdb |
| `compute-activation.json` | 14 | http | /v1/functions, /v1/proxy, /v1/sites |
| `compute-catalog.json` | 13 | http | /v1/functions, /v1/sites |
| `compute-descriptors.json` | 5 | http | /v1/functions, /v1/sites |
| `compute-mutations.json` | 26 | http | /v1/functions, /v1/proxy, /v1/sites |
| `compute-runtime-api.json` | 2 | http | non-/v1 |
| `compute-runtime-metadata.json` | 3 | http | non-/v1 |
| `compute-variables.json` | 19 | http | /v1/functions, /v1/sites |
| `console-bootstrap.json` | 18 | http | /v1/console, non-/v1 |
| `database-collection-deletes.json` | 23 | http | /v1/tablesdb |
| `database-encryption.json` | 7 | http | /v1/databases |
| `database-families.json` | 21 | http | /v1/databases, /v1/documentsdb, /v1/tablesdb, /v1/vectorsdb |
| `database-list-cache.json` | 15 | http | /v1/databases, /v1/tablesdb |
| `database-many-to-many.json` | 11 | http | /v1/tablesdb |
| `database-many-to-one.json` | 9 | http | /v1/tablesdb |
| `database-nested-relationships.json` | 28 | http | /v1/tablesdb |
| `database-relation-permissions.json` | 13 | http | /v1/tablesdb |
| `database-relationship-cascades.json` | 115 | http | /v1/tablesdb |
| `database-relationship-deletes.json` | 68 | http | /v1/tablesdb |
| `database-relationship-oneway.json` | 53 | http | /v1/tablesdb |
| `database-relationship-peer-events.json` | 35 | http | /v1/tablesdb |
| `database-relationship-select.json` | 32 | http | /v1/tablesdb |
| `database-relationship-updates.json` | 17 | http | /v1/tablesdb |
| `database-relationships.json` | 10 | http | /v1/tablesdb |
| `database-schema-deletes.json` | 32 | http | /v1/databases, /v1/tablesdb |
| `database-spatial.json` | 28 | **candidate** | /v1/databases, /v1/tablesdb |
| `database-transaction-bulk-creates.json` | 77 | http | /v1/databases, /v1/documentsdb, /v1/tablesdb, /v1/vectorsdb |
| `database-transaction-bulk-upserts.json` | 81 | http | /v1/databases, /v1/documentsdb, /v1/tablesdb, /v1/vectorsdb |
| `database-transaction-dependent-numeric.json` | 35 | http | /v1/databases, /v1/documentsdb, /v1/tablesdb |
| `database-transaction-dependent-upserts.json` | 39 | http | /v1/databases, /v1/documentsdb, /v1/tablesdb, /v1/vectorsdb |
| `database-transaction-encryption.json` | 47 | http | /v1/databases |
| `database-transaction-mutations.json` | 57 | http | /v1/databases, /v1/documentsdb, /v1/tablesdb, /v1/vectorsdb |
| `database-transaction-nested-relationships.json` | 27 | http | /v1/tablesdb |
| `database-transaction-nested-updates.json` | 43 | http | /v1/tablesdb |
| `database-transaction-operations.json` | 73 | http | /v1/databases, /v1/documentsdb, /v1/tablesdb, /v1/vectorsdb |
| `database-transaction-operators.json` | 32 | http | /v1/databases, /v1/tablesdb |
| `database-transaction-queries.json` | 72 | http | /v1/databases, /v1/documentsdb, /v1/tablesdb, /v1/vectorsdb |
| `database-transaction-relationships.json` | 57 | http | /v1/tablesdb |
| `database-transaction-upsert-operators.json` | 17 | http | /v1/tablesdb |
| `database-transaction-upserts.json` | 75 | http | /v1/databases, /v1/documentsdb, /v1/tablesdb, /v1/vectorsdb |
| `database-transactions.json` | 58 | http | /v1/databases, /v1/documentsdb, /v1/tablesdb, /v1/vectorsdb |
| `deployment-downloads.json` | 8 | http | /v1/functions, /v1/sites |
| `deployment-duplicates.json` | 9 | http | /v1/functions, /v1/sites |
| `deployment-mutations.json` | 18 | http | /v1/functions, /v1/proxy, /v1/sites |
| `deployment-uploads.json` | 12 | http | /v1/functions, /v1/sites |
| `email-login.json` | 24 | http | /v1/account, /v1/graphql |
| `email-tokens.json` | 24 | http | /v1/account |
| `embeddings.json` | 11 | http | /v1/embeddings |
| `function-async.json` | 5 | http | /v1/functions |
| `function-events.json` | 9 | http | /v1/functions, /v1/tablesdb, /v1/users |
| `function-executions.json` | 8 | http | /v1/functions, non-/v1 |
| `function-recurring.json` | 4 | http | /v1/functions |
| `function-sync.json` | 3 | http | /v1/functions |
| `graphql.json` | 22 | http | /v1/graphql |
| `health.json` | 18 | **candidate** | /v1/health |
| `http-origins.json` | 37 | http | /v1/account, /v1/graphql, /v1/locale, /v1/project, /v1/projects |
| `identities.json` | 33 | http | /v1/account, /v1/graphql, /v1/users |
| `legacy-deployment-downloads.json` | 3 | http | /v1/functions, /v1/sites |
| `messaging-message-read.json` | 10 | http | /v1/messaging |
| `messaging-message-write.json` | 35 | http | /v1/messaging, /v1/storage |
| `messaging-providers.json` | 49 | http | /v1/messaging |
| `messaging-targets.json` | 27 | http | /v1/account, /v1/messaging, /v1/users |
| `messaging-topics.json` | 28 | http | /v1/messaging |
| `migrations-jobs.json` | 11 | http | /v1/migrations |
| `mock-routes.json` | 10 | **candidate** | /v1/mock |
| `native-build-cleanup.json` | 4 | http | /v1/functions, /v1/sites |
| `native-build-results.json` | 4 | http | /v1/functions, /v1/sites, non-/v1 |
| `native-build-uploads.json` | 2 | http | /v1/functions, /v1/sites |
| `native-oidc.json` | 30 | http | /v1/account, /v1/mock |
| `notifications.json` | 10 | http | /v1/notifications |
| `oauth2-callback.json` | 2 | http | /v1/account |
| `oauth2-fixed.json` | 2 | http | /v1/account |
| `oauth2-login.json` | 13 | http | /v1/account, /v1/mock |
| `oauth2-mock.json` | 9 | http | /v1/mock |
| `oauth2-pkce-start.json` | 13 | http | /v1/account |
| `oauth2-provider-start.json` | 49 | http | /v1/account |
| `oauth2-return.json` | 5 | http | /v1/account |
| `oauth2-start.json` | 2 | http | /v1/account |
| `oidc-mock.json` | 4 | http | /v1/mock |
| `organization-keys.json` | 9 | http | /v1/organization |
| `organization-transfers.json` | 18 | http | /v1/organization |
| `passkeys.json` | 49 | http | /v1/account, /v1/graphql |
| `presences.json` | 8 | http | /v1/presences |
| `project-controls.json` | 47 | http | /v1/account, /v1/graphql, /v1/locale, /v1/project, /v1/projects |
| `project-keys.json` | 31 | http | /v1/locale, /v1/project, /v1/projects |
| `project-oauth2.json` | 38 | http | /v1/project, /v1/projects |
| `project-platforms.json` | 38 | http | /v1/account, /v1/project, /v1/projects |
| `project-policies.json` | 92 | http | /v1/account, /v1/graphql, /v1/project, /v1/projects, /v1/users |
| `project-variables.json` | 21 | http | /v1/functions, /v1/project, /v1/sites, non-/v1 |
| `proxy-compute-mutations.json` | 25 | http | /v1/graphql, /v1/proxy, non-/v1 |
| `proxy-rules.json` | 29 | http | /v1/graphql, /v1/locale, /v1/proxy, non-/v1 |
| `realtime-admin-impersonation-proof.json` | 3 | **candidate** | WebSocket |
| `realtime-admin-impersonation.json` | 7 | realtime | WebSocket |
| `realtime-connection-limits.json` | 1 | realtime | WebSocket |
| `realtime-console-tail-proof.json` | 3 | **candidate** | WebSocket |
| `realtime-database-transaction-bulk-creates.json` | 1 | realtime | WebSocket |
| `realtime-database-transaction-bulk-upserts.json` | 1 | realtime | WebSocket |
| `realtime-database-transaction-dependent-numeric.json` | 1 | realtime | WebSocket |
| `realtime-database-transaction-dependent-upserts.json` | 1 | realtime | WebSocket |
| `realtime-database-transaction-mutations.json` | 1 | realtime | WebSocket |
| `realtime-database-transaction-operations.json` | 1 | realtime | WebSocket |
| `realtime-database-transaction-operators.json` | 1 | realtime | WebSocket |
| `realtime-database-transaction-queries.json` | 1 | realtime | WebSocket |
| `realtime-database-transaction-upserts.json` | 1 | realtime | WebSocket |
| `realtime-frame-limits-proof.json` | 3 | **candidate** | WebSocket |
| `realtime-guest-policy.json` | 4 | realtime | WebSocket |
| `realtime-identities.json` | 1 | realtime | WebSocket |
| `realtime-limits.json` | 2 | realtime | WebSocket |
| `realtime-minimum-factors-proof.json` | 3 | **candidate** | WebSocket |
| `realtime-presence-release-proof.json` | 2 | **candidate** | WebSocket |
| `realtime-project-controls.json` | 1 | realtime | WebSocket |
| `realtime-project-platforms.json` | 2 | realtime | WebSocket |
| `realtime-proxy-rules.json` | 1 | realtime | WebSocket |
| `realtime-record-attribute-operators.json` | 1 | realtime | WebSocket |
| `realtime-record-bulk-upserts.json` | 1 | realtime | WebSocket |
| `realtime-record-filter-mutations.json` | 1 | realtime | WebSocket |
| `realtime-record-filter-operators.json` | 1 | realtime | WebSocket |
| `realtime-record-numeric-changes.json` | 1 | realtime | WebSocket |
| `realtime-record-upserts.json` | 1 | realtime | WebSocket |
| `realtime-relationship-peer-events.json` | 1 | **candidate** | WebSocket |
| `realtime-subscription-limits-proof.json` | 9 | **candidate** | WebSocket |
| `realtime-typed-records.json` | 2 | realtime | WebSocket |
| `realtime.json` | 10 | realtime | WebSocket |
| `record-attribute-operators.json` | 26 | http | /v1/databases, /v1/documentsdb, /v1/tablesdb, /v1/vectorsdb |
| `record-bulk-upserts.json` | 17 | http | /v1/databases, /v1/documentsdb, /v1/tablesdb, /v1/vectorsdb |
| `record-filter-mutations.json` | 20 | http | /v1/databases, /v1/documentsdb, /v1/tablesdb, /v1/vectorsdb |
| `record-filter-operators.json` | 17 | http | /v1/databases, /v1/documentsdb, /v1/tablesdb, /v1/vectorsdb |
| `record-nested-operators.json` | 29 | http | /v1/documentsdb, /v1/vectorsdb |
| `record-numeric-changes.json` | 70 | http | /v1/databases, /v1/documentsdb, /v1/tablesdb |
| `record-upserts.json` | 22 | http | /v1/databases, /v1/documentsdb, /v1/tablesdb, /v1/vectorsdb |
| `reviews-reports.json` | 13 | http | /v1/reports, /v1/reviews |
| `runtime-keys.json` | 4 | http | /v1/project, /v1/users, non-/v1 |
| `runtimes.json` | 2 | http | /v1/functions |
| `session-jwt.json` | 10 | http | /v1/account, /v1/users |
| `session-provider.json` | 5 | http | /v1/account, /v1/users |
| `session-refresh.json` | 7 | http | /v1/account |
| `site-logs.json` | 9 | http | /v1/sites, non-/v1 |
| `site-preview.json` | 9 | http | /v1/account, non-/v1 |
| `site-static.json` | 17 | http | non-/v1 |
| `storage-acl.json` | 30 | http | /v1/storage, /v1/tokens |
| `storage-buckets.json` | 15 | **candidate** | /v1/storage |
| `storage-compression.json` | 3 | **candidate** | /v1/storage |
| `storage-file-tokens.json` | 10 | http | /v1/tokens |
| `storage-upload-policy.json` | 9 | http | /v1/storage |
| `teams.json` | 22 | http | /v1/account, /v1/storage, /v1/teams, /v1/users |
| `typed-records.json` | 22 | http | /v1/documentsdb, /v1/vectorsdb |
| `usage.json` | 7 | http | /v1/usage |
| `users-impersonation.json` | 11 | http | /v1/account, /v1/users |
| `users.json` | 17 | http | /v1/account, /v1/users |
| `vcs-installations.json` | 8 | http | /v1/vcs |
| `videos.json` | 11 | http | /v1/storage, /v1/videos |
| `webhooks.json` | 20 | **candidate** | /v1/webhooks, /v1/projects |
| `worker-runtime.json` | 6 | http | non-/v1 |

Registered: 149 manifests / 3,063 scenarios. Candidate-only: 14 manifests / 134 scenarios. Total: 163 manifests / 3,197 scenarios.

### Appendix B — Proof artifacts by area

There are 176 files under `fixtures/` at this snapshot: 20 `.md`, 82 `.mjs`, 71 `.sql`, 1 `.rs`
and 2 `.sh`; the 79 entries in `scenarios/campaign.json` cover the runnable `.mjs` files. The
fixture directory was still receiving proofs during the refresh, so recount before using this
as a gate. Names below are relative to `crates/fullboard/migration/fixtures/`.
`candidate` means the file has not been executed in this audit; `recorded` means
`migration-status.md` or the RFC records an executed count.

| Area | Files | Artifacts (prefixes unless one file) | Status |
|---|---:|---|---|
| Databases / records / relationships / transactions | 56 | `database-*` (encryption, families, list-cache, many-to-one/many-to-many, nested relationships/depth, relationship cascades/deletes/oneway/peer-events/select/updates, relationships, schema-deletes, spatial, all `database-transaction-*`, `database-transactions`, `database-query-operators`, `database-transaction-lifecycle`, `database-relation-join`, `record-search-index`, `database-pagination`, `database-bulk-concurrency`, `database-relation-integrity`, `database-aggregate-vector`), `record-*`, `typed-records`, `bulk-records`, `collection-*`, `catalog-schema`, `embeddings` (`.md` + `.mjs`) | recorded for list-cache/relations/encryption; new proof files candidate |
| Relation / outbox integrity | 5 | `relation-integrity`, `record-relations`, `outbox-autoincrement`, `cleanup-indexes`, `project-scoped-ids` | candidate |
| Account / sessions / OAuth2 / passkeys / users | 20 | `account-flow`, `session-lifecycle` (`.md` + `.mjs`), `session-provider`, `session-refresh`, `oauth2-*`, `native-oidc`, `project-oauth2`, `access`, `passkey-device` (`.md` + `.mjs`), `users-admin` (`.md` + `.mjs`), `users-alerts-unsubscribed`, `impersonation` | candidate (SQL seed proofs are companion evidence) |
| Messaging / MQTT / presences | 11 | `messaging` (dispatch, dispatch-hardening, providers, provider, message-import/write, push-ledger-import, target, target-sequence), `presences-mqtt` | recorded for dispatch/recipient order; others candidate |
| Storage / S3 / object keys | 14 | `storage-acl`, `storage-compression`, `storage-encryption`, `storage-tokens`, `storage-upload-policy`, `storage-pagination` (each `.md` + `.mjs`), `s3-gateway`, `object-keys` | compression/upload-policy recorded; encryption/tokens/ACL/S3 candidate |
| Compute / scheduler / static sites / runtimes | 10 | `compute-execution`, `compute-deployment-index`, `deployment-upload`, `native-build`, `native-build-cleanup`, `project-platform` (`.mjs` + `.sql`), `runtimes`, `static-sites`, `worker-scheduler` | scheduler/runtimes recorded; others candidate |
| Console / health / HTTP core / compat | 13 | `abuse`, `abuse-writes`, `config-coverage`, `console-admin`, `console-admin-access`, `console-key`, `health`, `http-core`, `mock-routes`, `operations`, `origin`, `compat-proof.rs` + `compat-proof.sh` | candidate |
| Realtime | 5 | `realtime-admin` (`.md` + `.sql`), `realtime-edges` (`.md` + `.mjs` + `.sql`) | admin recorded candidate-only; edges candidate |
| GraphQL | 2 | `graphql` (`.md` + `.mjs`) | recorded 22/22 |
| Migrations | 2 | `migrations-api`, `migrations-replay` | candidate |
| Notifications / usage | 2 | `notifications-usage` (`.md` + `.mjs`) | candidate |
| Reviews / Advisor | 2 | `reviews` (`.md` + `.mjs`) | candidate |
| Teams | 2 | `teams-lifecycle` (`.md` + `.mjs`) | candidate |
| Videos | 2 | `videos-api` (`.md` + `.mjs`) | candidate |
| Alerts / monitors | 1 | `alerts` | candidate |
| Avatars | 1 | `avatars` | candidate |
| Projects | 2 | `catalog-projects`, `project-transfers` | candidate / seed |
| Services importers | 1 | `services` | candidate |
| VCS | 1 | `vcs` | candidate |
| Webhooks | 1 | `webhooks` | candidate |

Other runnable harnesses that are not named `*proof*`: `fixtures/fuzz-http.mjs` (negative-input
fuzz boundary), `fixtures/new-services-smoke.mjs` (candidate smoke over the new services) and
`fixtures/worker-harness.mjs` (shared Miniflare helper). They are not counted in the 153.

### Appendix C — Reproducing the counts

All figures were read from the working tree without running services:

```bash
# 36 service directories, 222 classes, 2,973 per-directory unique method names, 215 files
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

# 149 manifests, 3,025 scenarios
ls crates/fullboard/migration/scenarios/*.json | wc -l
jq -s 'map(.scenarios | length) | add' crates/fullboard/migration/scenarios/*.json

# 115 HTTP + 25 realtime registrations
grep -c 'include_str!("../scenarios/' crates/fullboard/migration/src/parity_http.rs
grep -c 'include_str!("../scenarios/' crates/fullboard/migration/src/parity_realtime.rs

# 153 proof-named files
ls crates/fullboard/migration/fixtures/*proof* | wc -l
```

The per-service method counts in §1.1 de-duplicate method names within a directory; the same
trait used by several services (for example `TransactionsBase`) is counted in each directory
that uses it. The `222 / 2,973 / 215` figures come from that per-directory aggregation, not
from a single global `sort -u` over all services.

### Appendix D — What is *not* claimed

- No registered scenario has been executed against the PHP reference in this refresh (PHP and
  Docker are absent). The 3,063 registered scenarios are candidate comparison inputs.
- No proof file has been executed by this audit. The checks listed in §2.3 and Appendix B are
  the checks defined on disk, not results. Only the counts recorded in
  `docs/migration-status.md` / the RFC are represented as acquired.
- Route existence is not behavioural parity. The worker tree was being edited during the
  refresh; recount before using these figures as a release gate.