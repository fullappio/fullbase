# Final report — Rust/Cloudflare migration

**Status: consolidated, read-only, 2026-11-24T23:30Z.** This document closes the
documentation set. It adds no code, configuration, scenario, RFC text or proof
result; every figure is cited or was read from source for this report.

**The tree moved while this report was written.** At 23:27Z the branch
`work/migration-rust-cloudflare` was at `1cfa019f8f`, with 131 dirty entries and
126 migration files; the registry snapshot is pinned at `a53272a8f3` (23:15Z),
`migration-status` at `c4eac2075c` (23:24Z), and the SDK/Console/E2E audits at
`ffe678f1b2` (23:25Z). Counts are the last recorded values, not a re-measurement
of the moving tree. §10 re-establishes them on a frozen candidate.

| | |
|---|---|
| Reference | Appwrite `f5ceb0b92ad128b13f81110b85f63d044d426654` |
| Branch | `work/migration-rust-cloudflare` — 265 commits since the reference, 1,212 files changed at one read |
| Verification level | Static audits + candidate-side D1/Miniflare/SQL proofs; no PHP reference, no A/B run, no Cloudflare deployment |
| Rule of precedence | The cited source file wins over prose; several audits predate the current tree |

## 0. Summary

| Area | Result at the recorded snapshot | Evidence |
|---|---|---|
| Contracts | **1,510**: 504 implemented-unverified (33.4%), 336 partial (22.3%), 570 review (37.7%), 91 discovered (6.0%), 8 resolution, 1 blocked | [`registry-final.md`](registry-final.md) |
| HTTP routes | **851 / 851** reference declarations have a dispatcher arm and a handler | [`final-gaps.md`](final-gaps.md) §1 |
| SDK | **789 / 789** locked methods routed; 731 served, 14 partial, 0 missing normal; 44 preview routed | [`sdk-api-coverage.md`](sdk-api-coverage.md) |
| Console API | **1,011 / 1,011** in-scope call sites served; 0 missing; 554 Cloud-only | [`console-api-coverage.md`](console-api-coverage.md) |
| E2E | 140 registered manifests / 2,970 scenarios; 2 covered, 18 partial, 16 proof-only, 0 uncovered | [`e2e-coverage.md`](e2e-coverage.md) |
| Proof batches | **17** recorded candidate-side batches | [`migration-status.md`](migration-status.md), RFC |
| Local campaign | **39 passed, 0 failed**, 68 manual not run, 3 seeds skipped | [`local-campaign.md`](local-campaign.md) |
| Foundation tests | **399 passed, 4 failed** of 403 | [`test-run.md`](test-run.md) |
| Security verification | **16 fixed, 2 partial, 2 open** of 20 | [`security-verification.md`](security-verification.md) |
| Worker check | `cargo check` passes, 45 warnings, 0 errors | [`migration-status.md`](migration-status.md) |
| A/B parity | **Not run** — PHP/Composer/Docker absent | [`migration-status.md`](migration-status.md) |
| Candidate freeze | **Not produced** — no manifest; local D1 at 99 applied | [`known-limitations.md`](known-limitations.md) LIM-84 |
| Deployment | **Not run** — no credentials, resources or ingress | [`deployment.md`](deployment.md) §16 |

The migration is **implemented and locally proven on its candidate side**, not
delivered. "Implemented-unverified" means a handler and a local proof exist, not
that behaviour matches the PHP reference.

## 1. Domains implemented

