# Changelog — Rust/Cloudflare migration

> **Generated from branch history.** This file is not a release announcement and
> carries no release date. It is generated from `git log` on
> `work/migration-rust-cloudflare` at commit `b836f9f5c6`
> (2026-11-25T00:45Z), 288 commits ahead of the Appwrite reference
> `f5ceb0b92ad128b13f81110b85f63d044d426654`. The branch was still moving while
> this file was written; `git log` and the proof artifacts are authoritative over
> the counts here.

## Source and method

- **Base:** Appwrite reference `f5ceb0b92ad128b13f81110b85f63d044d426654`
  (the merge base of the branch). Everything below is candidate-side work on top
  of it.
- **Anchor:** `b836f9f5c6` — 288 commits, 1,371 files changed,
  +394,887 / −4,947 lines. Commits landed after the anchor and the uncommitted
  working tree are not included.
- **Dates** are commit author dates (UTC), not release dates. The branch records
  work on 2026-11-23 (128 commits), 2026-11-24 (150) and 2026-11-25 (10) up to the
  anchor.
- **Proofs.** `proof` names a checked-in script or decision record; `recorded`
  means a pass count is written in `docs/release-notes.md` or the proof's own
  `.md`. No proof was re-run for this file, and no Worker/PHP build was made.
  Proofs are candidate-side (Miniflare, local D1/R2, standalone Rust harness),
  not an A/B comparison against the reference.
- **Narrative source.** [`release-notes.md`](release-notes.md) covers the branch
  through `f2aeff84f8`; 76 commits landed between that snapshot and this anchor.
  This file re-dates and extends that material rather than repeating its
  long-form limits sections.
- **Regenerate:**
  `git log --date=short --pretty='%h %ad %s' f5ceb0b92ad128b13f81110b85f63d044d426654..HEAD`

## Summary

| Area | Entries | Dates |
|---|---:|---|
| Worker modules, HTTP core and compatibility | 7 | 2026-11-24 – 2026-11-25 |
| Storage | 5 | 2026-11-24 – 2026-11-25 |
| Databases | 10 | 2026-11-23 – 2026-11-25 |
| Auth, account and teams | 8 | 2026-11-23 – 2026-11-25 |
| Messaging | 4 | 2026-11-23 – 2026-11-25 |
| Realtime and MQTT | 5 | 2026-11-23 – 2026-11-25 |
| Compute: Functions and Sites | 6 | 2026-11-23 – 2026-11-25 |
| Migrations | 5 | 2026-11-23 – 2026-11-25 |
| Console | 4 | 2026-11-23 – 2026-11-25 |
| Tooling and operations | 9 | 2026-11-23 – 2026-11-25 |
| Documentation | 6 | 2026-11-23 – 2026-11-25 |

## Worker modules, HTTP core and compatibility

- **2026-11-24 · Legacy response-format module** (`124ce5c508`). Adds
  `crates/fullboard/worker/src/compat.rs`: negotiation of
  `X-Appwrite-Response-Format`, the cumulative response filters V16–V30 and
  request filters V16–V27, `X-Appwrite-Warning`, and the `_APP_SYSTEM_RESPONSE_FORMAT`
  fallback. Proof: `crates/fullboard/migration/fixtures/compat-proof.sh`
  (51 cases: 43 in-module tests plus 8 harness tests). See
  [`api-versioning.md`](api-versioning.md).
- **2026-11-25 · Compatibility wired into the request path** (`b836f9f5c6`).
  Declares `mod compat`, negotiates once in `handle_request`, emits
  `X-Appwrite-Warning`, and adds `http::format_plan`, `json_response_shaped` and
  `request_error`. Project get/list and `projects.create` call the shapers; the
  other model families are implemented in `compat.rs` but still return the
  current shape at this anchor.
- **2026-11-24 · HTTP core and upload-range hardening** (`7d4955850d`). Origin
  and `Range` parsing were tightened; the CORS contract is exercised by
  `cors-proof.mjs` (added in `504688b100`).
- **2026-11-24 · Origin, passkey and device hardening** (`9400f3c066`). Stricter
  origin parsing and passkey/device flows; proofs `passkey-device-proof.mjs` and
  `cors-proof.mjs`.
