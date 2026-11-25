# Local Miniflare load results

**Status: one real local benchmark run, contention-limited. Two routes could not
run against any available bundle.** This document records the measured table,
the exact commands, the bundle checksums, the seed and the environment. It does
not tune the Worker, change migrations, rebuild the bundle, or claim a
production SLO.

| | |
|---|---|
| Run | `loadbench` 2026-11-25 01:13:23–01:16:37 UTC |
| Harness | `crates/fullboard/migration/fixtures/load/bench.mjs` (new; `node --check` passes) |
| Worker bundle | `/tmp/opencode/verify-src/crates/fullboard/worker/build-proof` |
| Bundle date | 2026-11-24 23:47:31 UTC |
| Migrations | 130 files applied, 0 failed, at prepare time |
| Seed | `20261124` |
| Wall time | 3 min 42 s including 21.4 s state preparation |
| Measured cells | 33 (11 routes × concurrency 1/10/50) |
| Errors | 0 in every measured cell (0.000 %) |

---

## 1. Why this run is contention-limited

The host is shared with other agents that were compiling the Worker throughout
the run. At the measurement window:

| Item | Value |
|---|---|
| CPU | Intel Core i9-9900, 8 cores / 16 threads (`os.availableParallelism()` = 16) |
| Memory | 33.5 GB |
| Load average at start | `54.18 63.54 63.86` (43 runnable / 2134 threads) |
| Load average at end | `59.83 62.63 63.45` (54 runnable / 2252 threads) |
| Idle CPU observed | 0 % (`top`: 85.2 % user, 10.7 % system) |
| Concurrent builds | 10 `worker-build` / `cargo build` processes from other sessions |
| Disk | 263 GB free before the run; state grew to 103 MB |

The consequence is that **wall-clock latency and RPS are dominated by host CPU
scheduling**, not by the Worker: at concurrency 10 a health request spends
~3.5 ms of workerd CPU but observes 82 ms p50. Worker CPU per request is the
least-contended signal in the table and the one used for the bottleneck
analysis. The run is a valid harness execution and a valid relative comparison
inside itself; it is **not** comparable to `docs/performance.md` §6.2 envelopes
or to a quiet-machine baseline.

## 2. Bundle

The repository bundle `crates/fullboard/worker/build` is stale (2026-11-24
20:49) and does not contain the service-module dispatch wired at 22:57. It was
not rebuilt, per the task constraint. Three complete bundles were probed:

| Bundle | `index.js` SHA-256 | `index_bg.wasm` SHA-256 | Wasm bytes | Probed routes |
|---|---|---|---|---|
| **`/tmp/opencode/verify-src/.../build-proof`** (used) | `196b873218b0281b1f8f1bde28a635bd6a2762da4f5885f5b7163fabed58ea12` | `5888c795822e9c35ef40eef1c9e2a5aadae41d5f7f2f7427c40d6bcdab4e8f99` | 18,373,686 | core routes 200/201/101 |
| `/tmp/opencode/vcs-build` | `e5f9cc9353da4ec9648c9e41ecb2aadc11864eeb72a3e20b725c234daefac8a0` | `833715c07899afaff7e1ad037c02924a399cd1508333bfb6b2505846c114f610` | 18,145,884 | same gaps |
| `crates/fullboard/worker/build` (repo) | `ee71e631d64ebe62946064e0ae1ccbf74e4e41f768c4858c84e75fd5da068496` | `a2037bcb0f2862f7be3ffde553fb3ec516be8cdd4ffbff45b1c97edcd08f375a` | 17,677,085 | older still |

`build-proof` (23:47) is the freshest complete release-profile bundle found. It
was built from a source snapshot copied before the later commits, which is why
`/v1/notifications` and `/v1/usage/*` return 404 (§6). `/v1/alerts` returns 404 from `build-proof`, and `/v1/alerts` and
`/v1/avatars` return 404 from `vcs-build`, confirming that the service-module
dispatch added at 22:57 is absent rather than only those two modules.
A rebuild was running during the window (`crates/fullboard/worker/build` and
`/tmp/opencode/observability-integration/.../build`); neither had produced a new
`index.js`/`index_bg.wasm` by 01:16 UTC.

## 3. Dataset and seed

The harness boots Miniflare itself, creates a fresh D1 state, applies every
migration in `crates/fullboard/worker/migrations`, then seeds:

