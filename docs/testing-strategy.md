# Testing strategy — Rust Worker on Cloudflare

| | |
|---|---|
| Scope | The Rust/Cloudflare target in `crates/fullboard/worker`, its foundation crates, and the migration harness in `crates/fullboard/migration` |
| Branch | `work/migration-rust-cloudflare` |
| Snapshot | 2026-11-25; tree under active edit, commits landed concurrently during the work. Counts are point-in-time; re-run the inventory commands before quoting a number |
| Reference | Appwrite `f5ceb0b92ad128b13f81110b85f63d044d426654` |
| Status | Strategy and status map. Counts move with the tree; re-run the inventory commands before quoting a number |

This document defines the test pyramid for the migration, the exact command for
each layer, the prerequisites, and what is **proven**, **pending** or **blocked**
at this snapshot. It does not replace the detailed reports:

- [`docs/unit-test-coverage.md`](unit-test-coverage.md) — reference unit areas vs Rust tests.
- [`docs/e2e-coverage.md`](e2e-coverage.md) — reference E2E suites vs scenarios and proofs.
- [`docs/harness-validation.md`](harness-validation.md) — static and executed proof checks.
- [`docs/local-campaign.md`](local-campaign.md) — campaign runner usage.
- [`docs/load-run.md`](load-run.md) — load harness and measured status.
- [`docs/test-run.md`](test-run.md) — recorded foundation-crate run.
- [`docs/ci.md`](ci.md) — CI wiring.

There is no `docs/proof-runner.md` in this tree. The runner is documented in
[`docs/local-campaign.md`](local-campaign.md), and its current inventory is the
script itself (`run-local-campaign.sh --dry-run`).

## Status vocabulary

| Label | Meaning |
|---|---|
| **Proven** | Executed and recorded, with the date and source cited. |
| **Partial** | Executed on an earlier snapshot or on only part of the surface; not a result for the current tree. |
| **Pending** | A harness exists but has no recorded run on the current tree. |
| **Blocked** | An external prerequisite is absent (PHP reference, Cloudflare account, quiet host). |
| **Gap** | No harness or no automated assertion exists. |

A candidate fixture is not evidence until it has run. A proof label
(`passed(...)`) inside a source file describes what the file will check, not a
result.

## 1. What the strategy must prove

The migration is a single cutover from the PHP reference to the Rust Worker. The
test strategy therefore has to establish, in increasing cost:

1. **Behavioural parity** with the frozen reference commit, not merely that the
   Rust code compiles.
2. **Data safety** — schema replay, constraint behaviour, backup/restore and
   tenant isolation.
3. **Failure behaviour** — malformed input, missing dependencies, queue retries,
   clock and expiry edges.
4. **Capacity** — the Worker stays inside its latency and error envelopes under
   the nominal, peak and noisy profiles.
5. **Reversibility** — a qualified Workers version can be restored and the data
   reconciled, as required by the RFC's operational rehearsal.

The repository currently proves (1) only partially, (2) and (3) broadly on the
candidate side, and does not prove (1) against the reference or (4) at profile
scale. (5) is unexercised.

## 2. The pyramid

| Layer | What it exercises | Runtime | Typical cost | Release gate |
|---|---|---|---|---|
| 1. Rust unit | Pure library contracts: validators, auth crypto, PHP value semantics, Worker helpers | Host `cargo test` | Seconds to a few minutes | Every crate compiles; every test passes |
| 2. SQL / migration | All D1 migrations on a fresh database; SQL assertions; backup round trip; index plans; retention statements | `node:sqlite` and local D1 | Seconds to a few minutes | Every migration applies in filename order; schema assertions pass |
| 3. Miniflare HTTP | The real Worker bundle over HTTP, WebSocket and MQTT against local D1, R2, Durable Objects and queues | Miniflare/workerd | Minutes per proof; roughly an hour for the automated set | Every automated proof passes on the frozen bundle |
| 4. A/B parity | The same frozen manifest against the PHP reference and the Rust candidate | Two loopback endpoints | Hours | Zero unexplained differences on the same candidate |
| 5. Load | Weighted HTTP mix at fixed closed-loop concurrency | Local origin | 5–20 minutes per profile | No 5xx, error-rate and latency envelopes met, completed-RPS floor met |
| 6. Fuzz / negative | Malformed JSON, invalid ranges, bad credentials, oversized headers, raw-socket framing | Miniflare | Minutes | No 5xx, no panic, no secret reflection, documented 4xx only |

