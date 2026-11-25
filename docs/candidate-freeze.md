# Candidate freeze — Rust Worker on Cloudflare

**Branch:** `work/migration-rust-cloudflare`
**Frozen revision:** `fd1fafbf7b524c963bc1d232551f468f0710c0ff` — *Record campaign final13: 88 automated proofs pass*, 2026-11-25 20:35 UTC
**Frozen at:** 2026-11-25 20:45 UTC
**Reference:** Appwrite `f5ceb0b92ad128b13f81110b85f63d044d426654`
**Bundle:** `build/index_bg.wasm` — 30,435,370 bytes, SHA-256
`9a2347c21caeb8746669febc4556fb3769efedcefea85d8cda6e36534a469b94`
**Migrations:** 131 files, `0001_platform.sql` … `0200_jobs_events.sql`
**Verification:** `verify-candidate` and `check-candidate` exit `0`
**Manifest:** `/tmp/opencode/manifest66.json` (144 artifacts, 31,021,753 bytes)

This is candidate-side evidence only. It does not claim Appwrite A/B parity, a Cloudflare
deployment or a Console build; those inputs are absent from this machine.

## 1. What was frozen

`/tmp/opencode/candidate-build66` contains only the release inputs a deployment reads:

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

`build/index_bg.wasm` was written at 2026-11-25 20:17Z by the pinned `worker-build`; it is
newer than every `src/**/*.rs` and every migration in the frozen tree. The build exited 0.

## 3. Proof status at the freeze

Campaign final13 (bundle SHA-256 `9a2347c2…`) recorded **88 passed, 0 failed, 81 manual,
3 skipped** on 172 entries, exit 0. The campaign ran on this revision before the freeze
commit, and the freeze commit contains only the documentation of that run.

The last two failures were an unacknowledged malformed queue message in the consumer and a
proof reading `queue_batch` lines from the wrong stream; both are fixed. Details are in
[`proof-run-final.md`](proof-run-final.md) § "Campaign final13".

One observed instability is recorded rather than hidden: `s3-gateway-proof` failed once in
final12 (the injected bucket-total abort did not fire) and passed in isolation and in
final13. It uses neither the queue nor any code changed by this batch.

## 4. External blockers

- **A/B parity**: `php`, `composer` and `docker` are absent; no reference endpoint was run.
- **Cloudflare deployment**: no credentials, D1/R2/queues/ingress; nothing was deployed.
- **Console build**: `bun` and `apps/console/node_modules` are absent; the Console was not built.

## 5. Verification commands

```sh
target/debug/fullboard-migration freeze-candidate /tmp/opencode/candidate-build66 \
  > /tmp/opencode/manifest66.json
target/debug/fullboard-migration verify-candidate /tmp/opencode/candidate-build66 \
  /tmp/opencode/manifest66.json
target/debug/fullboard-migration check-candidate /tmp/opencode/manifest66.json
```

Both verification commands returned 0 at freeze time (`candidate manifest: 144 artifacts,
31021753 bytes, revision fd1fafbf7b524c963bc1d232551f468f0710c0ff`, `working tree: clean`).
`verify-candidate` compares the checked-out revision with the frozen one, so it must run on
`fd1fafbf`; the documentation commits after it change no deploy input. `check-candidate`
still exits 0 on the current HEAD.

## 6. Superseded freeze

The previous freeze was `47c5421a` / build59 (`index_bg.wasm` 30,399,245 bytes, SHA-256
`9fd0cfcb…`, manifest `/tmp/opencode/manifest59.json`). It recorded final9's 79 passed /
9 failed and is kept only for traceability.