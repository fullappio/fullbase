# Candidate freeze — Rust Worker on Cloudflare

**Branch:** `work/migration-rust-cloudflare`
**Frozen revision:** `c62ca78edab1d7136de468502f43895d36e14451` — *Release only the failed callback's own VCS state keys*, 2026-11-25 13:10 UTC
**Frozen at:** 2026-11-25 13:13 UTC
**Reference:** Appwrite `f5ceb0b92ad128b13f81110b85f63d044d426654`
**Bundle:** `build/index_bg.wasm` — 30,397,186 bytes, SHA-256
`473b3a92697ddc0405f8a8e9b435e9d482885d2f0bf808bb44b16d68267322a6`
**Migrations:** 131 files, `0001_platform.sql` … `0200_jobs_events.sql`
**Verification:** `verify-candidate` and `check-candidate` exit `0`
**Manifest:** `/tmp/opencode/manifest50.json` (144 artifacts, 30,983,244 bytes)

This is candidate-side evidence only. It does not claim Appwrite A/B parity, a Cloudflare
deployment or a Console build; those inputs are absent from this machine.

## 1. What was frozen

`/tmp/opencode/candidate-build50` contains only the release inputs a deployment reads:

| Input | Source |
|---|---|
| `build/` (9 files) | `crates/fullboard/worker/build/`, without `build/.tmp` |
| `migrations/` (131 files) | `crates/fullboard/worker/migrations/*.sql` |
| `wrangler.toml` | `crates/fullboard/worker/wrangler.toml` |
| `entry.mjs` | `crates/fullboard/worker/entry.mjs` |
| `Cargo.lock` | repository root |
| `runtime_catalog.jsonl` | `crates/fullboard/runtime_catalog.jsonl` |

No `target/`, `node_modules/`, `.wrangler/` or `.git/` path is present.

## 2. Bundle freshness

`build/index_bg.wasm` was written at 2026-11-25 13:12:25Z by the pinned `worker-build`; it is
newer than every `src/**/*.rs` and every migration in the frozen tree. The build exited 0.

## 3. Proof status at the freeze

The final8 campaign (bundle build48) recorded **77 passed, 11 failed, 81 manual, 3 skipped**
on 172 entries. A targeted rerun of `worker-scheduler-proof` then passed, so the observed
automated result is **78 passed, 10 open**. The bundle build50 contains the retention/VCS
ledger changes from after final8; it was not put through a second full campaign before this
freeze.

Open automated proofs: `compute-execution`, `compute-runtime`, `database-transaction-lifecycle`,
`fuzz-http`, `operations`, `project-platform`, `reviews`, `vcs`, `webhooks-delivery`,
`worker-delivery`. The first failing assertion of each is in
[`proof-run-final.md`](proof-run-final.md).

## 4. External blockers

- **A/B parity**: `php`, `composer` and `docker` are absent; no reference endpoint was run.
- **Cloudflare deployment**: no credentials, D1/R2/queues/ingress; nothing was deployed.
- **Console build**: `bun` and `apps/console/node_modules` are absent; the Console was not built.

## 5. Verification commands

```sh
target/debug/fullboard-migration freeze-candidate /tmp/opencode/candidate-build50 \
  > /tmp/opencode/manifest50.json
target/debug/fullboard-migration verify-candidate /tmp/opencode/candidate-build50 \
  /tmp/opencode/manifest50.json
target/debug/fullboard-migration check-candidate /tmp/opencode/manifest50.json
```

Both verification commands returned 0 (`candidate manifest: 144 artifacts, 30983244 bytes,
revision c62ca78edab1d7136de468502f43895d36e14451`, `working tree: clean`).