Layers 1–3 are candidate-only evidence. Layer 4 is the only layer that can claim
parity. Layer 5 is a local regression diagnostic, not a production SLO. Layer 6
is a bounded negative-input suite, not coverage-guided fuzzing.

## 3. Global prerequisites

`[repo]` — required for layers 1–3 and 6:

- Rust `1.99.1` with `wasm32-unknown-unknown`; `worker-build 0.8.7` on `PATH`.
  The workspace declares a minimum of Rust 1.97, but the Worker pins 1.99.1.
- Node 24 (the proofs use `node:sqlite`, global `fetch`, `FormData` and
  `AbortSignal.timeout`).
- Bash 4.4 or newer and `jq` for the campaign index.
- `npm --prefix crates/fullboard/worker ci` for the pinned Wrangler 4.166.0 and
  Miniflare.
- A Worker bundle in `crates/fullboard/worker/build` (`index.js`,
  `index_bg.wasm`) for layers 3 and 6.
- `target/debug/fullboard-migration` for the `*-sql` importers and the parity
  commands.
- Free disk. The proof states and load seeds are large; keep them under `/tmp`,
  never under `docs/` or a tracked fixture directory.

One-time toolchain setup:

```sh
rustup toolchain install 1.99.1 --profile minimal --target wasm32-unknown-unknown
cargo install worker-build --version 0.8.7 --locked
cargo +1.99.1 fetch --locked
npm --prefix crates/fullboard/worker ci --no-audit --no-fund
```

`[external]` — required only for the layers marked blocked:

- A host able to run the PHP reference stack (PHP, Composer, the databases and
  Docker) for layer 4.
- A Cloudflare account and a promoted staging origin for remote load or deploy
  checks. No local layer uses a Cloudflare credential.

The campaign runner clears the Cloudflare credential variables and always passes
`--local`. Do not put a real key in a fixture or `.dev.vars`.

## 4. Layer 1 — Rust unit tests

### 4.1 What this layer owns

The foundation crates and the host-testable Worker helpers. It does **not** test
HTTP route actions, CLI tasks or workers; those are covered by layers 2–3, per
the repository test rules.

### 4.2 Commands

Per crate, from the repository root:

```sh
cargo +1.99.1 test -p utopia-auth
cargo +1.99.1 test -p utopia-validators
cargo +1.99.1 test -p utopia-image
cargo +1.99.1 test -p utopia-locale
cargo +1.99.1 test -p utopia-emails
cargo +1.99.1 test -p utopia-domains
cargo +1.99.1 test -p utopia-dsn
cargo +1.99.1 test -p utopia-user-agent
cargo +1.99.1 test -p php-std
cargo +1.99.1 test -p fullboard-worker
```

The whole workspace command used by CI:

```sh
cargo +1.99.1 test --locked --workspace --exclude utopia-extension --all-features
```

`utopia-image --all-features` needs `libheif` and `libwebp`; the default feature
set does not. The extension crate is a `cdylib` loaded by PHP and is excluded;
its PHP parity corpus is `crates/extension/tests/run.sh`, not a Rust unit suite.

CI reproduces the foundation slice offline:

```sh
cargo fetch --locked
cargo test --locked --offline \
  -p utopia-auth -p utopia-validators -p utopia-image -p utopia-locale \
  -p utopia-emails -p utopia-domains -p utopia-dsn -p utopia-user-agent \
  -p php-std
cargo check --locked --offline -p fullboard-worker
```

The CI workflow also builds the bundle and runs `health-proof.mjs`; see §9.

### 4.3 What is proven, what is pending

| Check | Status | Evidence |
|---|---|---|
| `utopia-auth`, `utopia-locale`, `utopia-emails`, `utopia-domains`, `utopia-dsn`, `utopia-user-agent`, `php-std` | Partial | `docs/test-run.md`: 399 passed, 4 failed across 403 cases on 2026-11-24 22:10–22:32 UTC. The tree moved during the run. |
| `utopia-validators` | Partial | One failure in the recorded run: `roles::tests::role_rules` expected an error and received `Ok`. Re-run on a frozen tree. |
| `utopia-image` | Partial | Three conformance failures recorded: EXIF orientation colours, 270° pixel mapping, corrupt-PNG typing. |
| `fullboard-worker` host tests | Pending | 31 helper tests were counted statically in `docs/unit-test-coverage.md`; the crate did not compile as a test target at that audit. Re-run `cargo +1.99.1 test -p fullboard-worker` before claiming a pass. |
| `fullboard-migration` | Proven (compile only) | It compiles and runs zero `#[test]` functions; its real coverage is layer 2. |