| Domain | Delivered | Proof level |
|---|---|---|
| Identity, accounts, teams | Accounts, sessions, MFA/TOTP, passkeys, users, teams/invitations, organizations, projects, keys/scopes, ACL, impersonation | Candidate proofs (`account-flow`, `users-admin`, `teams-lifecycle`, `access`, `realtime-admin`) |
| Databases and records | Legacy Databases, TablesDB, DocumentsDB, VectorsDB; schema, records, transactions, relations/cascade, encryption, list cache, search/geo definitions | 17 batches; D1/SQL proofs |
| Storage / S3 | Buckets, files, multipart, ranges, ACLs, tokens, previews, gzip, segmented encryption, simple S3 | Upload policy 10, compression 11, encryption 12, ACL 9, tokens 8, S3 20 |
| Messaging | Providers, topics, targets, messages, delivery plans, push ledger, MQTT dispatch, recipient order | Delivery 7–8, sequence proof |
| Realtime / MQTT | WebSockets, presence, replay, session/JWT auth, admin/impersonation, MQTT 5 auth | `realtime-edges` 33/33; admin 3/3 candidate-only |
| Compute | Functions/Sites CRUD, deployments, builds, activation, domains, executions, recurring schedules, runtime catalogs | D1 + Miniflare; VCS consumer absent |
| Service modules | Avatars, webhooks, videos (metadata), migrations (JSON/CSV), reviews, notifications, usage, VCS, alerts, mock, health | Module proofs, mostly unregistered |
| Console API | SMTP/LDAP tests, video profiles, templates, template/VCS deployments, users MFA/passkeys, monitors, VCS external deployments | Static route comparison; Console not built |
| Foundations / operations | Utopia crates, `php-std`, extension; Cron, sweeps, GC, health, operator CLI, provisioning script | 399/403 tests; harness/proofs; no remote run |

## 2. Route and SDK coverage

**HTTP.** `final-gaps` re-verified the route tables: **851 / 851** declarations
are dispatched, including all 79 Account, 47 Users, 132 Project, 34 Functions,
27 Sites, 52 Messaging, 14 Storage, 13 Teams, 16 Organization, 8 Locale,
15 Health, 19 Mock, 12 Proxy and 25 Videos declarations. The 15 families still
listed as missing in the 22:05Z `api-mapping.md` (project webhooks, team-photo
aliases, DocumentsDB/VectorsDB index writes, two relationship aliases) landed
before the 23:04Z review. This is route-level only: it does not claim identical
inputs, statuses or effects.

**SDK.** 789 distinct locked methods: 745 normal-build, of which 731 fully
served and 14 partial, with **0 missing**; 44 preview-only methods are separately
gated and all 44 are routed. The 14 partials are the SMTP/LDAP test methods and
template deployments into a connected repository, which return 501.

**Console.** 1,565 call sites / 706 service-method pairs; **1,011** map to
in-scope routes and all are served; **554** are frontend-only Cloud control-plane
calls. Of 512 route sources: 241 wired, 143 Cloud-only, 77 frontend-only,
50 local non-UI, 1 placeholder (advisor), 0 blocked. The Console was **not
installed, built or exercised** — Bun and network dependencies are absent. The
UI audit is static: 3 languages, 400 missing dictionary keys, 0 automated
accessibility/i18n gate. Source fixes exist but were not compiled or
browser-tested.

**Configuration / E2E.** Every consumed `app/config` catalogue is covered by
`config-coverage-proof.mjs`; the three tracked mismatches (`rows.read`,
`documents.read`, `.war`) are fixed in source but the proof was not rerun. E2E:
36 reference service directories, 222 suite classes, 2,973 test-method names;
149 manifests / 3,025 scenarios on disk, of which **140 / 2,970** are registered
and **9 / 55** are candidate-only. No service lacks both a scenario and a proof.

## 3. Registry counts

`fullboard-migration contracts` counts **1,510 contracts**:

| State | Count | Share |
|---|---:|---:|
| `implemented_unverified` | 504 | 33.4% |
| `partially_implemented` | 336 | 22.3% |
| `requires_review` | 570 | 37.7% |
| `discovered` | 91 | 6.0% |
| `requires_resolution` | 8 | 0.5% |
| `blocked` | 1 | 0.1% |

Largest modules: `apps/console` 512 review; `Databases` 207 (10 implemented,
174 partial, 23 discovered); `Project` 188 (158/29/1); `Account` 79 (66/5/8);
`Messaging` 52 implemented; `bin/*` 49 review; `Users` 47 implemented;
`Functions` 34 (26/3/5); `Sites` 27 (22/1/4); `VCS` 26 (24, 2 resolution);
`Videos` 25 partial; `Reviews` 23 partial; `Mock` 19 implemented;
`Avatars`/`Migrations` 17 partial each; `Console` 16 (13 partial, 1 discovered,
2 resolution); `Organization` 16 (5/11); `Health` 15 (14, 1 blocked — NTP);
`Storage` 14 (1/13); the rest below 14.

