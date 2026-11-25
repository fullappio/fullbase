# Final report — Rust/Cloudflare migration

**Status: consolidated, read-only, measured 2026-11-25T00:52Z.** This document
adds no code, configuration, scenario, RFC text or proof result; every figure is
cited to a source file, a command run during this pass, or a recorded run.

**The tree is still moving.** At the first measurement HEAD was `2bef6fc8cd`, 44
dirty entries, 286 commits since the reference; later reads were at
`afde8ac100` (287). Migration files moved from 126 to 131 during the pass
(three `0141_*` files, `0142`, `0143`), and a further E2E manifest batch
appeared. §11 lists every count that changed and every contradiction left in
documents this report does not own.

| | |
|---|---|
| Reference | Appwrite `f5ceb0b92ad128b13f81110b85f63d044d426654` |
| Branch | `work/migration-rust-cloudflare` — 286 commits since the reference at the first measurement (287 at the last read) |
| Verification level | Static audits + candidate-side D1/Miniflare/SQL proofs; **no PHP reference, no A/B run, no Cloudflare deployment, no Console build** |
| Rule of precedence | The cited source file wins over prose, including this table; every row below carries its own measurement time |

## 0. Summary

| Area | Current value | Source and status |
|---|---|---|
| Contracts | **1,510** total: 551 implemented-unverified (36.5%), 343 partial (22.7%), 570 review (37.7%), 37 discovered (2.5%), 8 resolution (0.5%), 1 blocked | [`registry-final.md`](registry-final.md) regenerated 2026-11-25T00:08Z and refreshed during this pass, re-read at 00:46Z — **verified from source at that date** |
| HTTP routes | **851 / 851** reference declarations have a dispatcher arm and a handler; 42 dispatch families | [`final-gaps.md`](final-gaps.md) §1/§9 at 23:04Z — **snapshot, re-derive** (reference declarations are fixed; arms have only been added since) |
| GraphQL | 786 operations (551 mutations, 235 queries), 69 without a Rust target, `unresolved` report empty | [`migration-status.md`](migration-status.md) 00:00Z — **snapshot, re-derive** |
| SDK | **789 / 789** locked methods routed; 745 normal-build, 731 fully served, 14 partial, 0 missing; 44 preview-only all routed | [`sdk-api-coverage.md`](sdk-api-coverage.md) refreshed 23:34Z — **verified from source at that date** |
| Console API | **1,011 / 1,011** in-scope call sites served; 0 missing; 554 Cloud-only; 1,565 call sites / 706 pairs | [`console-api-coverage.md`](console-api-coverage.md) refreshed 23:34Z — **verified from source at that date** |
| E2E | **163 manifests / 3,197 scenarios** (excluding `campaign.json`); **149 registered** (124 HTTP / 25 realtime) / 3,063 scenarios; **14 candidate / 134**; 29 services covered, 7 proof-only, 0 uncovered | [`e2e-coverage.md`](e2e-coverage.md) refreshed 00:44Z, cross-checked against the registries — **verified from source at that date** |
| Proof artifacts | Runner inventory **152** (81 `.mjs`, 71 `.sql`), **79 indexed** (75 automated, 3 manual, 1 library) with **974** labelled checks; `e2e-coverage` counts 176 proof-named artifacts including docs/scripts | `run-local-campaign.sh --list`, [`e2e-coverage.md`](e2e-coverage.md) at 00:46Z — **verified from source, moving** |
| Recorded proof batches | **22** rows in the RFC "lots" table, up from 17; counts are last-run values, not re-executions | RFC §2 table at 00:00Z — **snapshot** |
| Local campaign | Last recorded run: **39 passed, 0 failed**, 68 manual not run, 3 seeds skipped (inventory then 110/39/68/3) | [`local-campaign.md`](local-campaign.md) — **snapshot, re-derive** (runner now indexes 75 automated proofs) |
| Harness validation | 14 bundle-independent proofs executed: **11 pass, 3 fail**; 4 non-inventory harnesses pass; 118 pending; 1 blocked | [`harness-validation.md`](harness-validation.md) at 23:33Z — **verified execution at that date** |
| Foundation tests | **399 passed, 4 failed** of 403 across nine crates; `fullboard-migration` compiles with no tests | [`test-run.md`](test-run.md) 22:10–22:32Z — **snapshot, re-derive** (the two failing crates were edited at 23:42/23:46) |
| Security verification | **16 fixed, 4 partial, 0 open** of 20 | [`security-verification.md`](security-verification.md) refreshed during this pass, 00:44Z — **verified from source at that date** |
| Migrations | **131** files measured at 00:52Z (`0001`–`0143`, including three `0141_*`); replay is **blocked by duplicate `0141`**, last successful replay 126 | `find migrations -name '*.sql' \| wc -l`, RFC — **verified from source; renumber `0141` before freeze** |
| Worker check | `cargo check` passed with 45 warnings, 0 errors at `1cfa019f8f`; not re-run on the current tree | [`migration-status.md`](migration-status.md) / [`deployment.md`](deployment.md) — **snapshot, re-derive** |
| Worker bundle | **Stale**: built 20:49Z, at least 201 `src/**/*.rs` newer; the build was not completed | [`deployment.md`](deployment.md) §16, `build/index.js` mtime — **verified from source at 00:00Z** |
| Not run | **A/B parity** (no PHP/Composer/Docker), **candidate freeze** (no manifest; `freeze-candidate` never run on a clean revision), **Cloudflare deployment** (no credentials/resources/ingress), **Console build** (no Bun/node_modules) | [`known-limitations.md`](known-limitations.md), [`deployment.md`](deployment.md) §16 — **verified** |

