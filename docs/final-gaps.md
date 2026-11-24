# Final gap review — Rust/Cloudflare port

**Status: read-only review, 2026-11-24T22:56Z.** This is the consolidated list of
remaining gaps before the final campaign, as requested by the documentation index
([`docs/README.md`](README.md), "Pending documents"). It does not modify code,
configuration, scenarios, the RFC or any existing document.

- **Reference:** `f5ceb0b92ad128b13f81110b85f63d044d426654`, the commit the migration
  tool reads (`crates/fullboard/migration/src/main.rs`, `REFERENCE`).
- **Candidate snapshot:** HEAD `2c1b24760300a3915510f0ca01194dae49d5fbe1` plus 139
  untracked paths; worker `src/` SHA-256
  `7edca67f69939b31f0c2907f6df544660d1aefae865ed34fb9d7b3e4cee238c6`.
- **The tree was being written while this review ran.** The docs set grew from 20 to 32
  files, HEAD moved through `a2479371`, `6b13f2fa`, `092b41cc` and `2c1b2476`, and
  several worker modules were committed between 22:00Z and 22:56Z. A documented gap can
  therefore close between two reads. Every finding below was re-verified against the
  cited source at the snapshot above; re-check the line before acting.
- **Not run:** the Worker was not built or deployed, no request was sent to a running
  instance, and no A/B scenario was executed. This is static source analysis. The
  existing local proofs are the only runtime evidence.

## 1. Headline counts

| Category | Items | Meaning |
|---|---:|---|
| **(a) True missing code, not previously documented** | **6** | Stubs or missing jobs found in source that no existing report lists as open |
| **(b) Documented / intentional limits** | **20** | Open gaps already named by `data-import`, `security-review`, `error-consistency`, the RFC or a module note. The former route-gap item (B1) closed during this review |
| **(c) Cloud-only surfaces** | **15 services** | No HTTP route exists in this repository's PHP reference; cannot be implemented from it |
| **(d) Unverified-but-implemented** | **8 areas** | Handlers/proofs exist but no reference A/B run or no registered parity scenario |

Route-level result: **851 reference HTTP declarations; all 851 have a dispatcher arm and
a handler (100 %).** The 22:05Z `api-mapping.md` still reports 15 missing; those 15
landed before this snapshot: the `/v1/projects/:projectId/webhooks` family
(`webhooks.rs:99-121`), the `/v1/teams/:teamId/photo` aliases (`avatars.rs:31-45`), and
the DocumentsDB/VectorsDB index writes plus the two relationship aliases
(`catalog_writes/indexes.rs:69-115`). No route gap remains.

SDK-level result (derived here, not regenerated): every locked SDK method now maps to a
route arm, including `documentsDB.createIndex`/`deleteIndex` and
`vectorsDB.createIndex`/`deleteIndex`. This is a route-level statement, not a behavioural
parity claim. The 26-method missing count in
[`sdk-api-coverage.md`](sdk-api-coverage.md) is stale (see §7).

---

## 2. (a) True missing code — new findings

These are not assigned to an active module in the current reports and are not listed as
documented limits. Each is a silent or misleading behaviour rather than an explicit
"not supported" response, which is why it survives a route-level audit.

### A1 — LDAP authentication is a stub; the LDAP test reports success without connecting

- **Reference:** `src/Appwrite/Platform/Modules/Account/Http/Account/Sessions/LDAP/Create.php:145-158`
  reads `project.ldap` and calls `(new Client(...))->authenticate($username, $password)`.
  `Project/Http/Project/LDAP/Tests/Create.php:80` performs the bind and answers 204 only
  on success.
- **Rust:** `crates/fullboard/worker/src/account/ldap.rs:33-43` returns **424
  `user_ldap_directory_error`** whenever hosts/baseDn are configured, and **501** when
  they are not; it never attempts a bind. `crates/fullboard/worker/src/project/ldap.rs:338-349`
  now returns **501 `general_service_unsupported`** for the test route (the earlier
  false-success 204 was fixed during this review).
- **Impact:** enterprise directory sign-in is impossible. The test route is now honest
  about the missing transport, but the sign-in route replies 424 "could not be reached"
  even when the directory is reachable, which misdescribes the cause. The route is marked
  `implemented` in `api-mapping.md`, so a route-level audit does not catch it.