| Object | Value |
|---|---|
| Project | `perf-bench`, key `standard_synthetic_perf_bench` |
| Key scopes | `health.read`, `documents.read/write`, `files.read/write`, `buckets.read`, `messages.read`, `tokens.read/write`, `usage.read`, `sessions.write`, `account` |
| Session | user `bench-user`, secret `synthetic-bench-session-secret`, cookie `a_session_perf-bench` |
| Login user | `benches@example.com`, password `bench-password-1`, initial algorithm `md5` (upgraded to argon2 on first login) |
| Database | `load-db` (legacy) |
| Small collection | `items`, 100 records, key index `by-ordinal` |
| Large collection | `items10k`, 10,000 records, same schema/index |
| Bucket | `load-files`, one ready `bench-file` of 1,048,576 bytes (`perf-bench/load-files/bench-file`) |
| Token target | the same `bench-file` |
| Messaging | 200 sent email messages (no measured route uses them) |
| Notifications | 50 console rows for `bench-console-user` (route unavailable) |
| Usage gauges | 144 `network.requests` samples (route unavailable) |
| Console session | `bench-console-user`, `synthetic-bench-console-secret` (route unavailable) |

Each `record-update`, `storage-upload` and `file-token` request writes a new
`platform_outbox` row. That growth is expected and is reported in §5.

## 4. Exact commands

Validation:

```sh
cd /home/mabza/.t3/projects/fullboard
node --check crates/fullboard/migration/fixtures/load/bench.mjs
node --check crates/fullboard/migration/fixtures/load/load.mjs
node --check crates/fullboard/migration/fixtures/load/seed.mjs
```

Recorded run (state and output under `/tmp`, never committed):

```sh
cd /home/mabza/.t3/projects/fullboard
node crates/fullboard/migration/fixtures/load/bench.mjs \
  --bundle /tmp/opencode/verify-src/crates/fullboard/worker/build-proof \
  --state /tmp/opencode/loadbench/state-final \
  --out /tmp/opencode/loadbench/final \
  --duration-ms 2500 \
  --warmup-ms 2500 \
  --concurrency 1,10,50 \
  --keep-state
```

`--keep-state` was passed only to read the post-run row counts; omit it and the
state directory is deleted. `--prepare-only` reproduces just the migration and
seed step. The runner always starts from a fresh state unless `--reuse-state` is
explicitly passed.

Method: closed-loop clients (each of N workers sends the next request when the
previous one completes), a 2.5 s unmeasured warmup at concurrency 1 per route,
then a 2.5 s measured window per concurrency level. A cell can overrun the
window by one in-flight request; the actual seconds are in `summary.json`
(`seconds`). Percentiles are nearest-rank over successful responses only
(2xx, or 101 for the realtime upgrade); `rps` is attempted requests divided by
the actual measured seconds. Worker CPU is read from `/proc` for every
descendant of the harness process (the workerd runtime), including all its
threads, divided by attempted requests; it excludes the Node client.

## 5. Raw measured table

`RPS` is attempted requests / actual seconds. `Errors` counts network errors and
any non-2xx/non-101 response; every measured cell had 0 errors, so the error
rate is 0.000 % throughout. `CPU/req` is workerd process-tree CPU milliseconds
per attempted request. Cold rows (concurrency 1) include V8/Wasm tier-up; the
concurrency-50 rows are the warm steady state.

