# Appwrite — Rust Worker on Cloudflare

This branch ports the Appwrite API to one Rust Worker on Cloudflare: D1 for the database, R2
for objects, Durable Objects for realtime and MQTT, Queues and Cron for asynchronous work.
The PHP tree (`app/`, `packages/`, `src/`, `bin/`, `tests/`) is the frozen reference at
`f5ceb0b92ad128b13f81110b85f63d044d426654`. `crates/fullboard/worker/build.rs` and the
migration importers read it at build/import time, and the A/B campaign compares against it.
Do not edit the reference to make Rust code or a proof pass.

Nothing here is deployed and no parity is claimed. A passing candidate proof is evidence about
the candidate only; read [docs/testing-strategy.md](docs/testing-strategy.md) for the status
vocabulary before describing a result.

## Start here

| Area | Read |
|---|---|
| Delivery decision, campaign, deployment | [rfc/migration-rust-cloudflare.md](rfc/migration-rust-cloudflare.md) |
| Documentation index and status legend | [docs/README.md](docs/README.md) |
| Test layers, commands, what is proven | [docs/testing-strategy.md](docs/testing-strategy.md) |
| Current state and known limits | [docs/migration-status.md](docs/migration-status.md), [docs/known-limitations.md](docs/known-limitations.md) |
| Architecture and request lifecycle | [docs/architecture.md](docs/architecture.md) |
| Migration rules and open findings | [docs/migration-lint.md](docs/migration-lint.md) |
| SQL construction and tenant isolation | [docs/sql-safety.md](docs/sql-safety.md) |
| Bindings, secrets, provisioning | [docs/deployment.md](docs/deployment.md), [docs/provisioning.md](docs/provisioning.md) |

Counts in those documents are snapshots and drift with the tree. Re-derive with the command
they cite; the source file wins over the prose.

## Commands

Run from the repository root unless a row says otherwise. Rust is pinned to **1.99.1** with
`wasm32-unknown-unknown`, although `Cargo.toml` declares a 1.97 minimum: the default toolchain
on a machine can be older, so write `cargo +1.99.1` explicitly rather than relying on the
default.

### Toolchain and dependencies

| Command | Purpose |
|---|---|
| `rustup toolchain install 1.99.1 --profile minimal --target wasm32-unknown-unknown` | Install the pinned toolchain, rustfmt/clippy included |
| `cargo +1.99.1 fetch --locked` | Warm the registry for host targets |
| `cargo +1.99.1 fetch --locked --target wasm32-unknown-unknown` | Warm the registry for the wasm target |
| `cargo install worker-build --version 0.8.7 --locked` | Pin the bundle builder (`0.8.7`) |
| `npm --prefix crates/fullboard/worker ci --no-audit --no-fund` | Install the pinned Wrangler `4.166.0` and Miniflare |

Use `npm ci` and `--locked`; never refresh a lockfile as a side effect of a build.

### Format, check, test

| Command | Purpose |
|---|---|
| `cargo fmt --all --check` | Formatting gate (`rustfmt.toml`: edition 2024, width 120) |
| `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` | Lint gate |
| `cargo +1.99.1 check --locked --offline -p fullboard-worker` | Host compile check; the wasm bundle is `worker-build`'s job |
| `cargo +1.99.1 test -p <crate>` | One crate; run the narrowest thing first |
| `cargo +1.99.1 test --locked --workspace --exclude utopia-extension --all-features` | Whole suite, as CI's Extension job runs it |
| `cargo +1.99.1 test --locked --offline -p utopia-auth -p utopia-validators -p utopia-image -p utopia-locale -p utopia-emails -p utopia-domains -p utopia-dsn -p utopia-user-agent -p php-std` | CI's offline foundation slice |
| `cargo +1.99.1 test -p fullboard-migration` | Candidate-freeze integration tests |

`utopia-extension` is excluded because it is a `cdylib` loaded by PHP; its corpus is
`crates/extension/tests/run.sh`. `utopia-image --all-features` needs the system `libheif` and
`libwebp`; the default feature set does not.

### Build and run locally

| Command | Purpose |
|---|---|
| `cd crates/fullboard/worker && RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true worker-build --profile worker --out-dir build -- --locked` | Build `build/index.js` + `build/index_bg.wasm`; same command as `[build]` in `wrangler.toml` |
| `cd crates/fullboard/worker && CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local --local --persist-to <state> --config wrangler.toml` | Apply every D1 migration to a fresh local state |
| `cd crates/fullboard/worker && npx wrangler dev --local --persist-to <state> --port 8787 --no-bundle` | Serve the built bundle against that state |