The migration is **implemented and locally proven on its candidate side**, not
delivered. "Implemented-unverified" means a handler and a local proof artifact
exist, not that behaviour matches the PHP reference. The 551 implemented
contracts are not parity claims.

## 1. Domains implemented

The Worker now has 32 module directories, 57 `.rs` files at the root of `src`,
296 `.rs` files in total and 42 dispatch families (measured 00:30Z; the RFC still
says 23 modules / 56 root files at 00:00Z).

| Domain | Delivered | Proof level |
|---|---|---|
| Identity, accounts, teams | Accounts, sessions, MFA/TOTP, passkeys, users, teams/invitations, organizations, projects, keys/scopes, ACL, impersonation, phone (provider-gated) | Candidate proofs (`account-flow`, `users-admin`, `teams-lifecycle`, `access`, `organization-keys`, `organization-transfers`, `users-impersonation`) |
| Databases and records | Legacy Databases, TablesDB, DocumentsDB, VectorsDB; schema, records, transactions, relations/cascade, encryption, list cache, search/geo definitions, aggregates, distinct, inner joins, vector distance | Recorded D1/SQL batches (cascade 115/115, cache 15/15, relations 32/17/53/32, encryption 7/47); `database-pagination` and `database-query-operators` candidate |
| Storage / S3 | Buckets, files, multipart, ranges, ACLs, tokens, previews, gzip, segmented encryption, simple S3 and S3 multipart | Upload policy 10, compression 11, encryption 12, ACL 9, tokens 8, S3 20 |
| Messaging | Providers, topics, targets, messages, delivery plans, push ledger, MQTT dispatch, recipient order, **network dispatch for email/SMS/push** | Delivery 8, sequence proof; network dispatch is source-only, no recorded proof |
| Realtime / MQTT | WebSockets, presence, replay, session/JWT auth, admin/impersonation, MQTT 5 auth, **console tail** | `realtime-edges` 33/33 recorded; admin 3/3 candidate-only; `console.tail` moved to implemented in the 00:44Z registry refresh |
| Compute / static sites | Functions/Sites CRUD, deployments, builds, activation, domains, executions, recurring schedules, runtime catalogs, **static sites**, **VCS job consumer** | D1 + Miniflare; `static-sites-proof.mjs`; `vcs/jobs.rs` not on the Cron matrix and has no dedicated proof |
| Service modules | Avatars, webhooks, videos (metadata), migrations (JSON/CSV), reviews (engine), notifications (producer), usage, VCS, alerts/monitors (evaluation + probes), mock, health, embeddings, retention sweeps | `alerts-proof` 22 recorded pass; notifications 22, reviews, VCS 30, webhooks 26, mock 15, health 18 exist; network/VCS-jobs/retention proofs absent |
| Console API | SMTP/LDAP tests (501), video profiles, templates, template/VCS deployments, users MFA/passkeys, monitors, VCS external deployments, Security view | Static route comparison; Console not built |
| Foundations / operations | Utopia crates, `php-std`, extension; Cron, retention, sweeps, GC, health, operator CLI, provisioning script, observability/redaction | 399/403 tests; harness/proofs; no remote run |

## 2. Route and SDK coverage

**HTTP.** `final-gaps` re-verified the route tables at 23:04Z: **851 / 851**
declarations are dispatched, including all 79 Account, 47 Users, 132 Project,
34 Functions, 27 Sites, 52 Messaging, 14 Storage, 13 Teams, 16 Organization,
8 Locale, 15 Health, 19 Mock, 12 Proxy and 25 Videos declarations. The 15
families still listed as missing in the 22:05Z `api-mapping.md` (project
webhooks, team-photo aliases, DocumentsDB/VectorsDB index writes, two
relationship aliases) landed before that review. This is route-level only: it
does not claim identical inputs, statuses or effects. **Snapshot, re-derive.**

**GraphQL.** 786 operations (551 mutations, 235 queries); 69 have no Rust target
and are reported as `unresolved`; the report set is empty. The "46 missing
fields" of earlier notes is not reproducible as stated
([`migration-status.md`](migration-status.md) 00:00Z). Static count, no parity.

**SDK.** 789 distinct locked methods: 745 normal-build, of which 731 fully
served and 14 partial, with **0 missing**; 44 preview-only methods are
separately gated and all 44 are routed. The 14 partials are SMTP/LDAP tests,
template deployment into a connected repository, storage zstd/antivirus and the
query/vector edges listed in §8.2
([`sdk-api-coverage.md`](sdk-api-coverage.md), 23:34Z).