`requires_review` is almost entirely non-Worker surface: 512 Console frontend
route sources, 49 `bin/*` commands, 7 static catalogues, 2 Compose files.
`requires_resolution` covers dynamically built paths (CORS preflight, Console
alerts/redirects base classes, OAuth2 provider PATCH, S3 aliases, VCS base
classes). The single blocked contract is `GET /v1/health/time` (external NTP).
The registry was regenerated with the out-of-tree binary; the 504 implemented
contracts are not parity claims.

## 4. Proofs and results

### 4.1 Recorded candidate-side passes

| Batch | Result | Artifact |
|---|---:|---|
| Relation cascade + one-way | 115/115 | `database-relationship-cascades-oneway-proof.sql` |
| List cache | 15/15 | `database-list-cache-proof.sql` |
| Relation delete / update / one-way / select | 32/32, 17/17, 53/53, 32/32 | `database-relationship-*-proof.sql` |
| Two-level nesting | 28/28 | `database-nested-relationships-depth-proof.sql` |
| Encrypted attributes | 7/7 | `database-encryption-proof.sql` |
| Deferred + bulk encryption | 47/47 | `database-transaction-encryption-proof.sql` |
| Linked-collection delete | 23/23 | `collection-deletes-proof.sql` |
| Storage upload policy | 10 checks | `storage-upload-policy-proof.mjs` |
| Storage gzip | 11 checks | `storage-compression-proof.mjs` |
| Storage encryption | 12 scenarios | `storage-encryption-proof.mjs` |
| Messaging dispatch / recipient order | 7–8 checks / sequence | `messaging-dispatch-proof.mjs`, `messaging-target-sequence-proof.mjs` |
| GraphQL | 22/22 | `graphql-proof.md` |
| Spatial attributes/indexes | 28/28 | `database-spatial-proof.sql` |
| Realtime admin/impersonation | 3/3 candidate-only | `realtime-admin-proof.md` |
| Scheduled tasks (D1/R2) | 11/11 Miniflare | `worker-scheduler-proof.mjs` |
| Runtimes/specifications | 15/15 Miniflare | runtime proofs |

### 4.2 Harness and campaign results

- **Foundation tests** (real run, 22:10–22:32Z): 399 passed, 4 failed, 403
  cases; `utopia-validators` 1 of 38, `utopia-image` 3 of 36.
  `fullboard-migration` compiles with no tests. This is the only recorded
  unit-test execution.
- **Local campaign** (last recorded): 39 automated proofs passed, 0 failed,
  68 manual not run, 3 seeds skipped. Inventory then: 110 proof artifacts
  (41 `.mjs`, 69 `.sql`), 140 registered manifests, 9 candidate-only.
- **Type check**: `cargo check -p fullboard-worker` passes with 45 warnings at
  23:24Z.
- **Worker build**: still in flight when the documents were written. The bundle
  on disk (20:49Z) is **stale**; SBOM hashes do not describe the tree.
- **Load**: harness smoke-tested with 300 requests; `nominal`/`peak`/`noisy`
  campaigns **not run**. **Backup/restore**: local harness only.

### 4.3 What has not run

No scenario was executed against PHP. The RFC §3 final campaign — frozen
candidate, A/B comparison, load, migration/recovery drill — has not run. No
Cloudflare deployment or remote verification exists. Local work cannot close
these.

## 5. Audit findings and fix status