- **Evidence:** the unconditional 424 (`account/ldap.rs:36-41`); the "no LDAP transport"
  comment and 501 (`project/ldap.rs:338-349`).
- **Status:** **new** as an unimplemented feature. `api-mapping.md` says the route is
  implemented; no report states that the transport is absent. `e2e-coverage.md` only
  notes that the LDAP suites have no scenario.

### A2 — Project SMTP settings are stored but never used; the SMTP test always succeeds

- **Reference:** `Project/Http/Project/SMTP/Tests/Create.php:140-215` enqueues a mail
  with the supplied/configured SMTP host, port, credentials and sender; the mail worker
  reports a delivery error when the server refuses.
- **Rust:** `crates/fullboard/worker/src/project/smtp.rs:282-297` now returns **501
  `general_service_unsupported`** for the test route (the earlier false-success 204 was
  fixed during this review). The real gap remains: `crates/fullboard/worker/src/email.rs:10-37`
  builds every message from `AUTH_EMAIL_FROM`/`AUTH_EMAIL` only; the project `smtp`
  object is never read for delivery.
- **Impact:** saving project SMTP settings has no effect on transactional mail — account,
  MFA and team mail still go through `AUTH_EMAIL`, with no error or warning on the save.
  The test route now refuses honestly, but configuration remains decorative.
- **Evidence:** the "no SMTP transport" comment and 501 (`project/smtp.rs:282-297`);
  `Mailer` construction only from `AUTH_EMAIL` (`email.rs:10-37`).
- **Status:** **new** for the delivery path. The test false-success part is fixed.

### A3 — `/v1/projects/:projectId/schedules` writes rows that no worker consumes

- **Reference:** `Projects/Http/Schedules/Create.php:167` creates a `schedules` document;
  `Platform/Workers/Functions.php:357-414` claims it (`forUpdate`, `active=false`),
  enqueues the execution and deletes the schedule. `Appwrite/Schedule/Source/Database.php:143`
  lists the same collection for the generic scheduler.
- **Rust:** `crates/fullboard/worker/src/project/directory/schedules.rs:186-227` inserts
  into `platform_schedules` and writes the audit/event. A search of
  `crates/fullboard/worker/src` finds **no other reader** of `platform_schedules`.
  Recurring functions use a different table:
  `project/function_executions/recurring.rs:66-69` reads
  `platform_function_schedules`.
- **Impact:** a schedule created through the API is inert: no execution and no message
  ever fires for it. The Console list shows the schedule because it reads the same row.
- **Evidence:** `INSERT INTO platform_schedules` at `schedules.rs:188`; no `SELECT ...
  FROM platform_schedules` outside that file; the recurring loop's table at
  `recurring.rs:69`.
- **Status:** **new at runtime.** `data-import.md:233` calls the table "console CRUD
  only" and `data-model.md:925` notes the duplicate models, but no report states that the
  runtime never dispatches these rows.

### A4 — General abuse/throughput limits are not enforced outside auth, avatars, GraphQL and videos

- **Reference:** 134 actions declare `label('abuse', ...)`, e.g.
  `Storage/Http/Buckets/Files/Create.php:100`,
  `Databases/Http/Databases/Collections/Documents/Create.php:78`,
  `Teams/Http/Memberships/Create.php:80`,
  `Tokens/Http/Tokens/Buckets/Files/Create.php:48`. `tests/e2e/General/AbuseTest.php`
  exercises document, transaction, file, membership, token and avatar limits.
- **Rust:** the shared write counter landed during this review
  (`crates/fullboard/worker/src/access.rs:464-506`): it paces Databases/TablesDB/
  DocumentsDB/VectorsDB writes (120/min create/update, 60/min delete), Storage file
  writes and Tokens writes (60/min); Teams memberships use `Kind::TeamInvitation`. The
  remaining reference families have no counter: **Reviews 11, Proxy 4, Usage 2,
  Organization 2, Console 2, Advisor 1** (22 declarations).
- **Impact:** the database/storage/token DoS surface is now covered; an authenticated
  caller can still hammer review, proxy, usage, organization-transfer, console-alert and
  advisor routes beyond the reference limits. This is an availability/abuse exposure,
  not a data leak.
