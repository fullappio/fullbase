# Documentation index — Rust/Cloudflare migration

Entry point for the migration and operations documents. This index links all **45
top-level Markdown documents** in `docs/` (plus the RFC); the per-endpoint
`docs/references/` corpus is separate. Each document is an audit, plan or runbook written
against the working tree on 2026-11-24 and states its own snapshot commit. The tree moved
while these documents were written, so counts and line numbers drift: treat the cited code
and proof artifacts as authoritative over any prose here.

There is no separate docs build: these are plain Markdown files read from the repository.

## Start here

For a new contributor, read in this order:

1. [Migration status](migration-status.md) — what is actually done, what is in flight, the
   audit risks, and which external blockers stop the rest. Start with the registry table.
2. [Architecture](architecture.md) — the system that runs on Cloudflare: one Worker, D1,
   R2, Durable Objects, one Queue, one Cron trigger, and the request pipeline.
3. [Deployment](deployment.md) — why the tracked configuration is local-only, and the
   exact provisioning and secret steps that a real deployment needs.
4. [Local campaign](local-campaign.md) — how to run the candidate-side proofs locally
   before trusting any status line.
5. [Security review](security-review.md) — the original findings (VCS authorization,
   storage key placeholder, S3 SigV4) and their fix status. Follow with
   [security verification](security-verification.md), then the topic audits below.
6. [Final gaps](final-gaps.md) — the consolidated list of code, documentation and cloud-only
   gaps to clear before the final campaign.

After that, use [API mapping](api-mapping.md) to find an endpoint's handler, and the
coverage reports below to see how much of a surface is served.

## Source of truth

When documents disagree, use this order:

1. **The RFC** — [`rfc/migration-rust-cloudflare.md`](../rfc/migration-rust-cloudflare.md)
   holds the delivery decision, the pinned reference commit
   (`f5ceb0b92ad128b13f81110b85f63d044d426654`), the build and proof commands, and the
   final A/B campaign plan (§3). Its §2 is chronological: an older paragraph that says a
   capability "reste à porter" is superseded by a later paragraph describing it.
2. **The contract registry** — generated, not hand-written. `fullboard-migration contracts`
   writes `target/migration/contracts.jsonl` and `fullboard-migration files` writes
   `target/migration/files.jsonl`; the contract tables live in
   [`crates/fullboard/migration/src/services.rs`](../crates/fullboard/migration/src/services.rs)
   and its sibling modules. Regenerate it instead of editing a count by hand. Its last
   recorded state counts are themselves stale against the tree — see
   [final-gaps](final-gaps.md) §7.
3. **The proofs** — `crates/fullboard/migration/scenarios/*.json` are scenarios, and
   `crates/fullboard/migration/fixtures/*-proof.*` are the evidence that a lot passed.
   A status in a report or in the RFC is a claim; the proof artifact is what backs it.
   A scenario absent from `parity_http::append_scenario_ids()` or
   `parity_realtime::scenario_ids()` is candidate-only.
4. **The PHP reference** — `src/`, `app/` and `apps/console` at the pinned commit define
   the behaviour to match. They are not executed by the Cloudflare deployment.

[Final gaps](final-gaps.md) §7 tracks known drift between the older coverage reports and
the current tree; re-run a report's comparison before quoting its counts.

## Migration and architecture

| Document | Purpose | Read when |
|---|---|---|
| [rfc/migration-rust-cloudflare.md](../rfc/migration-rust-cloudflare.md) | Delivery decision and chronological migration record: target, reference commit, per-lot proofs, final campaign plan. Mostly French. | You need the intent, constraints or proof commands behind a port. |
| [migration-status.md](migration-status.md) | Current snapshot: document set, registry state, D1 migrations, committed lots and proofs, audit risks, security status, external blockers, known limits. | You need the honest state of the migration in one page. |
| [architecture.md](architecture.md) | Runtime architecture of the Cloudflare target: Worker entry and request lifecycle, D1/R2/Durable Objects/Queue/Cron roles, module layout, trust boundaries. | You are orienting yourself or tracing a request end to end. |
| [data-model.md](data-model.md) | D1 schema and persistence reference: migration set, logical tables, FTS5, views, triggers, tenancy keys, row lifecycle. Counts are snapshot-bound; re-check the migration directory. | You touch a migration, a table or a cascade. |
| [final-gaps.md](final-gaps.md) | Consolidated gap review: 4 newly found missing-code items, 20 documented limits, 15 cloud-only surfaces, 8 unverified areas, 851/851 routes dispatched, top 20 priorities. | You plan the last coding wave or decide what cannot be closed from this repository. |