| Audit | Findings | Fix status |
|---|---|---|
| [`security-review.md`](security-review.md) / [`security-verification.md`](security-verification.md) | 20: VCS admin bypass, storage placeholder, S3 SigV4, avatar SSRF, webhook/migration handling, DNS pinning, provider credentials | **16 fixed, 2 partial, 2 open**. Open: #10 DNS pinning, #18 credentials in GET. Partial: #4 avatar SSRF/redirect/rate, #17 decode budget. Source-level; only storage encryption has a recorded run. |
| [`sql-safety.md`](sql-safety.md) | 1,349 statements, 0 injection; 3 confirmed + H1–H4 + unprefixed R2 keys | Import now writes `grant.project`; upload abandon enqueues `platform_storage_gc`; health usage/stats use a console-admin check. H1–H4 and R2 key prefixes remain. **No runtime proof** of post-audit fixes. |
| [`concurrency.md`](concurrency.md) | 89 write paths, 189 batches, 665 DML lines; 0 High, 9 Medium, 11 Low | **Runtime pending.** Non-unique identity-email view, OAuth refresh before CAS, fixed 120 s build lease, S3 split transactions. Correct under D1 single-writer; portability risk. |
| [`pagination.md`](pagination.md) | 21 findings on 103 list routes: 4 High, 10 Medium, 6 Low, 1 parity-check | **Not re-audited after the tree moved.** Cursor 404-instead-of-400 sites remain in source. No A/B proof. |
| [`migration-lint.md`](migration-lint.md) | 123 files / 867 statements; 2 Critical (0134 syntax, plaintext transfer secret), several High | 0134 now uses a literal `RAISE(ABORT, …)`; transfer secret is sealed. Both postdate the audit with **no replay record**. Other Highs remain. Local D1 at **99 applied**; tree now 126 files (~27 pending). |
| [`api-compatibility.md`](api-compatibility.md) | 20 risks R1–R20 | `compat` implements response V16–V30, request V16–V27, negotiation/warning; 50-case proof. **Per-route wiring remains**; generator still pins `1.8.0`; 2 aliases missing. |
| [`upload-security.md`](upload-security.md) | 18 entry points, 20 findings: 3 High, 7 Medium | Open: S3 body before auth, S3 MIME/SVG bypass, multipart plaintext-before-encryption; `Content-Length` trust; no upload rate limit. |
| [`http-security.md`](http-security.md) | 46 response paths: 8 Medium, 2 Low/Medium, 5 Low | Open: custom domains/upgrades bypass the header hook; `SameSite=None`; universal preflight; MQTT origin unchecked; no default `no-store`. |
| [`retention.md`](retention.md) / [`privacy.md`](privacy.md) | 44 Cron entries, 31 not in the ledger, 15 risks; 52 PII tables, 25 credential tables, 24 findings (6 High) | Outbox ~72k events/day; VCS jobs, messages, video R2, notifications, reviews unbounded. Admin reads can return hashes/OAuth tokens; plaintext function inputs, SMTP/LDAP passwords, event copies, incomplete deletion. |
| [`realtime-protocol.md`](realtime-protocol.md) | 5 divergence areas | Revocation ordering, cursor reset on re-subscribe, console/admin families absent, MQTT push-only, limits/close codes differ. Candidate-only. |

## 6. Done and proven locally

- Route-level dispatch for **851 / 851** HTTP declarations.
- **789 / 789** locked SDK methods routed; 0 missing normal.
- **1,011 / 1,011** in-scope Console call sites served.
- 17 recorded candidate proof batches (§4.1).
- 39 automated local proofs passed, 0 failed, on a moving candidate.
- `cargo check` passes; foundation suite 399 passing, 4 known failures.
- The three critical security defects (VCS admin bypass, storage placeholder,
  S3 SigV4) are fixed in source; placeholder rejection has a recorded proof.
- Registry regenerated: 1,510 contracts with the split in §3.

## 7. Implemented but proof pending

| Item | Why it is not "proven" |
|---|---|
| 10 service suites: Advisor, Alerts, Avatars, Migrations, Notifications, Reviews, Tokens, Usage, VCS, Videos | No registered parity manifest; some have proof files only |
| 9 candidate-only manifests / 55 scenarios | Not registered for attribution (spatial, storage compression, realtime limit/tail, relationship peer events, …) |
| Newly wired routes: SMTP/LDAP tests, video profiles, users MFA/passkeys, templates, template/VCS deployments, schedules, stages, transfers, organization keys | Handler exists; no registered scenario or A/B run |
| Realtime admin/impersonation | 3/3 candidate-only |
| Security fixes (VCS, SigV4, avatars, webhooks, migrations) | Source only; no committed run log; SigV4/VCS need a disposable runtime |
| `config-coverage-proof.mjs` | Not rerun after the scope/format fixes |
| Full campaign | Last run was on a moving candidate; no frozen candidate |

## 8. Open gaps