- **2026-11-24 · Service modules wired, compile errors cleared**
  (`84cf8ede66`, `08c9b414a4`). All HTTP modules, and the observability helpers,
  are registered from the crate root; the remaining compile failures from the
  port were fixed before the coverage audits.
- **2026-11-24 · Permission grammar and GraphQL surface** (`d513c2b296`,
  `aaff04034b`). Adds `permissions/grammar.rs`, GraphQL coverage and transport
  checks; proofs `permissions-proof.mjs` and `graphql-proof.md`.
- **2026-11-25 · Route, CORS, retention and SQL-index harnesses**
  (`504688b100`). Adds `route-matrix.mjs`, `cors-proof.mjs`,
  `retention-proof.mjs`, `sql-index-proof.mjs` and expands
  `permissions-proof.mjs`; these exercise the assembled Worker rather than
  isolated units.

## Storage

- **2026-11-24 · gzip storage and range reads** (`5c20d9da2c`). Bucket `gzip`
  stores compressed bytes while `sizeOriginal` and `signature` keep describing
  plaintext; `sizeActual` describes R2 bytes, and ranges are served from the
  decompressed plaintext window. Proof: `storage-compression-proof.mjs`
  (11 scenarios) and `storage-compression-proof.md`.
- **2026-11-24 · Segmented encryption at rest** (`18e89aabc7`). Uses the
  reference `aes-256-gcm-segmented` envelope with per-file keys wrapped by
  `_APP_OPENSSL_KEY_V{n}`, 64 KiB segments and the R2 metadata
  `open-ssl-cipher` / `open-ssl-key` / `open-ssl-version`. A missing, empty or
  placeholder key fails the upload instead of writing plaintext. Proof:
  `storage-encryption-proof.mjs` (12 scenarios) and
  `storage-encryption-proof.md`.
- **2026-11-24 · Upload policy, tokens, avatars and S3 gateway**
  (`3966ba5830`). Adds `stripMetadata` container rewriting, SVG allowlist
  sanitisation, file tokens, avatar routes and the SigV4 S3 gateway. Proofs:
  `storage-upload-policy-proof.mjs` (10), `storage-tokens-proof.mjs` (8),
  `avatars-proof.mjs`, `s3-gateway-proof.mjs` (20).
- **2026-11-25 · S3 multipart, copy and atomic replacement** (`d513c2b296`).
  Completes multipart and copy with SigV4 and atomic replacement; the gateway
  still refuses unsupported features explicitly. Proof: `s3-gateway-proof.mjs`;
  the SigV4 runtime re-verification requested by the security review is still
  outstanding at this anchor.
- **2026-11-25 · Upload compensation on failure** (`f898f6fc8b`). If
  authorization, permission expansion or the D1 `ready` update fails after the
  R2 put, the upload is marked abandoned and the object is removed instead of
  leaking an orphan. Code-level fix in `storage/files/upload.rs`; no dedicated
  proof script yet.

## Databases

- **2026-11-24 · Relations written on both sides** (`a53e8b017f`,
  `f42eb73376`, `28d2b823d7`). `oneToOne`, `oneToMany`, `manyToOne` and
  `manyToMany` write both sides, with a canonical D1 junction for many-to-many.
  Proofs: `database-relationships-proof.sql`, `database-many-to-one-proof.sql`,
  `database-many-to-many-proof.sql`.
- **2026-11-24 · Cascades, one-way links and relationship deletes**
  (`b4bd1e00b6`, `dff1ae5502`, `dd48ea39d6`, `14103f64ef`, `2e3fcc3cd5`).
  Cascade deletes run on immediate and commit paths to depth 16; one-way links
  and in-place relationship updates/deletes are covered. Proofs:
  `database-relationship-cascades-proof.sql`,
  `database-relationship-cascades-oneway-proof.sql`,
  `database-relationship-updates-proof.sql`,
  `database-relationship-oneway-proof.sql`,
  `database-relationship-deletes-proof.sql`.
- **2026-11-24 · Nested and selected relationship reads**
  (`f4a7a52f6e`, `0b56f0a8df`, `50d0eff898`). Selected expansion on reads,
  two-level nesting and nested creates/updates inside deferred transactions.
  Proofs: `database-nested-relationships-proof.sql`,
  `database-nested-relationships-depth-proof.sql`.