The unit layer is strongest on the Utopia libraries and weakest on the Worker:
at the last audit, 9 of 266 Worker source files had tests (31 functions). Do not
read a green foundation-crate run as Worker coverage.

## 5. Layer 2 — SQL and migration proofs

### 5.1 What this layer owns

- Every migration file applies, in filename order, one transaction per file,
  with foreign keys on.
- Schema shape, index plans, retention statements, sealed-value envelopes and
  importers behave as asserted.
- The backup/restore harness round-trips local D1 and R2.

It does not prove HTTP behaviour; a passing SQL proof is not an API pass.

### 5.2 Prerequisites

```sh
cargo +1.99.1 build --locked --offline -p fullboard-migration
```

For proofs that need D1, also the pinned Wrangler and a state directory:

```sh
cd crates/fullboard/worker
rm -rf /tmp/fullboard-proof-state
CI=1 NO_COLOR=1 WRANGLER_SEND_METRICS=false \
  ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
  --local --persist-to /tmp/fullboard-proof-state --config wrangler.toml
```

Re-count the migration set before running a replay proof:

```sh
ls crates/fullboard/worker/migrations/*.sql | wc -l
ls crates/fullboard/worker/migrations/*.sql | sort | tail -1
```

At this snapshot the directory has **131** files through
`0143_account_keys.sql`, and three files share the `0141` number
(`0141_jobs_events.sql`, `0141_project_metadata_secrets.sql`,
`0141_retention.sql`). The count moved from 129 to 131 while this document was
being written. Wrangler tracks applied files by filename, so all three run; do
not renumber an applied file. Re-count before quoting a number.

### 5.3 Commands

Self-contained, no bundle and no state:

```sh
node crates/fullboard/migration/fixtures/migrations-replay-proof.mjs
node crates/fullboard/migration/fixtures/outbox-autoincrement-proof.mjs
node crates/fullboard/migration/fixtures/relation-integrity-proof.mjs
node crates/fullboard/migration/fixtures/cleanup-indexes-proof.mjs
node crates/fullboard/migration/fixtures/database-bulk-concurrency-proof.mjs
node crates/fullboard/migration/fixtures/record-search-index-proof.mjs
node crates/fullboard/migration/fixtures/sql-index-proof.mjs
node crates/fullboard/migration/fixtures/auth-secrets-proof.mjs target/debug/fullboard-migration
node crates/fullboard/migration/fixtures/retention-proof.mjs
```

Importers and relation proofs through the migration binary:

```sh
node crates/fullboard/migration/fixtures/services-proof.mjs target/debug/fullboard-migration
node crates/fullboard/migration/fixtures/record-relations-proof.mjs target/debug/fullboard-migration
node crates/fullboard/migration/fixtures/project-transfers-proof.mjs target/debug/fullboard-migration
node crates/fullboard/migration/fixtures/users-alerts-unsubscribed-proof.mjs target/debug/fullboard-migration
node crates/fullboard/migration/fixtures/messaging-target-sequence-proof.mjs target/debug/fullboard-migration
```

Backup/restore round trip:

```sh
crates/fullboard/migration/fixtures/backup-local-roundtrip.sh
```

SQL proof files are manual because their expected values are prose comments and
there is no machine comparator:

```sh
cd crates/fullboard/worker
CI=1 ./node_modules/.bin/wrangler d1 execute fullboard-platform-local \
  --local --persist-to /tmp/fullboard-proof-state \
  --file ../migration/fixtures/<name>-proof.sql
```

A SQL proof normally needs a campaign state or a reference run. The campaign
runner prints the exact inspection command for each one; see §6.3.

### 5.4 What is proven, what is pending

