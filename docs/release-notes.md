# Release notes — Rust/Cloudflare migration

**Branch:** `work/migration-rust-cloudflare` · **Reference:** Appwrite `f5ceb0b92ad128b13f81110b85f63d044d426654`
**Snapshot:** HEAD `f2aeff84f8` (2026-11-24 22:22Z) plus the working-tree batch still being committed. The branch was moving while these notes were written: `git log`, `git status` and the proof artifacts are authoritative over counts. Some service modules and proofs mapped by the RFC and `docs/migration-status.md` were not yet committed at the snapshot; check `git status` before tagging.

These notes cover **candidate-side work**. They do not claim Appwrite A/B parity or a Cloudflare deployment; both require external resources absent from this machine (see [What is not proven](#what-is-not-proven)).

## Current state — 2026-11-25, 00:45 UTC

Snapshot of the tree at `2bef6fc8cd`: **286 commits** since the reference, and the working tree is further ahead still (45 modified tracked files, 5 untracked paths at the time of measurement). This section supersedes the counts in the dated sections below; those keep the record of the earlier snapshot.

- **Registry:** **1,510 contracts** — 551 `implemented_unverified` (36.5%), 343 `partially_implemented` (22.7%), 570 `requires_review` (37.7%), 37 `discovered` (2.5%), 8 `requires_resolution`, 1 `blocked`. Regenerated with the out-of-tree `registry-target` binary; matches [`registry-final.md`](registry-final.md) at its 00:08Z snapshot.
- **Schema:** **129** D1 migrations, `0001_platform.sql`–`0142_sql_hot_path_indexes.sql`; gaps `0102`, `0115`–`0117`, `0120`–`0129` (14). **Replay is blocked:** the committed `migrations-replay-proof.mjs` still pins 123 migrations, and with the count corrected to 129 it stops on `migration numbers are unique` (`128 !== 129`) because `0141` is used twice (`0141_project_metadata_secrets.sql`, `0141_retention.sql`). The last clean replay covered the 126 files of `533b2fd54e` (152 tables, 13 FTS5 + 64 shadow, 21 views, 178 triggers, 198 indexes).
- **Proofs:** 162 `*-proof.*` artifacts (75 `.mjs`, 65 `.sql`, 20 `.md`, 1 `.rs`, 1 `.sh`) and 163 scenario manifests besides `campaign.json`: 149 registered (124 HTTP / 3,017 scenarios, 25 realtime / 46) and 14 unregistered.
- **Landed since the previous entry:** `database-aggregate-vector`, `database-pagination`, `database-bulk-concurrency`, `database-relation-integrity`, `record-search-index`, `compute-deployment-index`, `storage-pagination`, `project-scoped-ids`, `project-transfers`, `object-keys`, `session-lifecycle`, `compat` (response V16–V30), `console-admin-access`, `console-key` and `impersonation` proofs; migrations `0113_s3` (S3 multipart), `0139_project_scoped_ids`, `0140_compute_deployment_lookup`, `0141_project_metadata_secrets`, `0141_retention`, `0142_sql_hot_path_indexes`; response-format compatibility; the operational CLI, backup and coverage plans; nine service manifests (alerts/monitors, avatars, migrations jobs, notifications, reviews/reports, storage file tokens, usage, VCS installations, videos); and the 25 November commits for proxy, OAuth login, compute uploads, realtime parity, identity imports and account recovery.
- **Coverage now recorded:** Console **1,011 / 1,011** call sites served, 0 missing, 554 Cloud-only; SDK **789** locked / 731 served / 14 partial / **0 missing** / 44 preview; E2E 149 registered manifests.
- **Security:** **16 fixed, 4 partial, 0 open** of 20 (`security-verification.md`). Partials: avatar capture/SSRF (`#4`), VCS session `$permissions` (`#7`), outbound DNS pinning (`#10`), avatar decode budget (`#17`). Two fixes carry runtime caveats (S3 SigV4, VCS receipt `exp`); only the storage-encryption proof has a recorded run.
- **Geo/search:** distance and geometry predicates plus `join`/`innerJoin` are compiled in `database_queries.rs`; `regex`, `orderRandom`, `leftJoin`, `groupByTimeBucket` and joined/reshaped combinations stay 501. No lot proof covers the new predicates.
- **Still not run:** A/B parity (no PHP, Composer, Docker or reference endpoint), candidate freeze (`freeze-candidate` never ran on a clean committed revision; no manifest exists), Cloudflare deployment (no credentials, resources or ingress), Console build (no Bun), and the `nominal`/`peak`/`noisy` load campaigns.

## Status at a glance

The branch is 286 commits ahead; the committed diff spans **1,348 files** (+384k / −5k lines) against the reference, plus the working-tree batch still in flight. At the 22:22Z snapshot the generated registry counted 1,510 contracts with 99 `implemented_unverified`, 720 `partially_implemented`, 570 `requires_review`, 112 `discovered`, 8 `requires_resolution` and 1 `blocked`. Those figures are superseded: the counts at the current HEAD are **551 / 343 / 570 / 37 / 8 / 1** (see [Current state](#current-state--2026-11-25-0045-utc) and [`registry-final.md`](registry-final.md)).

- **SDK:** 789 locked methods — 731 served, 14 partial, 0 missing, 44 preview-only ([`sdk-api-coverage.md`](sdk-api-coverage.md)).
- **Console API:** 1,011/1,011 in-scope call sites served; 0 missing; 554 Cloud-control-plane-only ([`console-api-coverage.md`](console-api-coverage.md)).
- **E2E:** 163 manifests besides `campaign.json`, 149 registered, 14 unregistered; 29 services with at least one registered scenario ([`e2e-coverage.md`](e2e-coverage.md)).
- **Local campaign:** last recorded run 39 automated proofs passed, 0 failed, 68 manual not run, 3 seeds skipped ([`local-campaign.md`](local-campaign.md)).

The work is grouped into **10 domains**; each states what changed, what was verified, and what remains.

### Commit map

| Domain | Representative commits |
|---|---|
| Databases/relations/encryption | `b4bd1e00b6` cascade, `ddd84f9732` string encryption, `2b8aded9b3` spatial, `17ae4d0122` list cache |
| Storage | `5c20d9da2c` gzip + ranges, `18e89aabc7` segmented encryption |
| Messaging | `4d0b2499ec` target sequence, `62c4b75d9d` delivery gaps |
| Realtime/MQTT | `9402841f82` admin/impersonation, `dbaee02238` peer updates |
| Compute | `4737fe621a` multipart, `5ba3cb4ec9` native builds, `fd4ce71df9` queues, `609102afe6` descriptors |
| Account/teams/auth | `b3bee21fba` auth crate, `02cd2231a5` PKCE, `58ade95157` OIDC |
| Project/Console | `8785380c79` project catalogue, `dd1a60bbc9` console bootstrap |
| New services | Modules in the tree; migrations `0105`–`0119` (including `0113` S3 multipart) |
| Foundations | `b3bee21fba` primitives, `crates/utopia/*`, `crates/extension` |
| Operations | `0c8864c0bb` CLI, `487a0514cc` cleanup, `f34aad9cc3` health, `f2aeff84f8` observability |

## 1. Databases, relations and encryption

**Changed.** D1 is the system of record for databases, collections, attributes, indexes, records, relations and transaction journals (`0006`–`0012`, `0079`–`0103`). The port covers four API families (Legacy, TablesDB, DocumentsDB, VectorsDB), immediate/deferred transactions, bulk create/upsert, filter mutations, numeric increments and transactional operations. Relations are written on both sides: `oneToOne`, `oneToMany`, `manyToOne`, `manyToMany` with a canonical junction, one-way links, in-place updates/deletes, selected expansion on reads, two-level nesting, cascade deletes to depth 16 (`0098_record_delete_plan.sql`) and realtime-only peer events on `setNull` (`0097_realtime_peer_updates.sql`). String attributes use the legacy AES-128-GCM envelope on immediate, deferred and bulk paths; encrypted collections bypass the list cache. Lists cache documents/totals in D1 with a 1–86,400 s TTL (`0099_list_cache.sql`, `17ae4d0122`). Spatial attributes and fulltext/spatial/trigram index definitions are accepted (`2b8aded9b3`).

**Verified.** Candidate scenarios and D1 proofs: relationship cascades 115/115, attribute deletes 32/32, updates 17/17, one-way 53/53, selected expansion 32/32, two-level nesting 28/28, string encryption 7/7, deferred/bulk encryption 47/47, linked-collection delete 23/23, list cache 15/15, spatial attributes 28/28. Transaction lifecycles, upserts, numeric changes and operator replays have `database-transaction-*-proof.sql`. Paths: `crates/fullboard/migration/fixtures/{database-relationship-cascades-oneway,database-schema-deletes,database-relationship-updates,database-relationship-oneway,database-nested-relationships-depth,database-encryption,database-transaction-encryption,collection-deletes,database-list-cache,database-spatial}-proof.sql`.

**Limits.** `search` and geo filters no longer return 501: `search` is scoped to declared fulltext indexes (a missing index is the reference 400) and distance/geometry predicates are compiled in `database_queries.rs`. `regex`, `orderRandom`, `leftJoin`/outer joins, `groupByTimeBucket` and joined or reshaped combinations stay 501. None of these predicates has a lot proof or an A/B comparison yet. Operators over encrypted values, filter updates carrying ciphertext and nested encrypted writes stay 501. Relation recursion beyond two levels, relation objects nested in the child, grouped operations and nested deferred writes stay 501; a duplicate nested child id fails as a batch error, not 409. DocumentsDB projections and VectorsDB similarity search are unported; specialized schema types, large async deletes and engine-specific text-search parity remain open.

## 2. Storage

**Changed.** Buckets, files, multipart, ranged reads, ACLs, file tokens, previews and the S3 gateway run on D1 metadata plus private R2 objects. Uploads support single-request (≤20,000,000 bytes) and resumable multipart with out-of-order parts and idempotent replay. Previews use `utopia-image`. Upload policy applies `stripMetadata` by rewriting JPEG/PNG/GIF/WebP containers without re-encoding pixels and sanitizes SVG with an allowlist. Bucket `gzip` stores compressed bytes while `sizeOriginal`/`signature` describe plaintext and `sizeActual` describes R2 bytes (`5c20d9da2c`). Bucket encryption uses the reference `aes-256-gcm-segmented` envelope with per-file keys wrapped by `_APP_OPENSSL_KEY_V{n}`, 64 KiB segments and R2 metadata `open-ssl-cipher`, `open-ssl-key`, `open-ssl-version` (`18e89aabc7`). The S3 gateway supports SigV4 bucket/object operations, encrypted reads and multipart uploads (initiate, part, complete, abort, list parts, list uploads) backed by `platform_s3_uploads` (`0113_s3.sql`).

**Verified.** Miniflare candidate proofs: upload policy 10 scenarios, compression 11, encryption 12, ACL 9, tokens 8, S3 20 (`storage-*-proof.mjs`, `s3-gateway-proof.mjs`). Decision records: [`storage-encryption-proof.md`](../crates/fullboard/migration/fixtures/storage-encryption-proof.md), [`storage-compression-proof.md`](../crates/fullboard/migration/fixtures/storage-compression-proof.md). The encryption proof verifies that a missing, empty or placeholder key fails the upload with 500 instead of writing plaintext.

**Limits.** `zstd` is 501 on upload and on reading an imported zstd object. Antivirus is disabled and reported disabled; buckets accept unscanned uploads. HEIC, automatic gravity, oversized pixel budgets and historical preview cache headers are unported; orphan R2 reconciliation is incomplete. S3 tagging, versioning and unmodelled subresources return 501; a single S3 PUT is capped at 32 MiB and larger objects need the multipart routes. R2 versioning/lifecycle rules are not declared. The S3 SigV4 finding still needs runtime re-verification although the working tree now compares a hex-encoded HMAC.

## 3. Messaging

**Changed.** D1 stores topics, subscribers, targets, push subscriptions, providers, messages, delivery plans, the push ledger and delivery metrics (`0066`–`0073`, `0100`, `0101`). Providers include SMTP, email, SMS, FCM and APNs catalogues; secrets are sealed and message search indexes used provider names. Dispatch goes through the `EVENTS` queue, with MQTT finalization, APNs wake accounting, bounded errors and a `sent` transition once delivered (`0100_messaging_delivery_metrics.sql`, `62c4b75d9d`). Targets carry a project-wide `$sequence`: import preserves it, D1 triggers allocate/remove values, and recipient pagination orders by it with `(user_id, target_id)` as tie-breaker (`0101_target_sequences.sql`, `4d0b2499ec`).

**Verified.** `messaging-dispatch-proof.mjs` (8 scenarios), `messaging-target-sequence-proof.mjs`, and import/write proofs for messages, targets, providers and the push ledger (`messaging-*-proof.sql`). All candidate-side Miniflare/SQL.

**Limits.** No central durable mail queue: `AUTH_EMAIL` sends inline, and account tokens, MFA challenges and team invites keep `pending`/`sending`/`uncertain` state in their own D1 tables; Cron drives their pending retries and a census reports the backlog (`crates/fullboard/worker/src/workers/mail.rs`). Without `AUTH_EMAIL_FROM`, mail routes answer 503 and scheduled senders skip pending rows. Real SMTP/SMS/FCM/APNs delivery and provider-specific transport parity are not exercised.

## 4. Realtime and MQTT

**Changed.** `/v1/realtime` uses one Durable Object per project, keeping subscriptions across hibernation, handling URL/frame subscriptions, ping and session/JWT auth, and reading the D1 outbox with an alarm cursor. Isolation is structural, permissions are checked on mutation and before delivery, and sessions/roles are re-read before sending. `setNull` detaches publish realtime-only peer updates. `mode=admin` and `X-Appwrite-Impersonate-User-Id` follow the console or target user's roles/channels/presence, with revocation checked on every delivery (`9402841f82`). MQTT covers the historical WebSocket `/v1/mqtt`, a TCP broker class, session/cursor persistence, SUBACK-before-replay, subscription revocation and APNs wake delivery (`73742f90f4`, `aa06e0e2e9`, `d3895c10d1`).

**Verified.** `realtime-edges-proof.mjs` passed **33/33** on 2026-11-24 (guest policy, connection slots, channel/subscription limits, frames, rate limit, presence release/revocation, console-tail denials). `realtime-admin-proof.md` records 3/3 candidate-only scenarios. Presences/MQTT are covered by `presences-mqtt-proof.mjs` and the messaging dispatch proof.

**Limits.** Admin/impersonation is candidate-only; cross-engine comparison has not run. Admin sockets use raw membership roles and do not cover `team:` audiences. MQTT over TCP has no production ingress (needs Spectrum or TLS 8883 forwarding); WebSocket MQTT works. Connection/rate parity, cross-protocol revocation and the console live tail need A/B.

## 5. Compute: Functions and Sites

**Changed.** Functions/Sites use a D1 catalogue and R2 artifacts (`0038`–`0056`): catalogue reads, JSON mutations, activation/domain repointing, multipart source uploads, Queues build dispatch with a D1 lease, native `tar.gz` extraction, static-site indexes, Dynamic Workers artifacts, output archives, source downloads (including `build/download`), redeploy-from-archive, cancellation/deletion, deployment sequences and 15-minute orphan cleanup. Resource/project variables are sealed, inherit with documented precedence and feed the Dynamic Worker `env`; system `APPWRITE_FUNCTION_*`/`APPWRITE_SITE_*` metadata, ephemeral `X-Appwrite-Key` credentials and the local API gateway are implemented. Sync/background executions, recurring schedules and project-event dispatch use D1 ledgers. Runtime/framework/specification catalogues are generated from reference config (`ed62210f49`, `609102afe6`).

**Verified.** D1 proofs `deployment-upload-proof.sql`, `native-build-proof.sql`, `native-build-cleanup-proof.sql`; manifests `compute-catalog`, `compute-activation`, `compute-mutations`, `deployment-uploads`, `deployment-downloads`, `deployment-duplicates`, `deployment-mutations`, `native-build-*`, `function-sync`, `function-async`, `function-events`, `function-recurring`, `compute-runtime-metadata`, `runtime-keys`, `compute-runtime-api`; Miniflare proofs for runtimes (15 checks) and static sites. All candidate/SQL.

**Limits.** Shell build commands, non-prebundled dependencies, historical Linux runtimes and application logs do not fit the Worker build path; only prebundled Node modules and conforming `worker.json` descriptors produce Dynamic Workers artifacts. Git lifecycle, orphan artifact recovery, compile-time variable injection and build keys are unported. Legacy download tokens without a project claim, upload-time previews, binary multipart responses and full traces/retention are open. Templates and template/VCS deployments account for four missing SDK methods each on Functions and Sites. Dynamic Workers is a beta binding; isolate CPU/memory caps are unmeasured.

## 6. Account, teams and auth

**Changed.** Identity covers email signup, password login (plus historical alias), anonymous and email-token/magic-link login, session read/list/revoke, HS256 JWTs bound to sessions, MFA (TOTP, recovery codes, email/custom), passkeys (ES256/RS256, ceremonies, devices), account lifecycle, password policy and Argon2id upgrade on login. OAuth2 covers browser/token flows, PKCE for 13 providers, 50+ adapters, custom-domain providers, OIDC discovery/JWKS and native Apple/Google ID tokens. Users admin supports hashed imports (Argon2, bcrypt, MD5, SHA, PHPass, scrypt, scrypt-modified), labels, prefs, status, verification, impersonation discovery and cascades. Teams cover preferences, memberships, invitations, privacy and last-owner protection. Project keys, scopes, access modes and abuse limits are enforced in D1; the auth crate provides password/token/PKCE/OTP primitives (`b3bee21fba`).

**Verified.** `account-flow-proof.mjs` (13), `users-admin-proof.mjs` (12), `teams-lifecycle-proof.mjs` (13 contracts), `passkey-device-proof.mjs`, `abuse-proof.mjs`, `access-proof.mjs`, plus OAuth2/OIDC SQL proofs (`oauth2-*-proof.sql`, `session-refresh-proof.sql`, `native-oidc-proof.sql`). Teams explicitly covers concurrent last-owner removal, pending owners, membership privacy and organization-header isolation.

**Limits.** Pwned-password lookup is unavailable; SMTP/LDAP are feature-off (LDAP 501). Real provider availability, Apple/Google JWKS rotation, real-authenticator WebAuthn and realtime revocation effects are uncovered. Server Users still lacks 14 SDK methods (admin MFA writes/recovery, passkey admin). Mail requires `AUTH_EMAIL_FROM`.

## 7. Project and Console

**Changed.** Project routes cover the 20 historical policies, keys/scopes, platforms, sealed OAuth2 settings, variables, metadata/prefs/labels, transfers, schedules, video profiles and templates (`0031`, `0033`–`0037`, `0049`, `0057`–`0065`, `0111`). The console project/organization catalogue uses D1 teams, sessions and projects; organization deletion invalidates old-tenant pending events (`8785380c79`). Console bootstrap, redirects and public catalogues (scopes, SDK versions, OAuth2 providers) are generated or served by the Worker (`dd1a60bbc9`). Console admin mode, email templates, alert unsubscribe pages and organization membership checks are implemented. Reimporting a project export without OAuth2 settings clears stale settings.

**Verified.** `project-oauth2-proof.sql`, project-policy scenarios (92 scenarios/34 contracts), `project-keys`, `catalog-projects`, `console-admin-proof.mjs` (7 checks), `console-bootstrap`, `http-origins` and `project-controls`. Candidate/SQL only; the Console audit is static.

**Limits.** `apps/console` is not built (Bun and network dependencies absent); only redirects and console APIs are served. Delegated admin sessions, login alerts and compromised-password checks remain open. Project SMTP, LDAP and preview video profiles account for four missing SDK methods; organization-level keys/accounts and full console navigation remain unproven.

## 8. New services

Present in the working tree; some were not committed at the snapshot and are marked partial in the RFC until their lot proof runs.

| Service | What is ported | Proof | Remaining limit |
|---|---|---|---|
| Avatars | Artwork, initials, QR, remote image, favicon, account/team photos, auth and fetch hardening | `avatars-proof.mjs` | Screenshot needs `_APP_BROWSER_HOST` (404 without); HEIC 501; six project-photo SDK methods partial |
| Webhooks | CRUD, signed deliveries, secrets, ledger, isolation | `webhooks-proof.mjs` | Delivery drains synchronously (50 × 15 s); log-redaction finding pending |
| Videos | Video/rendition/caption/timeline routes, HLS/DASH/CMAF playback | `videos-api-proof.mjs` | Preview-only SDK; no encoding; thumbnail transforms 501; orphan R2 artifacts |
| Migrations | JSON/CSV import-export, downloads, reimport, pagination, scopes | `migrations-api-proof.mjs` | External-provider jobs 501; size-bound/encrypted-export findings |
| Reviews / Advisor | Repositories, installations, review lifecycle, findings, learnings, reports | `reviews-proof.mjs` | No `POST /v1/reviews` (VCS webhook unported); token route 501 |
| Notifications / Usage | Console notification centre, read tracking, logo pixel, usage series | `notifications-usage-proof.mjs` | Metrics without a source return empty series; tracking secret required |
| VCS | Installations, repositories, provider browsing, webhooks, PKCE, locks | `vcs-proof.mjs` | Critical admin-mode finding pending runtime re-verification; provider secrets required |
| S3 | SigV4 buckets/objects, encrypted reads, multipart uploads | `s3-gateway-proof.mjs` | Tagging/versioning 501; SigV4 fix needs runtime proof |
| Alerts / Monitors | Monitor/alert CRUD, search, acknowledgement, audits, usage | `alerts-proof.mjs` | No real probe egress; SQL-level proof |
| Mock | Local OIDC/OAuth2/SMTP/email/proxy fixtures | `mock-routes-proof.mjs` | Development only; fixture origins and `_APP_MOCK_OIDC_PRIVATE_JWK` never in production |
| Embeddings | `POST /v1/embeddings/text`, chunking, error mapping | `embeddings-proof.mjs` | Provider stubbed; no embedding container or credentials |

## 9. Foundations

**Changed.** The workspace adds `crates/utopia/{auth,validators,image,locale,emails,domains,dsn,user-agent}`, `crates/support/php-std` and the `utopia` PHP extension (48 classes, 299 declared methods). The Worker has a shared HTTP core (routing, CORS/origin, error envelope, access/scopes, GraphQL transport), build-time catalogues for scopes, OAuth2 providers, runtimes, frameworks, formats and locales, and a generated contract registry. PHP-compatible JSON/sort/string semantics live in `php-std`. Toolchain: Rust 1.99.1, `worker-build` 0.8.7, `wasm32-unknown-unknown`, Wrangler 4.166.0, compatibility date 2026-11-19.

**Verified.** `cargo test` for the Utopia crates (auth, validators, image, locale), `config-coverage-proof.mjs`, the extension audit ([`extension.md`](extension.md)) and the unit-test audit ([`unit-test-coverage.md`](unit-test-coverage.md)). The 39 automated campaign proofs exercise the assembled Worker, not isolated units.

**Limits.** Worker-module unit tests are largely missing (most marked `Missing` or `Proof only`); scenarios and SQL proofs carry the contract. The PHP extension cannot be built here (no PHP runtime, `php-config`, `libutopia.so`). Three catalogue mismatches were fixed (`rows.read`, `documents.read`, `.war`); OAuth2 parameter ordering is noted as a byte-level difference. No performance result is claimed.

## 10. Operations

**Changed.** `fullboard-migration` exposes local commands (`queue-count-*`, `queue-retry`, `maintenance`, `stats-resources`, `usage-setup`, `vars`, `doctor`) against Wrangler/D1 state (`0c8864c0bb`). The Cron trigger runs ~45 bounded tasks per minute (session/token/transaction expiry, staging-upload failure, outbox retention, storage/build GC, certificate housekeeping, mail backlog); each records success/error in `platform_worker_jobs` (`487a0514cc`, `0119_worker_jobs.sql`). Health routes cover HTTP, version, DB, cache, pubsub, time, certificate, storage, antivirus, geo, usage, stats and queue failures (`f34aad9cc3`). Config now declares Workers Logs, persisted traces at 10% sampling, queue `max_retries = 5` and a DLQ (`f2aeff84f8`). The campaign runner discovers candidate proofs and separates them from A/B manifests (`35fd288ba1`).

**Verified.** `operations-proof.mjs` (14 checks), `health-proof.mjs` (15 scenarios), `worker-scheduler-proof.mjs` (11 checks) and the recorded campaign run (39/0). Runbooks exist for D1 backup/time travel, R2 restore, queue replay, DO recovery, key rotation, deployment and observability.

**Limits.** Everything ran against local Wrangler state; no remote account was touched. Certificates cannot be issued without an edge (expiry is reported, not invented). Mail has no central queue. Each Cron task's error is recorded and swallowed, so alerting must read `platform_worker_jobs`. Performance/capacity remain plans and models.

## Upgrade and operating notes

**Upgrade checklist.**

1. Provision the real D1 database, five R2 buckets (`FILES`, `FUNCTIONS`, `SITES`, `BUILDS`, `AVATARS`), the `EVENTS` queue and DLQ, both Durable Object classes and the Worker Loader.
2. Add ingress (route or custom domain): the tracked config has `workers_dev = false`, `preview_urls = false` and no routes.
3. Set `_APP_DOMAIN`, `_APP_CONSOLE_URL` and a fresh `_APP_OPENSSL_KEY_V1`; do not copy the repository `.env`, which holds the rejected placeholder.
4. Apply migrations and import data before the Worker serves traffic.
5. Deploy the Worker, then smoke-test `/v1/health/db`, `/v1/health/storage` and `/v1/health/queue/failed/:name`.
6. Load the secrets listed below and confirm `doctor` reports no missing mandatory value.

**D1 ordering.** Wrangler applies `crates/fullboard/worker/migrations/*.sql` in filename order and records names in `d1_migrations`. The series is `0001`–`0140` with gaps at `0102`, `0115`–`0117` and `0120`–`0129`; gaps are harmless, but never rename or renumber an applied file.

- Apply schema first, then import in dependency order: **projects → teams → users (memberships) → databases → collections → records/relations → storage buckets → files → file tokens → compute resources/deployments → proxy rules → service data (webhooks, videos, reviews, notifications, usage, alerts, VCS) → messaging**.
- Apply generated SQL after its parent collections; keep one import per project at a time.
- Transforms (`0026`, `0027`, `0029`, `0049`, `0077`) require the exact prior schema and are not idempotent on a partly migrated database.
- The `0101` target-sequence backfill and the `0103` record-query-operator migration are single statements and may approach D1's 30-second limit on large data; batch them outside the migration when needed.
- `platform_worker_jobs` may be absent until `0119` (the loader tolerates it); every other missing table is a runtime error.

**New D1 tables (recent waves).** `0099` list cache; `0100` delivery metrics; `0101` target sequences; `0103` record query operators; `0105` user/team photos; `0106` webhooks + deliveries; `0107` videos/renditions/captions/timelines; `0108` migrations; `0109` review installations/repositories/reviews/findings/learnings/events/usage; `0110` notifications, usage events/gauges; `0111` project transfers, schedules, video profiles; `0112` VCS installations/repositories/detections/PKCE/locks/jobs; `0113` S3 multipart state; `0118` monitors, alerts, sequences, FTS5 search, usage/probe signals; `0119` worker jobs; `0130` outbox `AUTOINCREMENT`; `0131` relation integrity; `0132` record search index; `0133` batch previous snapshot; `0136` upload envelope; `0137` worker lease columns; `0138` schedule claims; `0139` project-scoped ids; `0140` deployment lookup index. The replayed schema has 152 tables (13 FTS5 + 64 shadow, 21 views, 178 triggers, 198 indexes); most are `STRICT` (`platform_record_relations` is the exception). FTS5 virtual tables and triggers are part of the schema and must be restored with a logical backup.

**R2 layout and metadata.** R2 stores bytes only; D1 owns identity, tenant, permissions, size, signature and object key (`platform_storage_files.object_key` is unique). Keys are **not** project-prefixed (`fullboard/files/<token>`, `compute-source/<id>`), so isolation depends on D1. Encrypted objects carry `open-ssl-cipher`, `open-ssl-key`, `open-ssl-version`; an object is encrypted only when its own metadata says so, and a policy change does not rewrite old objects. `sizeOriginal`/`signature` describe plaintext; `sizeActual`/bucket `totalSize` describe stored bytes. Build outputs are written to R2 only after their D1 row exists, keys are generation-scoped and the manifest stores the digest; unpublished outputs are removed after 15 minutes. R2 has no versioning: keys are effectively immutable, but GC deletion is final — restore from an external backup.

**Breaking/behavioural changes.** The Worker never reads the repository `.env`; use Wrangler `[vars]`, secrets and `.dev.vars` (`[vars]` are deleted on deploy unless present in config; secrets survive). Storage encryption fails closed on a missing/placeholder key (500) instead of writing plaintext; existing objects keep their recorded key version. Compressed/encrypted files report stored bytes in `sizeActual` and `totalSize`. Messaging order is the project-wide target `$sequence`, and expired targets are filtered before pagination. Realtime admin mode requires a credential; an unknown impersonation target returns 401. Compute build outputs use the Dynamic Workers format, not historical Linux bytes. Reimporting a project without OAuth2 settings clears them. A verified/pending passkey blocks a project domain change. Unsupported paths now return explicit 501s instead of degrading silently.

**Secrets.** Mandatory: `_APP_OPENSSL_KEY_V1` (JWT, sealed MFA/OAuth2/webhook/compute-variable secrets, token fingerprints, storage encryption), `_APP_OPENSSL_KEY_CURRENT`/`_APP_OPENSSL_KEY_OLDEST`, `AUTH_EMAIL_FROM`, and `_APP_DOMAIN`/`_APP_CONSOLE_URL` for CORS and links. Optional by feature: `APP_PROXY_API_TOKEN`, `_APP_REVIEWS_SECRET`, `_APP_NOTIFICATIONS_TRACKING_SECRET`, `_APP_PWNED_PASSWORDS_DSN`, `_APP_VCS_*_CLIENT_SECRET`, `_APP_VCS_*_WEBHOOK_SECRET`, `_APP_VCS_GITHUB_PRIVATE_KEY`, `_APP_VCS_ORIGIN_PRIVATE_KEY`, `_APP_VCS_ENTIRE_PRIVATE_KEY`. Never in production: `_APP_MOCK_OIDC_PRIVATE_JWK` and `APP_*_FIXTURE_ORIGIN`. Rotation: add `V2`, set `CURRENT=2`, keep `V1`/`OLDEST=1` until all sealed values and encrypted objects are rewritten, then drop `V1`; removing a version makes objects that recorded it unreadable.

**Rollback.** `wrangler rollback` restores code only. D1 has no down migrations and tracks files by name; use expand/contract (additive migration → compatible code → destructive cleanup later). A code rollback across the historical drops (`0026`, `0027`, `0049`) can query a table that no longer exists. D1 Time Travel is whole-database (all tenants), not a per-tenant restore; keep an independent logical export per release. R2 rollback is not automatic. Queue messages retry five times then move to the DLQ, while the D1 outbox remains the authoritative recovery path; rolling back a consumer does not delete queued or DLQ bodies.

| Situation | Rollback action |
|---|---|
| Bad code, schema compatible | `wrangler rollback <version-id>` |
| Bad additive migration, old code still compatible | Roll back code; keep the additive schema |
| Destructive migration already applied | Forward fix with a new migration; never roll code back across the drop |
| Bad data within 30 days, platform-wide restore acceptable | D1 Time Travel to before the change, then re-apply correct migrations |
| One tenant affected | Extract rows from a scratch restore and repair with a reviewed script |
| Lost or overwritten R2 object | Restore from an external backup; GC deletion is final |

## What is not proven

- **A/B parity.** PHP, Composer, Docker and reference DBs are absent; registered parity manifests exist but no reference endpoint was run. Proofs are candidate-only, D1/SQL or Miniflare.
- **Cloudflare deployment.** No credentials, remote D1/R2/Queues/DO, routes, certificates, Email Sending domain or Worker Loaders allowlist were available. `wrangler.toml` is local-only (`-local` names, placeholder D1 id, no ingress).
- **Console frontend.** Bun and network dependencies are absent; `apps/console` was not built. Console coverage is static call-site analysis.
- **External services.** Browser/screenshot, certificate edge, OAuth/VCS/review providers, pwned-password lookup, SMTP/SMS/FCM/APNs and Email Sending were not contacted.
- **Performance/capacity.** Documents define gates and models; no production benchmark or cost measurement was run.

## Known limitations

| Area | Behaviour at the snapshot |
|---|---|
| Storage `zstd` | Upload that would compress with zstd → 501; imported zstd object read → 501 |
| Antivirus | Disabled; health reports `disabled`; buckets accept unscanned uploads |
| Avatars screenshots | No `_APP_BROWSER_HOST` → 404 `avatar_remote_url_failed`; HEIC → 501 |
| Mail queue | No central queue; inline `AUTH_EMAIL` + per-table D1 retry state; Cron retries pending rows and reports the backlog |
| Certificates | No ACME/Cloudflare issuance from Cron; expired rules marked `expiring`, renewal not invented |
| Search / geo filters | Compiled in `database_queries.rs`, no lot proof or A/B comparison; `regex`, `orderRandom`, `leftJoin`, `groupByTimeBucket` → 501 |
| Encrypted values | Operators, filter updates and nested writes carrying ciphertext → 501 |
| Deep relations | Recursion >2 levels, relation objects in the child, grouped operations → 501 |
| GraphQL | 786 operations (551 mutations, 235 queries); 69 have no Rust target and answer `general_feature_unsupported`. The older "46 fields" figure is not reproducible from the current metadata. |
| DocumentsDB / VectorsDB | Nested projections and similarity search unported; remaining query methods → 501 |
| Compute builds | Shell commands, non-prebundled dependencies, Linux runtimes and app logs unsupported |
| Compute lifecycle | Git lifecycle, orphan artifact recovery, build keys, compile-time variables unported |
| MQTT over TCP | No production ingress; TLS 8883 needs Spectrum or equivalent |
| Videos | No encoding/timeline generation; explicit thumbnail transforms and some queries → 501 |
| Reviews | No `POST /v1/reviews`; token route 501 until the VCS webhook is ported |
| S3 gateway | Tagging, versioning and unmodelled subresources → 501 `NotImplemented`; multipart uploads work; SigV4 runtime proof pending |
| SMTP / LDAP | 503 for mail without `AUTH_EMAIL_FROM`; LDAP 501 until configured |
| Pwned passwords | External breach-check service unavailable |
| Realtime admin | Candidate-only proof; `team:` audiences and cross-engine limits unverified |
| Console UI | Not built; only redirects and console APIs are served |

Security: [`security-review.md`](security-review.md) records ten findings (critical VCS admin authorization, high storage-key placeholder and S3 SigV4, plus avatars, webhooks, migrations and outbound fetch). [`security-verification.md`](security-verification.md) now closes 20 tracked findings at **16 fixed, 4 partial, 0 open**; the partials are avatar capture/SSRF (`#4`), VCS session `$permissions` (`#7`), outbound DNS pinning (`#10`) and the avatar decode budget (`#17`). SigV4 and the VCS receipt `exp` are fixed with runtime caveats, so a disposable run is still required before calling them verified.

### External blockers

- **A/B campaign:** PHP, Composer, Docker and the reference databases are absent; the final campaign in RFC §3 has not run.
- **Cloudflare deployment:** credentials, remote D1/R2/Queues/DO, ingress, certificates and account allowlists are absent.
- **Console build:** Bun and network dependencies are absent, so `apps/console` is not rebuilt.
- **External integrations:** browser service, certificate edge, OAuth/VCS/review providers, breached-password lookup, SMTP/SMS/FCM/APNs and Email Sending need accounts, secrets and local counterparts.
- **Security proof:** the VCS/S3/storage fixes need a disposable runtime test; a static fix is not a verified fix.

## Verification index

- Registry/status: [`migration-status.md`](migration-status.md), RFC [`migration-rust-cloudflare.md`](../rfc/migration-rust-cloudflare.md).
- Schema: [`data-model.md`](data-model.md), `crates/fullboard/worker/migrations/`.
- Proofs: `crates/fullboard/migration/fixtures/*-proof.*`, scenarios in `crates/fullboard/migration/scenarios/`.
- Coverage: [`sdk-api-coverage.md`](sdk-api-coverage.md), [`console-api-coverage.md`](console-api-coverage.md), [`e2e-coverage.md`](e2e-coverage.md), [`config-coverage.md`](config-coverage.md), [`unit-test-coverage.md`](unit-test-coverage.md).
- Operations: [`operations.md`](operations.md), [`deployment.md`](deployment.md), [`observability.md`](observability.md), [`capacity.md`](capacity.md), [`performance.md`](performance.md).
- Reproduce: `crates/fullboard/migration/run-local-campaign.sh --list`, then run the runner; D1 proofs use local Miniflare SQLite, service proofs use Miniflare v5.