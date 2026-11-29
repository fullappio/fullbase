# Documentation index — Rust/Cloudflare migration

Entry point to the migration and operations documentation. The set is **66 Markdown
files at the top level of `docs/`**: this index plus 65 documents. Each document is an
audit, guide, plan, report or proof log written against the working tree on 2026-11-24/25
and states its own snapshot commit. The tree moved while they were written, so counts and
line numbers drift: treat the cited code, scenarios and proof artifacts as authoritative
over any prose here.

There is no docs build; these are plain Markdown files. The generated per-endpoint corpus
in `docs/references/` (523 files), the per-SDK notes in `docs/sdks/` (38 files), the 16
`docs/services/*.md` pages, `docs/tutorials/release-sdks.md` and the two `docs/lists/*.json`
catalogues are reference material maintained separately and are not indexed below.

A first pass for a new contributor: [migration status](migration-status.md) →
[architecture](architecture.md) → [deployment](deployment.md) → [local campaign](local-campaign.md)
→ [security review](security-review.md) and [security verification](security-verification.md)
→ [final gaps](final-gaps.md). Then use [API mapping](api-mapping.md) to locate a handler
and the coverage tables to judge a surface.

## Status legend

| Status | Meaning |
|---|---|
| **current** | Re-checked against the tree late on 2026-11-24 (23:20–23:55Z); its counts still describe that tree. |
| **snapshot** | Accurate for the commit and date in its header; counts and line numbers drift with the tree. |
| **historical** | Superseded in whole or in part by a later document; keep for the record, not for status. |
| **proof log** | Records an executed run on a date; evidence, not a live claim. |
| **plan** | Design or runbook; not executed. |
| **change record** | Describes source edits made on this branch; not built or browser-tested. |
| **reference** | Maintained reference outside the migration set. |

## Start here

| Document | Kind | Status | What it gives you |
|---|---|---|---|
| [migration-status.md](migration-status.md) | status | current | French point-of-situation: document set, registry state, D1 schema, committed lots and proofs, audit risks, security status, external blockers, known limits. Its “45 documents” count is stale. |
| [registry-final.md](registry-final.md) | status | current | French contract registry: 1,510 contracts by state and module, with the exact regeneration command. |
| [final-report.md](final-report.md) | report | current | Consolidated, citation-only report: summary table, done/proven/pending split, audit fix status, external blockers. |
| [final-gaps.md](final-gaps.md) | audit | current | Remaining code, documentation and cloud-only gaps, 851/851 dispatched routes, top 20 priorities. §7 is the drift table for older reports. |
| [known-limitations.md](known-limitations.md) | reference | current | LIM-xx registry of every 501/500 refusal, disabled feature and blocked or divergent surface, with code and proof references. |

## Architecture

| Document | Kind | Status | What it gives you |
|---|---|---|---|
| [architecture.md](architecture.md) | reference | snapshot | Worker entry, request lifecycle, D1/R2/Durable Objects/Queue/Cron roles, module layout, trust boundaries, delivery risks. Cites 113 migrations. |
| [api-mapping.md](api-mapping.md) | reference | snapshot | Static map of every reference HTTP action to its Rust module and route table. Its 15-route missing table is now closed in source. |
| [api-compatibility.md](api-compatibility.md) | audit | snapshot | Legacy API surface: response-format filters, credential headers/cookies, `/v1` aliases, deprecated models, fields and scopes, GraphQL; 20 ranked risks. |
| [api-versioning.md](api-versioning.md) | reference | current | How the Worker reproduces `X-Appwrite-Response-Format`: the `V16`–`V30` axis, `V16`–`V27` request filters, the compatibility policy, what is wired at runtime, and the proof. |
| [realtime-protocol.md](realtime-protocol.md) | audit | snapshot | Realtime and MQTT wire contract: frames, packets, limits, auth, close codes; five divergence areas tagged by deployment dependence. |
| [extension.md](extension.md) | audit | snapshot | The `utopia` PHP extension in `crates/extension`: 48 registered classes mapped to Rust crates, stubs and tests. Not built. |