## API and surface coverage

| Document | Purpose | Read when |
|---|---|---|
| [api-mapping.md](api-mapping.md) | Static map of every reference HTTP action under `src/Appwrite/Platform/Modules` to its Rust module and route table. Its missing-route table predates the tree; final-gaps records every declaration dispatched. | You need the handler for an endpoint, or the dispatch order. |
| [api-compatibility.md](api-compatibility.md) | Legacy API audit: `X-Appwrite-Response-Format` filters, credential headers/cookies, `/v1` aliases, deprecated models, fields and scopes, GraphQL; 20 ranked compatibility risks. | A client or SDK behaves differently against the Worker than against PHP. |
| [console-api-coverage.md](console-api-coverage.md) | Audit of `apps/console` API call sites against Worker routes (967/1,011 sites served at its snapshot). Later route work closed the reported sections; see final-gaps §7. | A Console screen fails and you need to know whether the route exists. |
| [console-ui-coverage.md](console-ui-coverage.md) | Audit of the 512 Console frontend route sources against reference pages and Worker APIs; static, Console not built. | You work on Console pages, redirects or SSR handlers. |
| [sdk-api-coverage.md](sdk-api-coverage.md) | Audit of the published SDK surface (789 locked methods) against Worker routes. Its 26-method missing count predates later route work; recompute before quoting. | You change an SDK-visible route or a `label('sdk', …)`. |
| [e2e-coverage.md](e2e-coverage.md) | Maps reference E2E suites to migration scenarios, separating registered scenarios from candidate-only ones and fixtures. | You need to know which reference behaviour has a scenario at all. |
| [config-coverage.md](config-coverage.md) | What each `app/config` catalogue feeds in the Worker, how `config-coverage-proof.mjs` verifies it, and the remaining gaps at its snapshot. | You add or regenerate a catalogue, scope list or runtime descriptor. |
| [unit-test-coverage.md](unit-test-coverage.md) | Maps `tests/unit` areas to the Rust unit tests that exist, with covered/partial/missing/proof-only status. | You add a Rust unit test or judge whether a reference case is covered. |
| [extension.md](extension.md) | Audit of the `utopia` PHP extension in `crates/extension`: 48 registered classes mapped to Rust crates, stubs and tests. | You change an extension class, stub or validator leaf. |

## Security and correctness