The bundle build must run inside a full checkout: `build.rs` parses the PHP reference with
tree-sitter. Before trusting any proof, check that the bundle is newer than its inputs:

```sh
cd crates/fullboard/worker
test -f build/index_bg.wasm
test -z "$(find src -name '*.rs' -newer build/index_bg.wasm -print -quit)"
```

If the second line prints a path, every proof below is testing older code.

### Migration and operator tool

`target/debug/fullboard-migration` is the host binary for registries, importers, parity and
local operations. Its usage string lives in `crates/fullboard/migration/src/main.rs` (`USAGE`);
a stale binary can list fewer modes than the source, so rebuild before trusting `--help`.

| Command | Purpose |
|---|---|
| `cargo +1.99.1 build --locked --offline -p fullboard-migration` | Build the binary and every `*-sql` importer |
| `target/debug/fullboard-migration doctor` | Config, binding, D1 and secret-presence checks |
| `target/debug/fullboard-migration files` / `contracts` | Regenerate the file and contract registries (JSONL on stdout) |
| `target/debug/fullboard-migration <name>-sql < fixture.jsonl` | Importer: JSONL on stdin, SQL on stdout; apply with `wrangler d1 execute --local` |
| `target/debug/fullboard-migration freeze-candidate <dir>` | Freeze tracked and deploy inputs plus the candidate manifest |
| `target/debug/fullboard-migration verify-candidate <dir> <manifest>` | Verify a frozen candidate |
| `target/debug/fullboard-migration parity-http <reference> <candidate> <manifest>` | Compare one HTTP manifest against both origins |
| `target/debug/fullboard-migration parity-realtime <reference> <candidate> <manifest>` | Same over WebSocket |
| `target/debug/fullboard-migration realtime-proof <candidate> <manifest>` | Candidate-only realtime proof |
| `target/debug/fullboard-migration maintenance`, `retention`, `queue-count-*`, `queue-retry`, `stats-resources`, `r2-orphans`, `vars` | Local operator surface replacing the old `bin/*` tasks |

The D1-backed operator modes take the local Wrangler triple first: `<wrangler-binary>
<wrangler-config> <local-state-dir>`. They are read-mostly and local; see
[docs/operations.md](docs/operations.md).

### Proofs and campaigns

| Command | Purpose |
|---|---|
| `node crates/fullboard/migration/fixtures/migrations-replay-proof.mjs` | Replay the whole migration set with foreign keys on |
| `node crates/fullboard/migration/fixtures/sql-index-proof.mjs` | Index plans, signature uniqueness and tenant-scoped statements |
| `node crates/fullboard/migration/run-proofs.mjs --list` (`--bundle <dir>`, `--check-sql`) | Classify or run the proof corpus; bundle-free subset by default |
| `crates/fullboard/migration/run-local-campaign.sh --list` | Authoritative campaign inventory, prerequisites and exact commands |
| `crates/fullboard/migration/run-local-campaign.sh crates/fullboard/worker/build /tmp/fullboard-campaign --only health-proof.mjs` | One Miniflare proof |
| `crates/fullboard/migration/run-local-campaign.sh crates/fullboard/worker/build /tmp/fullboard-campaign` | Full automated campaign, fail fast |
| `crates/fullboard/migration/run-ab-parity.sh --check` / `--dry-run` | A/B preflight; needs PHP, Composer, Docker and the reference checkout |
| `crates/fullboard/migration/backup-local.sh backup`, `restore`, `verify`, `tables` | Local D1/R2 backup and restore drill |
| `crates/fullboard/migration/provision-cloudflare.sh --check` / `--dry-run` | Validate or print the deployment steps; `--apply` is an operator action |
| `crates/fullboard/migration/sbom.sh --deterministic` | Deterministic SBOM from both lockfiles |

Each proof header documents its own two arguments. The common shape is `node
crates/fullboard/migration/fixtures/<name>-proof.mjs <bundle> <state>/v3`; proofs that migrate
themselves take the state root instead. The runner is authoritative for which is which.

## Stack

- **Rust** 2024 edition, workspace minimum 1.97, pinned toolchain **1.99.1**, target
  `wasm32-unknown-unknown`.