| Route | Conc. | Requests | 2xx | Errors | RPS | p50 ms | p95 ms | p99 ms | max ms | CPU/req ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| health | 1 | 128 | 128 | 0 | 47.41 | 8.06 | 33.69 | 317.38 | 695.05 | 4.844 |
| health | 10 | 308 | 308 | 0 | 120.16 | 82.47 | 145.66 | 151.86 | 162.35 | 3.571 |
| health | 50 | 320 | 320 | 0 | 112.46 | 417.61 | 546.26 | 547.91 | 551.08 | 3.063 |
| auth-session (`GET /v1/account`) | 1 | 150 | 150 | 0 | 59.94 | 14.30 | 28.87 | 44.85 | 49.15 | 7.533 |
| auth-session | 10 | 356 | 356 | 0 | 139.23 | 68.82 | 107.06 | 109.03 | 116.84 | 3.848 |
| auth-session | 50 | 441 | 441 | 0 | 148.98 | 272.04 | 464.00 | 471.37 | 478.21 | 3.175 |
| auth-login (`POST /v1/account/sessions/email`) | 1 | 8 | 8 | 0 | 2.81 | 272.80 | 981.56 | 981.56 | 981.56 | 106.250 |
| auth-login | 10 | 10 | 10 | 0 | 2.50 | 3972.45 | 3975.48 | 3975.48 | 3975.48 | 85.000 |
| auth-login | 50 | 50 | 50 | 0 | 5.32 | 9186.36 | 9387.12 | 9387.48 | 9387.48 | 78.600 |
| records-list-small (100 rows) | 1 | 5 | 5 | 0 | 1.94 | 459.99 | 1143.96 | 1143.96 | 1143.96 | 126.000 |
| records-list-small | 10 | 42 | 42 | 0 | 15.67 | 535.31 | 960.46 | 962.83 | 962.83 | 23.810 |
| records-list-small | 50 | 53 | 53 | 0 | 18.57 | 2642.54 | 2651.14 | 2653.34 | 2653.34 | 12.075 |
| records-list-10k (10,000 rows) | 1 | 8 | 8 | 0 | 2.95 | 320.08 | 637.82 | 637.82 | 637.82 | 131.250 |
| records-list-10k | 10 | 43 | 43 | 0 | 12.44 | 797.61 | 1094.30 | 1094.46 | 1094.46 | 38.140 |
| records-list-10k | 50 | 100 | 100 | 0 | 18.50 | 2183.65 | 3188.87 | 3190.12 | 3190.18 | 26.400 |
| record-read | 1 | 7 | 7 | 0 | 2.77 | 392.55 | 493.43 | 493.43 | 493.43 | 122.857 |
| record-read | 10 | 40 | 40 | 0 | 15.33 | 427.77 | 512.70 | 512.71 | 512.71 | 17.500 |
| record-read | 50 | 143 | 143 | 0 | 46.96 | 1085.86 | 1198.83 | 1781.04 | 1781.18 | 9.930 |
| record-update | 1 | 7 | 7 | 0 | 2.73 | 417.77 | 635.16 | 635.16 | 635.16 | 131.429 |
| record-update | 10 | 34 | 34 | 0 | 11.03 | 871.51 | 1117.14 | 1117.17 | 1117.17 | 36.471 |
| record-update | 50 | 50 | 50 | 0 | 16.23 | 2855.50 | 3055.53 | 3055.88 | 3055.88 | 21.000 |
| storage-download (1 MiB) | 1 | 1 | 1 | 0 | 0.11 | 8781.55 | 8781.55 | 8781.55 | 8781.55 | 3690.000 |
| storage-download | 10 | 10 | 10 | 0 | 0.98 | 10125.20 | 10204.32 | 10204.32 | 10204.32 | 571.000 |
| storage-download | 50 | 50 | 50 | 0 | 3.46 | 14306.56 | 14377.94 | 14386.47 | 14386.47 | 162.400 |
| storage-upload (1 MiB multipart) | 1 | 5 | 5 | 0 | 1.78 | 550.30 | 976.53 | 976.53 | 976.53 | 260.000 |
| storage-upload | 10 | 21 | 21 | 0 | 4.88 | 1988.01 | 2317.30 | 2331.52 | 2331.52 | 79.524 |
| storage-upload | 50 | 60 | 60 | 0 | 7.01 | 8463.87 | 8496.43 | 8515.74 | 8515.74 | 67.500 |
| file-token (`POST /v1/tokens/...`) | 1 | 12 | 12 | 0 | 4.09 | 230.34 | 604.07 | 604.07 | 604.07 | 120.833 |
| file-token | 10 | 22 | 22 | 0 | 8.69 | 900.66 | 1560.33 | 1578.42 | 1578.42 | 21.818 |
| file-token | 50 | 50 | 50 | 0 | 18.34 | 2697.88 | 2704.51 | 2704.65 | 2704.65 | 13.200 |
| notifications-list | — | — | — | — | — | — | — | — | — | **not run (HTTP 404)** |
| usage-gauges | — | — | — | — | — | — | — | — | — | **not run (HTTP 404)** |
| realtime handshake (WS) | 1 | 8 | 8 | 0 | 3.07 | 318.93 | 425.86 | 425.86 | 425.86 | 113.750 |
| realtime handshake | 10 | 50 | 50 | 0 | 16.00 | 602.90 | 690.57 | 692.46 | 692.46 | 18.400 |
| realtime handshake | 50 | 100 | 100 | 0 | 25.29 | 1740.60 | 2254.69 | 2263.19 | 2264.00 | 9.500 |

Notes on individual rows:

- `health` at concurrency 1 includes the first measured request at 695 ms; the
  warmup was only 2.5 s and the workerd isolate had just started.