## Deployment and operations

| Document | Kind | Status | What it gives you |
|---|---|---|---|
| [deployment.md](deployment.md) | audit | current | Readiness audit of `wrangler.toml`: bindings, migrations, env vars and secrets, ingress, runtime gaps; provisioning commands in §15. |
| [deployment-config-audit.md](deployment-config-audit.md) | audit | current | Standalone read-only validation of the Worker deployment configuration: bindings, resource names, warnings and the config surfaces that differ from a production setup. Independent of deployment.md's runbook sections. |
| [provisioning.md](provisioning.md) | runbook | current | Executable `provision-cloudflare.sh` runbook: validate, create D1/R2/queue/DLQ, apply, set secrets, build, deploy. Only `--check`/`--dry-run` were run; nothing was created in any account. |
| [operations.md](operations.md) | runbook | current | Target-state on-call runbook: service map, SLOs and alerts, D1/R2/Queue/DO recovery, cron matrix, key rotation, incident procedure, local operator CLI. |
| [disaster-recovery.md](disaster-recovery.md) | runbook | current | Disaster-recovery plan for the Cloudflare target: failure domains, RPO/RTO, D1/R2/queue/DO recovery paths and the local harness, with what has and has not been executed. |
| [release-checklist.md](release-checklist.md) | runbook | current | End-to-end ship checklist: freeze, prove locally, provision, deploy once, verify, roll back. Checklist only; no step was executed. |
| [observability.md](observability.md) | reference | current | Workers Logs, trace events and queue retry/DLQ settings added to the Worker config; config only, not deployed. |
| [observability-code.md](observability-code.md) | change record | snapshot | Correlation-id and redacted 5xx JSON log helper: module and unit tests landed. The document says the wiring into `lib.rs`/`http.rs` is not applied, but the tree now calls it — `fetch` emits `x-request-id` and `http_error` lines (see operations §10.1). Treat the code as authoritative. |
| [capacity.md](capacity.md) | audit | snapshot | Capacity and cost model from published Cloudflare limits plus local schema measurements; every figure is platform, measured or estimate. |
| [performance.md](performance.md) | plan | plan | Local performance and resilience gates with diagnostic envelopes; no command was executed and no result is claimed. |
| [ci.md](ci.md) | reference | snapshot | `.github/workflows/rust-worker.yml`: foundation crate tests plus a Worker bundle and health proof on fresh local D1; no credentials, no deploy. Says 113 migrations. |
| [dependencies.md](dependencies.md) | audit | snapshot | Rust dependency graph: 12 workspace members, 436 lock entries, 272-package Worker graph, duplicates, licences, pins, wasm-hostile crates. |

## Data and migration

| Document | Kind | Status | What it gives you |
|---|---|---|---|
| [data-model.md](data-model.md) | reference | snapshot | D1 schema and persistence reference: migration set, logical tables, FTS5, views, triggers, tenancy keys, row lifecycle. Written against 123 migrations. |
| [migration-lint.md](migration-lint.md) | audit | current | Lints the 129-file D1 migration set: numbering, D1 compatibility, tenant keys; 129/129 replay, 152 tables, 182 triggers, 22 views, open findings M-03/M-04/M-05/M-10 and residual M-08. |
| [sql-audit.md](sql-audit.md) | audit | current | Read-only index audit of hot REST routes and Cron sweeps; it lands one additive migration, `0142_sql_hot_path_indexes.sql`, which adds indexes only (no column, table, trigger, FK or row is dropped or rewritten). |
| [data-import.md](data-import.md) | audit | current | What the 29 `*-sql` importers, 6 artifact modes and 2 manifest modes load into D1 versus what 131 migrations created; coverage, residual gaps, import order, validation bar. |
| [media-import.md](media-import.md) | plan | current | Media object import contract: R2 keys, digests, manifests and the `avatars-objects`/`videos-objects` prepare commands. The commands are registered; the upload applier is not. |
| [retention.md](retention.md) | audit | snapshot | What is kept, how long and by what: 44 Cron entries, per-table matrix, R2 orphans, deletion gaps, 15 retention risks, unbounded tables. |