- **2026-11-24 · Transactions and deferred writes** (`a372b388dc`,
  `206c345d7f`, `7e3910e8fd`, `a73235fe66`). Immediate and deferred
  create/update/delete, bulk upserts, grouped creates, transactional operations
  and replay after deferred mutations. Proofs:
  `database-transaction-lifecycle-proof.mjs`,
  `database-transaction-operations-proof.sql` and the
  `database-transaction-*-proof.sql` family.
- **2026-11-24 · Write operators** (`d52033640f`, `e773f9fe1e`,
  `a73235fe66`). Numeric increments/decrements, operator validation, filter
  updates and operator replay in transactions, including nested objects.
  Proofs: `database-query-operators-proof.mjs`,
  `database-transaction-operators-proof.sql`,
  `database-transaction-upsert-operators-proof.sql`,
  `record-filter-operators-proof.sql`, `record-nested-operators-proof.sql`.
- **2026-11-24 · String encryption and deferred-encryption gaps**
  (`ddd84f9732`, `62c4b75d9d`). The legacy AES-128-GCM database envelope covers
  immediate, deferred and bulk paths; encrypted collections bypass the list
  cache. Proofs: `database-encryption-proof.sql`,
  `database-encryption-proof.md`,
  `database-transaction-encryption-proof.md`.
- **2026-11-24 · D1 list cache** (`17ae4d0122`). Document and total lists are
  cached in D1 with a 1–86,400 s TTL; encrypted collections are excluded.
  Proof: `database-list-cache-proof.sql`.
- **2026-11-24 · Spatial attributes and specialised indexes**
  (`2b8aded9b3`). Accepts point/line/polygon attributes and fulltext/spatial/
  trigram index definitions. Proof: `database-spatial-proof.sql` and the
  `database-spatial.json` scenario.
- **2026-11-23 · DocumentsDB and VectorsDB families** (`21a13a5f35`,
  `a07b6ea702`). Collection reads/writes, index reads and the typed-document
  paths for the two newer API families; scenarios in
  `scenarios/database-*.json`. Nested projections and VectorsDB similarity
  search remain partial.
- **2026-11-24 – 2026-11-25 · Search and geo predicates** (`05c37b27f5`,
  `2c30e55b20`, `d513c2b296`). Adds `search`/`notSearch` and spatial query
  operators on top of the release-notes snapshot where they returned 501.
  Proof: `database-query-operators-proof.mjs` (exercises
  `platform_record_search` through the public HTTP API).

## Auth, account and teams

- **2026-11-24 · Auth primitives crate** (`b3bee21fba`). `crates/utopia/auth`
  provides password hashing/verification, token, PKCE and OTP primitives used
  by the Worker; covered by the crate's `cargo test` suite.
- **2026-11-24 · OAuth2 PKCE flows and providers** (`02cd2231a5`,
  `58ade95157`, `00b852f9bc`). Thirteen PKCE flows, 50+ provider adapters,
  configurable-domain and self-hosted GitLab providers, generic OIDC discovery/
  JWKS, and legacy OIDC clients without a secret. Proofs:
  `oauth2-*-proof.sql`, `native-oidc-proof.sql`, `session-refresh-proof.sql`.
- **2026-11-24 · Account, users, passkeys, sessions and teams**
  (`04116fa579`). Completes email/password, anonymous and token login, session
  read/revoke, HS256 JWTs, MFA, passkeys, account lifecycle, admin user
  management, team memberships and access modes. Proofs:
  `account-flow-proof.mjs` (13), `users-admin-proof.mjs` (12),
  `teams-lifecycle-proof.mjs` (13 contracts), `passkey-device-proof.mjs`,
  `abuse-proof.mjs`, `access-proof.mjs`.
- **2026-11-24 · Impersonation, admin mode and abuse limits**
  (`caa7ab2e22`). HTTP impersonation and console admin mode resolve the target
  user's roles; abuse limits are enforced per route. Proof:
  `impersonation-proof.mjs`.