| Document | Purpose | Read when |
|---|---|---|
| [security-review.md](security-review.md) | Initial static security review of newly ported modules, with severity table: critical VCS authorization, high storage-key and S3 SigV4 findings, avatars, webhooks, migrations, outbound fetch. | You touch auth, VCS, S3, storage encryption, avatars, webhooks or migrations. |
| [security-verification.md](security-verification.md) | Re-reads 20 security findings: 15 fixed, 2 partially fixed, 3 open, plus 5 residual low gaps; maps each to code and proof fixtures. Static only, runtime not re-verified. | You need the fix status of a security finding before merge or freeze. |
| [threat-model.md](threat-model.md) | Assets, actors, trust boundaries and a STRIDE analysis of HTTP, sessions, console, realtime, MQTT, S3, storage, compute and outbound integrations. Runtime/edge claims unverified. | You assess a new boundary, integration or attack surface. |
| [http-security.md](http-security.md) | HTTP-layer audit of 46 response paths: header baseline, early returns, cookies, CORS, redirects, MQTT origin, cache policy; 8 Medium, 2 Low/Medium and 5 Low findings. | You change headers, CORS, cookies, redirects or a response path. |
| [upload-security.md](upload-security.md) | Upload audit across 18 entry points and 8 families; 20 findings, including 3 High: S3 body read before auth, S3 MIME/SVG bypass, multipart plaintext before encryption. | You touch Storage, S3, avatars, compute archives, migration imports or multipart. |
| [sql-safety.md](sql-safety.md) | SQL construction and tenant-isolation audit: no injection found across 1,349 statements; 3 confirmed issues (import tenant, orphaned R2 object, health aggregate leak) and H1–H4 hardening. | You write a query, a tenant predicate or a migration import. |
| [error-consistency.md](error-consistency.md) | Compares status, `code`, `type`, `message` and the error envelope across REST, GraphQL, realtime, MQTT and S3. | You add an error path or an SDK-visible error contract. |
| [pagination.md](pagination.md) | Pagination and cursor conformance against the PHP reference and `utopia-php/database`: 82 query-bearing routes, 21 findings, 4 High (cursor documents, missing-cursor 404, dropped filters, video limits). | You change a list route, a cursor, a total or a default limit. |
| [concurrency.md](concurrency.md) | Transaction, idempotence and lease audit under D1's single-writer model: 20 findings, 0 High, 9 Medium, 11 Low; identity-email uniqueness, OAuth refresh CAS, build leases, R2/D1 partial writes. | You change a write path, a retry, a lease or a multi-statement batch. |
| [realtime-protocol.md](realtime-protocol.md) | Realtime and MQTT wire contract: frames, packets, limits, auth, close codes; five divergence areas (revocation order, cursors, console tail, MQTT behavior, limits). Deployment-dependent items are tagged `[D]`. | You change a socket frame, subscription, presence channel or MQTT packet. |

## Data, migrations and retention

| Document | Purpose | Read when |
|---|---|---|
| [migration-lint.md](migration-lint.md) | Lints the D1 migration set: numbering, ordering, D1 compatibility, tenant keys and cleanup. 818 statements replayed in SQLite; 10 top risks (FTS write amplification, project-delete cascade, outbox rebuild, in-place edits, missing indexes, plaintext transfer secret). | You add, edit or review a migration, or plan a production apply. |
| [retention.md](retention.md) | What is kept, for how long, by what: 44 Cron entries, task matrix, per-table matrix, R2 orphans, deletion gaps, 15 top retention risks and unbounded tables. | You change a cleanup task, a delete path, a privacy window or storage growth. |
| [privacy.md](privacy.md) | Privacy and PII audit: 52 personal-data tables, 25 credential tables, 9 exposure channels, 24 findings (6 High) on admin reads, provider tokens, plaintext SMTP/LDAP, logs, export and deletion paths. | You change what is stored, returned, logged, exported or erased. |
| [data-import.md](data-import.md) | Inventory of what the `fullboard-migration` importers load into D1 versus what the migrations created; proposals only. Later importers landed; residual gaps are avatar/video objects and review chats (final-gaps §7). | You import reference data or need the remaining-importer list. |

## Operations, capacity and performance

| Document | Purpose | Read when |
|---|---|---|
| [deployment.md](deployment.md) | Read-only readiness audit of `wrangler.toml`: bindings, migration state, env vars and secrets, ingress, runtime gaps; provisioning commands in §15. | You prepare, deploy or explain the deployment gap. |
| [provisioning.md](provisioning.md) | Executable provisioning runbook for `provision-cloudflare.sh`: validates before mutating, creates D1/R2/queue/DLQ, applies migrations, sets secrets, builds and deploys. Only `--check`/`--dry-run` were run; never applied (no credentials). | You provision a real account or review the exact remote steps. |
| [operations.md](operations.md) | Target-state on-call runbook: command conventions, service map, SLOs and alerts, D1/R2/Queue/DO recovery, key rotation, incident runbook. | You are on call, or writing a recovery or rotation procedure. |
| [observability.md](observability.md) | Workers Logs, trace events and queue retry/DLQ settings added to the Worker config, superseding the earlier state in operations §10 and deployment F17/F18. | You need to know what is actually logged or retried today. |
| [observability-code.md](observability-code.md) | Hand-off guide for request correlation ids and redacted 5xx JSON logs: helper and unit tests landed, wiring into `lib.rs`/`http.rs`/`cors.rs` not applied. | You wire the log helper or review its redaction contract. |
| [capacity.md](capacity.md) | Capacity and cost model from published Cloudflare limits plus local schema measurements; every figure marked platform, measured or estimate. No remote account or bill asserted. | You plan limits, quotas or spend for a real deployment. |
| [performance.md](performance.md) | Local performance and resilience test plan with hard gates, diagnostic envelopes and blocked scenarios; plan only, no results claimed. | You run or extend the local performance gates. |
| [load-run.md](load-run.md) | HTTP load harness (`nominal`, `peak`, `noisy`), deterministic two-tenant seeding, output format. Verified by dry-run and a 300-request smoke; the campaigns are unrun. | You measure local HTTP throughput or reproduce a load run. |
| [backup-restore.md](backup-restore.md) | Local Miniflare D1/R2 backup, verify and restore harness with checksums, row counts and migration list; explicitly not a production backup mechanism. | You snapshot or restore local state before a proof run. |
| [dependencies.md](dependencies.md) | Rust dependency audit: 12 workspace members, 436 lock entries, 272-package Worker graph, duplicates, licences, pins, wasm-hostile crates and unused dependencies. | You add, pin, replace or audit a crate, or check what ships in the Worker. |