**Console.** 1,565 call sites / 706 service-method pairs; **1,011** map to
in-scope routes and all are served; **554** are frontend-only Cloud
control-plane calls. Of 512 route sources: 241 wired, 143 Cloud-only, 77
frontend-only, 50 local non-UI, 1 placeholder (advisor), 0 blocked. The Console
was **not installed, built or exercised** — Bun and node_modules are absent; the
UI audit is static (3 languages, 400 missing keys, 0 automated a11y/i18n gate),
and its source fixes were not compiled or browser-tested.

**Configuration / E2E.** Every consumed `app/config` catalogue is covered by
`config-coverage-proof.mjs`; the three tracked mismatches (`rows.read`,
`documents.read`, `.war`) are fixed in source, and the proof is now recorded as
**29 checks, 0 failed** ([`harness-validation.md`](harness-validation.md)) —
closing final-gaps D5. E2E: 36 reference service directories, 222 suite classes,
2,973 test-method names. The 23:34Z audit counted 158 manifests / 3,118
scenarios; its 00:44Z refresh records **163 manifests / 3,197 scenarios**, 149
registered / 3,063, and **14 candidate / 134**. The five additions are
candidate-only service suites: `health` (18), `mock-routes` (10), `webhooks` (20),
`embeddings` (11) and `storage-buckets` (15), joining nine earlier candidates.
`campaign.json` is a campaign index, not a parity manifest and is excluded from
the 163. No service lacks both a scenario and a proof.

## 3. Registry counts

`fullboard-migration contracts` counts **1,510 contracts** at the 00:08Z
regeneration:

| State | Count | Share | Previous (23:15Z) |
|---|---:|---:|---:|
| `implemented_unverified` | 551 | 36.5% | 504 |
| `partially_implemented` | 343 | 22.7% | 336 |
| `requires_review` | 570 | 37.7% | 570 |
| `discovered` | 37 | 2.5% | 91 |
| `requires_resolution` | 8 | 0.5% | 8 |
| `blocked` | 1 | 0.1% | 1 |

Largest modules now: `apps/console` 512 review; `Databases` 207 (10/174/23);
`Project` 188 (179 implemented, 8 partial, 1 resolution); `Account` 79
(66/5/8); `Messaging` 52 implemented; `bin/*` 49 review; `Users` 47
implemented; `Functions` 34 (26/5/3); `Sites` 27 (22/3/2); `VCS` 26 (24, 2
resolution); `Videos` 25 and `Reviews` 23 partial; `Mock` 19 implemented;
`Avatars`/`Migrations` 17 partial; `Organization` 16 (11/5); `Console` 16
(13/1/2); `Health` 15 (14, 1 blocked — NTP); `Storage` 14 (1/13); `Projects`
13 (10/3); `Teams` 13 implemented.

The 00:08Z pass (refreshed at 00:44Z) moved 47 contracts to
`implemented_unverified` (Project +21, Organization +11, Projects +9, Tokens +5,
Realtime +1) and 7 to partial, draining `discovered` from 91 to 37. The moves
rest on `project-platform-proof.mjs`, `organization-keys.json` (9) /
`organization-transfers.json` (18), `compute-execution-proof.mjs`,
`storage-tokens-proof.md` / `storage-file-tokens.json` (10), the video-profile
proof and the `console.tail` proof. The registry was regenerated with the
out-of-tree binary; the 551 implemented contracts are not parity claims. The
remaining 37 discovered are 23 Databases, 8 Account, 3 Functions, 2 Sites and 1
Console. `src/Appwrite/Realtime` now has 6 implemented, 1 partial and 0
discovered: `console.tail` is implemented and its proof updated.

`requires_review` is still 512 Console route sources, 49 `bin/*` commands, 7
static catalogues and 2 Compose files. `requires_resolution` covers dynamic
paths (CORS preflight, Console alerts/redirects bases, OAuth2 provider PATCH, S3
aliases, VCS bases). The one blocked contract is `GET /v1/health/time` (NTP).

## 4. Proofs and results

### 4.1 Recorded candidate-side passes

| Batch | Result | Artifact |
|---|---:|---|
| Relation cascade + one-way | 115/115 | `database-relationship-cascades-oneway-proof.sql` |
| List cache | 15/15 | `database-list-cache-proof.sql` |
| Relation delete / update / one-way / select | 32/32, 17/17, 53/53, 32/32 | `database-relationship-*-proof.sql` |
| Two-level nesting / encrypted attributes | 28/28 / 7/7 | `database-nested-relationships-depth-proof.sql`, `database-encryption-proof.sql` |
| Deferred + bulk encryption | 47/47 | `database-transaction-encryption-proof.sql` |
| Linked-collection delete | 23/23 | `collection-deletes-proof.sql` |
| Storage upload / gzip / encryption / ACL / tokens / S3 | 10 / 11 / 12 / 9 / 8 / 20 | `storage-*-proof.mjs`, `s3-gateway-proof.mjs` |
| Messaging dispatch / recipient order | 8 / sequence | `messaging-dispatch-proof.mjs`, `messaging-target-sequence-proof.mjs` |
| GraphQL / spatial attributes | 22/22 / 28/28 | `graphql-proof.md`, `database-spatial-proof.sql` |
| Realtime edges / admin / scheduled tasks / runtimes | 33/33 / 3/3 candidate / 11/11 / 15/15 | `realtime-edges-proof.mjs`, `realtime-admin-proof.md`, `worker-scheduler-proof.mjs`, runtime proofs |
| Service modules | counts printed by each proof | `avatars`, `webhooks`, `videos`, `migrations-api`, `reviews`, `notifications-usage`, `vcs`, `alerts`, `mock-routes`, `embeddings`, `health`, `operations`, `retention` |

