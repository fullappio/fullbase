# Local campaign runner

`crates/fullboard/migration/run-local-campaign.sh` runs the candidate-side proof
artifacts under `crates/fullboard/migration/fixtures` in isolated local states.
It is a repeatable wrapper around the commands documented in each proof header.
It does **not** build anything, start the PHP reference, or contact Cloudflare.

The runner is deliberately separate from the final A/B campaign in
[`rfc/migration-rust-cloudflare.md`](../rfc/migration-rust-cloudflare.md) §3.
It proves candidate behaviour only. The registered parity manifests still need
a reference endpoint and are listed by the runner but never executed by it.

## Inventory

The authoritative inventory is the script itself:

```sh
crates/fullboard/migration/run-local-campaign.sh --list
```

The runner discovers proofs from the filesystem, so a newly added proof appears
without editing the script:

- automated proofs: every `fixtures/*-proof.mjs` that has an argv mapping;
- manual proofs: `*-proof.mjs` without a mapping (the header usage is printed),
  plus every `*.sql` that is not a state seed;
- state seeds: `fixtures/*-state.sql`;
- registered parity manifests: the `include_str!("../scenarios/*.json")` lists
  inside `parity_http::append_scenario_ids()` and
  `parity_realtime::scenario_ids()`;
- candidate-only manifests: every other `scenarios/*.json`, shown separately.

`tmp-*` scratch copies and helper modules such as `worker-harness.mjs` are not
proof artifacts and are excluded (`worker-harness.mjs` does not match
`*-proof.mjs`).

Snapshot taken while writing this document (the branch is under active work;
re-run `--list` for the current set):

| Set | Count |
|---|---:|
| Proof artifacts | 110 |
| `*-proof.mjs` | 41 |
| `*.sql` | 69 |
| Automated | 39 |
| Manual | 68 |
| State seeds (skipped) | 3 |
| Registered manifests | 140 (115 HTTP + 25 realtime) |
| Candidate-only manifests | 9 |

### Automated proofs

These use only the Worker bundle, a fresh state and (for some) the
`fullboard-migration` binary. `self` means the proof applies the migrations
itself; `wrangler` means the runner pre-migrates the state.

| Proof | State | Extra input |
|---|---|---|
| `abuse-proof.mjs` | self | bundle |
| `access-proof.mjs` | self | bundle |
| `account-flow-proof.mjs` | self | bundle + binary |
| `alerts-proof.mjs` | none | none |
| `avatars-proof.mjs` | wrangler | bundle |
| `catalog-schema-proof.mjs` | self | bundle |
| `console-admin-proof.mjs` | self | bundle |
| `database-query-operators-proof.mjs` | wrangler | bundle |
| `database-transaction-lifecycle-proof.mjs` | wrangler | bundle |
| `embeddings-proof.mjs` | wrangler | bundle |
| `graphql-proof.mjs` | wrangler | bundle |
| `health-proof.mjs` | wrangler | bundle |
| `http-core-proof.mjs` | wrangler | bundle |
| `messaging-dispatch-proof.mjs` | wrangler | bundle |
| `messaging-target-sequence-proof.mjs` | none | binary |
| `migrations-api-proof.mjs` | none | bundle |
| `mock-routes-proof.mjs` | self | bundle |
| `notifications-usage-proof.mjs` | wrangler | bundle |
| `operations-proof.mjs` | none | binary + Wrangler |
| `origin-proof.mjs` | self | bundle |
| `passkey-device-proof.mjs` | self | bundle + binary |
| `presences-mqtt-proof.mjs` | self | bundle |
| `realtime-edges-proof.mjs` | self | bundle + binary |
| `reviews-proof.mjs` | wrangler | bundle |
| `runtimes-proof.mjs` | wrangler | bundle |
| `s3-gateway-proof.mjs` | wrangler | bundle |
| `services-proof.mjs` | none | binary |
| `static-sites-proof.mjs` | wrangler | bundle |
| `storage-acl-proof.mjs` | wrangler | bundle |
| `storage-compression-proof.mjs` | wrangler | bundle |
| `storage-encryption-proof.mjs` | wrangler | bundle |
| `storage-tokens-proof.mjs` | wrangler | bundle |
| `storage-upload-policy-proof.mjs` | wrangler | bundle |
| `teams-lifecycle-proof.mjs` | wrangler | bundle |
| `users-admin-proof.mjs` | self | bundle |
| `vcs-proof.mjs` | self | bundle |
| `videos-api-proof.mjs` | wrangler | bundle |
| `webhooks-proof.mjs` | wrangler | bundle |
| `worker-scheduler-proof.mjs` | self | bundle |