**8.1 New code gaps.** A1 LDAP is a stub (sign-in 501/424, test 501, no bind);
A2 project SMTP is stored but unused for delivery (test 501); A3 is **closed in
source** (`workers/schedules.rs` consumes `platform_schedules`, scheduler proof
11/11; `final-gaps` is stale); A4 leaves **22** review/proxy/usage/organization/
console/advisor declarations without an abuse counter.

**8.2 Documented limits (B-series).** No avatar/video object import or
review-chat table; notifications never inserted, monitors never evaluated, usage
events never produced, reviews/advisor have no engine; `platform_vcs_jobs` has
no consumer, so a push creates no deployment, and `/v1/jobs/event` is a signed
no-op; no video transcoder; `console.tail.*` rejected and nine event families
absent; MQTT 3.1.1 auth, inbound publish, QoS 2, will/retain absent; `regex`,
`orderRandom`, joins and some cursor/encryption combinations return 501;
`limit > 5000` returns 501 instead of 400; `zstd`/antivirus and S3 multipart/
folder markers 501; external migration providers unavailable; no SMS OTP or
email/SMS/APNs messaging delivery; no deployment retention, transfer expiry
sweep, DLQ consumer, video R2 GC or audit table; error-contract mismatches F-01,
F-08, F-09, F-10, F-12, F-20 remain.

**8.3 Cloud-only.** 15 surfaces with no PHP route account for 484 of 554
frontend-only Console sites: domains/DNS (107), billing (86), AI agent (67), app
distribution (59), dedicated PostgreSQL (31), dedicated MySQL (25), analytics
(23), OAuth2 provider server (21), WAF (18), dedicated backups (16), affiliates
(13), cloud manager (12), activities (3), `/account/zero` (2), growth (1).

**8.4 Known-limitation register.** `known-limitations.md` totals **103 rows**:
88 product/runtime (45 scope choices, 14 runtime constraints, 16 external
dependencies, 13 accepted parity debts) plus 15 Cloud-only. Closing a row needs
a source and a proof, not a prose edit.

## 9. External blockers

| Blocker | Consequence |
|---|---|
| PHP, Composer, Docker and reference DBs absent | No A/B scenario can run; proofs remain candidate-side |
| No Cloudflare credentials/resources | `wrangler.toml` is local-only: `-local` names, zero-UUID D1 id, no ingress/queues/R2/secrets; deploy cannot succeed unchanged |
| Plan and beta entitlements | Bundle ~5.7 MiB gzip exceeds the free 3 MiB; Dynamic Workers needs an allowlist; Email Sending needs a verified sender; MQTT TCP needs Spectrum |
| Bun and network dependencies absent | `apps/console` not installed, built or browser-tested; the Worker serves redirects/APIs, not the bundle |
| Third-party services absent | OAuth/VCS/review providers, pwned-password lookup, SMTP/SMS/FCM/APNs, screenshots, certificate edge not contacted |
| No frozen candidate | `candidate-freeze.md` and its manifest do not exist; local D1 is stale at 99 applied |

**A/B parity and deployment are not run.** No document in this set should be
read as claiming either.

## 10. How to verify

Run from the repository root. Use an out-of-tree target directory, do not run
two `worker-build` processes concurrently, and keep at least 30 GB free.

**10.1 Registry.**

```sh
export CARGO_TARGET_DIR=/tmp/opencode/migration-target
cargo +1.99.1 build --offline -p fullboard-migration
/tmp/opencode/migration-target/debug/fullboard-migration contracts \
  > /tmp/opencode/contracts-final.jsonl
wc -l /tmp/opencode/contracts-final.jsonl        # 1510 at the last snapshot
```

**10.2 Type-check and bundle.**

```sh
cargo +1.99.1 check --offline -p fullboard-worker

cd crates/fullboard/worker
RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
  worker-build --profile worker --out-dir build -- --locked
cd -
```

**10.3 Foundation tests.**

```sh
CARGO_TARGET_DIR=/tmp/opencode/fb-foundation-target \
cargo +1.99.1 test --offline \
  -p utopia-auth -p utopia-validators -p utopia-image -p utopia-locale \
  -p utopia-emails -p utopia-domains -p utopia-dsn -p utopia-user-agent \
  -p php-std
```

Last recorded: 399 passed / 4 failed (`utopia-validators` 1,
`utopia-image` 3). Do not report the suite green until resolved or accepted.

