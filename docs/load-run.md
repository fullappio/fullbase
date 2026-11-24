# Local load harness — usage and limits

| | |
|---|---|
| Scope | HTTP load against a locally running Rust Worker candidate; seed helpers; result format |
| Status | Harness implemented and verified with `node --check`, `--dry-run` and a functional 300-request smoke. **The nominal/peak/noisy campaigns are unrun.** See §10 |
| Toolchain | Node 24, `fullboard-migration` `*-sql` importers, Wrangler 4.166, Miniflare/workerd local |
| Files added | `crates/fullboard/migration/fixtures/load/{load.mjs,seed.mjs,profiles.json}` and this document |
| Writing rule | This document and the harness are verification tooling. The Worker, `wrangler.toml`, migrations, scenarios, RFC and existing documents are unchanged |

This harness implements the **measurement subset** of
[`docs/performance.md`](performance.md) that can run over plain HTTP against one
local origin: health, records list, records create, storage download and
messaging list. It is not the full campaign. WebSocket, MQTT, function
execution, 20 MB multipart upload, D1/R2/DO/queue sampling and fault injection
remain in the plan and are listed as external or not implemented in §9.

The numbers it produces are **local regression diagnostics**, not production
SLOs. A local success says nothing about TLS, edge latency, D1 replication, R2
service errors, queue backoff or billed CPU.

---

## 1. Files

| File | Role |
|---|---|
| `crates/fullboard/migration/fixtures/load/load.mjs` | Weighted HTTP load generator, probes, warmup, percentiles, JSONL/Markdown output |
| `crates/fullboard/migration/fixtures/load/seed.mjs` | Deterministic two-tenant JSONL generator, `fullboard-migration *-sql` driver, Wrangler applier, storage uploader |
| `crates/fullboard/migration/fixtures/load/profiles.json` | Route mix, fixed concurrency, tenant shares and diagnostic envelopes for `nominal`, `peak`, `noisy` |
| `docs/load-run.md` | This usage and limits document |

The harness does not boot the Worker. It accepts an origin, so it works with
`wrangler dev`, an ad-hoc Miniflare process, or any local server that exposes the
same routes. No `serve.mjs`, `observe.mjs`, `fault.mjs` or `report.mjs` is added:
those responsibilities remain proposals in `docs/performance.md` §5.4.

---

## 2. Prerequisites

- Node 24 (`node --version`; `node:sqlite` is not needed by this harness, but
  global `fetch`, `FormData`, `Blob` and `AbortSignal.timeout` are).
- A built Worker bundle (`crates/fullboard/worker/build/index.js` and
  `index_bg.wasm`) and the Worker dependencies in
  `crates/fullboard/worker/node_modules`.
- The `fullboard-migration` binary (for `*-sql` generation):
  `cargo +1.99.1 build --locked --offline -p fullboard-migration`.
- A local `.dev.vars` copied from
  `crates/fullboard/worker/.dev.vars.example` if the local Worker requires one.
  Never commit it and never put a real key in it.
- Free disk >= 30 GB before a large seed (`df -h ~`). Do not run two
  `worker-build` processes at once (`docs/migration-status.md`).
- A local D1 state already migrated with
  `wrangler d1 migrations apply --local --persist-to <state>`.
- Synthetic keys only. The default keys are
  `standard_synthetic_perf_load_a` and `standard_synthetic_perf_load_b`; never
  use a real project key or a real bucket.

The harness refuses a non-loopback origin unless `--allow-remote-origin` is
passed. Keep that flag off unless a reviewed staging target is explicitly in
scope.

---

## 3. Seed two tenants

The seed creates two independent tenants, each with:

- one project and one multi-scope synthetic key (health, documents,
  collections, files, buckets, messages);
- one legacy database `load-db` with one collection `items` and one
  `by-ordinal` key index;
- 2,000 records by default (the collection is large enough for list pages and
  offset/order variants);