- **2026-11-25 · Session refresh rotation** (`d513c2b296`). Rotates the refresh
  token and preserves the current-session marker; account session listing and
  revocation follow. Proof: `session-lifecycle-proof.mjs` /
  `session-lifecycle-proof.md`.
- **2026-11-25 · Identity provider tokens kept private** (`f898f6fc8b`).
  Privacy finding P-02: provider access/refresh/ID tokens are returned only to
  the owning account session; a project key sees the identity shape with empty
  token fields. Code-level fix in `account/identities.rs`; the identity proof
  lives in `account-flow-proof.mjs`.
- **2026-11-24 · Team invitations, privacy and last-owner concurrency**
  (`7b5f462865`). Covers pending owners, membership privacy, concurrent
  last-owner removal and organisation-header isolation. Proof:
  `teams-lifecycle-proof.mjs`.
- **2026-11-24 · Server-side user administration** (`c2fa677bc9`). Password,
  MFA, passkey and contact administration, including hashed-import verification
  for Argon2, bcrypt, MD5, SHA, PHPass, scrypt and scrypt-modified. Proof:
  `users-admin-proof.mjs` (imported-hash section).

## Messaging

- **2026-11-23 – 2026-11-24 · Messaging catalogue on D1** (`bbd64c748c`,
  `62c4b75d9d`). Topics, subscribers, targets, push subscriptions, providers,
  messages, delivery plans, the push ledger and delivery metrics. Proofs:
  `messaging-message-import-proof.sql`, `messaging-target-proof.sql`,
  `messaging-provider-proof.sql`, `messaging-push-ledger-import-proof.sql`.
- **2026-11-24 – 2026-11-25 · Dispatch, retries and DLQ** (`62c4b75d9d`,
  `85b63327b4`). Dispatch runs through the `EVENTS` queue with MQTT
  finalisation, APNs wake accounting, bounded errors and a `sent` transition.
  Proof: `messaging-dispatch-proof.mjs` (8 scenarios).
- **2026-11-24 · Project-wide target sequence** (`4d0b2499ec`). Targets carry a
  `$sequence`; imports preserve it, D1 triggers allocate/remove values, and
  recipient pagination orders by it with `(user_id, target_id)` as tie-breaker.
  Proof: `messaging-target-sequence-proof.mjs`.
- **2026-11-24 · Provider and topic validation** (`3809a4b211`). Messaging
  provider settings and topic roles are validated before persistence; proof
  added to `messaging-dispatch-proof.mjs` and the provider SQL proofs.

## Realtime and MQTT

- **2026-11-24 · Realtime admin mode and impersonation** (`9402841f82`).
  `mode=admin` and `X-Appwrite-Impersonate-User-Id` follow the console or target
  user's roles/channels/presence, with revocation checked on delivery. Proof:
  `realtime-admin-proof.md` (3/3 candidate-only scenarios).
- **2026-11-24 · `setNull` peer updates** (`dbaee02238`). Detaching a relation
  publishes realtime-only peer events. Proof:
  `database-relationship-peer-events-proof.sql`.
- **2026-11-24 · Realtime edge proof** (recorded in
  [`release-notes.md`](release-notes.md)). `realtime-edges-proof.mjs` recorded
  **33/33** on 2026-11-24: guest policy, connection slots, channel/subscription
  limits, frames, rate limit, presence release/revocation and console-tail
  denials.
- **2026-11-23 – 2026-11-24 · MQTT WebSocket and TCP** (`aa06e0e2e9`,
  `ecb1b3fe4f`). Session/cursor persistence, SUBACK-before-replay, subscription
  revocation, version negotiation and APNs wake delivery; TCP has no production
  ingress. Proof: `presences-mqtt-proof.mjs` and the MQTT scenarios.
- **2026-11-25 · Realtime parity harness** (`504688b100`). Adds the local
  parity/route harness work around the realtime and permissions proofs; the
  candidate-only caveat for admin sockets remains.

## Compute: Functions and Sites

- **2026-11-23 · Queues build dispatch** (`fd4ce71df9`). Builds are dispatched
  through Cloudflare Queues with a D1 lease; cancellation and orphan cleanup
  are bounded. Proofs: `deployment-upload-proof.sql`, `native-build-*.proof.sql`.