- **Cloudflare Workers** through `worker` **0.8.7**; `worker-build` **0.8.7**; Wrangler
  **4.166.0**; compatibility date `2026-11-19` with `enable_ctx_exports` (required by
  `entry.mjs`'s `ctx.exports`).
- **D1** database `PLATFORM` (SQLite, single writer, `STRICT` tables, FTS5, views, triggers).
- **R2** buckets `FILES`, `FUNCTIONS`, `SITES`, `BUILDS`, `AVATARS`.
- **Durable Objects** `Realtime` (`REALTIME`) and `MqttBroker` (`MQTT`), both SQLite-backed.
- **Queues** producer/consumer `EVENTS` with `fullboard-events-dlq-local` after 5 retries; the
  D1 outbox remains the authoritative recovery path.
- **Cron** `* * * * *` drives the scheduler matrix in `src/events.rs`.
- **`worker_loaders`** `COMPUTE_LOADER` for Dynamic Workers; **`send_email`** `AUTH_EMAIL` for
  auth mail.
- **Foundation crates:** `utopia-auth`, `-validators`, `-image`, `-locale`, `-emails`,
  `-domains`, `-dsn`, `-user-agent` and `php-std` (PHP value semantics). There is no PHP, Redis,
  PostgreSQL or Docker at runtime: pub/sub is the Realtime DO, queues are D1 + Cloudflare
  Queues, storage is R2.
- **Proof runtime:** Node 24 (`node:sqlite`, global `fetch`, `FormData`), Bash 4.4+, `jq`.

Local proofs need no Cloudflare credential, PHP or Docker. The A/B campaign does.

## Layout

```text
crates/fullboard/worker/       Worker crate (cdylib, wasm32)
  src/                         route modules and shared helpers; dispatch in lib.rs
  migrations/*.sql             D1 schema, applied by filename
  proofs/                      Worker-local checks (not in the campaign inventory)
  entry.mjs                    ES-module entry: WorkerEntrypoint, RuntimeGateway
  build.rs                     parses PHP config/sources at build time
  wrangler.toml                bindings, cron, compatibility date, build command
  build/                       worker-build output (git-ignored)
crates/fullboard/migration/    Host tool and harness
  src/                         registries, 29 `*-sql` importers, parity, operator modes
  fixtures/                    `*-proof.mjs`, `*-proof.sql`, seeds
  scenarios/                   HTTP and realtime parity manifests
  run-local-campaign.sh        Candidate campaign runner
  run-proofs.mjs               Proof corpus runner (bundle-free subset by default)
  run-ab-parity.sh             A/B reference-vs-candidate harness
  backup-local.sh              Local D1/R2 backup and restore
  provision-cloudflare.sh      Provisioning runbook (`--check`, `--dry-run`, `--apply`)
  sbom.sh                      SBOM generator
crates/fullboard/*.rs          Shared modules compiled into both crates with `#[path]`
crates/utopia/*                Generic Utopia libraries (Rust equivalents of packages/*)
crates/support/php-std/        PHP engine/value semantics
crates/extension/              `utopia` PHP extension (cdylib); excluded from cargo test
apps/console/                  Console (TanStack Start + Bun); see apps/console/AGENTS.md
docs/                          Audits, runbooks, coverage; index in docs/README.md
rfc/                           Delivery decision and monorepo history
app/ packages/ src/ bin/ tests/  Frozen PHP reference, read at build/import/parity time
```

## Modules and routes

- One directory per domain under `crates/fullboard/worker/src/`; a sibling `<domain>.rs` is the
  dispatcher, with resource submodules in the directory (`account/{sessions,users,mfa,…}`).
- A family exposes either `matches(path)` + `respond(request, env)`, or a `Route` enum with
  `lookup(method, path)` + `respond(request, env)`. Match exact paths first, then prefixes;
  parse and validate path parameters inside the handler.
- Register every family in `dispatch_rest` in `src/lib.rs`. A handler that is not reachable
  from that function does not exist, whatever else compiles. Put specific families before
  general ones.
- Routes mirror the reference `/v1` paths and aliases. Do not invent a new URL shape or an
  RPC-style verb to make the Rust side easier.
- Validate identifiers with the existing `valid_id` / `valid_key` helpers; never trust a path
  segment, header or query value as a table, column or JSON path.
- Responses go through `http::json_response` or `http::json_response_shaped` when the
  `X-Appwrite-Response-Format` filter applies. Errors go through `http::error(status, type,
  message)`, which emits `{message, code, type, version}` with `code == status`; a status
  outside 400–599 becomes 500.
- Authorize with `access::require(request, env, Scope::X)` and then scope every statement by
  `project_id`. Console/admin branches must prove membership or `project::GRANTED`; a console
  session alone is not authorization.
- Keep the Worker wasm-safe: no filesystem, threads, `std::net`, or blocking calls. Outbound
  HTTP goes through `worker::Fetch`; fixtures stub it with Miniflare's `outboundService`.
- Shared code belongs in the domain module that owns the table or contract. Do not add
  `Helper`/`Utils` modules, global functions or callable injection to avoid duplicating a
  few lines. Prefer a private method, then a shared domain module, then a crate.
- Avoid regular expressions in the Worker: the crate has no `regex` dependency. Use string
  functions, the existing validators, and FTS5 expression builders.
- Never hardcode credentials. Read them from bindings/vars; the proof campaign clears the
  Cloudflare variables and always passes `--local`.

## Migrations (D1)

- File name `NNNN_snake_case.sql`, four digits, next free number = current maximum + 1. Wrangler
  tracks applied files by **filename**: never renumber, rename or reuse a number.
- Once a migration is committed or applied to any state, it is immutable. Fix forward with a
  new migration; editing an applied file leaves every existing database on the old shape
  (M-05 in [docs/migration-lint.md](docs/migration-lint.md)).
- Do not put transaction control (`BEGIN`/`COMMIT`) in a migration; trigger bodies excepted.
  Wrangler applies one file per transaction with foreign keys on.
- D1 is SQLite. New tables are `STRICT`, every reference resolves to an earlier file, and a
  statement stays inside D1's limits (100 KB statement, 100 columns, 30 s statement budget).
  Treat a full-table rewrite on a large table as a delivery risk, not a normal migration.
- Every project-scoped table carries `project_id` in its key path and an index that leads with
  `project_id`. A new tenant table also joins the project-deletion list in
  `src/project/deletions.rs` (`TABLES`) and, once it grows, the retention matrix.
- Name an index after the statement that uses it. Prove it with `sql-index-proof.mjs`: the plan
  must `SEARCH`, not `SCAN <table>`; a documented `USE TEMP B-TREE` for a `rowid` cursor is the
  only accepted sort.
- Triggers sit on every write path. Add one only when the invariant cannot live in Rust, and
  keep the outbox/event triggers consistent with the statements that feed them.
- Recount before quoting: `ls crates/fullboard/worker/migrations/*.sql | wc -l`. Replay the
  full set with `migrations-replay-proof.mjs`. When a batch adds files, update that proof's
  count constants in the same batch; never delete the count assertion.
- Import order is schema first, then the `*-sql` importers. An importer emits SQL; it does not
  write D1 directly.

## SQL

- Bind every value (`?N`, `bind_refs`). No request body, path, header, query or search term may
  reach a SQL literal position. `format!` is allowed only around static `const` fragments and
  validated identifiers.
- Dynamic identifiers (table, column, JSON path, alias) come from a closed enum or from
  `valid_id` / `valid_key` / `valid_alias`. Quote JSON path segments; never hand-build an
  escaped path.
- Lists go through `json_each(?N)` with a bound JSON array, not string concatenation.
- Every project-scoped statement filters on `project_id`, directly or through a subquery that
  does. Cross-tenant access is a visible predicate (console membership, `project::GRANTED`),
  never a missing filter.
- Keep one invariant in one `db.batch`; do not split a reference transaction across awaits.
- FTS5 expressions are built by the existing helpers and bound as one parameter; never
  concatenate a term into `MATCH`.
- R2 keys must be project-namespaced for new families. The D1 row authorizes the object; an
  unnamespaced key must not be the only boundary.
- Logs use `observability`; never print a token, cookie, API key or secret. Query strings are
  redacted for a reason.

## Tests and proofs

The pyramid is in [docs/testing-strategy.md](docs/testing-strategy.md). Pick the lowest layer
that can catch the regression:

| Change | Evidence |
|---|---|
| Pure library, validator, crypto, PHP semantics | `#[cfg(test)]` unit test in that crate, `cargo +1.99.1 test -p <crate>` |
| Schema, constraint, index, retention, importer | SQL proof (`fixtures/*-proof.sql`) or a `node:sqlite` `.mjs` replay |
| Route status, body, auth, tenancy, storage bytes, realtime frame | Miniflare proof (`fixtures/*-proof.mjs`) and, when parity matters, a scenario manifest |
| Cross-surface or asynchronous workflow | Registered scenario manifest, runnable through `parity-http` / `parity-realtime` |
| Load or negative input | `fixtures/load/load.mjs`, `fuzz-http.mjs` |

Rules:

- Put new proofs in `crates/fullboard/migration/fixtures/` as `<domain>-proof.mjs` or
  `<domain>-proof.sql`. Give the file a header that states what it proves, its prerequisites and
  the exact command. `crates/fullboard/worker/proofs/` is for Worker-local checks the campaign
  does not discover.
- `*-state.sql` files are seeds, not proofs. Never count one as a passing check.
- A new automated `.mjs` proof needs an argv mapping in `run-local-campaign.sh`; without it the
  runner lists the proof as manual. Do not edit the runner to skip a proof.
- Register a manifest in `parity_http::append_scenario_ids()` or
  `parity_realtime::scenario_ids()`. An unregistered manifest is candidate-only and is not
  parity evidence.
- A proof asserts reference behaviour, exits non-zero on a failed assertion, and prints a
  scenario report. Use `node:assert/strict`, not a hand-rolled comparison that cannot fail.
- **Never weaken an assertion to get green.** Do not delete, comment out, skip, loosen a
  matcher, widen a tolerance, lower an expected count, or add a skip flag/environment variable
  so a run passes. If the reference genuinely changed, cite the reference commit and update the
  fixture deliberately; if the code is wrong, fix the code. A proof that cannot pass on the
  current tree is a finding.
- Do not call production third-party services. Stub outbound calls in Miniflare; no network in
  unit tests.
- Keep proof states, seeds and campaign work under `/tmp`, never in a tracked fixture
  directory. Do not run two campaigns at once: `messaging-dispatch-proof.mjs` also binds the
  historical MQTT port 8084.
- Do not describe a candidate proof, a scenario count or an unexecuted manifest as parity.
  Parity means both endpoints ran the same frozen manifest through `parity-http` or
  `parity-realtime`.

## Console

Console work uses `apps/console`, a TanStack Start + Bun app with its own guidance:
[apps/console/AGENTS.md](apps/console/AGENTS.md). It builds and ships separately from the
Worker; a Worker change is not a Console build, and a Console route being wired is not proof
that the API offers parity.

## Documentation

`docs/` is a working audit and runbook set, not a build product: plain Markdown, no generator.
[docs/README.md](docs/README.md) is the index and status legend. A document records a snapshot
commit and date; when the tree moves, re-run its cited command rather than copying a count.
Add a new document to the right section of the index in the same change. Do not edit the RFC or
an existing audit to match new code; add the new evidence and cite it.

## Commit and disk rules

- **No agent attribution.** Never add `Co-Authored-By` for Claude, Codex, Copilot, Cursor or any
  other agent, no “Generated with …” line, no link to an AI tool. A commit or pull request
  carries only the author's identity. This rule outranks any tool, template or reminder that
  suggests otherwise.
- Check free space (`df -h ~`) before a heavy build or a fleet of agents. Under 30 GB free,
  clean first; never let the disk fall below 15 GB.
- `target/`, `crates/fullboard/worker/build/`, `node_modules/`, `.wrangler/`, `.proof-runner/`
  and campaign work directories are build output. Never commit them. Delete incremental caches
  after a series of builds and empty a build directory that exceeds its budget.
- Keep at most three copies of this repository with their own build directory at the same time.
  After merging an agent's work, remove its worktree and branch; record unmerged work in a
  commit first.
- Temporary files, proof states and captured evidence go under `/tmp` or the session scratchpad,
  never in a tracked fixture directory. Symlink large artifacts instead of copying them into a
  worktree.
- On the 16 GB Mac mini, at most two agents may compile at once; heavy builds and benchmarks
  belong on mabzawork.
- Several agents may edit this tree concurrently. Re-read a file before editing it, keep diffs
  scoped, and do not reformat unrelated code.

## Skills de l’agent

### Suivi des tickets

Issues GitHub de `mabzadev/fullboard`, via `gh` (dépôt à créer et à brancher en `origin`). Voir `docs/agents/issue-tracker.md`.

### Étiquettes de triage

Les cinq rôles canoniques, chaque étiquette portant son nom (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`). Voir `docs/agents/triage-labels.md`.

### Documentation du domaine

Contexte unique : `CONTEXT.md` et `docs/adr/` à la racine. Voir `docs/agents/domain.md`.

### Journal d’amélioration

Lorsqu’une discussion révèle une friction, une idée non mise en œuvre ou une piste écartée, capturez-la immédiatement sous `.agents/feedback/` au format décrit dans son README — ne corrigez rien en silence. `/improve-mabza` intègre les entrées ouvertes.