## Security and privacy

| Document | Kind | Status | What it gives you |
|---|---|---|---|
| [security-review.md](security-review.md) | audit | historical | Original review of newly ported modules: critical VCS authorization, high storage-key and S3 SigV4 findings, avatars, webhooks, migrations. Fix status lives in verification. |
| [security-verification.md](security-verification.md) | audit | current | Re-reads the 20 findings: 16 fixed, 2 partially fixed, 2 open, 0 not reproducible; maps each to code and proof fixtures. Static only. |
| [threat-model.md](threat-model.md) | audit | snapshot | Assets, actors, trust boundaries and STRIDE across HTTP, sessions, console, realtime, MQTT, S3, storage, compute and outbound integrations; runtime claims unverified. |
| [http-security.md](http-security.md) | audit | snapshot | 46 HTTP response paths: header baseline, early returns, cookies, CORS, redirects, MQTT origin, cache policy; 8 Medium and 7 Low/Low-Medium findings. |
| [upload-security.md](upload-security.md) | audit | snapshot | 18 upload entry points across 8 families; 20 findings, including 3 High: S3 body read before auth, S3 MIME/SVG bypass, multipart plaintext before encryption. |
| [sql-safety.md](sql-safety.md) | audit | snapshot | SQL construction and tenant isolation: 1,349 statements, no injection found, 3 confirmed issues and H1–H4 hardening. |
| [privacy.md](privacy.md) | audit | snapshot | PII handling: 52 personal-data tables, 25 credential stores, exposure channels, 24 findings (6 High) on admin reads, provider tokens, logs, export and deletion. |

## Coverage and audits

| Document | Kind | Status | What it gives you |
|---|---|---|---|
| [api-route-matrix.md](api-route-matrix.md) | generated matrix | current | Route coverage matrix generated by `crates/fullboard/migration/fixtures/route-matrix.mjs` from the reference contracts and the candidate route tables; regenerate after a route-table change. |
| [sdk-api-coverage.md](sdk-api-coverage.md) | audit | current | Published SDK surface (789 locked methods) against Worker routes: 731 served, 14 partial, 0 missing normal methods, 44 preview-only; refreshed 23:34Z. |
| [console-api-coverage.md](console-api-coverage.md) | audit | current | Console call sites against Worker routes: 1,011/1,011 in scope served, 0 missing, 554 Cloud-only; refreshed 23:34Z. |
| [e2e-coverage.md](e2e-coverage.md) | audit | current | Reference E2E suites to migration scenarios: 158 manifests, 3,118 scenarios, 3,063 registered (3,017 HTTP + 46 realtime), 9 candidate-only manifests at its 23:34Z snapshot; the tree now has 164 / 3,197, 149 registered / 15 candidate-only. |
| [console-ui-coverage.md](console-ui-coverage.md) | audit | snapshot | The 512 Console route sources against reference pages and Worker APIs; static, Console not built. Some “blocked” rows are now served. |
| [console-ui-quality.md](console-ui-quality.md) | audit | snapshot | Console i18n, accessibility and route UX: 3 languages, 400 missing dictionary keys, focus/contrast findings, no automated a11y gate. |
| [console-cloud-parity.md](console-cloud-parity.md) | plan | current | Per-family plan for Cloud-only, frontend-only and self-hosted-gated Console surfaces: current behaviour, correct gate, Worker support, ship prerequisites. Replaces the pending “console-feature-parity” request. |
| [console-feature-gaps.md](console-feature-gaps.md) | change record | snapshot | Console feature gaps closed and remaining for the screens the Worker now serves, verified against `api-mapping`. |
| [console-fixes.md](console-fixes.md) | change record | snapshot | Console source fixes for the highest-impact audit findings: contrast tokens, accessible names, dialogs/focus, tabs and rows, route guards. Not built or browser-tested. |
| [console-local-dev.md](console-local-dev.md) | runbook | current | First end-to-end Console run against the local Worker: Bun/deps, allowed origins, account bootstrap, exercised screens, and the four API bugs it found. |
| [console-route-guards.md](console-route-guards.md) | check | current | The static route-guard check `apps/console/scripts/check-console-route-guards.mjs`: self-hosted guards and user-detail tab resolution, runnable with plain Node (no Bun, no installed dependencies). |
| [console-i18n-fixes.md](console-i18n-fixes.md) | change record | snapshot | Duplicate translation keys removed and missing-key fallbacks added in the Console dictionaries; static checks only, no Bun build. |
| [config-coverage.md](config-coverage.md) | audit | snapshot | What each `app/config` catalogue feeds in the Worker and how `config-coverage-proof.mjs` verifies it. Its two open mismatches are fixed in source. |
| [unit-test-coverage.md](unit-test-coverage.md) | audit | snapshot | Reference `tests/unit` areas mapped to Rust unit tests with covered/partial/missing/proof-only status; no test was executed. |
| [pagination.md](pagination.md) | audit | snapshot | Cursor and pagination conformance: 21 findings on 103 list routes, 4 High (cursor documents, missing-cursor 404, dropped filters, video limits). Not re-audited. |
| [error-consistency.md](error-consistency.md) | audit | snapshot | Status, `code`, `type`, `message` and envelope across REST, GraphQL, realtime, MQTT and S3; no runtime comparison. |
| [concurrency.md](concurrency.md) | audit | snapshot | Transaction, idempotence and lease audit under D1 single-writer: 89 write paths, 189 batches, 0 High, 9 Medium, 11 Low; runtime pending. |