- `storage-download` at concurrency 1 measured a single request: one request
  takes longer than the 2.5 s window, so N=1. The 1 MiB bodies were read in full
  (50 successes × 1,048,576 B = 52,428,800 B in the c=50 cell).
- `realtime` counts an upgrade (101) plus the `connected` frame; bytes are the
  frame length, not a payload.
- `auth-login` warms up from md5 to argon2 on the first success; the measured
  cells verify argon2 on every request.

## 6. What did not run

| Route | Evidence | Reason |
|---|---|---|
| `GET /v1/notifications` | preflight HTTP 404 `general_route_not_found` | The route is registered in the working tree (`src/lib.rs:172`, `src/notifications.rs:71`) but absent from every complete bundle available. No rebuild was allowed. |
| `GET /v1/usage/gauges` | preflight HTTP 404 `general_route_not_found` | Same; source exists at `src/lib.rs:178` and `src/usage.rs:96`. |
| Migration edge case | Earlier prepare at 00:52 applied 127 files and failed `0141_project_metadata_secrets.sql` with `near "DO": syntax error` | The tree was edited during the session: the file was renumbered to `0144_project_metadata_secrets.sql` and the final prepare applied 130/130 migrations with **0 failures**. Recorded as working-tree churn, not a blocker for the recorded run. |
| 20 MB multipart upload | not attempted | Out of scope for this task (1 MiB class measured). |
| MQTT, queue drain, D1 replication, edge timing | not attempted | Not representable in one local workerd process; see `docs/load-run.md` §9. |

The two unavailable routes are the only task items not measured. They were not
reported as passing and no synthetic substitute was used.

## 7. D1 row counts

Counted by opening the state SQLite file before and after each cell. Only
non-zero deltas are shown; the full per-cell matrix is in the generated
`summary.json`.

| Route (successful requests) | Rows added per success | Measured at c=50 |
|---|---|---|
| `record-update` | `platform_outbox` +1 | 50 requests → 50 outbox rows |
| `storage-upload` | `platform_storage_files` +1, `platform_outbox` +1, one 1 MiB R2 object | 60 → 60 files, 60 outbox |
| `file-token` | `platform_file_tokens` +1, `platform_outbox` +1 | 50 → 50 tokens, 50 outbox |
| `auth-login` | `platform_outbox` +1; a session row is inserted but the session-limit policy deletes an older one, so the net session delta is 0 in steady state | 50 → 0 net sessions, 50 outbox |
| `health`, `auth-session`, `records-list-*`, `record-read`, `storage-download`, `realtime` | none | 0 |

Post-run totals (seeded baseline before the measured cells in parentheses):

| Table | Rows |
|---|---:|
| `platform_data_records` | 10,100 (10,100) |
| `platform_storage_files` | 93 (1) |
| `platform_file_tokens` | 94 (0) |
| `platform_outbox` | 364 (0) |
| `platform_sessions` | 11 (2) |
| `platform_event_log` | 178 |
| `platform_usage_events` | 200 |
| `platform_notifications` | 50 (50) |
| `platform_usage_gauges` | 147 (147) |
| `platform_users` / `platform_projects` | 2 / 2 |

The outbox is not drained in the benchmark: no cron or worker runs, so every
mutation's event row stays for inspection. `platform_outbox` reached 180 KB.

## 8. Bottlenecks and hypotheses

Static D1 round-trip counts are from the source; the harness cannot trace D1
because Miniflare exposes no per-request D1 telemetry. "Warm CPU/req" is the
concurrency-50 value from §5, which still includes host contention but is the
best signal available.