## Build, CI and release evidence

| Document | Purpose | Read when |
|---|---|---|
| [sbom.md](sbom.md) | Generated software bill of materials for the Worker: 569 components (436 Cargo crates + 133 npm packages), licences, wasm/native classification, toolchain and migration set. The recorded bundle is stale; rebuild before using its hashes. | You need the dependency inventory or release evidence for a bundle. |
| [ci.md](ci.md) | `.github/workflows/rust-worker.yml`: foundation crate tests plus a Worker bundle and health proof on a fresh local D1; no credentials, no deploy. A/B and the full campaign stay manual. | You change CI, a pin or a build gate. |
| [test-run.md](test-run.md) | Executed foundation test run (2026-11-24): 399 passed, 4 failed (`utopia-validators`, `utopia-image`), 7 crates passing with tests, `fullboard-migration` compiles with no tests; exact commands and exit codes. | You need the last real unit-test evidence, not a plan. |
| [local-campaign.md](local-campaign.md) | How `run-local-campaign.sh` discovers and runs the candidate-side proofs in isolated local state, and how that differs from the final A/B campaign. Last recorded run: 39 automated passed, 0 failed, 68 manual not run, 3 seeds skipped. | You want to reproduce the proof results locally. |
| [release-notes.md](release-notes.md) | Candidate-side release notes by domain, commit map, known limitations, external blockers and verification index. | You prepare a tag, an upgrade note or a hand-off. |

## Console UI

| Document | Purpose | Read when |
|---|---|---|
| [console-ui-quality.md](console-ui-quality.md) | Static audit of Console i18n, accessibility and route UX: 3 languages, 400 missing dictionary keys, focus/contrast findings, 512 routes, 0 automated a11y/i18n gate. Console not built. | You change a Console string, dialog, form, table or route state. |
| [console-fixes.md](console-fixes.md) | Source changes for the highest-impact audit findings: contrast tokens, accessible names, dialogs/focus return, tabs and clickable rows, self-hosted route guards. Not built or browser-tested; §7 lists what remains open. | You review or extend the Console remediation. |

## Pending documents

These topics were requested for the index but have no file in the tree as of 2026-11-24.
They are genuinely missing, not merely unlinked. The i18n topic is covered by
[console-ui-quality.md](console-ui-quality.md) §3, so no standalone i18n document is
listed.

| Pending document | Topic |
|---|---|
| `candidate-freeze.md` | Frozen candidate manifest: commit, tree hash, migration aggregate hash, bundle hash, scenario list and proof command set used for the final campaign. |
| `console-feature-parity.md` | Plan for Console features that are cloud-only or still missing; the coverage reports audit routes, they do not schedule the work. |

To promote an entry: add the file, replace the pending row with a link in the right
section, and verify the link resolves before committing.

## Outside this index

Repository-wide guidance that predates the migration lives in
[`AGENTS.md`](../AGENTS.md), [`CONTRIBUTING.md`](../CONTRIBUTING.md),
[`docs/releases.md`](releases.md) and [`rfc/monorepo.md`](../rfc/monorepo.md). They are
not part of the migration set and are not maintained by it.