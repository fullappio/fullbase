# Candidate freeze — Rust Worker on Cloudflare

**Branch:** `work/migration-rust-cloudflare`
**Frozen revision:** `47c5421aeb8d9f96a8491e25759e1d58cfe6b71d` — *Rebuild compute domain responses with mutable headers and fix the compute fixture seed*, 2026-11-25 15:00 UTC
**Frozen at:** 2026-11-25 15:01 UTC
**Reference:** Appwrite `f5ceb0b92ad128b13f81110b85f63d044d426654`
**Bundle:** `build/index_bg.wasm` — 30,399,245 bytes, SHA-256
`9fd0cfcb921c0409391cc658ffe7cac93e37606c413b449807c6a2adfe660219`
**Migrations:** 131 files, `0001_platform.sql` … `0200_jobs_events.sql`
**Verification:** `verify-candidate` and `check-candidate` exit `0`
**Manifest:** `/tmp/opencode/manifest59.json` (144 artifacts, 30,985,557 bytes)

This is candidate-side evidence only. It does not claim Appwrite A/B parity, a Cloudflare
deployment or a Console build; those inputs are absent from this machine.

> **Update 2026-11-25 18:30 UTC.** The tree has moved past this freeze. The proof batch after
> it brought the automated result to 87 passed / 1 failed (`worker-delivery-proof`); the
> candidate has **not** been refrozen. This document still describes build59, the last
> verified freeze.

## 1. What was frozen

`/tmp/opencode/candidate-build59` contains only the release inputs a deployment reads:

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

`build/index_bg.wasm` was written at 2026-11-25 14:56Z by the pinned `worker-build`; it is
newer than every `src/**/*.rs` and every migration in the frozen tree. The build exited 0.

## 3. Proof status at the freeze

The final9 campaign (bundle build57, same SHA-256 as build54) recorded **79 passed, 9 failed,
81 manual, 3 skipped** on 172 entries. The transaction lifecycle proof now passes.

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
target/debug/fullboard-migration freeze-candidate /tmp/opencode/candidate-build59 \
  > /tmp/opencode/manifest59.json
target/debug/fullboard-migration verify-candidate /tmp/opencode/candidate-build59 \
  /tmp/opencode/manifest59.json
target/debug/fullboard-migration check-candidate /tmp/opencode/manifest59.json
```

Both verification commands returned 0 (`candidate manifest: 144 artifacts, 30983244 bytes,
revision 47c5421aeb8d9f96a8491e25759e1d58cfe6b71d`, `working tree: clean`).