| Observation | Measurement | Hypothesis (file:line) |
|---|---|---|
| Login is CPU-bound | 78.6–106.25 ms workerd CPU per successful login; 2.8–5.3 req/s; p95 9.4 s at c=50 | Argon2id with `MEMORY_COST=7168`, `TIME_COST=5`, 1 thread (`src/account/password.rs:15-17`), verified on each request (`src/account/password.rs:107`); the first success also re-hashes the seeded md5 (`src/account/authenticate.rs:556`). 78 ms CPU exceeds a 10 ms Free-plan CPU budget and is the single largest CPU item measured. |
| 1 MiB download is the slowest route | 162.4 ms CPU/MiB warm; 3.46 req/s at c=50; one request alone takes >2.5 s | Two R2 operations per request: `HEAD` to read encryption metadata (`src/storage/files/delivery.rs:56`) then `GET` (`src/storage/files/delivery.rs:169`), plus 2 D1 statements (auth `src/access.rs:540`, file row `src/storage/files.rs:124`). Miniflare stores R2 blobs in SQLite on the same disk as D1, so the local CPU number overstates production R2; the redundant HEAD remains a real round trip when encryption is off. |
| 10k list costs ~2× the small list | 26.4 vs 12.1 ms CPU/req at c=50; p95 3,189 vs 2,651 ms | The default `total` count is computed with `SELECT count(*) ... LIMIT 5000` over the collection (`src/records.rs:651`), while the page itself reads only 25 rows through the `by-ordinal` index (`src/records.rs:88`). The count scans 10,000 index entries instead of 100. |
| Every mutation writes an outbox row | exactly +1 `platform_outbox` per successful update/upload/token; outbox 180 KB after 364 rows | `INSERT INTO platform_outbox` in `src/records/writes.rs:828` (and the corresponding mutation paths for storage/tokens). With one SQLite writer these inserts serialize the write cells: 16–21 req/s at c=50 for update/upload/token regardless of 50 clients. |
| Writes do not scale with clients | record-update 2.73 → 16.23 req/s from c=1 to c=50; upload 1.78 → 7.01; token 4.09 → 18.34 | Single Miniflare D1 database, single writer, and host CPU saturation. The per-request CPU stays high (21–67 ms) rather than dropping as it does for reads. |
| Health has a ~3 ms CPU floor | 3.06 ms CPU/req warm for a static body | Two D1 reads per request: project settings (`src/access.rs:540`) and the key digest/scopes lookup (`src/project/keys.rs:168`). This is the minimum auth cost every route pays; `auth-session` is similar at 3.18 ms. |
| Realtime handshakes are cheap per frame but serialize | 9.5 ms CPU/req warm; 25.3 handshakes/s at c=50 | Each handshake reads project settings (`src/realtime.rs:1238`) and enters the project's `Realtime` Durable Object; one DO instance per project serializes connection setup. No frames are exchanged after `connected`, so this measures setup only. |
| Notifications / usage unknown | 404 | Cannot be attributed to the Worker or the bundle; see §6. Expected D1 shape from source if measured later: notifications total + page (`src/notifications.rs:131`, `:199`), usage gauge snapshot (`src/usage.rs:846`). |

The strongest conclusion that survives the host noise is the CPU ordering:
**1 MiB download (local R2) > login ≫ 10k list > record update > record read ≈
file token ≈ realtime > auth-session ≈ health**. The download figure is the
local Miniflare R2 cost, not a production R2 cost; excluding it, login is the
largest Worker CPU item. Latency and RPS ordering at c=50 is consistent with
that CPU ordering plus write serialization, but should be re-measured on a
quiet host before being quoted as capacity.

## 9. Limits and non-claims

- Loopback HTTP/WebSocket only: no TLS, edge RTT, HTTP/2/3, 524, 413, WAF or
  bot management.
- One workerd process, one SQLite D1 file, one filesystem R2, one in-process
  Durable Object. No D1 read replication, R2 service errors, queue backoff or
  DO placement.
- Client, runtime and state live on the same saturated host. Absolute latency
  and RPS are lower bounds on a quiet machine; they must not be compared with
  the `docs/performance.md` §6.2 envelopes.
- Worker CPU is process-tree CPU time, not billed CPU, and includes workerd
  runtime threads and cold JIT tier-up at low concurrency.
- No Worker code, migration, Cargo file, RFC or existing document was changed.
  Only `bench.mjs` (new harness fixture) and this file were added.

## 10. Reproduction

```sh
cd /home/mabza/.t3/projects/fullboard
node --check crates/fullboard/migration/fixtures/load/bench.mjs
node crates/fullboard/migration/fixtures/load/bench.mjs \
  --bundle /tmp/opencode/verify-src/crates/fullboard/worker/build-proof \
  --state /tmp/opencode/loadbench/state-final \
  --out /tmp/opencode/loadbench/final \
  --duration-ms 2500 --warmup-ms 2500 --concurrency 1,10,50
```

Outputs: `summary.json` (bundle hashes, environment, per-cell latency, CPU and
row deltas), `table.md` (the table above) and `workloads/` (the generated JSONL
inputs). Keep them under `/tmp`; the state directory is 103 MB in this run and
is deleted on exit unless `--keep-state` is passed. `--prepare-only` reproduces just the migration and seed step and writes
`prepare.json` with the migration result and seed counts.