The RFC table now lists **22** batches (17 in the previous snapshot). Only the
counts above are recorded run results; the rest are candidate artifacts that
describe what they will check.

### 4.2 Harness and campaign results

- **Foundation tests** (real run, 22:10–22:32Z): 399 passed, 4 failed, 403
  cases; `utopia-validators` 1 of 38 (`roles::tests::role_rules`),
  `utopia-image` 3 of 36 (`conformance`, first failure EXIF orientation). This is the only
  recorded unit-test execution. Commits `64cb76b1e8` (23:42) and `ed07d68f11`
  (23:46) then changed `validators/src/roles.rs`, `image/src/conformance.rs`
  and other foundation files, so the failures may be closed; **no rerun is
  recorded**.
- **Local campaign** (last recorded): 39 automated proofs passed, 0 failed,
  68 manual not run, 3 seeds skipped, on a moving candidate. The runner now
  indexes 79 proofs (75 automated, 3 manual, 1 library) with 974 labelled
  checks; 54 require a Worker bundle. **Snapshot, re-derive.**
- **Harness validation** (23:33Z, new): 14 bundle-independent proofs executed,
  **11 pass, 3 fail**; `bash -n` 6/6, `node --check` 71/71, four
  non-inventory harnesses pass. Failures: `migrations-replay-proof.mjs`
  (`126 !== 123` migrations), `outbox-autoincrement-proof.mjs` (rebuild drops
  `index:platform_outbox_delivered`, a real `0130`/`0137` interaction) and
  `relation-integrity-proof.mjs` (`relationship_value_invalid` from an
  intentional `0134` trigger). 118 proofs remain pending; `operations-proof`
  was blocked by contention.
- **Migration replay**: the 126 files at 00:00Z apply from an empty database
  and again without schema drift: 152 tables, 13 FTS5 tables with 64 shadow
  tables, 21 views, 178 triggers, 198 explicit indexes. The committed fixture
  still pins 123 migrations / 151 tables / 190 indexes and fails on its first
  assertion. With the count corrected to 129, it failed on `migration numbers
  are unique` (`128 !== 129`); the tree has since added `0141_jobs_events.sql`
  and `0143_account_keys.sql`, so three files now use `0141`. `0141` must be
  renumbered and the whole directory replayed before a freeze; no complete
  replay of the current 131 files is claimed.
- **Type check**: `cargo check -p fullboard-worker` passed with 45 warnings at
  23:24Z (`1cfa019f8f`). Not re-run: several `worker-build` processes were
  running in parallel during this pass.
- **Worker build**: **not completed**. The bundle on disk was built at 20:49Z;
  at least 201 source files are newer, so SBOM hashes and the deployment
  description do not describe the tree. Do not treat the bundle as a candidate.
- **Backup/restore**: local drill **passed** (exact backup, verify, restore;
  `--force`; non-empty and corrupted-manifest negatives rejected) against a
  pinned 124-file migration snapshot ending at `0139`. Not the current tree.
- **Load**: harness smoke-tested with 300 requests and `--dry-run`;
  `nominal`/`peak`/`noisy` campaigns **not run**.
- **Provisioning**: `provision-cloudflare.sh --check` exits **2** (credentials
  absent, no Wrangler call) and `--dry-run` exits **0** (plan only). Never
  applied.

### 4.3 What has not run

No scenario was executed against PHP. The RFC §3 final campaign — frozen
candidate, A/B comparison, load, migration/recovery drill — has not run. No
Cloudflare deployment or remote verification exists. The Console was not built.
Local work cannot close these.

## 5. Audit findings and fix status