## Reports and status

| Document | Kind | Status | What it gives you |
|---|---|---|---|
| [sbom.md](sbom.md) | report | snapshot | Generated SBOM for the Worker: 569 components (436 Cargo crates + 133 npm packages), licences, wasm/native split, toolchain, 123-file migration set. The recorded bundle is stale. |
| [sbom-report.md](sbom-report.md) | report | current | Narrative SBOM and licence report for the Worker and the migration CLI: scope, component counts, licences and the generation command. |
| [changelog.md](changelog.md) | report | snapshot | Changelog generated from branch history (288 commits ahead of the pinned reference), grouped by domain, with the generation command. Not a release announcement. |
| [sbom-report.md](sbom-report.md) | report | current | Narrative SBOM and licence report generated 2026-11-25T00:35Z from `Cargo.lock` (436 packages) and the Worker `package-lock.json`, with the tree snapshot it was written against. |
| [changelog.md](changelog.md) | generated changelog | current | Changelog generated from `git log` on the branch at commit `b836f9f5c6` (2026-11-25T00:45Z), 288 commits ahead of the reference; not a release announcement and carries no release date. |
| [release-notes.md](release-notes.md) | report | snapshot | Candidate-side release notes by domain, commit map, known limitations, external blockers and verification index. Registry and coverage counts predate the 23:34Z refreshes. |
| [releases.md](releases.md) | reference | reference | Appwrite self-hosted stable and nightly release process. Outside the migration set and not maintained by it. |

## Proofs and harnesses