| Check | Status | Evidence |
|---|---|---|
| 131 migrations apply from empty, one transaction per file, FKs on | Partial | The 126-file set applied in the 2026-11-24 drill and the RFC replay; the tree has since gained `0141`–`0143`. Re-run the replay on the current set. |
| `migrations-replay-proof.mjs` | Pending / failing by inspection | `EXPECTED.migrations = 126`; the directory has 131. The count assertion stops the proof before its schema assertions. Update the three count constants with the migration batch that adds the files. |
| `outbox-autoincrement-proof.mjs` | Pending | Recorded failure at the 2026-11-24 snapshot: the rebuild changed the schema object set (`platform_outbox_delivered` disappeared). Re-run after the `0137`/`0130` interaction is resolved. |
| `relation-integrity-proof.mjs` | Pending | Recorded failure: `relationship_value_invalid` aborts the legacy-edge setup; the proof seeds a raw `INSERT` that the `0134` trigger now rejects. |
| 66 SQL proof/evidence files parse against the migrated schema | Proven (syntax only) | `docs/harness-validation.md`: all executed without SQL or schema errors against 126 migrations; expected values were not compared. |
| `project-platform-proof.sql` (self-contained) | Proven | 24 probes, all `ok = 1`, in the same validation. |
| `backup-local-roundtrip.sh` | Proven | `PASS: backup/verify/restore round trip`; re-verified for this document on 2026-11-25 (exit 0, 9 `ok:` checks). |
| `auth-secrets-proof.mjs`, `retention-proof.mjs`, `sql-index-proof.mjs` | Pending | Manual proofs added with `0141`/`0142`; no recorded run in the reports read for this document. |

The SQL layer is good at catching schema and constraint regressions; it is not
a substitute for the API proofs, because it does not exercise route
authorization or response shapes.

## 6. Layer 3 — Miniflare HTTP proofs

### 6.1 What this layer owns

The real Worker bundle served by Miniflare/workerd, with local D1, R2, queues and
Durable Objects. This is the candidate-side integration layer: HTTP status and
body, auth, tenant isolation, storage bytes, WebSocket and MQTT frames, cron
recovery and service lifecycles.

### 6.2 Build the bundle

```sh
cd crates/fullboard/worker
RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
  worker-build --profile worker --out-dir build -- --locked
```

The build must run inside the full repository: `crates/fullboard/worker/build.rs`
reads PHP configuration and sources. `build/` is git-ignored.

Check that the bundle is newer than its inputs before trusting any result:

```sh
test -f build/index_bg.wasm
test -z "$(find src -name '*.rs' -newer build/index_bg.wasm -print -quit)"
```

If that second command prints a path, the bundle is stale and every proof below
is testing older code.

### 6.3 Run one proof directly

Each proof header documents its own two arguments. The common shape is:

```sh
cd crates/fullboard/worker
rm -rf /tmp/fullboard-health-state
CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
  --local --persist-to /tmp/fullboard-health-state --config wrangler.toml

cd ../..
node crates/fullboard/migration/fixtures/health-proof.mjs \
  crates/fullboard/worker/build /tmp/fullboard-health-state/v3
```

The second argument is the Wrangler v3 resource directory, `<state>/v3` — not
`<state>`. Proofs that migrate themselves (`self` state) take the state root
instead; use the runner or the proof header, not guesswork.

### 6.4 Run the campaign

Inventory, no state and no proof:

```sh
crates/fullboard/migration/run-local-campaign.sh --dry-run
crates/fullboard/migration/run-local-campaign.sh --list
```

Full automated campaign:

```sh
crates/fullboard/migration/run-local-campaign.sh \
  crates/fullboard/worker/build /tmp/fullboard-campaign
```

Narrow run:

```sh
crates/fullboard/migration/run-local-campaign.sh \
  crates/fullboard/worker/build /tmp/fullboard-campaign \
  --only health-proof.mjs

crates/fullboard/migration/run-local-campaign.sh \
  crates/fullboard/worker/build /tmp/fullboard-campaign \
  --only alerts-proof.mjs,fuzz-http.mjs --keep-going
```

Runner facts, from the script at this snapshot:

- It discovers `fixtures/*-proof.mjs` plus the two extra harnesses
  (`fuzz-http.mjs`, `new-services-smoke.mjs`) and every `*.sql` that is not a
  state seed.
- Each automated proof gets a fresh `proofs/<name>/state`; the runner removes a
  previous run's directory first. Proofs run sequentially.
- `wrangler`-state proofs are pre-migrated with the pinned Wrangler; `self`
  proofs migrate their own state; `none` proofs use an in-memory database.
- A missing bundle, migration binary or Wrangler is recorded as `skipped` with
  the reason; the rest of the campaign continues. A missing positional argument
  or an unknown `--only` is exit 2.
- Exit 0 = every executed proof passed; 1 = at least one failed; 2 = usage.
- The runner does not build. Rebuild the bundle first.
- Do not run two campaigns concurrently: `messaging-dispatch-proof.mjs` also
  binds the historical MQTT port `8084`.

The inventory at the latest re-count (it grew twice during this work) is:

| Set | Count |
|---|---:|
| Proof artifacts | 165 (94 `.mjs`, 71 `.sql`) |
| Automated | 88 |
| Manual | 74 |
| State seeds (skipped) | 3 |
| Expected labelled checks in the campaign index | 1,195 |
| Automated proofs needing a bundle | 65 |
| Automated proofs needing the migration binary | 14 |
| Automated proofs needing pinned Wrangler/D1 | 35 |
| Parity manifests on disk | 163 |
| Registered manifests | 149 (150 printed, because `storage-acl.json` appears twice) |
| Candidate-only manifests | 14 |

`--dry-run` prints the campaign-index coverage check and the exact command for
every proof. Treat its output as authoritative over this table.

### 6.5 What is proven, what is pending

| Check | Status | Evidence |
|---|---|---|
| `health-proof.mjs` as the CI smoke | Pending on the current bundle | CI runs it after applying the migrations and uploads the log; no current-tree pass is recorded here. |
| Automated campaign | Partial | Last recorded campaign (moving tree, 2026-11-24): **39 passed, 0 failed, 68 manual, 3 skipped**. The inventory has since grown to 165 artifacts / 88 automated, so this is not a current-tree result. |
| Manual proofs | Pending | 74 entries, mostly SQL with prose expected values; the runner lists them but does not execute them. |
| Proofs executed without a bundle | Partial | `docs/harness-validation.md`: 11 passed, 3 failed (`migrations-replay`, `outbox-autoincrement`, `relation-integrity`), 1 blocked (`operations-proof.mjs`, terminated after 6 minutes under contention). |
| Bundle-dependent proofs | Pending | At the 2026-11-24 harness-validation snapshot, 54 JavaScript proofs were not executed because the bundle was stale (238 newer source/migration files). Rebuild and re-run. |
| Candidate-only manifests | Pending | 14 manifests are not registered for test-ID attribution; they are candidate files, not parity evidence. |

The automated campaign is the broadest candidate-side signal available. It is
still not parity: it has no reference endpoint.

## 7. Layer 4 — A/B parity (blocked)

### 7.1 What this layer owns

The same frozen manifest executed against the PHP reference (A) and the Rust
candidate (B), with isolated state, driven inputs and clock, and a comparison of
responses, ordering, asynchronous effects, metadata and persisted state. A
negative control must prove the comparator detects a known difference.

### 7.2 Prerequisites

- The PHP reference stack at `f5ceb0b92ad128b13f81110b85f63d044d426654`:
  PHP, Composer, the databases and Docker.
- A candidate Worker bundle at the same frozen revision.
- **Two distinct loopback endpoints.** `parity-http` rejects identical origins.
- Registered manifests. The manifest's `reference` field must equal the frozen
  commit; the command rejects a different one.
- `target/debug/fullboard-migration`.

### 7.3 Commands

Freeze and verify the candidate first. `freeze-candidate` writes the manifest to
stdout, so redirect it to a file. The release freeze requires a clean committed
tree; `--allow-dirty` exists for a rehearsal and must not produce the release
manifest.

```sh
# Release freeze: clean, committed tree.
target/debug/fullboard-migration freeze-candidate /tmp/fullboard-candidate \
  > /tmp/fullboard-candidate-manifest.json

target/debug/fullboard-migration verify-candidate \
  /tmp/fullboard-candidate /tmp/fullboard-candidate-manifest.json
```

Run one HTTP manifest:

```sh
target/debug/fullboard-migration parity-http \
  http://127.0.0.1:<reference-port> \
  http://127.0.0.1:<candidate-port> \
  crates/fullboard/migration/scenarios/<manifest>.json
```

Run one realtime manifest:

```sh
target/debug/fullboard-migration parity-realtime \
  http://127.0.0.1:<reference-port> \
  http://127.0.0.1:<candidate-port> \
  crates/fullboard/migration/scenarios/<manifest>.json
```

Run a realtime proof against a candidate only:

```sh
target/debug/fullboard-migration realtime-proof \
  http://127.0.0.1:<candidate-port> \
  crates/fullboard/migration/scenarios/<manifest>.json
```

The exact manifest commands are printed by
`run-local-campaign.sh --dry-run` under “Registered parity manifests”.

### 7.4 Status

**Blocked.** No manifest has run against the PHP reference. PHP, Composer and
Docker are absent from this machine, and no reference endpoint is listening on
loopback. The registered manifests, the registered scenario inventory (3,063 at
the 2026-11-24 E2E audit) and the
candidate proofs describe the candidate, not a comparison. The RFC's §3 final
campaign (frozen candidate, A/B comparison, load, restore) remains unrun.