| Audit | Findings | Fix status |
|---|---|---|
| [`security-review.md`](security-review.md) / [`security-verification.md`](security-verification.md) | 20: VCS admin bypass, storage placeholder, S3 SigV4, avatar SSRF, webhook/migration handling, DNS pinning, provider credentials | **16 fixed, 4 partial, 0 open** at the 00:44Z refresh. Partial: #4 avatar SSRF/redirect/rate, #7 VCS session permissions, #10 DNS pinning (now partly mitigated by `outbound.rs`, wired only for migrations), #17 decode budget. #18 query-string credentials is fixed and proofed. Source-level; only storage encryption and migration #18 have recorded proofs. |
| [`harness-validation.md`](harness-validation.md) | 14 executed proofs | **11 pass, 3 fail** at 23:33Z: stale replay constants; `0130` rebuild drops the `0137` outbox index; `0134` trigger trips the legacy-edge fixture. No fix recorded. |
| [`sql-safety.md`](sql-safety.md) | 1,349 statements, 0 injection; 3 confirmed + H1–H4 + unprefixed R2 keys | Import now writes `grant.project`; upload abandon enqueues `platform_storage_gc`; health usage/stats use a console-admin check. H1–H4 and R2 key prefixes remain. **No runtime proof** of post-audit fixes. |
| [`concurrency.md`](concurrency.md) | 89 write paths, 189 batches, 665 DML lines; 0 High, 9 Medium, 11 Low | **Runtime pending.** Non-unique identity-email view, OAuth refresh before CAS, fixed 120 s build lease, S3 split transactions. Correct under D1 single-writer; portability risk. |
| [`pagination.md`](pagination.md) | 21 findings on 103 list routes: 4 High, 10 Medium, 6 Low, 1 parity-check | **Not re-audited after the tree moved.** Cursor 404-instead-of-400 sites remain in source. No A/B proof. |
| [`migration-lint.md`](migration-lint.md) | 116-file snapshot / 867 statements; 2 Critical (0134 syntax, plaintext transfer secret), several High | 0134 uses a literal `RAISE(ABORT, …)`; the transfer secret is sealed (`0111`, `transfers.rs`). The audit has not been replayed on 126, 129 or 131 files. `0130`'s rebuild still drops the `0137` index (harness-validation). |
| [`api-compatibility.md`](api-compatibility.md) | 20 risks R1–R20 | `compat` implements response V16–V30, request V16–V27, negotiation/warning; 50-case proof. **Per-route wiring remains**; generator still pins `1.8.0`; 2 aliases missing. |
| [`upload-security.md`](upload-security.md) | 18 entry points, 20 findings: 3 High, 7 Medium | Open: S3 body before auth, S3 MIME/SVG bypass, multipart plaintext-before-encryption; `Content-Length` trust; no upload rate limit. S3 multipart is now implemented, which makes the multipart findings more relevant, not less. |
| [`http-security.md`](http-security.md) | 46 response paths: 8 Medium, 2 Low/Medium, 5 Low | Open: custom domains/upgrades bypass the header hook; `SameSite=None`; universal preflight; MQTT origin unchecked; no default `no-store`. |
| [`retention.md`](retention.md) / [`privacy.md`](privacy.md) | 44 Cron entries, 31 not in the ledger, 15 risks; 52 PII tables, 25 credential tables, 24 findings (6 High) | `retention.rs` now sweeps outbox/audit windows, delivery plans, VCS jobs, transfers, deployments and orphaned objects; `0141` seals project SMTP/LDAP secrets and `project-secrets-sql` backfills. Remaining: video R2 GC, DLQ replay, admin reads of hashes/OAuth tokens, plaintext execution copies, incomplete deletion. |
| [`realtime-protocol.md`](realtime-protocol.md) | 5 divergence areas | Revocation ordering, cursor reset on re-subscribe, MQTT push-only, limits/close codes differ. `realtime/tail.rs` exists and `console.tail` is now registered as implemented after its proof update; no A/B run. Candidate-only for the rest. |

## 6. Done and proven locally

- Route-level dispatch for **851 / 851** declarations; **789 / 789** SDK
  methods routed; **1,011 / 1,011** in-scope Console call sites served.
- **22** recorded candidate proof batches (§4.1) and **11** further proofs
  executed successfully in the harness validation; config coverage now passes
  29/29.
- 149 manifests / 3,063 scenarios registered for test-ID attribution; the
  candidate-only set is explicitly separated (14 / 134 at 00:44Z).
- Registry regenerated at 00:08Z and refreshed at 00:44Z: 1,510 contracts with
  the split in §3.
- The three critical security defects (VCS admin bypass, storage placeholder,
  S3 SigV4) are fixed in source; placeholder rejection has a recorded proof.
- Local backup/restore round-trip passed on its pinned schema; migration replay
  passed on 126 files with the fixture constants corrected. The committed
  fixture still pins 123, and the 131-file tree is blocked by duplicate `0141`.

## 7. Implemented but proof pending

| Item | Why it is not "proven" |
|---|---|
| Messaging network dispatch (`messaging/dispatch/network.rs`) | Source exists for email/SMS/push provider delivery; no dedicated proof and no provider contacted |
| VCS job consumer (`vcs/jobs.rs`) | Turns webhook build rows into deployments; runs from the webhook and an explicit refresh, **not on the Cron matrix**; no dedicated proof |
| Notifications producer (`notifications/producer.rs`), monitors evaluation (`alerts/evaluate.rs`), review engine (`reviews/engine.rs`), retention sweeps (`retention.rs`), static sites | Handler and proof artifacts exist; most lack a registered scenario or a recorded run |
| 14 candidate manifests / 134 scenarios | Not registered for attribution (spatial, storage compression, health, mock routes, storage buckets, webhooks, embeddings, realtime limit/tail/peer families) |
| Newly wired routes: SMTP/LDAP tests, video profiles, users MFA/passkeys, templates, template/VCS deployments, schedules, stages, transfers, organization keys | Handler exists; no A/B run |
| Realtime admin/impersonation | 3/3 candidate-only; the console tail handler is now registered as implemented after its proof update, but neither has an A/B run |
| Security fixes (VCS, SigV4, avatars, webhooks, migrations, query-string credentials) | Source only; no committed run log; SigV4/VCS need a disposable runtime |
| Full campaign | Last run was on a moving candidate; no frozen candidate |