- **Evidence:** `write_class` returns `None` for those namespaces
  (`access.rs:490-506`); the 134 reference labels show the expected limits.
- **Status:** **new residual**, much narrower than the pre-22:56 tree. `e2e-coverage.md`
  risk #8 still says no scenario covers abuse.

### A5 — `deployments/vcs` works for GitHub only; every other provider returns 501

- **Reference:** `Functions/Http/Deployments/Vcs/Create.php:109-123` loads the
  installation and calls `VcsFactory::fromInstallation($installation)`; the factory
  supports GitHub, GitLab, Gitea, Bitbucket, Entire and Origin (the same providers the
  Rust `vcs.rs` accepts).
- **Rust:** `crates/fullboard/worker/src/project/compute/remote.rs:196-201` returns
  **501 `general_service_unavailable`** when `installation.provider != "github"`.
- **Impact:** `POST /v1/functions/:id/deployments/vcs` and the Sites equivalent fail for
  every non-GitHub connection, although the routes are counted served by
  `api-mapping.md` (Functions/Sites "0 missing").
- **Evidence:** the provider check at `remote.rs:196`; the GitHub-only tarball URL and
  token path at `remote.rs:211-220`.
- **Status:** **new**.

### A6 — Migration import/export routes return 202 but execute synchronously

- **Reference:** `Migrations/Http/Migrations/JSON/Imports/Create.php:221-228` enqueues a
  `MigrationMessage` and returns 202; the `worker-migrations` consumer performs the
  transfer.
- **Rust:** `crates/fullboard/worker/src/migrations/transfer.rs:158` and `:274` call
  `run(env, db, grant, &mut model).await?` **before** returning the 202. `run()` parses
  the JSON/CSV and writes rows/objects inline.
- **Impact:** a large import or export blocks the request until it finishes or hits the
  Worker request/CPU limits; the client has already been told 202, and a retry can
  duplicate or conflict with the still-running work. The reference's queue separation is
  lost.
- **Evidence:** `jobs::create(...)` followed by `run(...)` in the same handler
  (`transfer.rs:158`, `:274`).
- **Status:** **new**.

---

## 3. (b) Documented / intentional limits

These are real gaps, but each is already named somewhere in the tree. They are kept in
one place so the final campaign does not rediscover them as "new". "Docs" names the file
that already records the gap. **B1 (the 15 missing routes) closed during this review;
all 851 declarations now have an arm, so it is reported in §9 instead of here.**