Do not present any of the following as parity evidence:

- a candidate proof that passes against the Worker bundle;
- a candidate-only manifest;
- a registered manifest that was never executed;
- a scenario count (the registered-scenario inventory is not a result).

## 8. Layer 5 — Load (pending)

### 8.1 What this layer owns

A closed-loop HTTP mix over health, record list, record create, storage download
and messaging list, with cold/warm runs at `nominal`, `peak` and `noisy`
profiles. It measures local latency percentiles, throughput, error classes and
tenant isolation signals. It does not measure TLS, edge RTT, D1 replication, R2
service errors, queue backoff, Durable Object placement or billed CPU.

### 8.2 Seed and start the candidate

```sh
REPO=$PWD
RUN=/tmp/fullboard-load/state
SEED=/tmp/fullboard-load/seed

cd "$REPO/crates/fullboard/worker"
RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
  worker-build --profile worker --out-dir build -- --locked

rm -rf "$RUN"
CI=1 npx wrangler d1 migrations apply fullboard-platform-local \
  --local --persist-to "$RUN"

cd "$REPO"
cargo +1.99.1 build --locked --offline -p fullboard-migration

node crates/fullboard/migration/fixtures/load/seed.mjs \
  --out "$SEED" \
  --binary target/debug/fullboard-migration \
  --state "$RUN" \
  --apply

cd "$REPO/crates/fullboard/worker"
npx wrangler dev --local --persist-to "$RUN" --port 8787 --no-bundle
```

Upload the seeded objects once the origin answers:

```sh
cd "$REPO"
node crates/fullboard/migration/fixtures/load/seed.mjs \
  --out "$SEED" --origin http://127.0.0.1:8787 --upload-only
```

### 8.3 Run

Validate with no traffic:

```sh
node crates/fullboard/migration/fixtures/load/load.mjs \
  --origin http://127.0.0.1:8787 \
  --profile nominal \
  --manifest /tmp/fullboard-load/seed/seed-manifest.json \
  --dry-run
```

Functional smoke:

```sh
node crates/fullboard/migration/fixtures/load/load.mjs \
  --origin http://127.0.0.1:8787 \
  --manifest /tmp/fullboard-load/seed/seed-manifest.json \
  --profile nominal \
  --iterations 300 --warmup 2 --concurrency 4 \
  --out /tmp/fullboard-load/smoke
```

Profile runs:

```sh
node crates/fullboard/migration/fixtures/load/load.mjs \
  --origin http://127.0.0.1:8787 \
  --manifest /tmp/fullboard-load/seed/seed-manifest.json \
  --profile nominal --warmup 600 --duration 1200 --concurrency 16 \
  --out /tmp/fullboard-load/nominal-warm

node crates/fullboard/migration/fixtures/load/load.mjs \
  --origin http://127.0.0.1:8787 \
  --manifest /tmp/fullboard-load/seed/seed-manifest.json \
  --profile peak --warmup 600 --duration 1200 --concurrency 64 \
  --out /tmp/fullboard-load/peak-warm

node crates/fullboard/migration/fixtures/load/load.mjs \
  --origin http://127.0.0.1:8787 \
  --manifest /tmp/fullboard-load/seed/seed-manifest.json \
  --profile noisy --warmup 600 --duration 1200 --concurrency 48 \
  --out /tmp/fullboard-load/noisy-warm
```

Exit codes: `0` pass, `1` a check failed, `2` configuration/run error, `3`
`harness-limited` (the completed-RPS floor was missed while the Node event-loop
p95 was at least 50 ms). A `harness-limited` run is not evidence about the
Worker.

### 8.4 Status

**Pending / blocked.** The harness is implemented; `node --check` passes on
`load.mjs` and `seed.mjs`, `--dry-run` reports `valid: true`, and a functional
smoke completed 300/300 2xx requests with a 0.000% error rate. That smoke
measured 26.16 req/s and p95 R/W/D1 of 465/502/626 ms on a host with load average
around 60; those numbers are **not** a profile result.

The `nominal`, `peak` and `noisy` campaigns are **unrun**. They are blocked by
the absence of a quiet, stable host and of a promoted staging origin. Do not
compare the smoke numbers with the profile envelopes, and do not quote a local
`pass` as a production SLO.

## 9. Layer 6 — Fuzz and negative input

### 9.1 Command