## 8. Open gaps

**8.1 New code gaps.** A1 LDAP is a stub (sign-in never binds: 424 when
configured, 501 when not; test 501); A2 project SMTP is stored but unused for
delivery (test 501); A3 is **closed in source** (`workers/schedules.rs`
consumes `platform_schedules`; scheduler proof 11/11; `final-gaps` A3 and the
old `migration-status` paragraph are stale); A4 leaves 22
review/proxy/usage/organization/console/advisor routes without an abuse counter.

**8.2 Documented limits (B-series), re-checked in source.** Still open:

- no video transcoder and no screenshot/browser service; avatars return 404
  without `_APP_BROWSER_HOST`, HEIC 501, thumbnail resize 501;
- external migration providers return 501; imported transfers with
  `sealed:unavailable` need a reissued secret;
- `regex`, `orderRandom`, `leftJoin`/outer joins and `groupByTimeBucket` return
  501; cursor/relation/encrypted combinations remain unsupported; pagination
  contract edges remain (LIM-40);
- `zstd` and antivirus return 501; S3 tagging, versioning, folder markers and
  unmodelled subresources return 501 (multipart is now implemented);
- compute archives for Entire/Origin and Git rebuilds return 501; VCS jobs are
  not on the Cron matrix, and `/v1/jobs/event` is still a signed no-op;
- phone OTP delivery is still called out as absent (final-gaps B15); the network
  dispatcher covers message plans, not the OTP route;
- no DLQ replay consumer (the `-dlq` queue is parked/acked, not replayed), no
  video R2 GC, no admin-facing credential redaction for every read;
- 0130's outbox rebuild drops the `0137` `platform_outbox_delivered` index when
  applied last; `migrations-replay-proof.mjs` pins stale counts and the tree's
  duplicate `0141` (three files) blocks replay;
- error-contract mismatches F-01, F-08, F-09, F-10, F-12, F-20 remain.

Closed in source since the earlier report, but **not A/B-proven**: messaging
network delivery, VCS job consumption, project schedules, notifications
producer, monitor evaluation, review engine, retention sweeps, S3 multipart,
console tail handler, DB aggregates/spatial/vector distance, config coverage.
The limitation register's §13 records the source evidence.

**8.3 Cloud-only.** 15 surfaces with no PHP route account for 484 of 554
frontend-only Console sites: domains/DNS (107), billing (86), AI agent (67), app
distribution (59), dedicated PostgreSQL/MySQL (31/25), analytics (23), OAuth2
provider server (21), WAF (18), dedicated backups (16), affiliates (13), cloud
manager (12), activities (3), `/account/zero` (2), growth (1).

**8.4 Known-limitation register.** [`known-limitations.md`](known-limitations.md)
totals **103 rows**: 88 product/runtime (45 scope, 14 runtime, 16 external, 13
parity debt) plus 15 Cloud-only. Closing a row needs a source and a proof, not
prose. LIM-85 and §13 are themselves behind the 00:44Z registry, the
`vcs/jobs.rs` consumer and the config-proof run.

## 9. External blockers

| Blocker | Consequence |
|---|---|
| PHP, Composer, Docker and reference DBs absent | No A/B scenario can run; proofs remain candidate-side |
| No Cloudflare credentials/resources | `wrangler.toml` is local-only: `-local` names, zero-UUID D1 id, `workers_dev=false`, `preview_urls=false`, 14 bindings, no ingress/queues/R2/secrets; `provision-cloudflare.sh --check` exits 2 and deploy cannot succeed unchanged |
| Plan and beta entitlements | Bundle ~5.76 MiB gzip exceeds the free 3 MiB; Dynamic Workers needs an allowlist; Email Sending needs a verified sender; MQTT TCP needs Spectrum |
| Bun and network dependencies absent | `apps/console` not installed, built or browser-tested; the Worker serves redirects/APIs, not the bundle |
| Third-party services absent | OAuth/VCS/review providers, pwned-password lookup, SMTP/SMS/FCM/APNs, screenshots, certificate edge not contacted |
| No frozen candidate | `candidate-freeze.md` and its manifest do not exist; `freeze-candidate` never ran on a clean committed revision |

**A/B parity was not run: PHP, Composer and Docker are absent.** **Cloudflare
deployment was not run: credentials and remote resources are absent.** **The
Console build was not run: Bun and node_modules are absent.** No document in
this set should be read as claiming any of the three.

## 10. How to verify

Run from the repository root. Use an out-of-tree target directory, do not run
two `worker-build` processes concurrently, and keep at least 30 GB free.

**10.1 Registry.**

```sh
export CARGO_TARGET_DIR=/tmp/opencode/registry-target
cargo +1.99.1 build --offline -p fullboard-migration
/tmp/opencode/registry-target/debug/fullboard-migration contracts \
  > /tmp/opencode/contracts-current.jsonl
wc -l /tmp/opencode/contracts-current.jsonl     # 1510 at 00:08Z
```