| ID | Gap | Evidence | Docs |
|---|---|---|---|
| **B2** | **Import residual**: no object mode for avatar photo bytes or video R2 artifacts; `reviewChats` has no table. The 11 service importers (`webhooks-sql`, `videos-sql`, `schedules-sql`, `vcs-sql`, …), `record-relations-sql` and `alertsUnsubscribed` in `users-sql` now exist. | `main.rs:1353` usage (no `avatars-objects`/`videos-objects`); `services.rs:3992-3999` writes photo metadata only; `services.rs` has no review-chat writer | `data-import.md` §6.2-§6.3, §9 (its "29 missing" count is stale) |
| **B3** | **Console notifications are never created**: `platform_notifications` has read/update paths only; no `INSERT` in the Worker. | `notifications.rs` list/get/update; no `INSERT INTO platform_notifications` anywhere under `worker/src` | `data-model.md:1005` |
| **B4** | **Monitors are never evaluated**: no evaluator job reads `platform_monitors`; the API can create a monitor but it cannot fire. | no `platform_monitor*` consumer in `workers/` or `events.rs` | `operations.md` §13.2 item 6 |
| **B5** | **VCS webhook jobs have no consumer**: `platform_vcs_jobs` is inserted, never selected/updated, so a push never creates a deployment. | `vcs.rs:5075` insert; no `FROM platform_vcs_jobs`/`UPDATE platform_vcs_jobs` in `worker/src` | `data-model.md:1000` |
| **B6** | **No video transcoder**: renditions stay `pending`; only metadata/playback routes work. | no encoder in `workers/` or `events.rs`; `videos/api.rs` creates `status:"pending"` | `architecture.md:302`, `data-model.md` §3.10 |
| **B7** | **`worker-stats-usage` has no writer**: usage *events* are read but never produced; only resource gauges are written. | `workers/stats.rs` header; no writer for `platform_usage_events` | `data-model.md:565` |
| **B8** | **Realtime console tail is rejected**: `console.tail*` subscriptions return a policy error; no tail authorization/termination. | `realtime/protocol.rs:96-97` | `e2e-coverage.md` §5 #6 |
| **B9** | **GraphQL fields whose REST handler is missing** (the RFC records 46 at its snapshot) resolve to 404/error. | `graphql.rs:31`; generated schema metadata | `rfc/migration-rust-cloudflare.md` line 37 |
| **B10** | **DB query operators still 501**: `regex`, `orderRandom`, joins, aggregates; full-text search needs a declared index. | `database_queries.rs:854-866`; `records.rs:359-370` | RFC, `api-mapping.md` Databases row |
| **B11** | **Storage `zstd` and antivirus return 501**; `gzip`/none work. | `storage/files/upload.rs:75-80`; `storage/files/compression.rs:4-6` | RFC line 39 |
| **B12** | **S3 multipart, signed copy and folder markers return 501**; only single PUT/GET/HEAD/DELETE and simple copy. | `s3.rs:31-35`, `:725-743`, `:1083-1115` | `api-mapping.md` S3 row, `e2e-coverage.md` §4.1 |
| **B13** | **External migration providers (Appwrite/Firebase/NHost/Supabase) return unsupported**: no outbound provider API access; JSON/CSV transfers work. | `migrations/providers.rs:291-295` | RFC "migration provider/transfer effects" |
| **B14** | **Reviews external effects**: repository token returns 501 (no GitHub App client); usage returns 404 because no chat is queued; `reviewChats` are not stored. | `reviews/repository.rs:356-392` | `data-import.md:388` |
| **B15** | **Phone OTP is not delivered**: `_APP_SMS_PROVIDER` only enables the route; no SMS is sent. Mock numbers are the only usable codes because the code is generated locally. | `account/phone.rs:139-141`, `:246-267`, `:591-593` | RFC line 132 ("la vérification téléphonique … reste à couvrir") |
| **B16** | **Messaging network delivery is absent**: the message planner only publishes MQTT; no email/SMS/APNs send path. Provider test adapters exist for Resend/Mailgun/SendGrid/Twilio/mock, but the message dispatch never calls them. | `messaging/dispatch/mqtt.rs`; `messaging/providers/delivery.rs:9-12`; no `delivery::send` from dispatch | RFC messaging section ("Les livraisons sur le réseau … restent à porter") |
| **B17** | **No deployment retention and no screenshot capture**: old deployments are not pruned; screenshot fields are preserved as imported. | no retention code; `workers/mod.rs` header notes no screenshot service | `e2e-coverage.md` §4.1/§5 #28, `architecture.md` §3.4 |
| **B18** | **Project transfer rows have no expiry sweep**: `platform_project_transfers` stores a secret and expiry but no scheduled cleanup. | `data-model.md:103-104`; no transfer sweep in `workers/` | `data-model.md` §3.2 |
| **B19** | **No DLQ consumer**: the queue has retry configuration but no dead-letter consumer; recovery relies on the outbox/Cron. | `observability.md` §5.3 | `observability.md` |
| **B20** | **`POST /v1/jobs/event` is a signed no-op**: it verifies HMAC and returns 204 but never enqueues or applies a jobs event, because the build pipeline is native. | `project/compute/jobs.rs:10-38` | module note only |
| **B21** | **Error status/type contract mismatches** remain (F-01…F-21). The top 15 are listed in `error-consistency.md`; the most visible verified here are: any `Authorization` header → 501; 32 sites of unknown `general_conflict`; cursor 404 vs 400; `storage_invalid_file` 400 vs 403. | `access.rs:347-348`; `project/smtp.rs:145`; `notifications.rs:149-153`; `storage/files/upload.rs:440` | `error-consistency.md` §6 |

---

## 4. (c) Cloud-only surfaces — not implementable from this reference

These have no HTTP action under `src/Appwrite/Platform/Modules/**` in this fork. They
are Appwrite Cloud control-plane APIs (or newer APIs absent from this reference), not
gaps in the Rust port. Counts are Console call sites from
[`console-api-coverage.md`](console-api-coverage.md); the total is 554.