```sh
cd crates/fullboard/worker
rm -rf /tmp/fullboard-fuzz-http-state
CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
  --local --persist-to /tmp/fullboard-fuzz-http-state --config wrangler.toml

cd ../..
node crates/fullboard/migration/fixtures/fuzz-http.mjs \
  crates/fullboard/worker/build /tmp/fullboard-fuzz-http-state/v3
```

Or through the runner:

```sh
crates/fullboard/migration/run-local-campaign.sh \
  crates/fullboard/worker/build /tmp/fullboard-campaign \
  --only fuzz-http.mjs
```

### 9.2 What it asserts

- Every request is designed to fail before mutating state: malformed JSON,
  invalid ranges, invalid credentials, invalid queries and invalid HTTP framing.
- No 5xx, panic or stack trace.
- JSON errors are `{message, code, type, version}` with `code == status`; S3 XML
  is well formed.
- The status is a documented 4xx (`400`, `401`, `403`, `404`, `405`, `413`,
  `416`, `431`).
- No API key, JWT, cookie, secret or header value is reflected.
- One project never sees another project's users, buckets or files.

### 9.3 Status and limits

The fixture is now in the runner's automated inventory (`fuzz-http.mjs`,
Wrangler-state). No run on the current bundle is recorded in the documents read
for this report; treat it as **pending**. Requests that Miniflare rejects before
the Worker sees them (invalid `Content-Length`, oversized or control-byte
headers) are classified as `edge_rejected`; they are not evidence about Worker
parsing.

## 10. Module ownership

“Owner” below is a role, not a person: the maintainer of the named source tree
owns keeping its proofs green and updating the fixture when the contract
changes. The migration harness maintainer owns `run-local-campaign.sh`,
`fixtures/` and `scenarios/`.

| Surface | Source | Primary test layer | Required evidence |
|---|---|---|---|
| Utopia libraries | `crates/utopia/{auth,validators,image,locale,emails,domains,dsn,user-agent}` | Unit | `cargo test -p <crate>`; no Worker HTTP substitute |
| PHP value semantics | `crates/support/php-std` | Unit | `cargo test -p php-std` |
| Worker helpers | `crates/fullboard/worker/src/{s3,origin,console,webhooks,embeddings}.rs` and their submodules | Unit + proof | `cargo test -p fullboard-worker` plus the matching Miniflare proof |
| Account, auth, sessions, MFA, passkeys, OAuth/OIDC | `worker/src/account/**` | Miniflare | `account-flow`, `passkey-device`, `session-lifecycle`; `account-*` manifests |
| Databases, TablesDB, records, transactions | `worker/src/{databases,records,transactions}/**` | SQL + Miniflare | `database-*` and `record-*` proofs; `database-*` manifests |
| Storage, S3 gateway, file tokens | `worker/src/{storage,s3}/**` | Miniflare | `storage-*`, `s3-gateway`, `object-keys`; `storage-*` manifests |
| Compute, Functions, Sites | `worker/src/{compute_builds,compute_runtime,project/compute}/**` | Miniflare | `compute-execution`, `runtimes`, `deployment-*`, `native-build-*` |
| Realtime, MQTT, presences | `worker/src/{realtime,mqtt,presences}**` | Miniflare | `realtime-edges`, `presences-mqtt`; `realtime-*` manifests |
| Messaging, notifications, usage | `worker/src/{messaging,notifications,usage}**` | Miniflare | `messaging-*`, `notifications-usage`; matching manifests |
| Webhooks and VCS | `worker/src/{webhooks,vcs}**` | Miniflare (proof-only) | `webhooks-proof`, `vcs-proof`; no registered `/v1/vcs` manifest |
| Console and project settings | `worker/src/{console,project}/**` | Miniflare | `console-admin*`, `project-*` proofs and manifests |
| Health, operations, cron | `worker/src/{health,workers,events}.rs` | Miniflare | `health-proof`, `operations-proof`, `worker-scheduler-proof` |
| Migration import/export | `crates/fullboard/migration/src/{services,projects,users,...}.rs` | SQL/importers | `migrations-api`, `migrations-replay`, `services-proof` |
| Backup and restore | `crates/fullboard/migration/backup-local.sh` | Shell drill | `backup-local-roundtrip.sh` and the seeded drill in `docs/backup-drill.md` |

The Worker has 23 module directories. Most have no `#[cfg(test)]`; their
contracts are owned by the Miniflare proofs, not by unit tests. A bug found in a
Worker library should get a unit regression where the library is testable; a
route bug belongs in a proof or scenario, not a unit test of the action.

## 11. CI wiring

`.github/workflows/rust-worker.yml` has two jobs:

| Job | What it proves |
|---|---|
| Foundation crates | The nine foundation crates pass `cargo test --offline`; `cargo check -p fullboard-worker` compiles the Worker for the host |
| Worker bundle | `worker-build` produces `build/index.js` + `build/index_bg.wasm`; the D1 migrations apply to a fresh local state; `health-proof.mjs` passes against that state and bundle |

CI does **not** run the A/B campaign, the full local campaign, the load profiles,
the fuzz harness or any remote command. It has no `CLOUDFLARE_API_TOKEN`, no
`wrangler deploy` and no `--remote` call. Formatting and clippy stay in the
Extension job of `ci.yml`.

A green CI run therefore means: the foundation crates compile and pass, the
Worker compiles for the host, the bundle builds and the health slice works. It
does not mean parity or production readiness.

## 12. Release gate

Before the RFC's single publication, all of the following must be true on the
**same frozen candidate**:

1. `freeze-candidate` has produced a manifest and `verify-candidate` accepts it.
2. Every required manifest has run against both the reference and the candidate;
   failures, blocks and unproven scenarios are recorded, not averaged away.
3. The full automated campaign passes on the frozen bundle; manual SQL proofs
   have a reviewer and a recorded comparison.
4. The nominal, peak and noisy load profiles have run on a quiet host with the
   same seed and bundle digest.
5. The backup/restore and reverse-reconciliation rehearsal has completed with
   zero acknowledged writes lost and zero extra effects.
6. The bundle SHA-256, lockfiles, compatibility date and migration count are
   recorded beside the report.

At this snapshot none of items 2–5 is complete. Do not advertise parity, a
production SLO or a measured recovery time.

## 13. Command index

| Task | Command |
|---|---|
| Foundation tests | `cargo +1.99.1 test -p utopia-auth` … `-p php-std`, `-p fullboard-worker` |
| Workspace test | `cargo +1.99.1 test --locked --workspace --exclude utopia-extension --all-features` |
| Build the migration binary | `cargo +1.99.1 build --locked --offline -p fullboard-migration` |
| Migration replay | `node crates/fullboard/migration/fixtures/migrations-replay-proof.mjs` |
| Index plans | `node crates/fullboard/migration/fixtures/sql-index-proof.mjs` |
| Sealed-value envelope | `node crates/fullboard/migration/fixtures/auth-secrets-proof.mjs target/debug/fullboard-migration` |
| Retention statements | `node crates/fullboard/migration/fixtures/retention-proof.mjs` |
| Backup round trip | `crates/fullboard/migration/fixtures/backup-local-roundtrip.sh` |
| Build the Worker | `cd crates/fullboard/worker && RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true worker-build --profile worker --out-dir build -- --locked` |
| Local migrations | `cd crates/fullboard/worker && CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local --local --persist-to <state> --config wrangler.toml` |
| One Miniflare proof | `node crates/fullboard/migration/fixtures/<name>-proof.mjs crates/fullboard/worker/build <state>/v3` |
| Campaign inventory | `crates/fullboard/migration/run-local-campaign.sh --dry-run` |
| Full campaign | `crates/fullboard/migration/run-local-campaign.sh crates/fullboard/worker/build /tmp/fullboard-campaign` |
| One campaign proof | `crates/fullboard/migration/run-local-campaign.sh crates/fullboard/worker/build /tmp/fullboard-campaign --only health-proof.mjs` |
| Freeze candidate | `target/debug/fullboard-migration freeze-candidate <dir>` |
| Verify candidate | `target/debug/fullboard-migration verify-candidate <dir> <manifest>` |
| HTTP parity | `target/debug/fullboard-migration parity-http <reference> <candidate> <manifest>` |
| Realtime parity | `target/debug/fullboard-migration parity-realtime <reference> <candidate> <manifest>` |
| Realtime proof | `target/debug/fullboard-migration realtime-proof <candidate> <manifest>` |
| Seed load data | `node crates/fullboard/migration/fixtures/load/seed.mjs --out <seed> --binary target/debug/fullboard-migration --state <state> --apply` |
| Load dry run | `node crates/fullboard/migration/fixtures/load/load.mjs --origin http://127.0.0.1:8787 --profile nominal --manifest <manifest> --dry-run` |
| Fuzz / negative | `node crates/fullboard/migration/fixtures/fuzz-http.mjs <bundle> <state>/v3` |
| CI health smoke | `node crates/fullboard/migration/fixtures/health-proof.mjs crates/fullboard/worker/build /tmp/fullboard-ci-state/v3` |