**10.2 Type-check and bundle.**

```sh
cargo +1.99.1 check --offline -p fullboard-worker
# expected last recorded: exit 0, 45 warnings. Re-run before quoting it.

cd crates/fullboard/worker
RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
  worker-build --profile worker --out-dir build -- --locked
cd -
```

The bundle must be rebuilt before any freeze; the 20:49Z bundle is stale.

**10.3 Foundation tests.**

```sh
CARGO_TARGET_DIR=/tmp/opencode/fb-foundation-target \
cargo +1.99.1 test --offline \
  -p utopia-auth -p utopia-validators -p utopia-image -p utopia-locale \
  -p utopia-emails -p utopia-domains -p utopia-dsn -p utopia-user-agent \
  -p php-std -p fullboard-migration
```

Last recorded: 399 passed / 4 failed. The two failing crates changed afterwards;
report the suite green only after a fresh run, and count `fullboard-migration`
as compile-only.

**10.4 Local campaign.**

```sh
crates/fullboard/migration/run-local-campaign.sh --list
crates/fullboard/migration/run-local-campaign.sh \
  crates/fullboard/worker/build /tmp/opencode/final-campaign
```

Exit 0 means every executed proof passed; manual proofs and state seeds do not
fail the run. This is **not** A/B parity and does not execute the 149 registered
manifests. `migrations-replay-proof.mjs` fails until its constants are moved to
126 migrations / 152 tables / 198 indexes; the current 131-file tree needs its
own replay and counts, which are not yet established.

**10.5 Candidate freeze.** Prepare a directory outside the repository containing
only release artifacts, then freeze from a clean committed revision:

```sh
rm -rf /tmp/opencode/candidate
mkdir -p /tmp/opencode/candidate
cp crates/fullboard/worker/build/index.js \
   crates/fullboard/worker/build/index_bg.wasm \
   Cargo.lock composer.lock \
   /tmp/opencode/candidate/
cp -r crates/fullboard/worker/migrations /tmp/opencode/candidate/migrations
cp crates/fullboard/worker/package-lock.json /tmp/opencode/candidate/
/tmp/opencode/registry-target/debug/fullboard-migration \
  freeze-candidate /tmp/opencode/candidate \
  > /tmp/opencode/candidate-manifest.json
/tmp/opencode/registry-target/debug/fullboard-migration \
  verify-candidate /tmp/opencode/candidate /tmp/opencode/candidate-manifest.json
```

`freeze-candidate` refuses a dirty tree unless `--allow-dirty`; a dirty freeze
is not a release candidate. Rerun the campaign on this manifest; a changed
artifact invalidates it. No candidate-freeze manifest exists today.

**10.6 A/B parity (reference available).** The comparison needs two distinct
loopback origins:

```sh
/tmp/opencode/registry-target/debug/fullboard-migration parity-http \
  http://127.0.0.1:<ref-port> http://127.0.0.1:<cand-port> \
  crates/fullboard/migration/scenarios/<manifest>.json

/tmp/opencode/registry-target/debug/fullboard-migration parity-realtime \
  http://127.0.0.1:<ref-port> http://127.0.0.1:<cand-port> \
  crates/fullboard/migration/scenarios/<manifest>.json
```

Run the **149 unique registered manifests** (3,063 scenarios; the runner prints
150 because `storage-acl.json` is included twice), plus the RFC §3 load,
restore and recovery drills. A manifest whose reference cannot run is blocked.

**10.7 Provisioning preflight (no credentials needed).**

```sh
crates/fullboard/migration/provision-cloudflare.sh --check   # exit 2: credentials unset
crates/fullboard/migration/provision-cloudflare.sh --dry-run # exit 0: prints the plan
```

`--check` exits 2 on this machine by design; an exit 0 would mean the account
id/token are present and shaped correctly. `--apply` was never run.

**10.8 Console build (when Bun is available).**

```sh
cd apps/console
bun install
bun run check
bun run build
bun run e2e
```

These were **not** executed here; Bun and `node_modules` are absent.

## 11. Document drift and limits of this report

### 11.1 Count deltas from the previous 23:30Z report

| Item | Previous | Current |
|---|---:|---:|
| Contracts implemented / partial / discovered | 504 / 336 / 91 | **551 / 343 / 37** |
| Registry regeneration | 23:15Z (`a53272a8f3`) | **00:08Z (`f898f6fc8b`), refreshed 00:44Z** |
| Migrations | 126 | **131**, replay blocked by duplicate `0141`; last replay 126 |
| E2E manifests / scenarios | 149 / 3,025 (140 registered) | **163 / 3,197** (149 registered) |
| Candidate manifests / scenarios | 9 / 55 | **14 / 134** |
| Proof artifacts | 110 | runner **152** proofs, **79 indexed**, 974 checks; 176 proof-named artifacts per E2E |
| Recorded batches | 17 | **22** |
| Harness validation | absent | **11 pass / 3 fail / 118 pending** |
| Security | 16 / 2 / 2 | **16 / 4 / 0** |
| Worker modules / root `.rs` / total `.rs` | not stated | **32 / 57 / 296** |
| Commits since reference | 265 | **286** at 00:30Z (287 at 00:40Z) |