- **2026-11-23 · Native builds and multipart uploads** (`5ba3cb4ec9`,
  `4737fe621a`). `tar.gz` extraction, multipart source uploads with out-of-order
  parts, output archives and build cleanup. Proofs:
  `native-build-proof.sql`, `native-build-cleanup-proof.sql`,
  `deployment-uploads` manifest, `deployment-downloads`.
- **2026-11-23 · Activation, downloads, redeploy and sequences**
  (`cf093cce24`, `197a1e99c5`, `c5fa3530a7`, `b7d761cc74`, `57cb725498`).
  Activation and domain repointing, source/build downloads, redeploy from a
  retained archive, deployment sequence ordering and historical archive import.
  Manifests: `compute-activation`, `deployment-downloads`,
  `deployment-duplicates`, `deployment-mutations`.
- **2026-11-23 · Executions, events and schedules** (`36f34be583`,
  `0d17ba1984`, `6be4b4ad5c`, `ca4c09e943`). Sync/background executions,
  project-event dispatch, recurring schedules and execution persistence.
  Proof: `compute-execution-proof.mjs`; manifests `function-sync`,
  `function-async`, `function-events`, `function-recurring`.
- **2026-11-23 · Runtime, framework and specification catalogues**
  (`ed62210f49`, `609102afe6`). Generated from the reference config; used by
  descriptors and the Dynamic Worker `env`. Manifests:
  `compute-catalog`, `compute-descriptors`, `compute-runtime-metadata`.
- **2026-11-24 – 2026-11-25 · Static sites and compute uploads**
  (`2c1b247603`, `2c30e55b20`). Static-site fallbacks, byte ranges and
  isolation, plus the remaining compute upload routes. Proof:
  `static-sites-proof.mjs`.

## Migrations

- **2026-11-23 – 2026-11-25 · D1 schema** (migration series `0001`–`0142`).
  129 SQL files are checked in; gaps at `0102`, `0115`–`0117` and `0120`–`0129`
  are harmless. Never rename or renumber an applied file. Latest additions
  include `0141_project_metadata_secrets.sql` (`f898f6fc8b`).
- **2026-11-24 · Migrations API** (`bf8833c015`). JSON/CSV import and export,
  downloads, reimport, pagination and scopes. Proof:
  `migrations-api-proof.mjs`; external-provider jobs remain 501.
- **2026-11-24 · Full migration replay** (`647495f783`). Replays a project
  import end to end through the Worker; proof `migrations-replay-proof.mjs`
  (expanded in `908a4a6581`).
- **2026-11-25 · Project metadata secrets importer**
  (`f898f6fc8b`, migration `0141`). Seals SMTP, OAuth2 and other project
  metadata secrets during import; covered by `project-secrets.jsonl` and the
  import tests in `crates/fullboard/migration/tests/candidate.rs`.
- **2026-11-24 · Cleanup and index hygiene** (`c29469a3b1`, `d4b540ccbc`,
  `b3a013471d`). Removes a duplicate cleanup-index migration number, indexes
  the scheduled cleanup queries and corrects the capacity snapshot after a
  clean replay.

## Console

- **2026-11-23 · Project/organisation catalogue and bootstrap**
  (`8785380c79`, `dd1a60bbc9`). The console project catalogue uses D1 teams,
  sessions and projects; bootstrap, redirects and public catalogues are served
  by the Worker. Scenario: `console-bootstrap.json`; proof:
  `console-admin-proof.mjs` (7 checks).
- **2026-11-24 · Accessibility, i18n and feature screens** (`3b707b252c`,
  `b9e56f4e3e`). Fixes route guards and accessibility, completes i18n, and adds
  the missing feature screens. Coverage is static (`console-ui-coverage.md`,
  `console-cloud-parity.md`), not a browser build.
- **2026-11-24 · Security screens and usage producers** (`1cfa019f8f`). Adds
  the console security screens and usage producers; proofs
  `notifications-usage-proof.mjs` and `console-admin-access-proof.mjs`.
- **2026-11-25 · User security route, templates and monitors**
  (`d513c2b296`, `504688b100`). Adds the per-user security route, template
  configuration view and monitor page fixes; the Console is still not built in
  this environment (Bun absent), so only static call-site coverage is claimed.