### Manual proofs

| Proof | Why manual |
|---|---|
| `compute-execution-proof.mjs` | Needs the Worker **source** directory (`entry.mjs` + `build/`), not the bundle directory. |
| `config-coverage-proof.mjs` | Needs the `cargo check` build output (`target/*/build/fullboard-worker-*/out`), not the bundle. |
| 64 `*-proof.sql` files | Assertions whose expected values are comments. They need a campaign state (usually a reference run) and have no machine comparator here. |
| 2 `*evidence.sql` files | Campaign evidence, same limitation. |
| 3 `*-state.sql` files | Input state, not proofs; reported as skipped. |

The SQL proof set is, in alphabetical order:
`bulk-records`, `catalog-projects`, `collection-deletes`, `collection-families`,
`database-encryption`, `database-families`, `database-list-cache`,
`database-many-to-many`, `database-many-to-one`,
`database-nested-relationships-depth`, `database-nested-relationships`,
`database-relationship-cascades-oneway`, `database-relationship-cascades`,
`database-relationship-deletes`, `database-relationship-oneway`,
`database-relationship-peer-events`, `database-relationship-updates`,
`database-relationships`, `database-schema-deletes`, `database-spatial`,
`database-transaction-bulk-creates`, `database-transaction-bulk-upserts`,
`database-transaction-dependent-numeric`,
`database-transaction-dependent-upserts`, `database-transaction-encryption`,
`database-transaction-mutations`,
`database-transaction-nested-relationships`,
`database-transaction-nested-updates`, `database-transaction-operations`,
`database-transaction-operators`, `database-transaction-queries`,
`database-transaction-relationships`,
`database-transaction-upsert-operators`, `database-transaction-upserts`,
`database-transactions`, `deployment-upload`, `messaging-message-import`,
`messaging-message-write`, `messaging`, `messaging-provider`,
`messaging-push-ledger-import`, `messaging-target`, `native-build-cleanup`,
`native-build`, `native-oidc`, `oauth2-legacy`, `oauth2-login`,
`oauth2-pkce-start`, `oauth2-provider`, `oauth2-return`, `oauth2-start`,
`project-oauth2`, `realtime-admin`, `realtime-edges`,
`record-attribute-operators`, `record-bulk-upserts`,
`record-filter-mutations`, `record-filter-operators`,
`record-nested-operators`, `record-numeric-changes`, `record-upserts`,
`session-provider`, `session-refresh`, `typed-records`
(each with the `.sql` suffix).

Evidence: `function-event-evidence.sql`, `function-recurring-evidence.sql`.
Seeds: `database-transaction-bulk-creates-state.sql`,
`database-transactions-state.sql`, `realtime-edges-state.sql`.

For the five SQL proofs with a companion `.md` (`collection-deletes`,
`database-encryption`, `database-transaction-encryption`, `realtime-admin`,
`realtime-edges`), the runner prints the documented `*-sql` seeds, the
`parity-http`/`parity-realtime` command and the final inspection command. For
the others it prints only the unambiguous `wrangler d1 execute` inspection and
points at the file header and RFC §3: a seed sequence is not invented.

### Registered parity manifests

The registry is the Rust source, not a copy in this document. `--list` prints
every registered manifest with its `parity-http` or `parity-realtime` command.
All of them require **two distinct loopback endpoints**, a reference and a
candidate, so they are outside this runner.

The current candidate-only manifests are:
`database-spatial.json`, `realtime-admin-impersonation-proof.json`,
`realtime-console-tail-proof.json`, `realtime-frame-limits-proof.json`,
`realtime-minimum-factors-proof.json`, `realtime-presence-release-proof.json`,
`realtime-relationship-peer-events.json`,
`realtime-subscription-limits-proof.json`, `storage-compression.json`.