| Surface | Call sites | Why it cannot be ported |
|---|---:|---|
| Custom domains + DNS | 107 | No PHP route; Cloud DNS control plane |
| Organization billing/invoices/add-ons/credits | 86 | No PHP route |
| AI agent / assistant | 67 | No `/v1/agent/**` route in this fork |
| App distribution (`apps`) | 59 | No PHP route |
| Dedicated PostgreSQL | 31 | Cloud-only |
| Dedicated MySQL | 25 | Cloud-only |
| Product analytics | 23 | No PHP route |
| OAuth2 provider-server (consent/token/PAR) | 21 | No PHP route |
| WAF | 18 | Cloud-only |
| Dedicated DB backups | 16 | Cloud-only |
| Affiliates | 13 | Cloud-only |
| Cloud manager | 12 | Cloud-only |
| Activities/audit feed | 3 | No PHP route |
| `/v1/account/zero` project claim | 2 | Cloud-only |
| Growth conversations | 1 | Cloud-only |

The Console frontend itself (`apps/console`, 512 route sources) is also outside the
Worker: the Worker serves redirects and APIs, not the Bun/TanStack bundle
(`architecture.md` R13, `deployment.md`).

---

## 5. (d) Unverified-but-implemented

These have code (and often a local proof) but no reference-side measurement, so they
must not be reported as parity.

| ID | Area | Why unverified |
|---|---|---|
| **D1** | 10 service suites have no registered parity manifest: Avatars, Alerts, Migrations, Notifications, Reviews, Tokens, Usage, VCS, Videos, Webhooks | `e2e-coverage.md` §4.3; several now have proof `.mjs` files, but a proof is not a registered scenario |
| **D2** | 2,970 registered scenarios (140 manifests) have not been executed against the PHP reference | PHP/Docker absent; `migration-status.md` "Blocages externes" |
| **D3** | 9 candidate-only manifests / 55 scenarios, including `database-spatial`, `storage-compression`, four realtime limit/tail proofs and `realtime-relationship-peer-events` | `parity_http.rs`/`parity_realtime.rs` registration lists |
| **D4** | The newly wired routes have no proof or scenario: project SMTP/LDAP, project video profiles, users MFA/passkeys, function/site templates, template/VCS deployments, schedules, stages, transfers, organization keys | `api-mapping.md` "behavioural proofs outstanding"; no `smtp`/`ldap` proof file |
| **D5** | `config-coverage-proof.mjs` was not rerun after the scope/format fixes | requires `cargo check` output; source now contains the two missing scopes and `war` |
| **D6** | The Console UI was not installed, built or exercised | Bun absent; `console-ui-coverage.md` snapshot |
| **D7** | No Cloudflare deployment or remote verification exists | `deployment.md`; no credentials/resources |
| **D8** | Error-contract and security findings are static, not runtime-reproduced | `error-consistency.md`, `security-review.md` status lines |

---

## 6. Wrong statuses and cross-tenant checks

### 6.1 Status/type mismatches still present

All are documented in [`error-consistency.md`](error-consistency.md); they are repeated
here because they are client-visible and were re-verified in source.

| Finding | Verified site | Mismatch |
|---|---|---|
| F-01 | `access.rs:347-348` | Any non-empty `Authorization` header (or `mode=admin` on a non-admin route) returns **501 `user_auth_method_unsupported`** instead of being ignored/401 |
| F-08 | 32 sites, e.g. `project/smtp.rs:145` | **409 `general_conflict`** is not a reference type |
| F-09 | `notifications.rs:149-153`, `catalog_page.rs:119-122` | `general_cursor_not_found` is **404** in 9 sites while the reference declares 400 and other Worker sites use 400 |
| F-10 | `storage/files/upload.rs:440`, `avatars/photo.rs:347` | `storage_invalid_file` is **400**; reference is **403** |
| F-12 | `account/abuse.rs:143-151` | 429 lacks `X-RateLimit-Limit` (present on success only) |
| F-20 | S3 contention paths | **500 `InternalError`** instead of 503 `SlowDown` |

The full list and fixes are in `error-consistency.md` §4 and §6. They are scope/contract
gaps, not missing routes.

### 6.2 Cross-tenant

