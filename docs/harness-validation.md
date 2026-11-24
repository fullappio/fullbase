# Local proof and harness validation

**Status: static validation plus limited execution, snapshot 2026-11-24 23:33 UTC.**
This report covers every shell script, JavaScript proof and SQL proof query under
`crates/fullboard/migration/`, the local campaign runner, and the harnesses that
sit outside its inventory. No source, migration, fixture, scenario, proof, RFC or
existing document was modified; this file is the only addition.

The working tree moved during the run (the runner inventory grew from 124 to 137
artifacts, and `0139_project_scoped_ids.sql` was briefly broken and fixed at
23:31). Counts and results below are a point-in-time snapshot. Re-run the
commands in [Reproduction](#reproduction) before trusting them.

Snapshot metadata:

| Item | Value |
|---|---|
| `HEAD` | `a53272a8f3` |
| Working tree | modified and untracked; active concurrent edits |
| Node | `v24.22.2` |
| Bash | `5.2.21(1)-release` |
| Worker migrations | 126 files (`0001`–`0140`) |
| Worker bundle | `crates/fullboard/worker/build/index_bg.wasm`, 20:49 UTC |
| Bundle freshness | 238 source and migration files newer than the bundle |

## Summary

| Check | Count | Pass | Fail | Pending / blocked |
|---|---:|---:|---:|---:|
| `bash -n` shell scripts | 6 | 6 | 0 | 0 |
| `node --check` JavaScript files | 71 | 71 | 0 | 0 |
| Runner inventory (`--list`) | 137 | 137 discovered | 0 | 0 |
| Executed bundle-independent proofs | 14 | 11 | 3 | 0 |
| Executed non-inventory harnesses | 4 | 4 | 0 | 0 |
| Bundle-dependent proofs | 54 | 0 | 0 | 54 |
| SQL campaign-state proofs | 66 | 0 | 0 | 66 |
| SQL state seeds | 3 | 0 | 0 | 3 skipped |
| SQL helper misclassified as proof | 1 | 0 | 0 | 1 warning |

Inventory composition:

| Set | Count |
|---|---:|
| Proof artifacts | 137 |
| `*.mjs` | 66 |
| `*.sql` | 71 |
| Automated proofs | 40 |
| Manual proofs | 94 |
| — manual `*.mjs` | 26 |
| — manual `*.sql` | 68 |
| State seeds (skipped) | 3 |
| Registered parity manifests (reported) | 150 (125 HTTP + 25 realtime) |
| — unique registered manifests | 149 (`storage-acl.json` printed twice) |
| Candidate-only manifests | 9 |

Of the 68 manual SQL artifacts, 65 are `*-proof.sql`, two are `*evidence.sql`,
and one (`operations-schema.sql`) is an input schema, not a proof.

Inventory outcome:

| Outcome | Count |
|---|---:|
| Passed | 11 |
| Failed | 3 |
| Pending (bundle or campaign state) | 118 |
| Blocked (operations proof) | 1 |
| Skipped state seeds | 3 |
| Misclassified helper | 1 |

The 118 pending are 52 bundle-dependent JavaScript proofs and 66 SQL queries that
need a campaign state or a reference comparator. Two further bundle-dependent
harnesses (`fuzz-http.mjs`, `new-services-smoke.mjs`) are outside the inventory,
so the total pending JavaScript set is 54.

## Legend

| Status | Meaning |
|---|---|
| `PASS` | Executed in this run and exited 0 with a final success report. |
| `FAIL` | Executed in this run and exited non-zero. |
| `PENDING` | Not executed. The stated input is missing or stale. |
| `BLOCKED` | Execution was attempted but did not complete. |
| `OK` | Documented usage matches the runner mapping and what the code reads. |
| `WARN` | Static mismatch, ambiguity or missing documentation; no execution claim. |
| `SKIP` | Input state, not an executable proof. |

## Harness scripts

| Script | Checks performed | Result | Blocker / note |
|---|---|---|---|
| `crates/fullboard/migration/run-local-campaign.sh` | `bash -n`; `--list`; `--help`; missing argument; unknown `--only`; missing bundle | PASS | `--list`, help exit 0; usage and prerequisite errors exit 2; no work directory created |
| `crates/fullboard/migration/backup-local.sh` | `bash -n`; no-argument usage; exercised by the round trip | PASS | No-argument exits 2 with usage |
| `crates/fullboard/migration/fixtures/backup-local-roundtrip.sh` | `bash -n`; full backup/verify/tables/restore/corruption run | PASS | 9 `ok:` checks, final `PASS` |
| `crates/fullboard/migration/provision-cloudflare.sh` | `bash -n`; no-argument usage; `--check` | BLOCKED (environment) | `--check` exits 2: `CLOUDFLARE_ACCOUNT_ID`/`CLOUDFLARE_API_TOKEN` absent and the tracked config still has placeholder names |
| `crates/fullboard/migration/sbom.sh` | `bash -n`; `--help` | PASS (help) | Full SBOM generation not run |
| `crates/fullboard/migration/fixtures/compat-proof.sh` | `bash -n`; compile and run standalone Rust compat tests | PASS | 51 tests passed |
| `crates/fullboard/migration/fixtures/load/load.mjs` | `node --check`; `--dry-run` | PASS | Dry run exits 0 with empty `errors` |
| `crates/fullboard/migration/fixtures/load/seed.mjs` | `node --check`; small deterministic seed | PASS | 6 records / 2 messages / 2 files across two tenants, written under `/tmp` |
| `crates/fullboard/migration/fixtures/fuzz-http.mjs` | `node --check`; inventory check | PENDING | Takes the Worker bundle and a migrated state; not discovered by `--list` |
| `crates/fullboard/migration/fixtures/new-services-smoke.mjs` | `node --check`; inventory check | PENDING | Takes the Worker bundle and a migrated state; not discovered by `--list` |
| `crates/fullboard/migration/fixtures/worker-harness.mjs` | `node --check`; import resolution | OK | Shared helper, not a standalone proof |

## Automated proofs

All 40 runner-mapped proofs were checked for argv arity, state mode, migration
application and documented usage. None were executed against the bundle: the
bundle predates 238 source and migration files. Three automated proofs need no
bundle and were executed.

| Proof | State | Header usage | Code consistency | Result |
|---|---|---|---|---|
| `abuse-proof.mjs` | root (self) | root | 2 args, self-migrates | PENDING |
| `access-proof.mjs` | root (self) | root | 2 args, self-migrates | PENDING |
| `account-flow-proof.mjs` | root (self) | bundle, state, binary | 3 args, self-migrates | PENDING |
| `alerts-proof.mjs` | none | no args | in-memory migrations | PASS — 22 scenarios |
| `avatars-proof.mjs` | wrangler (`/v3`) | generic “persistence directory”, no `/v3` | 2 args, pre-migrated | PENDING — WARN |
| `catalog-schema-proof.mjs` | root (self) | root | 2 args, self-migrates | PENDING |
| `console-admin-proof.mjs` | root (self) | generic directory | 2 args, self-migrates | PENDING |
| `database-query-operators-proof.mjs` | wrangler (`/v3`) | says apply with `--persist-to <state>` then pass the persistence directory | 2 args, pre-migrated | PENDING — WARN (state-root mismatch) |
| `database-transaction-lifecycle-proof.mjs` | wrangler (`/v3`) | `/v3` | 2 args, pre-migrated | PENDING |
| `embeddings-proof.mjs` | wrangler (`/v3`) | `/v3` | 2 args, pre-migrated | PENDING |
| `graphql-proof.mjs` | wrangler (`/v3`) | `/v3` | 2 args, pre-migrated | PENDING |
| `health-proof.mjs` | wrangler (`/v3`) | `/v3` | 2 args, pre-migrated | PENDING |
| `http-core-proof.mjs` | wrangler (`/v3`) | inline `/v3`; no `Usage` block | 2 args, pre-migrated | PENDING — WARN (runner prints no manual usage) |
| `messaging-dispatch-proof.mjs` | wrangler (`/v3`) | no header | 2 args, pre-migrated | PENDING — WARN |
| `messaging-target-sequence-proof.mjs` | none | binary | in-memory migrations | PASS |
| `migrations-api-proof.mjs` | none | bundle | in-memory migrations | PENDING — WARN (bundle prerequisite not enforced) |
| `mock-routes-proof.mjs` | root (self) | root | 2 args, self-migrates | PENDING |
| `notifications-usage-proof.mjs` | wrangler (`/v3`) | `/v3` | 2 args, pre-migrated | PENDING |
| `object-keys-proof.mjs` | wrangler (`/v3`) | generic “persistence directory”, no `/v3` | 2 args, pre-migrated | PENDING — WARN |
| `operations-proof.mjs` | none | binary, Wrangler, config | own temporary Wrangler state | BLOCKED — no output after 6 min; terminated |
| `origin-proof.mjs` | root (self) | root | 2 args, self-migrates | PENDING |
| `passkey-device-proof.mjs` | root (self) | bundle, state, binary | 3 args, self-migrates | PENDING |
| `presences-mqtt-proof.mjs` | root (self) | root | 2 args, self-migrates | PENDING |
| `realtime-edges-proof.mjs` | root (self) | bundle, state; binary omitted | 3 args, self-migrates | PENDING — WARN (minor) |
| `reviews-proof.mjs` | wrangler (`/v3`) | generic; companion `.md` says `/v3` | 2 args, pre-migrated | PENDING — WARN |
| `runtimes-proof.mjs` | wrangler (`/v3`) | `/v3` | 2 args, pre-migrated | PENDING |
| `s3-gateway-proof.mjs` | wrangler (`/v3`) | no header | 2 args, pre-migrated | PENDING — WARN |
| `services-proof.mjs` | none | binary | in-memory migrations | PASS — 20 scenarios |
| `static-sites-proof.mjs` | wrangler (`/v3`) | `/v3` | 2 args, pre-migrated | PENDING |
| `storage-acl-proof.mjs` | wrangler (`/v3`) | no header | 2 args, pre-migrated | PENDING — WARN |
| `storage-compression-proof.mjs` | wrangler (`/v3`) | no header | 2 args, pre-migrated | PENDING — WARN |
| `storage-encryption-proof.mjs` | wrangler (`/v3`) | no header | 2 args, pre-migrated | PENDING — WARN |
| `storage-tokens-proof.mjs` | wrangler (`/v3`) | no header | 2 args, pre-migrated | PENDING — WARN |
| `storage-upload-policy-proof.mjs` | wrangler (`/v3`) | no header | 2 args, pre-migrated | PENDING — WARN |
| `teams-lifecycle-proof.mjs` | wrangler (`/v3`) | `/v3` | 2 args, pre-migrated | PENDING |
| `users-admin-proof.mjs` | root (self) | root; removes its state | 2 args, self-migrates | PENDING |
| `vcs-proof.mjs` | root (self) | root | 2 args, self-migrates | PENDING |
| `videos-api-proof.mjs` | wrangler (`/v3`) | no header | 2 args, pre-migrated | PENDING — WARN |
| `webhooks-proof.mjs` | wrangler (`/v3`) | no header | 2 args, pre-migrated | PENDING — WARN |
| `worker-scheduler-proof.mjs` | root (self) | inline bracket syntax; no `Usage` block | 2 args, self-migrates | PENDING — WARN (runner prints no manual usage) |

Every runner argv has the same arity as the proof destructures. No automated
proof reads a state in a shape different from the runner's `<state>` (self) or
`<state>/v3` (Wrangler) argument.

## Manual JavaScript proofs

These are discovered as manual because they have no `AUTO_MJS`/`build_argv`
mapping. Twenty-four of the 26 only need inputs the runner can already construct
(a bundle, a fresh state and optionally the migration binary); two need inputs it
cannot derive.

| Proof | Inputs read | Header usage | Result |
|---|---|---|---|
| `abuse-writes-proof.mjs` | bundle, state | present, self-migrating | PENDING |
| `cleanup-indexes-proof.mjs` | none | present, `node:sqlite` | PASS — 5 scenarios |
| `compute-deployment-index-proof.mjs` | worker dir, bundle, state | present | PENDING |
| `compute-execution-proof.mjs` | worker source dir, state | none (code error only) | PENDING — WARN |
| `config-coverage-proof.mjs` | cargo build output | present | PASS — 29 checks, 0 failed |
| `console-admin-access-proof.mjs` | bundle, state | present, self-migrating | PENDING |
| `console-key-proof.mjs` | bundle, state | present, self-migrating | PENDING |
| `database-aggregate-vector-proof.mjs` | bundle, state | present, pre-migrated | PENDING |
| `database-bulk-concurrency-proof.mjs` | none | present, Miniflare D1 only | PASS |
| `database-pagination-proof.mjs` | bundle, state | present, pre-migrated | PENDING |
| `database-relation-integrity-proof.mjs` | bundle, state | present, pre-migrated | PENDING |
| `database-relation-join-proof.mjs` | bundle, state | present; says apply migrations first, no `/v3` | PENDING — WARN |
| `impersonation-proof.mjs` | bundle, state | present, self-migrating | PENDING |
| `messaging-delivery-hardening-proof.mjs` | bundle, state | “Run from…”, not extracted by the runner | PENDING — WARN |
| `messaging-providers-proof.mjs` | bundle, state | present, self-migrating | PENDING |
| `migrations-replay-proof.mjs` | none | present | FAIL — expects 123 migrations, found 126 |
| `outbox-autoincrement-proof.mjs` | none | present | FAIL — rebuild changes the schema object set |
| `project-platform-proof.mjs` | bundle, state | none (code error only) | PENDING — WARN |
| `project-scoped-ids-proof.mjs` | bundle, state, migrations dir | none (code error only) | PENDING — WARN |
| `project-transfers-proof.mjs` | migration binary | present | PASS — 8 scenarios |
| `record-relations-proof.mjs` | migration binary | present | PASS |
| `record-search-index-proof.mjs` | none | present, Miniflare D1 only | PASS |
| `relation-integrity-proof.mjs` | none | present | FAIL — `relationship_value_invalid` aborts the legacy-edge setup |
| `session-lifecycle-proof.mjs` | bundle, state, binary | present, self-migrating | PENDING |
| `storage-pagination-proof.mjs` | bundle, state | none (code error only) | PENDING — WARN |
| `users-alerts-unsubscribed-proof.mjs` | migration binary | present | PASS — 5 scenarios |

## SQL proofs and seeds

Every non-self-contained `*-proof.sql` (64) and every `*evidence.sql` (2) was
parsed and executed against a schema built from all 126 Worker migrations in
`node:sqlite` with foreign keys on. All 66 files executed without an SQL or
schema error. This validates syntax and column/table references, not expected
values: the tables are empty, and the proofs normally run over a campaign state.

`project-platform-proof.sql` is self-contained (it creates its own schema). It
was executed separately: 24 probes, all `ok = 1`.

| Class | Count | Static check | Result | Blocker |
|---|---:|---|---|---|
| `*-proof.sql` with a leading comment header | 19 | 18 against the migrated schema, `project-platform` self-contained | PASS (static) | Expected values remain a human comparison |
| `*-proof.sql` with no leading comment header | 46 | executed against migrated schema | PASS (static) | 45 of the 46 contain no comments at all |
| `*evidence.sql` | 2 | executed against migrated schema | PASS (static) | Needs campaign evidence |
| `*-state.sql` | 3 | not executable | SKIP | Input state |
| `operations-schema.sql` | 1 | not a proof | WARN | Runner lists it as a manual SQL proof |

The 65 `*-proof.sql` files:

```text
bulk-records
catalog-projects
collection-deletes
collection-families
database-encryption
database-families
database-list-cache
database-many-to-many
database-many-to-one
database-nested-relationships-depth
database-nested-relationships
database-relationship-cascades-oneway
database-relationship-cascades
database-relationship-deletes
database-relationship-oneway
database-relationship-peer-events
database-relationship-updates
database-relationships
database-schema-deletes
database-spatial
database-transaction-bulk-creates
database-transaction-bulk-upserts
database-transaction-dependent-numeric
database-transaction-dependent-upserts
database-transaction-encryption
database-transaction-mutations
database-transaction-nested-relationships
database-transaction-nested-updates
database-transaction-operations
database-transaction-operators
database-transaction-queries
database-transaction-relationships
database-transaction-upsert-operators
database-transaction-upserts
database-transactions
deployment-upload
messaging-message-import
messaging-message-write
messaging
messaging-provider
messaging-push-ledger-import
messaging-target
native-build-cleanup
native-build
native-oidc
oauth2-legacy
oauth2-login
oauth2-pkce-start
oauth2-provider
oauth2-return
oauth2-start
project-oauth2
project-platform
realtime-admin
realtime-edges
record-attribute-operators
record-bulk-upserts
record-filter-mutations
record-filter-operators
record-nested-operators
record-numeric-changes
record-upserts
session-provider
session-refresh
typed-records
```

All carry the `.sql` suffix in the fixture directory.

## Executed results

| Check | Exit | Result |
|---|---:|---|
| `alerts-proof.mjs` | 0 | 22 scenarios passed |
| `cleanup-indexes-proof.mjs` | 0 | 5 scenarios passed |
| `services-proof.mjs` | 0 | 20 scenarios passed |
| `messaging-target-sequence-proof.mjs` | 0 | completed |
| `record-relations-proof.mjs` | 0 | re-import stable at 3 junctions, cascade delete passed |
| `users-alerts-unsubscribed-proof.mjs` | 0 | 5 scenarios passed |
| `project-transfers-proof.mjs` | 0 | 8 scenarios passed |
| `database-bulk-concurrency-proof.mjs` | 0 | JSON proof report, all checks true |
| `record-search-index-proof.mjs` | 0 | 20,001 records, 40 backfill batches, covering-index plan |
| `config-coverage-proof.mjs` | 0 | 29 checks, 0 failed |
| `project-platform-proof.sql` | 0 | 24 probes, 0 failed |
| `backup-local-roundtrip.sh` | 0 | 9 `ok:` checks, final `PASS` |
| `compat-proof.sh` | 0 | 51 tests passed |
| `load.mjs --dry-run` | 0 | `errors: []` |
| `seed.mjs` small run | 0 | JSONL and manifest written |
| `migrations-replay-proof.mjs` | 1 | `126 !== 123` migrations |
| `outbox-autoincrement-proof.mjs` | 1 | rebuild changes the schema object set |
| `relation-integrity-proof.mjs` | 1 | `relationship_value_invalid` aborts setup |

Failures, with the first failing assertion:

| Proof | First failure | Interpretation |
|---|---|---|
| `migrations-replay-proof.mjs` | `assert.equal(migrationFiles.length, EXPECTED.migrations)` → `126 !== 123` | The hard-coded migration count is stale. The proof passed at 23:21 with 123 files; later migrations, including `0139` and `0140`, moved the tree to 126. |
| `outbox-autoincrement-proof.mjs` | `the rebuild changed the schema object set`; `index:platform_outbox_delivered` is missing after the rebuild | `0130` recreates only the three outbox indexes it knows; `0137_worker_cron.sql` adds `platform_outbox_delivered` later, and the 0130 rebuild drops it when applied last. This is a real migration-interaction finding, not only a stale message. |
| `relation-integrity-proof.mjs` | `Error: relationship_value_invalid` in `legacyEdge()` before the assertion | `0134_relation_validation.sql` deliberately raises the domain error from BEFORE INSERT triggers. The proof still seeds a legacy edge with a raw `INSERT` and does not expect the trigger. |

`operations-proof.mjs` was launched in this validation and produced no output for
more than six minutes; it was terminated. A second instance from another session
was running at the same time, so the result is reported as blocked by contention,
not failed.

## Fixture and scenario path audit

All paths referenced by the proofs and their documentation were resolved against
the tree at the snapshot:

| Reference set | Checked | Missing | Result |
|---|---:|---:|---|
| Relative `import` specifiers in `.mjs` | 6 | 0 | All resolve to `./worker-harness.mjs` |
| `scenarios/*.json` references in `docs/`, the RFC and `.mjs` proofs | 154 unique | 0 | All exist |
| `fixtures/...` paths in `docs/` and the RFC | 353 mentions | 0 real | All missing targets are accounted for below |
| Literal `.jsonl` / `.dev.vars` names in `fixtures/*` | 49 unique | 0 | `runtime_catalog.jsonl` resolves as `crates/fullboard/runtime_catalog.jsonl` |
| Scenario directory files | 158 | 0 | 149 unique registered + 9 candidate-only |

The `fixtures/...` mentions that do not resolve under
`crates/fullboard/migration/fixtures/` are not broken proof inputs:

- the eight `nominal-*.jsonl` files are explicitly proposed, not committed, in
  `docs/performance.md` §5.2;
- `tmp-debug-proof.mjs` is described as an earlier debug copy in
  `docs/e2e-coverage.md`;
- `oidc.rs` and `special.rs` live under
  `crates/fullboard/migration/src/oauth2_provider_proof/fixtures/`;
- `drill-file.jsonl` and `record-relations-project.jsonl` are created by the
  commands in `docs/backup-drill.md`;
- `cloud-route-families.json` belongs to `apps/console/tests/fixtures/`.

`f.jsonl` in `fixtures/realtime-admin-proof.md` is a literal placeholder in a
documented loop, not a file reference.

## Static contract findings

### 1. The runner's manual count and documentation are stale

`docs/local-campaign.md` records 110 proof artifacts (41 `.mjs`, 69 `.sql`),
39 automated and 68 manual. The snapshot has 137 (66 `.mjs`, 71 `.sql`), 40
automated and 94 manual. `docs/ci.md` and `docs/README.md` repeat 39/68.
`docs/local-campaign.md` explicitly says the branch is under active work and to
re-run `--list`, so this is expected drift, but the numbers no longer describe
the tree. The document still says 140 registered manifests; `--list` reports 150
(125 HTTP + 25 realtime), but only 149 are unique. The nine candidate-only
manifests are correct.

### 2. Most SQL proofs are not self-describing

`docs/local-campaign.md` and the runner reason say the SQL proofs are assertions
“whose expected values are comments.” That is true for 19 of 65: 46 have no
leading comment header and 45 contain no comment at all. They are bare queries.
The runner also prints “Seed the campaign state described by the file header”
for them, but most have no header to describe a seed sequence.

### 3. `operations-schema.sql` is not a proof

The runner inventories every `*.sql` that is not a state seed. It therefore lists
`operations-schema.sql` as a manual proof and prints a `wrangler d1 execute`
command for it. The file is the schema input for `operations-proof.mjs`; running
it as a proof proves nothing.

### 4. `migrations-api-proof.mjs` is bundle-dependent but not preflighted

`build_argv` correctly passes `$BUNDLE`, but `NO_STATE_MJS` also sets
`NEEDS_BUNDLE=0` for every member. `migrations-api-proof.mjs` is in that list and
is the only no-state proof that actually reads a bundle. A missing bundle
therefore passes preflight and fails inside the proof. All other no-state
members (`alerts`, `services`, `messaging-target-sequence`, `operations`) use no
bundle.

### 5. Twenty-four manual proofs are automatable

Only `compute-execution-proof.mjs` (Worker source directory) and
`config-coverage-proof.mjs` (cargo build output) need an input the runner cannot
derive. The other 24 manual JavaScript proofs take a bundle, a fresh state, the
migration binary, or nothing. Ten manual proofs also need no bundle at all:
`cleanup-indexes`, `config-coverage`, `database-bulk-concurrency`,
`migrations-replay`, `outbox-autoincrement`, `project-transfers`,
`record-search-index`, `record-relations`, `relation-integrity` and
`users-alerts-unsubscribed`. The runner's generic reason “no automated
invocation is mapped” is accurate but hides that most mappings are trivial.

### 6. Wrangler-state usage examples omit `/v3`

The runner passes `<state>/v3` to every Wrangler-state proof, and the proofs set
`resourcePersistencePath` directly. Miniflare 5 then uses `<state>/v3/d1`, which
matches Wrangler's `--persist-to <state>` output. Headers that say only
“persistence directory” are ambiguous, and the ones that say to pass the same
directory given to `--persist-to` are wrong:

| Artifact | Header problem |
|---|---|
| `avatars-proof.mjs` | Generic directory, no `/v3`. |
| `database-query-operators-proof.mjs` | Says apply with `--persist-to <state>` then pass “the persistence directory”; following it literally passes `<state>`, not `<state>/v3`. |
| `object-keys-proof.mjs` | Generic directory, no `/v3`. |
| `reviews-proof.mjs` | Header says pass the persistence directory; `reviews-proof.md` correctly uses `/v3`. |
| `database-relation-join-proof.mjs` | Says apply first, no `/v3`; runner does not run it. |
| `database-pagination-proof.mjs` | Generic directory, no `/v3`. |
| `database-relation-integrity-proof.mjs` | Generic directory, no `/v3`. |
| `database-aggregate-vector-proof.mjs` | Generic directory, no `/v3`. |
| `storage-pagination-proof.mjs` | No header; pre-migrated state, no `/v3`. |

### 7. Usage blocks are missing or not extractable

The runner only prints a manual command when the first comment block contains a
line beginning with `Usage` or `Run after`. Nine automated proofs have no header
at all: `messaging-dispatch`, `s3-gateway`, `storage-acl`,
`storage-compression`, `storage-encryption`, `storage-tokens`,
`storage-upload-policy`, `videos-api`, `webhooks`. Two more are documented
inline but not extracted: `http-core` and `worker-scheduler`. Four manual proofs
have no header: `compute-execution`, `project-platform`, `project-scoped-ids` and
`storage-pagination`; `messaging-delivery-hardening` has a usage block that starts
with “Run from the repository root” and is missed by the extractor.

### 8. Shell proofs are outside the inventory

`compat-proof.sh` and `backup-local-roundtrip.sh` are runnable proofs but
`--list` only scans `*-proof.mjs` and `*.sql`. `fuzz-http.mjs` and
`new-services-smoke.mjs` are full harnesses that also do not match the proof
glob. The documentation names only `tmp-*` and `worker-harness.mjs` as
exclusions. All five were checked manually; only the shell two are executable
without the bundle.

### 9. The manifest registry count includes a comment

`--list` reports 150 registered manifests but prints only 149 unique names:
`scenarios/storage-acl.json` appears twice under `parity-http`. The parity source
contains the manifest once in `include_str!` and once in the prose comment above
the post-audit service manifests. The extractor counts both. The header
(`125 HTTP + 25 realtime`) therefore overstates the HTTP registry by one. This
does not affect a campaign run, but the inventory number is wrong.

### 10. The bundle is stale

`crates/fullboard/worker/build/index_bg.wasm` is from 20:49 UTC; 238 Worker
source and migration files are newer. Fifty-four JavaScript harnesses read that
bundle. They are marked pending, not passed. Rebuild with the command in
`docs/local-campaign.md` before running any of them.

## Pending work

| Set | Count | Why pending |
|---|---:|---|
| Automated bundle-dependent proofs | 36 | Stale Worker bundle |
| Manual bundle-dependent proofs | 16 | Stale Worker bundle |
| Out-of-inventory bundle harnesses | 2 | Stale Worker bundle |
| SQL proofs needing campaign state | 64 | No reference state or machine comparator |
| SQL evidence queries | 2 | Campaign evidence not produced |
| State seeds | 3 | Input state, not proofs |
| `operations-proof.mjs` | 1 | Blocked during this run |

The 16 manual bundle-dependent proofs are `abuse-writes`, `compute-deployment-index`,
`compute-execution`, `console-admin-access`, `console-key`,
`database-aggregate-vector`, `database-pagination`,
`database-relation-integrity`, `database-relation-join`, `impersonation`,
`messaging-delivery-hardening`, `messaging-providers`, `project-platform`,
`project-scoped-ids`, `session-lifecycle` and `storage-pagination`.

## Reproduction

Static checks:

```sh
cd /home/mabza/.t3/projects/fullboard

find crates/fullboard/migration -name '*.sh' -print0 | xargs -0 -n1 bash -n
find crates/fullboard/migration -name '*.mjs' -print0 | xargs -0 -n1 node --check

crates/fullboard/migration/run-local-campaign.sh --list
crates/fullboard/migration/run-local-campaign.sh --help
crates/fullboard/migration/run-local-campaign.sh /nonexistent /tmp/harness-work --only health-proof
crates/fullboard/migration/run-local-campaign.sh crates/fullboard/worker/build /tmp/harness-work --only no-such-proof
```

The last three commands must exit 0 (help) and 2 (missing bundle, unknown proof)
and must not create `/tmp/harness-work`.

Bundle-independent proofs:

```sh
cd /home/mabza/.t3/projects/fullboard

node crates/fullboard/migration/fixtures/alerts-proof.mjs
node crates/fullboard/migration/fixtures/cleanup-indexes-proof.mjs
node crates/fullboard/migration/fixtures/migrations-replay-proof.mjs
node crates/fullboard/migration/fixtures/outbox-autoincrement-proof.mjs
node crates/fullboard/migration/fixtures/relation-integrity-proof.mjs
node crates/fullboard/migration/fixtures/services-proof.mjs target/debug/fullboard-migration
node crates/fullboard/migration/fixtures/messaging-target-sequence-proof.mjs target/debug/fullboard-migration
node crates/fullboard/migration/fixtures/record-relations-proof.mjs target/debug/fullboard-migration
node crates/fullboard/migration/fixtures/users-alerts-unsubscribed-proof.mjs target/debug/fullboard-migration
node crates/fullboard/migration/fixtures/project-transfers-proof.mjs target/debug/fullboard-migration
node crates/fullboard/migration/fixtures/database-bulk-concurrency-proof.mjs
node crates/fullboard/migration/fixtures/record-search-index-proof.mjs
node crates/fullboard/migration/fixtures/config-coverage-proof.mjs
crates/fullboard/migration/fixtures/backup-local-roundtrip.sh
crates/fullboard/migration/fixtures/compat-proof.sh
node crates/fullboard/migration/fixtures/load/load.mjs --dry-run
node crates/fullboard/migration/fixtures/load/seed.mjs \
  --out /tmp/harness-seed --records 3 --messages 1 --files 1
```

SQL parse check against the current migration set:

```sh
cd /home/mabza/.t3/projects/fullboard
node - <<'EOF'
const { DatabaseSync } = require("node:sqlite");
const fs = require("node:fs");
const path = require("node:path");

const db = new DatabaseSync(":memory:");
db.exec("PRAGMA foreign_keys=ON");
const migrations = "crates/fullboard/worker/migrations";
for (const file of fs.readdirSync(migrations).filter((f) => f.endsWith(".sql")).sort()) {
  db.exec(fs.readFileSync(path.join(migrations, file), "utf8"));
}

const fixtures = "crates/fullboard/migration/fixtures";
let ok = 0;
for (const file of fs.readdirSync(fixtures).filter((f) => f.endsWith("-proof.sql") || f.endsWith("evidence.sql")).sort()) {
  if (file === "project-platform-proof.sql") continue; // self-contained; see below
  db.exec(fs.readFileSync(path.join(fixtures, file), "utf8"));
  ok++;
}
console.log({ executed: ok, failed: 0 });
EOF
```

`project-platform-proof.sql` was run with a statement splitter against an empty
`node:sqlite` database because it creates its own schema and emits one `ok` row
per probe:

```sh
cd /home/mabza/.t3/projects/fullboard
node - <<'EOF'
const { DatabaseSync } = require("node:sqlite");
const fs = require("node:fs");

const sql = fs.readFileSync("crates/fullboard/migration/fixtures/project-platform-proof.sql", "utf8");
const db = new DatabaseSync(":memory:");
const statements = sql.split(/;\s*(?:\n|$)/).map((s) => s.trim()).filter(Boolean);
let probes = 0;
let bad = 0;
for (const statement of statements) {
  const prepared = db.prepare(statement);
  if (/^select/i.test(statement)) {
    for (const row of prepared.all()) {
      if ("ok" in row) {
        probes++;
        if (Number(row.ok) !== 1) bad++;
      }
    }
  } else {
    prepared.run();
  }
}
console.log({ probes, bad });
EOF
```

The simple `split(/;\s*(?:\n|$)/)` is sufficient for this self-contained file; it
produced 24 probes and 0 bad. The runner does not perform either SQL check.

## Commands that need the rebuilt bundle

After rebuilding `crates/fullboard/worker/build` from the current source, the
campaign is the supported entry point:

```sh
cd /home/mabza/.t3/projects/fullboard
crates/fullboard/migration/run-local-campaign.sh \
  crates/fullboard/worker/build /tmp/fullboard-campaign
```

Use `--only` for a narrower run, for example:

```sh
crates/fullboard/migration/run-local-campaign.sh \
  crates/fullboard/worker/build /tmp/fullboard-campaign \
  --only health-proof.mjs
```

Those runs are deliberately not reported here: the bundle at the snapshot does
not correspond to the source or migrations it would be tested against.