## Prerequisites

- **Bash 4.4+** (`mapfile`, associative arrays).
- **Node 22+**; the proofs use `node:sqlite`. Tested with Node 24.
- **jq**, for the JSONL summary.
- A built Worker bundle, normally `crates/fullboard/worker/build`, containing
  `index.js` and `index_bg.wasm`:
  ```sh
  cd crates/fullboard/worker
  RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
    worker-build --profile worker --out-dir build -- --locked
  ```
- `target/debug/fullboard-migration`, or `FULLBOARD_MIGRATION_BIN` pointing at
  it:
  ```sh
  cargo build -p fullboard-migration --offline
  ```
- The repository's pinned Wrangler at
  `crates/fullboard/worker/node_modules/.bin/wrangler` (4.166.0 in
  `package.json`/`package-lock.json`) with `wrangler.toml` and `migrations/`.
  `npm ci` in `crates/fullboard/worker` installs it.
- No PHP, Docker, Cloudflare login, API token or network access. The runner
  clears the Cloudflare credential variables and always passes `--local`.

The runner does not build. Missing prerequisites abort with exit status 2 before
any state is created.

## Usage

```sh
# Full candidate campaign, fail fast.
crates/fullboard/migration/run-local-campaign.sh \
  crates/fullboard/worker/build \
  /tmp/fullboard-campaign

# Inventory only, no state, no proof.
crates/fullboard/migration/run-local-campaign.sh --list

# One proof by filename, or by unique stem.
crates/fullboard/migration/run-local-campaign.sh \
  crates/fullboard/worker/build /tmp/fullboard-campaign \
  --only health-proof.mjs

# Several proofs, continuing after a failure.
crates/fullboard/migration/run-local-campaign.sh \
  crates/fullboard/worker/build /tmp/fullboard-campaign \
  --only alerts-proof.mjs,operations-proof.mjs --keep-going
```

`--only` is repeatable and accepts a comma-separated list. Proof names are the
fixture filenames (`realtime-edges-proof.mjs` and `realtime-edges-proof.sql` are
different proofs). A stem is accepted only when it is unique.

## Ordering

The runner is sequential. It runs cheap and foundational checks first so a
setup error surfaces before the long Miniflare proofs:

1. in-memory/no-state: `alerts`, `messaging-target-sequence`, `migrations-api`;
2. `operations` (Wrangler CLI surface);
3. HTTP core, health, mock routes;
4. access, catalog/schema, console, account;
5. databases, transactions, embeddings, messaging, notifications;
6. presences/MQTT, realtime edges, reviews, runtimes;
7. S3, static sites, teams, storage, VCS, videos, webhooks;
8. scheduler;
9. manual SQL entries (alphabetical; not executed).

A failure stops the campaign unless `--keep-going` is passed. Remaining
automated proofs are recorded as `skipped` with the aborting proof named.

## Isolation and state

Every automated proof gets a new directory:

```text
<work>/
  summary.jsonl
  summary.md
  proofs/
    health-proof.mjs/
      command.txt
      migration-command.txt     # Wrangler state only
      migrations.log            # Wrangler state only
      stdout.log
      stderr.log
      state/                    # removed and recreated for every run
        v3/                     # Wrangler state; passed to the proof
```

- The runner removes `proofs/<name>/` before each run, so a previous failed run
  cannot leak D1 rows, R2 objects, cookies or sessions.
- `wrangler` state: the state root is passed to
  `wrangler d1 migrations apply --local --persist-to <state>`; the proof gets
  `<state>/v3`, as its header documents.
- `self` state: the proof receives the state root and applies the migrations
  with `node:sqlite` or the Miniflare D1 API. Pre-migrating it would apply every
  migration twice, so the runner does not.
- `none`: the proof uses an in-memory database; a state directory is still
  created but unused.
- Proofs run one at a time. Miniflare binds `127.0.0.1` with port `0`, except
  `messaging-dispatch-proof.mjs`, which also exercises the historical MQTT port
  `8084`; do not run two campaigns concurrently.
- D1 and R2 never cross proof directories. Each Miniflare instance is disposed
  when its proof exits. The work directory is retained for the evidence; remove
  it with `rm -rf <work>` when it is no longer needed.