- The critical VCS `mode=admin` bypass reported in `security-review.md` finding 1 is
  **fixed**: the admin branch now runs the same `GRANTED` predicate as project settings
  (`vcs.rs:444-476`), and the session branch checks role + project `$permissions`
  (`vcs.rs:480-510`).
- S3 SigV4 (finding 3) is fixed: the expected digest is hex-encoded before the
  constant-time compare (`s3/auth.rs:169`).
- The storage master key (finding 2) rejects the shipped placeholder
  (`storage/files/encryption.rs:103`).
- Migration export objects (finding 6) now use the storage envelope and report
  `encryption: envelope.is_some()` (`migrations/transfer.rs:1385-1422`).
- Webhook delivery (finding 5) is drained by Cron (`events.rs:54`), not by API traffic.
- Public avatar fetches (finding 17) now use an abuse counter
  (`avatars/generated.rs:191-212`).
- The new project/user/schedule modules bind every query to `project_id` and the caller
  grant; spot checks of `project/videos.rs`, `project/smtp.rs`, `project/ldap.rs`,
  `account/users/mfa.rs`, `account/users/passkeys.rs`, `project/directory/schedules.rs`
  and `project/directory/organization_keys.rs` found no missing tenant predicate.
- **No new cross-tenant predicate gap was found in this review.** The architectural
  risk remains (hand-written SQL, one D1 database, the key branch before service flags:
  `architecture.md` R1-R3); it is not a specific defect.

---

## 7. Documentation and registry drift (not a code gap)

This is the largest remaining risk to the final campaign: several reports still describe
the pre-22:00 tree. They should be regenerated or annotated before being used as a
checklist.

| Document | Stale claim | Current source |
|---|---|---|
| `sdk-api-coverage.md` | 26 normal methods missing; top 25 includes SMTP/LDAP/templates/users MFA/passkeys | All named routes have handlers, including the four `documentsDB`/`vectorsDB` index methods. Recompute the lock comparison; no SDK route gap remains at this snapshot |
| `console-api-coverage.md` | 44 missing call sites; sections A-E | Every route in A-E now has an arm: monitors (`alerts.rs`), VCS PATCH (`vcs.rs`), templates/deployments (`project/compute/{templates,jobs,remote}.rs`), SMTP/LDAP (`project/{smtp,ldap}.rs`), users MFA/passkeys (`account/users/{mfa,passkeys}.rs`), video profiles (`project/videos.rs`) |
| `console-ui-coverage.md` | Rows 2-12 "blocked" on the same missing routes | Same evidence; only Cloud-only and genuinely missing UI flows remain |
| `e2e-coverage.md` | `/projects/:id/schedules` CRUD absent; templates/users MFA absent | `project/directory/schedules.rs`, `project/compute/templates.rs`, `account/users/{mfa,passkeys}.rs` exist and are wired |
| `config-coverage.md` | Two open mismatches: `rows.read`, `documents.read`, `war` | Fixed: `project/keys/scopes.rs:39,46`; `s3.rs:67` (11 formats) |
| `security-review.md` | Findings 1,2,3,5,6,17 open | Fixed in source (see §6.2); residual is outbound DNS pinning/browser egress (R9) |
| `data-import.md` | 29 missing importers | 11 service importers + `record-relations-sql` now registered (`main.rs:1378-1388`); residual is avatar/video objects, review chats, `alertsUnsubscribed` |
| `architecture.md` §3.4 | Webhook delivery not called by Cron | `events.rs:54` calls `webhooks::drain` |
| `api-mapping.md` | 15 missing routes | All 15 are now implemented: webhooks (`webhooks.rs:99-121`), team photos (`avatars.rs:31-45`), DB indexes and relationship aliases (`catalog_writes/indexes.rs:69-115`) |
| `migration-status.md` | Registry snapshot 1,510 contracts / 112 discovered | The binary at `target/debug` predates the current tree; `contracts` still reports implemented routes such as `/v1/jobs/event`, `/v1/functions/templates` and `/v1/users/:id/passkeys` as `discovered` |

Re-run the route comparison before using any of the stale tables; the source is the
authority at this snapshot.

---

## 8. Top 20 prioritised gaps

Ranking is by user impact first (broken flows, data loss, security), then by breadth.
“New” marks a finding from §2; “doc” marks a gap already recorded elsewhere.