- 200 sent email messages by default (enough for a list page and pagination);
- one bucket `load-files` with `maximumFileSize` 20,000,000 and 16 objects of
  1 MiB by default, uploaded through the real Storage route.

Default ids: `perf-load-a` and `perf-load-b`. The `noisy` profile sends 80% of
its traffic to `perf-load-a` and 20% to `perf-load-b`, matching the
hot-tenant/small-tenant reduction described in `docs/performance.md` §3.1. Both
tenants receive the same row and file count by default; the noisy profile's
asymmetry is traffic weight, not physical data size. Raise `--records` for a
more realistic hot collection, or treat the default noisy run as a traffic-weight
isolation probe rather than a full 100,000-row hot-tenant reproduction.

### 3.1 Build and migrate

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
```

`worker-build` is the only build step. Do not run it concurrently with another
run.

### 3.2 Generate and apply the fixtures

```sh
cd "$REPO"
cargo +1.99.1 build --locked --offline -p fullboard-migration

node crates/fullboard/migration/fixtures/load/seed.mjs \
  --out "$SEED" \
  --binary target/debug/fullboard-migration \
  --state "$RUN" \
  --apply
```

The script writes `jsonl/*.jsonl`, runs the existing importers
(`projects-sql`, `databases-sql`, `collections-sql`, `records-sql`,
`storage-sql`, `messaging-sql`), then applies the six SQL files with
`wrangler d1 execute --local --persist-to "$RUN"`. The importers remain the
source of truth for the SQL shape; the script does not write SQL itself.

Useful overrides:

```sh
# A closer nominal row count: 10,000 records per tenant (20,000 total).
node crates/fullboard/migration/fixtures/load/seed.mjs \
  --out "$SEED" --records 10000 --messages 500 --files 32 \
  --binary target/debug/fullboard-migration --state "$RUN" --apply

# A hot tenant for the noisy profile: 50,000 records, 64 files of 1 MiB.
node crates/fullboard/migration/fixtures/load/seed.mjs \
  --out "$SEED" --records 50000 --messages 2000 --files 64 \
  --binary target/debug/fullboard-migration --state "$RUN" --apply
```

`--records` applies per tenant. The maximum is 200,000 per tenant. `--files` is
also per tenant; the maximum object size is 20,000,000 B, matching the Worker
upload cap.

Default seed cost: 4,400 D1 rows plus 32 MiB of R2 object data. A 20,000-record
seed (10,000 per tenant) is roughly 20 MB of JSONL and 25 MB of SQL; a
100,000-record seed is roughly 100–150 MB before D1 state growth. Put all of it
under `/tmp`, never under a tracked fixture directory or `docs/`.

### 3.3 Start the candidate on a fixed port

```sh
cd "$REPO/crates/fullboard/worker"
npx wrangler dev --local --persist-to "$RUN" --port 8787 --no-bundle
```

`--no-bundle` uses the already built `build/` output and avoids a second
`worker-build`. If the local Wrangler version still runs the configured build,
use an ad-hoc Miniflare runner instead (the proof headers in
`crates/fullboard/migration/fixtures/*-proof.mjs` show the options) or the
runner already used for the campaign; the harness only needs
`http://127.0.0.1:8787` to answer `/v1/health`, records, storage and messaging.

### 3.4 Upload the storage objects

With the candidate listening:

```sh
cd "$REPO"
node crates/fullboard/migration/fixtures/load/seed.mjs \
  --out "$SEED" --origin http://127.0.0.1:8787 --upload-only
```

Uploads use the real multipart route and are idempotent: a rerun receives the
duplicate-file response, which the script treats as already present. The
manifest records the file ids; the load harness also discovers them through
`GET /v1/storage/buckets/load-files/files` before warmup.

---

## 4. Run the harness

### 4.1 Validate without traffic

```sh
node crates/fullboard/migration/fixtures/load/load.mjs \
  --origin http://127.0.0.1:8787 \
  --profile nominal \
  --manifest /tmp/fullboard-load/seed/seed-manifest.json \
  --dry-run
```

The output is JSON on stdout. It validates the origin (loopback by default),
profile, tenant/key pairs, resource ids, bounds, concurrency, manifest and output
parent, and prints the resolved route mix, tenant shares and thresholds. It sends
**no traffic** and creates no files. Exit code 0 means valid; 1 means one or more
validation errors; 2 means an unexpected configuration failure.

A valid dry run starts like this (trimmed):

```json
{
  "mode": "dry-run",
  "trafficSent": false,
  "valid": true,
  "origin": "http://127.0.0.1:8787",
  "profile": "nominal",
  "tenants": [
    { "project": "perf-load-a", "keyLength": 30, "keyDigest": "5cf35a82bbd0", "files": 16 },
    { "project": "perf-load-b", "keyLength": 30, "keyDigest": "f3fc90f70aa3", "files": 16 }
  ],
  "tenantShares": [0.5, 0.5],
  "bounds": {
    "durationSeconds": 300,
    "iterations": null,
    "warmupSeconds": 30,
    "concurrency": 16,
    "thinkMs": 0,
    "timeoutMs": 30000,
    "seed": 20261124
  },
  "routeMix": [
    { "name": "health", "class": "R", "share": 15, "method": "GET" },
    { "name": "records-list", "class": "R", "share": 35, "method": "GET" },
    { "name": "records-create", "class": "W", "share": 20, "method": "POST" },
    { "name": "storage-download", "class": "D1", "share": 15, "method": "GET" },
    { "name": "messaging-list", "class": "R", "share": 15, "method": "GET" }
  ],
  "thresholds": {
    "latencyMs": {
      "R": { "p95": 80, "p99": 200 },
      "W": { "p95": 120, "p99": 300 },
      "D1": { "p95": 300, "p99": 700 }
    },
    "completedRpsFloor": 55,
    "targetRps": 60,
    "maxServerErrors": 0,
    "errorRateMax": 0.001
  }
}
```

### 4.2 Functional smoke

A short run that exercises every route and proves the probes, writers and report
generator work. It is **not** a profile measurement; use a quiet machine for the
real runs.

```sh
node crates/fullboard/migration/fixtures/load/load.mjs \
  --origin http://127.0.0.1:8787 \
  --manifest /tmp/fullboard-load/seed/seed-manifest.json \
  --profile nominal \
  --iterations 300 \
  --warmup 2 \
  --concurrency 4 \
  --out /tmp/fullboard-load/smoke
```

`--duration` and `--iterations` are both bounds: the measured window stops at
the first one reached. `--warmup` is always time-based and is never counted in
the measured percentiles or error rate; its counters are kept under `warmup` in
`summary.json`.

Before warmup, the harness probes each tenant: health, records list, messaging
list and storage file discovery, plus one create followed by one delete to prove
the write path. Probe requests are not measured and are not written to
`requests.jsonl`. The create/delete pair leaves no record row behind, though its
outbox/audit effects may remain.

### 4.3 Profile runs

```sh
# Nominal: 10 min warmup + 20 min measurement, 16 clients.
node crates/fullboard/migration/fixtures/load/load.mjs \
  --origin http://127.0.0.1:8787 \
  --manifest /tmp/fullboard-load/seed/seed-manifest.json \
  --profile nominal --warmup 600 --duration 1200 --concurrency 16 \
  --out /tmp/fullboard-load/nominal-warm

# Peak: 64 clients.
node crates/fullboard/migration/fixtures/load/load.mjs \
  --origin http://127.0.0.1:8787 \
  --manifest /tmp/fullboard-load/seed/seed-manifest.json \
  --profile peak --warmup 600 --duration 1200 --concurrency 64 \
  --out /tmp/fullboard-load/peak-warm

# Noisy: 80% of traffic to perf-load-a, 20% to perf-load-b.
node crates/fullboard/migration/fixtures/load/load.mjs \
  --origin http://127.0.0.1:8787 \
  --manifest /tmp/fullboard-load/seed/seed-manifest.json \
  --profile noisy --warmup 600 --duration 1200 --concurrency 48 \
  --out /tmp/fullboard-load/noisy-warm
```

The concurrency is **closed-loop**: each of the fixed clients sends the next
request when the previous one completes. The profile's `targetRps` is a
reference point, not an open-loop rate limiter. If the completed floor is missed
because the harness event loop is saturated, the verdict is `harness-limited`
and the run must not be reported as a Worker failure (`docs/performance.md`
§6.2).

The default run uses both seeded tenants. A single `--project/--key` or a custom
`--tenant` set with a different count than the profile's `tenantShares` is
allowed; the harness falls back to equal shares and reports a warning in the dry
run and in the report.

---

## 5. Profiles

All values are in `profiles.json`; `--profile` selects one and CLI flags can
override `--duration`, `--warmup`, `--concurrency` and the resources.

| Profile | Target RPS | Fixed clients | Default warmup + measure | Completed floor | Error-rate max | Tenant shares (A/B) |
|---|---:|---:|---|---:|---:|---|
| `nominal` | 60 | 16 | 30 s + 300 s | 55 req/s | 0.1% | 50/50 |
| `peak` | 400 | 64 | 30 s + 300 s | 360 req/s | 0.5% | 50/50 |
| `noisy` | 200 | 48 | 30 s + 300 s | 180 req/s | 1% | 80/20 |

Route mix, as percentages of HTTP requests:

| Route | Class | Nominal | Peak | Noisy |
|---|---|---:|---:|---:|
| `GET /v1/health` | R | 15 | 8 | 5 |
| `GET .../documents` (list) | R | 35 | 40 | 30 |
| `POST .../documents` (create) | W | 20 | 25 | 35 |
| `GET .../files/:id/download` | D1 | 15 | 17 | 20 |
| `GET /v1/messaging/messages` | R | 15 | 10 | 10 |

Local diagnostic envelopes from `docs/performance.md` §6.2:

| Class | Nominal p95 / p99 | Peak p95 / p99 | Noisy p95 / p99 |
|---|---:|---:|---:|
| R (health, list, messaging list) | 80 / 200 ms | 200 / 500 ms | 250 / 600 ms |
| W (record create) | 120 / 300 ms | 300 / 800 ms | 500 / 1,200 ms |
| D1 (1 MiB storage download) | 300 / 700 ms | 600 / 1,500 ms | 800 / 2,000 ms |

The D1 envelope assumes the default 1 MiB objects. If `--file-size` is changed,
keep the result as an indicative comparison instead of applying the envelope
literally.

The hard-gate checks applied by the harness are: no 5xx, an error rate below the
profile maximum, the completed-RPS floor, and the p95/p99 envelopes. Client 4xx
responses are reported separately as a likely seed/scope problem and are not
counted in the error-rate formula (5xx + 429 + network / attempted). The plan's
other hard gates — zero lost writes, zero duplicate effects, zero cross-tenant
reads, queue drain, D1 integrity — need the evidence queries in
`docs/performance.md` §6.1 and are not implemented here.

---

## 6. Output

Each real run writes to `--out` (default
`load-results/<timestamp>-<profile>`):

| File | Content |
|---|---|
| `run.json` | Origin, profile, bounds, resources, route mix, thresholds, tenant key digests (never keys), Node/platform/CPU info |
| `summary.json` | Per-route, per-class and per-tenant counts, percentiles, throughput, error classes, status distribution, warmup, event-loop delay and verdict |
| `requests.jsonl` | One line per measured request: `run`, `seq`, `phase`, `perfId`, `recordId` (only for creates), `tenant`, `route`, `class`, `method`, `path`, `status`, `outcome`, `ms`, `bytes`, `errorType`, `at` |
| `report.md` | Generated human report with the envelope table, throughput, latency, tenant isolation view and limits |

`requests.jsonl` does **not** contain `x-appwrite-key`, cookies, JWTs or request
bodies. Paths contain only the seeded resource ids and query strings. Keep the
output under `/tmp`: at 400 RPS for 20 min it is roughly 480,000 lines and
100–200 MB, plus the D1 state growth from record creates.

`perfId` is the value sent in the `x-perf-id` header. `recordId` is the
`documentId` sent by a create, so a 2xx create can be matched to the persisted
`platform_data_records` row and its outbox event without logging the body.

The harness does not produce `d1-before.json`, `d1-after.json`,
`queue-samples.jsonl`, `r2-manifest.json` or `do-state.json` from
`docs/performance.md` §5.7. Those are separate observer/fault artifacts and are
not part of this implementation.

Percentiles are nearest-rank over **successful 2xx responses only**, per route,
per class and per tenant. `completedRps` uses all responses received (including
4xx/5xx) divided by the actual measured seconds. `errorRate` is
`(5xx + 429 + network) / attempted`; timeouts are included in `network` and also
counted separately. `bytes` counts successful response bodies (the download
class reads the stream so the last-byte latency is measured).

---

## 7. Interpreting a result

| Verdict / exit | Meaning |
|---|---|
| `pass` (0) | Every diagnostic check for this profile and mix is inside its local envelope |
| `fail` (1) | At least one check missed; inspect the per-route and per-tenant tables before blaming the Worker |
| configuration/run error (2) | Probe, seed, auth, manifest, storage-file discovery or output failed; no usable measurement |
| `harness-limited` (3) | The completed-RPS floor was missed while the Node event loop p95 was >= 50 ms; rerun with more generator processes or fewer clients, do not relax the gate |

A 4xx is almost always a seed/scope mismatch (missing collection, bucket, file or
scope). A 5xx is a hard-gate failure; do not treat it as a retry. A
`harness-limited` run is not evidence that the Worker passed or failed.

Before comparing two runs, confirm:

- the same seed digest and the same state directory (warm runs reuse the cold
  state; never reseed for a warm comparison);
- the same bundle SHA-256, Node version, concurrency and warmup;
- no other load generator, `worker-build`, proof suite or migration is running;
- `df -h ~` still has room and the state did not grow into a different disk
  regime.

The machine must be quiet. A shared 16 GB Mac mini or a host with other agents
compiling is not a valid load generator; the smoke in §10 was run under such a
load and its latency numbers must not be used.

---

## 8. Scale and cost

| Seed | Records total | Messages total | Files/tenant | Object data | Approx. JSONL + SQL |
|---|---:|---:|---:|---:|---:|
| Default | 4,000 | 400 | 16 | 32 MiB | ~5 MB |
| Nominal-ish (`--records 10000 --files 32`) | 20,000 | 1,000 | 32 | 64 MiB | ~25 MB |
| Peak/noisy-ish (`--records 50000 --files 64`) | 100,000 | 4,000 | 64 | 128 MiB | ~120 MB |
| Maximum per tenant (`--records 200000`) | 400,000 | 200,000 | up to 1,000 | up to ~39 GiB at 20 MB/file | ~400 MB–1 GB |

The caps are per tenant: 200,000 records, 100,000 messages, 1,000 files and
20,000,000 B per file. The maximum row is shown to bound the controls, not as a
recommended run; a 1,000 × 20 MB object seed would dominate disk and upload time
long before D1 does. Object data is `files × file-size × 2 tenants`; D1 state,
WAL files and generated SQL are additional. The default is deliberately modest;
raise `--records` for the row-count question and keep the run directory under
`/tmp`. Delete the state and seed directories after the run; never commit
generated SQL or logs.

The seed's record ids are deterministic (`seed-item-000001` …), so re-running
the importer upserts rather than doubles rows. Record creates during the load
run use `load-<run-token>-m-<seq>` ids and are not deleted; use a fresh state
for each cold run and a reused state only for the matching warm run.

---

## 9. What remains external

These cannot be proven by loopback HTTP and must be recorded as **blocked**, not
as passing:

| Scenario | Why the harness cannot prove it |
|---|---|
| Edge RTT, TLS, HTTP/2/3, 524, per-plan 413 | No Cloudflare edge or zone; loopback has no TLS or PoP |
| D1 read replication, bookmarks and primary failover | Local D1 is one SQLite file |
| R2 production 5xx/429 and same-key rate limiting | Local R2 is a filesystem; the Worker uses the native binding, not `outboundService` |
| Queue retry, backoff, retention and DLQ | Miniflare retries in-process; no platform backoff/DLQ observation |
| Durable Object placement, overload, hibernation and 70–140 s eviction | One local process cannot reproduce the edge scheduler |
| Spectrum MQTT on 8883 with TLS | Not Spectrum; no MQTT workload in this harness |
| Cloudflare Access, custom hostnames, certificate issuance | Account/zone features |
| Browser Rendering, email/SMS/OAuth/VCS/push delivery | External providers or account services |
| Billed CPU and isolate memory | Local wall time is not billed CPU; one workerd process is not the edge |
| Multi-colo fan-out and cross-tenant noisy neighbour at the edge | One local process, one D1 file, one machine |
| WAF, abuse rate limits, bot management | Not present locally |

The local substitutes still prove route reachability, seed/key scopes, error
mapping, storage upload/download state and report generation. They do not prove
platform timing or availability. The full blocked list and the SLO proposals
remain in `docs/performance.md` §6.4 and `docs/operations.md` §2.1.

Not implemented in this harness (also not proven):

- WebSocket connect/event latency, presence and MQTT;
- function execution, cold starts and deployment uploads;
- 20 MB multipart upload and download classes (`U1/U20/D20`);
- D1/R2/DO/queue sampling, fault injection, restart/recovery scenarios;
- the six-tenant peak shape: this harness reduces the campaign to two tenants,
  with the noisy profile sending 80% to tenant A.

---

## 10. Current verification status

**Harness status: implemented; campaign unrun.**

The following was executed on 2026-11-24 while writing this document, with the
working tree under active use by other agents:

| Check | Result |
|---|---|
| `node --check crates/fullboard/migration/fixtures/load/load.mjs` | pass |
| `node --check crates/fullboard/migration/fixtures/load/seed.mjs` | pass |
| `load.mjs --dry-run` with the default two tenants | pass, `"valid": true`, no traffic |
| `seed.mjs --records 20 --messages 10 --files 2 --file-size 65536 --binary ...` | pass; all six importers accepted the JSONL and emitted SQL |
| Functional smoke: 300 iterations, 4 clients, 2 s warmup, temporary local Miniflare state | 300/300 2xx, 0.000% error rate, every route exercised, `requests.jsonl`/`summary.json`/`report.md` written |

The smoke measured 26.16 req/s and p95 R/W/D1 of 465/502/626 ms on a host with
load average around 60 (other agents compiling and running proofs). Those numbers
are **not** a profile result and must not be compared with the envelopes; they
only prove the harness probes, uploads, writers and report generator work. The
`nominal`, `peak` and `noisy` campaign rows are **unrun** because there was no
quiet, stable candidate on this machine and no promoted staging origin.

To turn the campaign from unrun into measured, follow §3–§4 on a quiet machine,
one run per state directory, and record the bundle SHA-256, seed digest, Node
version, warmup and measured window next to the result.

---

## 11. Non-goals

- No Worker, `wrangler.toml`, migration, scenario or RFC change.
- No PHP reference comparison.
- No production load test or remote run by default.
- No tuning of D1 indexes or Worker code as part of a load run.
- No claim that a local `pass` is a production SLO or that a local `fail` is a
  platform regression until the quiet-machine and harness-limited checks in §7
  are satisfied.