## Migrations, fixtures and seeding

For a Wrangler-state proof the runner executes, from
`crates/fullboard/worker`:

```sh
CI=1 NO_COLOR=1 WRANGLER_SEND_METRICS=false \
  ./node_modules/.bin/wrangler d1 migrations apply \
  fullboard-platform-local --local --persist-to <state> --config wrangler.toml
```

The exact command is stored in `migration-command.txt` and
`summary.jsonl:migration_command`. A version mismatch with the pinned Wrangler
aborts the run; `FULLBOARD_ALLOW_WRANGLER_MISMATCH=1` overrides it deliberately.

`seed_fixtures()` supports
`SEEDS[<proof>]="projects-sql:file.jsonl,records-sql:file.jsonl,..."`: the
importer runs, its SQL is applied with `wrangler d1 execute --local`, and the
log lands in `migrations.log`. No current automated proof declares a seed:
their headers seed through the HTTP API or their own SQL, and several call
`projects-sql`/`users-sql` themselves. The hook exists so a future proof that
needs an external fixture can be added without a second state path.

The runner never guesses a fixture list. The manual SQL entries carry the seed
sequence only when a companion `.md` documents it.

## Registered parity manifests

`--list` prints the registry extracted from:

- `parity_http::append_scenario_ids()` — HTTP manifests;
- `parity_realtime::scenario_ids()` — realtime manifests.

They are not campaign proofs. `parity-http` requires two distinct loopback
origins and verifies the manifest's frozen reference; `parity-realtime` does
the same over WebSocket. Both are reference-dependent and are reported with
counts only in `summary.md`. Candidate-only manifests are shown separately by
`--list`.

## Expected output

Console:

```text
campaign: 110 proofs, work directory /tmp/fullboard-campaign
run     alerts-proof.mjs ... passed
run     messaging-target-sequence-proof.mjs ... passed
...
manual  compute-execution-proof.mjs
...
39 passed, 0 failed, 68 manual, 3 skipped
summary: /tmp/fullboard-campaign/summary.md
jsonl:   /tmp/fullboard-campaign/summary.jsonl
```

`summary.jsonl` is appended after every proof, so it survives an interruption.
One JSON object per line (wrapped below for readability):

```json
{"name":"health-proof.mjs","kind":"mjs","mode":"auto","status":"passed",
 "reason":"","command":"node .../health-proof.mjs <bundle> <state>/v3",
 "migration_command":"env CI=1 ... wrangler d1 migrations apply ...",
 "state":".../state/v3","exit_status":0,
 "stdout":"proofs/health-proof.mjs/stdout.log",
 "stderr":"proofs/health-proof.mjs/stderr.log",
 "migrations_log":"proofs/health-proof.mjs/migrations.log","docs":""}
```

Each line has `name`, `kind` (`mjs`/`sql`), `mode` (`auto`/`manual`/`seed`),
`status` (`passed`/`failed`/`manual`/`skipped`), `reason`, `command`,
`migration_command`, `state`, `exit_status`, the three log paths and `docs`.

Proofs that print a final JSON report (for example `account-flow-proof.mjs` and
`migrations-api-proof.mjs`) keep it in `stdout.log`; the runner does not
normalise or merge that report.

`summary.md` contains the run header (bundle, work directory, Wrangler version,
counts, aborting proof), the results table, the exact command for every
executed or manual proof, and the manifest counts. `skipped` entries have no
command block.

Exit status:

- `0`: every executed proof passed; manual proofs and state seeds do not fail;
- `1`: at least one proof failed (with `--keep-going`, every failure is
  reported; without it, later automated proofs are skipped);
- `2`: usage, unknown `--only` name, or missing prerequisite.

## Limits

- This is not the A/B campaign. It cannot measure parity without a reference,
  and it does not claim it.
- SQL proofs are manual because their expected values are prose comments. The
  runner prints a deterministic inspection command; comparing the rows remains
  a human step.
- Manual proofs listed by the runner may need a source tree, a `cargo check`
  output or a reference that the two arguments do not provide.
- The proof set is discovered at run time. If the set grows, `--list` changes
  immediately; only a new automated proof needs an argv mapping in the script.