| # | Gap | Class | Why it ranks here |
|---:|---|---|---|
| 1 | LDAP authentication is a stub; the test now returns 501 (A1) | New | Enterprise sign-in is impossible; the test is honest but the feature is absent |
| 2 | Project SMTP is not used for transactional mail; the test now returns 501 (A2) | New | Custom email setup is decorative; all mail still goes through `AUTH_EMAIL` |
| 3 | Project schedules are never consumed (A3) | New | Scheduled executions/messages silently never fire |
| 4 | Avatar bytes, video artifacts and review chats are not imported (B2) | Doc | Silent data loss at cutover; avatars/videos cannot be reconstructed |
| 5 | Messaging does not deliver over email/SMS/APNs; only MQTT is published (B16) | Doc | The messaging product accepts and schedules messages but never sends them |
| 6 | Phone OTP is never delivered; only mock numbers work (B15) | Doc | Phone login/verification is unusable outside test fixtures |
| 7 | Monitors are never evaluated (B4) | Doc | Monitoring/alerting UI is inert |
| 8 | VCS webhook jobs are never consumed (B5) | Doc | Git push does not create a deployment |
| 9 | VCS deployment is GitHub-only (A5) | New | GitLab/Gitea/Bitbucket/Entire/Origin connections cannot deploy |
| 10 | Migration import/export is synchronous behind a 202 (A6) | New | Large transfers can time out and retry ambiguously |
| 11 | Console notifications are never inserted (B3) | Doc | Notification centre is permanently empty after migration |
| 12 | No video transcoder (B6) | Doc | Renditions stay pending; video feature is metadata-only |
| 13 | `worker-stats-usage` has no writer (B7) | Doc | Usage-event charts are empty |
| 14 | Function/Site deployment retention and screenshots are absent (B17) | Doc | Old deployments accumulate; screenshot fields never refresh |
| 15 | Residual abuse limits on 22 review/proxy/usage/organization/console/advisor routes (A4) | New | Lower-volume DoS surface remains; DB/storage/tokens are now covered |
| 16 | Error contract mismatches: F-01, F-08, F-09, F-10 (B21) | Doc | 501 on `Authorization`, unknown `general_conflict`, cursor 404, file 400 vs 403 |
| 17 | DB `regex`, joins, aggregates and random order return 501 (B10) | Doc | Console offers operators that fail |
| 18 | Storage `zstd` and antivirus return 501 (B11) | Doc | A bucket can be configured into a state that rejects uploads |
| 19 | S3 multipart/copy/folder operations return 501 (B12) | Doc | AWS SDK multipart clients cannot use the gateway |
| 20 | Realtime console tail is rejected (B8) | Doc | Console live tail cannot be used |

---

## 9. No remaining code gap found

Areas checked exhaustively enough to say "no undiscovered code gap" at this snapshot
(route-level, not behavioural parity):

1. **HTTP route dispatch.** 851 declarations were compared with the current route tables;
   all 851 have a dispatcher arm and a handler. All 79 Account, 47 Users, 132 Project,
   34 Functions, 27 Sites, 52 Messaging, 14 Storage, 13 Teams, 16 Organization,
   8 Locale, 15 Health, 19 Mock, 12 Proxy and 25 Videos declarations are served.
   The previously missing SMTP/LDAP/video-profile/user MFA/passkeys/templates/jobs,
   project-webhook, team-photo and DocumentsDB/VectorsDB index families were verified in
   the working tree (`project/{smtp,ldap,videos}.rs`, `account/users/{mfa,passkeys}.rs`,
   `project/compute/{templates,jobs,remote}.rs`, `webhooks.rs:99-121`,
   `avatars.rs:31-45`, `catalog_writes/indexes.rs:69-115`).
2. **SDK surface.** Every locked method, including the four `documentsDB`/`vectorsDB`
   index methods, maps to a route arm. The 26-method count in `sdk-api-coverage.md` is
   stale.
3. **SDK-visible create/delete statuses.** Spot checks of account, session, team, bucket,
   database, document, function, site, messaging provider/topic/message and schedule
   creates return 201; deletes return 204; SMTP/LDAP tests now return 501 instead of the
   earlier false-success 204 (A1/A2). No new status mismatch beyond
   `error-consistency.md` was found.