**10.4 Local campaign.**

```sh
crates/fullboard/migration/run-local-campaign.sh --list
crates/fullboard/migration/run-local-campaign.sh \
  crates/fullboard/worker/build /tmp/opencode/final-campaign
```

Exit 0 means every executed proof passed; manual proofs/seeds do not fail the
run. This is **not** A/B parity.

**10.5 Candidate freeze.** Prepare a directory outside the repository containing
only release artifacts (bundle, migrations, lockfiles, version record), then
freeze from a clean committed revision:

```sh
rm -rf /tmp/opencode/candidate
mkdir -p /tmp/opencode/candidate
cp crates/fullboard/worker/build/index.js \
   crates/fullboard/worker/build/index_bg.wasm \
   Cargo.lock composer.lock \
   /tmp/opencode/candidate/
cp -r crates/fullboard/worker/migrations /tmp/opencode/candidate/migrations
cp crates/fullboard/worker/package-lock.json /tmp/opencode/candidate/

/tmp/opencode/migration-target/debug/fullboard-migration \
  freeze-candidate /tmp/opencode/candidate \
  > /tmp/opencode/candidate-manifest.json

/tmp/opencode/migration-target/debug/fullboard-migration \
  verify-candidate /tmp/opencode/candidate /tmp/opencode/candidate-manifest.json
```

`freeze-candidate` refuses a dirty tree unless `--allow-dirty` is passed; a
dirty freeze is not a release candidate. Rerun the campaign on this exact
manifest; a changed artifact invalidates the run.

**10.6 A/B parity (reference available).** The comparison needs two distinct
loopback origins:

```sh
/tmp/opencode/migration-target/debug/fullboard-migration parity-http \
  http://127.0.0.1:<ref-port> http://127.0.0.1:<cand-port> \
  crates/fullboard/migration/scenarios/<manifest>.json

/tmp/opencode/migration-target/debug/fullboard-migration parity-realtime \
  http://127.0.0.1:<ref-port> http://127.0.0.1:<cand-port> \
  crates/fullboard/migration/scenarios/<manifest>.json
```

Run every registered manifest (140 at the last snapshot) and the RFC §3 load,
restore and migration/recovery drills. A manifest whose reference cannot run is
blocked, not passed.

**10.7 Console build (when Bun is available).**

```sh
cd apps/console
bun install
bun run check
bun run build
bun run e2e
```

These were **not** executed here; Bun is not installed.

## 11. Limits of this report

- The branch was being written throughout the audits and this consolidation:
  HEAD moved from `6b13f2fa` to `1cfa019f8f`, migrations from 123 to 126.
  Re-run the commands before citing a line, count or migration name.
- Counts come from different snapshots: registry 23:15Z, migration-status
  23:24Z, SDK/Console/E2E 23:25Z, deployment 23:26Z, audits 21:52–23:22Z.
- `final-gaps` "no remaining code gap" is route-level on checked areas, not
  behavioural parity. The 2,970 registered scenarios have not run against PHP.
- Proofs marked passed are candidate-side; only §4.1 batches have a recorded
  pass. A fixture describes what it will check.
- This report writes no code, configuration, scenario, RFC or existing document.

## 12. Source map

- State: [`migration-status.md`](migration-status.md) · counts:
  [`registry-final.md`](registry-final.md) · gaps:
  [`final-gaps.md`](final-gaps.md) · limits:
  [`known-limitations.md`](known-limitations.md)
- Routes/SDK/Console/E2E: [`api-mapping.md`](api-mapping.md),
  [`sdk-api-coverage.md`](sdk-api-coverage.md),
  [`console-api-coverage.md`](console-api-coverage.md),
  [`e2e-coverage.md`](e2e-coverage.md)
- Proofs: [`local-campaign.md`](local-campaign.md), [`test-run.md`](test-run.md)
- Findings: `security-review`, `security-verification`, `sql-safety`,
  `concurrency`, `pagination`, `migration-lint`, `retention`, `privacy`,
  `http-security`, `upload-security`, `api-compatibility`, `realtime-protocol`
- Delivery: [`deployment.md`](deployment.md), [`provisioning.md`](provisioning.md)