## Tooling and operations

- **2026-11-24 · Local campaign runner** (`35fd288ba1`). Discovers candidate
  proofs and separates them from A/B manifests; `run-local-campaign.sh --list`
  is the entry point.
- **2026-11-25 · A/B parity runner** (`504688b100`). Adds
  `crates/fullboard/migration/run-ab-parity.sh` (1,951 lines) and expands the
  campaign/route matrix. It still requires the external reference stack that is
  absent here.
- **2026-11-24 · Operational CLI** (`0c8864c0bb`). `fullboard-migration` exposes
  `queue-count-*`, `queue-retry`, `maintenance`, `stats-resources`,
  `usage-setup`, `vars` and `doctor` against Wrangler/D1 state.
- **2026-11-24 · Cron scheduler** (`487a0514cc`, `0119_worker_jobs.sql`). About
  45 bounded tasks per minute (session/token/transaction expiry, staging-upload
  failure, outbox retention, storage/build GC, certificates, mail backlog),
  each recorded in `platform_worker_jobs`. Proof:
  `worker-scheduler-proof.mjs` (11 checks).
- **2026-11-24 · Health probes** (`f34aad9cc3`). HTTP, version, DB, cache,
  pubsub, time, certificate, storage, antivirus, geo, usage, stats and queue
  failures. Proofs: `health-proof.mjs` (15 scenarios), `operations-proof.mjs`
  (14 checks).
- **2026-11-24 · Observability and queue retries** (`f2aeff84f8`). Declares
  Workers Logs, persisted traces at 10% sampling, queue `max_retries = 5` and a
  DLQ; documented in `observability.md`.
- **2026-11-24 · Provisioning and SBOM** (`908a4a6581`, `b9e56f4e3e`). Adds
  `provision-cloudflare.sh`, the SBOM script and the dependency audit
  (`dependencies.md`, `sbom.md`).
- **2026-11-24 · Standalone compatibility harness** (`908a4a6581`, feature in
  `124ce5c508`). `compat-proof.sh` compiles `compat.rs` with `rustc --test`
  against a `serde_json` rlib, with no Worker bundle, D1 or runtime; see
  [`api-versioning.md`](api-versioning.md).
- **2026-11-24 · Backup, restore and load harnesses** (`876d5ed381`,
  `d513c2b296`). D1/R2 backup and restore harness, `backup-drill.md`,
  `backup-restore.md`, and `fixtures/load/bench.mjs`; all local, no remote
  account touched.

## Documentation

- **2026-11-24 · Release notes and migration status** (`6b13f2fa13`).
  [`release-notes.md`](release-notes.md), [`migration-status.md`](migration-status.md)
  and the verification runbook.
- **2026-11-24 · Architecture, data model and API mapping**
  (`cf07bf96b3` lineage, refreshed in `647495f783`). [`architecture.md`](architecture.md),
  [`data-model.md`](data-model.md), [`api-mapping.md`](api-mapping.md).
- **2026-11-24 · Security review and threat model** (`6b13f2fa13`).
  [`security-review.md`](security-review.md), [`threat-model.md`](threat-model.md),
  [`http-security.md`](http-security.md), [`upload-security.md`](upload-security.md).
- **2026-11-24 · Coverage audits** (`e4a4101129`, `647495f783`).
  [`sdk-api-coverage.md`](sdk-api-coverage.md),
  [`console-api-coverage.md`](console-api-coverage.md),
  [`e2e-coverage.md`](e2e-coverage.md), [`config-coverage.md`](config-coverage.md),
  [`unit-test-coverage.md`](unit-test-coverage.md).
- **2026-11-24 · Compatibility and pagination audits** (`647495f783`).
  [`api-compatibility.md`](api-compatibility.md) and
  [`pagination.md`](pagination.md). The compatibility audit predates the
  `compat` module; see the contradiction log in
  [`api-versioning.md`](api-versioning.md).
- **2026-11-24 · Final report and gap review** (`aaff04034b`, `ee2a399449`).
  [`final-report.md`](final-report.md), [`final-gaps.md`](final-gaps.md),
  [`known-limitations.md`](known-limitations.md).