### 11.2 Contradictions left in documents this report does not edit

The documents below were also being edited while this report was written; each
item is as read at 00:46Z and may be fixed by a concurrent refresh.

- **`rfc/migration-rust-cloudflare.md`** records 129 migrations, the duplicate
  `0141` and the blocked replay (the tree is now 131 with three `0141` files),
  and 163 manifests, but its summary table and registry paragraph still show
  **504 / 336 / 570 / 91**. The 00:44Z `registry-final.md` shows
  551 / 343 / 570 / 37 (37 discovered).
- **`docs/final-gaps.md` (23:04Z)** still reports A3 schedules as inert (closed
  by `workers/schedules.rs`), B10 as a blanket "aggregates/geo 501" (they are
  implemented; only regex/random/outer joins/groupByTimeBucket remain), B12 S3
  multipart 501 (implemented), D1 as 10 suites without a registered manifest
  (nine were registered: alerts, avatars, migrations-jobs, notifications,
  reviews-reports, file tokens, usage, VCS installations, videos) and D5 config
  proof not rerun (ran 29 checks, 0 failed).
- **`docs/known-limitations.md`** totals 103 rows correctly, but LIM-85 still
  cites the 504/336/570/91 registry and calls Console/SDK counts stale (they
  read 1,011/1,011 and 789/789); §13 says the VCS queue has no build consumer
  (`vcs/jobs.rs` exists), the config proof was not rerun (it ran) and finding 18
  remains open (fixed and proofed at 00:44Z).
- **`docs/security-verification.md` (00:44Z)** is now **16 / 4 / 0**;
  `docs/migration-status.md` and `docs/release-notes.md` still print
  **16 / 2 / 2**. `release-notes.md` is explicitly flagged as stale by the
  verification document.
- **`docs/deployment.md` (00:28Z)** counts 129 migrations (the tree is 131) and
  296 sources, but reports a local D1 at 99/129 applied; `.wrangler/state` is
  absent from the tree at this read, and `migration-status` says only an
  out-of-repo stale state survives. Re-check before quoting "99 applied".
- **`docs/test-run.md`** records 399/4 at 22:32Z. The failing `roles.rs` and
  `conformance.rs` were edited at 23:42/23:46; no rerun is recorded either way.
- **`docs/local-campaign.md`** inventory (110 artifacts, 39 automated, 140
  registered) predates the current runner (152 proofs, 79 indexed / 75
  automated, 149 unique registered; 150 printed because `storage-acl.json` is
  included twice).
- **`docs/sbom.md`** describes 123 migrations and a 20:49Z bundle; the tree has
  131 files, a blocked replay and a stale bundle.
- **`docs/migration-lint.md`** is a 116-file snapshot; 126, 129 and 131 files
  have not been linted, and the `0130` rebuild finding is confirmed by
  `harness-validation`.

### 11.3 Limits

- The branch was being written throughout this consolidation. HEAD moved from
  `1cfa019f8f` to `2bef6fc8cd` during the audit window and again while this
  report was written; migration files moved from 126 to 131 and E2E manifests
  from 158 to 163.
- Counts come from different snapshots: registry 00:44Z, migration-status
  00:00Z, SDK/Console 23:34Z, E2E 00:44Z, security 00:44Z, deployment 00:28Z,
  harness 23:33Z, foundation tests 22:32Z.
- `final-gaps` "no remaining code gap" is route-level, not behavioural parity;
  the 3,063 registered scenarios have not run against PHP. Proofs marked passed
  are candidate-side, and a fixture describes what it will check.
- `docs/proof-run.md` and `docs/load-results.md` do not exist; the execution
  evidence is in `harness-validation.md`, `local-campaign.md`, `load-run.md` and
  `backup-drill.md`. `docs/candidate-freeze.md` does not exist either.
- This report writes no code, configuration, scenario, RFC or existing document;
  only this file changed.

## 12. Source map

- State and counts: [`migration-status.md`](migration-status.md), [`registry-final.md`](registry-final.md), [`final-gaps.md`](final-gaps.md), [`known-limitations.md`](known-limitations.md)
- Surfaces: [`api-mapping.md`](api-mapping.md), [`sdk-api-coverage.md`](sdk-api-coverage.md), [`console-api-coverage.md`](console-api-coverage.md), [`e2e-coverage.md`](e2e-coverage.md)
- Proofs and harnesses: [`local-campaign.md`](local-campaign.md), [`harness-validation.md`](harness-validation.md), [`test-run.md`](test-run.md), [`backup-drill.md`](backup-drill.md), [`load-run.md`](load-run.md)
- Findings: `security-review`, `security-verification`, `sql-safety`, `concurrency`, `pagination`, `migration-lint`, `retention`, `privacy`, `http-security`, `upload-security`, `api-compatibility`, `realtime-protocol`
- Delivery: [`deployment.md`](deployment.md), [`provisioning.md`](provisioning.md), [`sbom.md`](sbom.md)