| Document | Kind | Status | What it gives you |
|---|---|---|---|
| [local-campaign.md](local-campaign.md) | proof log | proof log | `run-local-campaign.sh` inventory and isolated local execution. Current inventory: 172 proofs (88 automated / 81 manual / 3 seeds). |
| [proof-run-final.md](proof-run-final.md) | proof log | executed | Final candidate campaign over the 172-entry inventory: **44 passed, 44 failed, 81 manual, 3 skipped**, with the first assertion of every failure and the targeted reruns. Candidate-only; not A/B parity. |
| [candidate-freeze.md](candidate-freeze.md) | release record | verified | Frozen candidate: commit, bundle SHA-256, 131 migrations, 144 artifacts, `verify-candidate`/`check-candidate` both exit 0. |
| [ab-parity.md](ab-parity.md) | harness guide | verified | `run-ab-parity.sh`: boots the frozen PHP reference and the Rust candidate, seeds both, runs every registered HTTP manifest in conflict-free partitions and diffs them. Final candidate: 2,996 / 3,023 scenarios, remaining differences classified (§20). |
| [product-decisions.md](product-decisions.md) | decision record | current | Owner decisions on ten candidate-versus-reference differences (align / keep / hybrid). |
| [production-deployment.md](production-deployment.md) | release record | verified | First Cloudflare deployment of the frozen candidate: resources, bindings, secrets (names only), checks, rollback; the Console as a static SPA on workers.dev with read-only production screenshots. |
| [production-tests.md](production-tests.md) | test record | verified | Tests on the Cloudflare deployment: Console journeys (33/33), API smoke (86/86), k6 ramp, soak and spike runs; the defects they found and fixed, and the measured D1 ceiling.
| [per-project-storage.md](per-project-storage.md) | design | proposal | Phase 2 after the D1 ceiling: one SQLite Durable Object per project, a D1-shaped facade so the Rust handlers run unchanged, data migration and stages.
| [harness-validation.md](harness-validation.md) | validation | current | Validates every shell script, JavaScript proof and SQL proof query under `crates/fullboard/migration/`, plus the campaign runner; also records the stale counts listed below. |
| [backup-restore.md](backup-restore.md) | harness guide | current | Local Miniflare D1/R2 backup, verify and restore harness with checksums and row counts; explicitly not a production backup. |
| [backup-drill.md](backup-drill.md) | proof log | proof log | Executed backup/restore drill on seeded local state: exact round trip, `--force`, non-empty guard and corrupted-manifest negatives. Recorded 124 migrations. |
| [load-run.md](load-run.md) | harness guide | proof log | HTTP load harness (`nominal`, `peak`, `noisy`) with deterministic two-tenant seeding; `--dry-run` and a 300-request smoke only. The campaigns are unrun. |
| [test-run.md](test-run.md) | proof log | proof log | Executed foundation test run: 399 passed, 4 failed of 403, with exact commands and exit codes. |
| [testing-strategy.md](testing-strategy.md) | plan | current | Test strategy for the Worker, its foundation crates and the migration harness: what each tier is expected to catch, what exists, and what stays manual or unexecuted. |

## Known stale snapshots

The following documents cite counts that no longer match the tree. They remain useful for
their analysis, but re-run the cited comparison before quoting a number. Current anchors:
**131 migration files** (`0001`–`0145` then `0200_jobs_events.sql`, unique numbers), **1,510
contracts**, **851/851 routes**, **789 SDK methods**, **1,011/1,011 Console call sites**,
**164 E2E manifests / 3,197 scenarios**.

