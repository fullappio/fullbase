# Candidate freeze — Rust Worker on Cloudflare

**Branch:** `work/migration-rust-cloudflare`
**Frozen revision:** `90911045e82aeeb98c8787fea8b142b309c00f2c` — *Record the first A/B execution and its two runner fixes*, 2026-11-26 02:45 UTC
**Frozen at:** 2026-11-26 02:50 UTC
**Reference:** Appwrite `f5ceb0b92ad128b13f81110b85f63d044d426654`
**Bundle:** `build/index_bg.wasm` — 30,440,048 bytes, SHA-256
`bf26d65a15f2596b74ac803a5794d90a4ce350235f16785d1a7b2f72d51fa21b`
**Migrations:** 131 files, `0001_platform.sql` … `0200_jobs_events.sql`
**Verification:** `verify-candidate` and `check-candidate` exit `0`
**Manifest:** `/tmp/opencode/manifest68.json` (144 artifacts, 31,026,431 bytes)

This is candidate-side evidence only. It does not claim Appwrite A/B parity, a Cloudflare
deployment or a Console build; the parity campaign now runs but has only an empty-state
comparison (see below).

> **Update 2026-11-26 (seeded campaign).** The working tree now carries the candidate fixes found
> by the seeded A/B campaign (CORS lists, scope-denial actor, imported user defaults and console
> scope fallback). A fresh clean freeze was taken after those fixes and the campaign docs:
> revision `da254164389420622739fbf1b2748d131fdbfe6c`, 144 artifacts, 31,026,941 bytes,
> bundle `build/index_bg.wasm` 30,440,558 bytes, SHA-256
> `950ea7ee005c1fe4d6d5d0a596b589e71a813b7035f6475f5947e1278ad1cc76`. `check-candidate`
> and `verify-candidate` exit `0` with manifest `/tmp/opencode/manifest-final.json` and
> candidate directory `/tmp/opencode/candidate-final`. The `90911045` freeze below remains
> the last candidate-only campaign evidence before these fixes.

> **Final freeze 2026-11-27 (re-frozen at `7cd29deb17bc0e15264d6a898c38868e1acb8501`).** The
> 145 artifacts are byte-identical to the `3dcefc20ea` freeze below (only the migration lint
> and the A/B harness changed); manifest `/tmp/opencode/manifest-7cd29deb17.json`.
>
> **Deployed freeze.** Revision `3dcefc20ea28d5f53ce1a53c8f6fb285063a1717`, clean
> working tree, 145 artifacts, 31,244,248 bytes; bundle `build/index_bg.wasm` 30,655,728 bytes,
> SHA-256 `60fbacafbee45f78d87c6abcec3e6733fb2ba308110ae375f5cc8c0633bbff75`; 132 migrations.
> `verify-candidate` and `check-candidate` exit `0` with manifest
> `/tmp/opencode/manifest-3dcefc20ea.json` and candidate directory
> `/tmp/opencode/candidate-3dcefc20ea` (Cargo.lock, build/, entry.mjs, wrangler.toml,
> migrations/, runtime_catalog.jsonl). A/B evidence: `ab-parity.md` §20 (2,996 / 3,023, every
> remaining difference classified). The entries below are superseded history.

## 1. What was frozen

`/tmp/opencode/candidate-build68` contains only the release inputs a deployment reads:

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

`build/index_bg.wasm` was written after the last `src/**/*.rs` edit (transfer cursor and video
profile fixes) and after every migration in the frozen tree. The pinned `worker-build` exited
0.

## 3. Proof status at the freeze

- Campaign **final15**: **88 passed, 0 failed, 81 manual, 3 skipped** on 172 entries, exit 0.
- Manual `project-list-query-proof`: **10/10** scenarios (schedules, transfers, video profiles).
- Foundation slice: **465 passed, 0 failed** across 30 targets, exit 0.
- Schema: migrations replay 22/22, SQL index 12/12.
- Route audit: 843 unique reference routes called; 831 handled, 12 `general_route_not_found`
  (9 mock OAuth2 routes gated to loopback+development, 3 native-ID-token mock endpoints not
  ported).

## 4. A/B parity

Docker, PHP 8.5, Composer and buildx were installed; the reference image was built from the
frozen checkout (`appwrite-parity:f5ceb0b9`) and the full `separate` stack booted. Two runner
defects were fixed (managed `CANDIDATE_URL`, health 401 gate). The first one-manifest run
(`account-lifecycle.json`, `--skip-seed`) compared 30 scenarios: both sides returned the same
404 for every unseeded request, so there is **no seeded parity evidence yet**. The reference
seed adapter (projects and encrypted keys created inside the container) remains the missing
piece. See [`ab-parity.md`](ab-parity.md) §8.

## 5. External blockers

- **Seeded A/B parity**: reference boots, but the reference-side seeder for the shared plan
  does not exist yet.
- **Cloudflare deployment**: no credentials, D1/R2/queues/ingress; nothing was deployed.
- **Console build**: the Console runs locally against the Worker (see
  [`console-local-dev.md`](console-local-dev.md)); no production build.

## 6. Verification commands

```sh
target/debug/fullboard-migration freeze-candidate /tmp/opencode/candidate-build68 \
  > /tmp/opencode/manifest68.json
target/debug/fullboard-migration verify-candidate /tmp/opencode/candidate-build68 \
  /tmp/opencode/manifest68.json
target/debug/fullboard-migration check-candidate /tmp/opencode/manifest68.json
```

Both verification commands returned 0 at freeze time (`144 artifacts, 31026431 bytes,
revision 90911045e82aeeb98c8787fea8b142b309c00f2c`, `working tree: clean`).
`verify-candidate` compares the checked-out revision with the frozen one, so it must run on
`90911045`; documentation commits after it change no deploy input.

## 7. Superseded freezes

- `fd1fafbf7b` / build66 — 88/0 after the Console usage and project-select fixes.
- `47c5421a` / build59 — final9's 79 passed / 9 failed.