4. **Config catalogues.** The two documented mismatches are fixed: `rows.read` and
   `documents.read` are present in `project/keys/scopes.rs` (lines 39 and 46), and
   `war` is in `s3.rs`'s 11-entry format map (line 67). No other catalogue difference was
   found in the files checked (scopes, storage formats, MIME maps, auth methods,
   services, protocols, video codecs, alert types).
5. **Security review findings.** The critical VCS admin bypass, S3 SigV4 rejection,
   storage key placeholder, synchronous webhook delivery, migration export plaintext and
   avatar rate-limit findings are fixed in source. The remaining items are the
   architectural DNS-pinning/browser-egress risks (R9), not new defects.
6. **Cross-tenant boundaries.** New project/user/team/schedule/key modules scope reads
   and writes by `project_id` and the caller grant; no new cross-tenant predicate gap was
   found. The VCS admin fix was re-read, not trusted from the report.
7. **Webhooks (both families).** List/create/get/update/delete/secret/signature, the
   `/v1/projects/:id/webhooks` aliases and Cron delivery are present. No route gap.
8. **Realtime/MQTT limits.** Connection, guest, all-factor, channel, subscription and
   frame limits are implemented (`realtime.rs`, `protocol.rs`); MQTT revalidates the
   session on each delivery (`mqtt/auth.rs:61-69`). Only the console tail is missing.
9. **Importers.** 29 `*-sql` commands are registered (15 original + 11 service + 
   `record-relations-sql` + others); the residual is the object/metadata items in B2,
   not a wholesale missing service domain.
10. **Database schema/records/transactions.** All canonical schema, record, transaction,
    relationship, cascade and list-cache routes exist, including the DocumentsDB/VectorsDB
    index writes and relationship aliases (`catalog_writes/indexes.rs:69-115`). The
    remaining gaps are the explicit 501 operators in B10.
11. **Storage buckets/files/tokens/push.** All 14 canonical declarations and the file
    token routes exist; the explicit 501s are `zstd`, antivirus and S3 multipart (B11/B12).
12. **Console APIs.** All previously missing in-scope Console routes now have a handler;
    the only remaining Console surface is Cloud-only (c).

---

## 10. Reproduction

```sh
cd /home/mabza/.t3/projects/fullboard
git rev-parse HEAD
find crates/fullboard/worker/src -name '*.rs' -print0 | sort -z | xargs -0 cat | sha256sum

# route declarations and missing count (current api map)
grep -c "setHttpPath" $(find src/Appwrite/Platform/Modules -name '*.php') 2>/dev/null | tail -1
sed -n '/Missing declarations by service/,/Total/p' docs/api-mapping.md

# the six new findings
nl -ba crates/fullboard/worker/src/account/ldap.rs | sed -n '33,43p'
nl -ba crates/fullboard/worker/src/project/smtp.rs | sed -n '282,300p'
grep -rn "platform_schedules" crates/fullboard/worker/src
nl -ba crates/fullboard/worker/src/project/compute/remote.rs | sed -n '196,201p'
nl -ba crates/fullboard/worker/src/migrations/transfer.rs | sed -n '158p;274p'

# importers registered
sed -n '1353p;1378,1388p' crates/fullboard/migration/src/main.rs

# scenario registration
grep -c 'include_str!("../scenarios/' crates/fullboard/migration/src/parity_http.rs
grep -c 'include_str!("../scenarios/' crates/fullboard/migration/src/parity_realtime.rs
```

## 11. Caveats

- The tree changed under this review: HEAD moved from `a2479371` to `6b13f2fa`, the docs
  set grew from 20 to 32 files, and the worker SHA changed several times. The findings
  were stable across those reads, but re-run the commands before using a line number.
- The "all 851 routes have an arm" result is a source re-verification of the
  `api-mapping.md` audit (whose 15-route table predates the last three fixes); it is not a
  runtime measurement.
- "No remaining code gap found" means no *route-level* gap in the checked areas. It does
  not claim behavioural parity: the 2,970 registered scenarios have not been executed
  against the reference, and the partial behaviours in B3-B21 remain.
- New finding A3 is the remaining place where an endpoint reports success (201) without
  doing the work. A1/A2/A5 now fail explicitly; A4 is an absent control; A6 does the work
  but in the wrong execution model.