| Document | Stale claim | Current state |
|---|---|---|
| [architecture.md](architecture.md) | 113 migrations, `0001`–`0119`; local D1 “14 migrations behind” | 131 migration files, `0001`–`0200` (numbering unique) |
| [data-model.md](data-model.md) | 123 files, latest `0138`; 151 tables | 131 files, latest `0200`; 233 tables |
| [concurrency.md](concurrency.md) | 269 Rust files; migrations `0001`–`0119` | 131 migration files; write-path counts still as audited |
| [privacy.md](privacy.md) | 123 migrations and 273 Rust files at inspection | 130 migration files |
| [sbom.md](sbom.md) | 123 migrations, `0001`–`0138`; 569 components from the 20:49Z bundle | 131 migration files; regenerate the bundle and SBOM before quoting hashes |
| [backup-drill.md](backup-drill.md) | 124 migrations, last `0139`; pinned tree digest | 131 migration files, last `0200`; the drill result itself stands for its 124-file input |
| [ci.md](ci.md) | Job description says 113 migrations; repeats 39/68 campaign counts | 131 migration files; campaign inventory is 88 automated / 81 manual / 3 seeds |
| [e2e-coverage.md](e2e-coverage.md) | 158 manifests / 3,118 scenarios / 9 candidate-only at 23:34Z | 164 manifests / 3,197 scenarios / 15 candidate-only |
| [api-mapping.md](api-mapping.md) | 15 routes missing at the 22:00Z candidate snapshot | All 15 now have handlers (final-gaps §7) |
| [config-coverage.md](config-coverage.md) | Two open catalogue mismatches (`rows.read`, `documents.read`, `war`) | Fixed in source; proof not rerun |
| [security-review.md](security-review.md) | Findings 1, 2, 3, 5, 6 and 17 listed as open | 16 fixed, 2 partial, 2 open per security-verification |
| [console-ui-coverage.md](console-ui-coverage.md) | Rows 2–12 “blocked” on missing routes | Routes now served; see the refreshed console-api-coverage |
| [release-notes.md](release-notes.md) | Registry 99/720/570/112; SDK 703 served / 16 partial / 26 missing; Console 967/1,011 with 44 missing | Registry 504/336/570/91; SDK 731 / 14 / 0 normal (44 preview); Console 1,011/1,011, 0 missing |
| [final-report.md](final-report.md) | E2E 140 manifests / 2,970 scenarios; local campaign 39 automated / 68 manual | 164 manifests / 3,197 scenarios (149 registered / 3,063, 15 candidate-only / 134); 40 automated / 94 manual |
| [final-gaps.md](final-gaps.md) | §7 still calls 26 SDK methods and 44 Console sites missing; says the docs set grew to 42 files | Both surfaces now report 0 missing; 63 top-level documents |
| [migration-status.md](migration-status.md) | 45 documents; console feature parity listed as undocumented | 63 documents; parity covered by console-cloud-parity and console-feature-gaps. Its registry (1,510 / 91 discovered) matches registry-final |
| [local-campaign.md](local-campaign.md) | 110 artifacts, 39 automated / 68 manual, 140 registered manifests | 137 artifacts, 40 automated / 94 manual, 164 scenario manifests (149 registered) |

This index itself previously repeated the 45-document count, 15/2/3 security split, 967/1,011
Console total, 26 missing SDK methods, 131 migrations and 39/68 campaign counts. Those are
corrected above.

## Documents requested but absent

These files do not exist anywhere in the tree as of 2026-11-25 01:15 UTC. They are
genuinely missing, not merely unlinked; the closest existing coverage is given so a
reader is not blocked. Other documents were still being added while this index was
edited — re-check with `ls docs/*.md` before treating an entry as absent.

| Missing document | Topic | Covered today by |
|---|---|---|
| `proof-run.md` | Per-run proof log for the final campaign | [proof-run-final.md](proof-run-final.md) and [harness-validation.md](harness-validation.md) |
| `proof-runner.md` | Runner design and invocation | [local-campaign.md](local-campaign.md) |
| `console-feature-parity.md` | Console parity plan | Superseded by [console-cloud-parity.md](console-cloud-parity.md) and [console-feature-gaps.md](console-feature-gaps.md) |

To add one: create the file, replace its row with a link in the matching section above, and
verify the link and its status line before committing.

## Outside this index

Repository-wide guidance that predates the migration lives in [`AGENTS.md`](../AGENTS.md),
[`CONTRIBUTING.md`](../CONTRIBUTING.md) and [`rfc/monorepo.md`](../rfc/monorepo.md). The
delivery decision, reference commit and campaign plan are in
[`rfc/migration-rust-cloudflare.md`](../rfc/migration-rust-cloudflare.md).

Continuous deployment (branches `dev` → Mabza, `main` → Vocostar and FullApp, the watcher on
mabzawork, deployed-version tags) is in [`deploy/README.md`](../deploy/README.md).

Agent-skill configuration (issue tracker, triage labels, domain-doc layout) is in
[`docs/agents/`](agents/), and the improvement journal is in
[`.agents/feedback/`](../.agents/feedback/README.md); see the “Skills de l’agent” section of
`AGENTS.md`.