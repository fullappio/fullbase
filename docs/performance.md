# Local performance and resilience test plan — Rust/Cloudflare port

| | |
|---|---|
| Scope | The Rust Worker in `crates/fullboard/worker`, its local Wrangler/Miniflare state and the `fullboard-migration` proof tools |
| Status | **Plan only.** No command in this document was executed for this document, and no result is claimed |
| Snapshot | Working tree at 2026-11-24, HEAD `b3bee21fba`, under active edit |
| Target configuration | `crates/fullboard/worker/wrangler.toml` (local names, placeholder D1 id, no ingress) |
| Toolchain assumed | Rust 1.99.1, worker-build 0.8.7, Wrangler 4.166.0 (`crates/fullboard/worker/package.json:5`), Miniflare 5.20261119.0-beta, Node 24 |
| Writing rule | This document adds one file. It changes no code, config, scenario, RFC or existing document |

This plan defines **local acceptance gates**, not production SLOs. Local
workerd/Miniflare numbers do not predict Cloudflare edge latency, D1
replication, Durable Object placement, Queues backoff, or billed CPU time.
Scenarios that need the real edge are marked **blocked** in §6.4; they must not
be reported as passing because a local substitute succeeded. The production SLO
proposals already in [`docs/operations.md`](operations.md) §2.1 remain the
reference for remote targets.

---

## 0. Reading rules

- **Hard gate** — a correctness invariant. A failure blocks the candidate.
- **Diagnostic envelope** — a local latency/throughput budget used to compare
  profiles and catch regressions. It is not a platform guarantee and must not be
  copied into a customer SLO.
- **Blocked** — the scenario cannot be proven with local workerd/Miniflare and
  needs the real edge, a real Cloudflare account, or an external provider.
- **Partial** — the local run proves the application path, but not the platform
  behaviour that makes the path hard in production.

The measurement unit is the **client-observed request** (harness start to last
response byte), plus database and object-store state sampled outside the request
path. The Worker does not emit a request id or a trace correlation, so the
harness supplies its own `x-perf-id`, records it beside every result, and
matches it to D1 rows by the application id returned in the response
(`docs/operations.md` §7.6).

The sizing and cost estimates that motivate these profiles live in
[`docs/capacity.md`](capacity.md). They are estimates, not measurements; this
document is the test plan that would confirm or refute them.

---

## 1. System under test

### 1.1 Bindings and local names

The tracked configuration is local-only: all resources carry a `-local` name,
the D1 id is a placeholder, and there is no route or custom domain
(`crates/fullboard/worker/wrangler.toml:1-74`; [`docs/deployment.md`](deployment.md)
§1 and §16).

| Binding | Type | Local resource | Code use |
|---|---|---|---|
| `PLATFORM` | D1 | `fullboard-platform-local` | every authenticated request, all catalog/data/ledger tables |
| `FILES` | R2 | `fullboard-files-local` | Storage objects, avatars fallback |
| `FUNCTIONS` | R2 | `fullboard-functions-local` | function execution input, bundles |
| `SITES` | R2 | `fullboard-sites-local` | static site assets |
| `BUILDS` | R2 | `fullboard-builds-local` | build archives and artifacts |
| `AVATARS` | R2 | `fullboard-avatars-local` | generated/uploaded avatars |
| `COMPUTE_LOADER` | Worker Loader | local dynamic worker | function/site execution |
| `AUTH_EMAIL` | Send Email | local email binding | transactional mail |
| `EVENTS` | Queue producer/consumer | `fullboard-events-local` | outbox, builds, function wakes, messaging plans |
| `REALTIME` | Durable Object | `Realtime` | one object per project |
| `MQTT` | Durable Object | `MqttBroker` | 16 code-derived shards |
| Cron | Trigger | `* * * * *` | ~45 maintenance tasks per tick |

Binding declarations: `crates/fullboard/worker/wrangler.toml:16-74`. Binding
use: `crates/fullboard/worker/src/lib.rs:73-118` and the dispatch chain at
`crates/fullboard/worker/src/lib.rs:121-300`.

### 1.2 Request path and write amplification

Every REST request performs authentication against D1 before the route runs:

1. one `platform_projects` read for REST/GraphQL/account/service flags
   (`crates/fullboard/worker/src/access.rs:318-328`);
2. one project-key read, or one session/user read for a session cookie
   (`crates/fullboard/worker/src/access.rs:334-380`,
   `crates/fullboard/worker/src/session.rs:85-98`);
3. optional key `accessedAt` tracking write (`crates/fullboard/worker/src/access.rs:358-360`).

After a successful `POST`, `PUT`, `PATCH` or `DELETE`, the Worker schedules a
`waitUntil()` block that may enqueue up to **100 pending outbox events for the
project** and, for GraphQL or messaging message writes, due messaging plans
(`crates/fullboard/worker/src/lib.rs:102-117`;
`crates/fullboard/worker/src/events.rs:264-282`). This is the main write
amplification path: one client write can become one D1 write, one queue batch
and up to 100 queue messages. The cron tick is the fallback, not the primary
publisher.

Record writes use one D1 `batch()` containing a guard/check statement, the row
write and the outbox insert, plus relation/nested statements when applicable
(`crates/fullboard/worker/src/records/writes.rs:755-839`). D1 `batch()` is
transactional: a failure aborts or rolls back the sequence
([D1 `batch()`](https://developers.cloudflare.com/d1/worker-api/d1-database/#batch)).
This is why the restart scenario in §7.1 can assert all-or-nothing rows.

### 1.3 Existing local proof and latency helpers

Reuse these instead of inventing a second emulator:

| Helper | What it gives the harness |
|---|---|
| `crates/fullboard/migration/src/local_wrangler.rs` | local Wrangler runner with `--local --persist-to` |
| `crates/fullboard/migration/src/loopback_http.rs` | loopback fixture HTTP server |
| `crates/fullboard/migration/src/parity_http.rs:178-195,757-760` | `DurationCheck` for business timestamps; **not** request latency |
| `crates/fullboard/migration/src/parity_realtime.rs:309-330` | timeout-bounded WebSocket receive |
| `crates/fullboard/migration/fixtures/health-proof.mjs` | boots Miniflare with D1/R2/queue/DO and seeds a tenant (`getD1Database`, `dispatchFetch`) |
| `crates/fullboard/migration/fixtures/compute-execution-proof.mjs` | `workerLoaders: { COMPUTE_LOADER: {} }`, migration replayer `sqlStatements` |
| `crates/fullboard/migration/fixtures/realtime-edges-proof.mjs` | WebSocket limits: 120 messages/min, guest cap, frame handling |
| `crates/fullboard/migration/fixtures/messaging-dispatch-proof.mjs` | queue consumer + messaging dispatch + WebSocket collection |
| `crates/fullboard/migration/fixtures/storage-acl-proof.mjs` | storage upload/download and ACL proof with Miniflare R2 |
| `crates/fullboard/migration/fixtures/operations-proof.mjs` | exercises `queue-count-*`, `queue-retry`, `maintenance`, `stats-resources` |
| `docs/operations.md` §2.1, §5, §6 | proposed SLOs, queue retry/DLQ status, DO recovery |

The `DurationCheck` in `parity_http.rs` verifies a timestamp difference inside a
response (for example token lifetimes). It is deliberately not a latency
assertion. Do not reuse it as a p95 measurement.

---

## 2. Platform limits that bound the campaign

These are the limits a local result must be interpreted against. Values are the
Cloudflare-published limits at the snapshot date; the local emulator does not
enforce all of them.

### 2.1 Workers

| Limit | Value | Consequence for this plan |
|---|---|---|
| CPU per HTTP request | 10 ms Free / 5 min Paid, default 30 s | Argon2/bcrypt login, image preview and JSON parsing are CPU-heavy; local wall time is not billed CPU |
| Memory per isolate | 128 MB | 20 MB upload buffering plus multipart/form parsing and image transforms share this budget |
| Subrequests per invocation | 50 Free / 10,000 Paid | D1, R2, Queue and DO calls all count; a request fanning out to 100 queue messages still counts as one `sendBatch` call |
| Simultaneous outgoing connections | 6 per invocation | parallel R2/D1/queue fan-out must stay under six waiting-for-headers connections |
| Request body | 100 MB Free/Pro, 200 MB Business, up to 5 GB Enterprise | the Worker's own single-upload cap is lower (20,000,000 B) |
| Worker size / startup | 64 MiB uncompressed / 1 s startup | the tracked bundle is ~17.7 MB raw and ~5.7 MiB gzip (`docs/deployment.md` §3); the deployment audit's 3 MiB/10 MiB figures predate the current limits page, so re-check the plan requirement at deploy time |
| HTTP duration | no hard limit while connected | a client that disconnects can cancel in-flight work unless passed to `waitUntil()`; `waitUntil()` adds up to 30 s |
| Cron / queue consumer / DO alarm | 15 min wall time | the single cron tick has ~45 tasks and must finish inside 15 min |

Source: [Workers limits](https://developers.cloudflare.com/workers/platform/limits/).

### 2.2 D1

| Limit | Value | Consequence for this plan |
|---|---|---|
| Database size | 10 GB Paid / 500 MB Free | one shared `PLATFORM` database holds every tenant's data and ledgers |
| Queries per Worker invocation | 1,000 Paid / 50 Free | the Worker is far below this; the binding constraint is database throughput, not the per-request count |
| SQL statement length | 100,000 B | large list queries and generated catalog SQL must stay under it |
| Bound parameters | 100 per query | bulk operations must stay under the bind limit |
| Row / string / BLOB size | 2,000,000 B | the record writer rejects a payload approaching this (`crates/fullboard/worker/src/records/writes.rs:720-730`) |
| Query duration | 30 s | a pathological list/filter query can occupy the single-threaded database for 30 s |
| Query result size | 50 MB (from 2026-11-04) | large list pages and export queries can fail |
| Columns / select terms | 100 / 5 | advanced relation projection is bounded |
| Concurrency | one database is single-threaded; queries are processed one at a time | **all tenants share one head-of-line queue**; this is the dominant risk in §8 |

Source: [D1 limits](https://developers.cloudflare.com/d1/platform/limits/). The
same page states that throughput is approximately `1 / query duration` and that
`batch()` is the way to avoid per-request overhead.

### 2.3 R2

| Limit | Value | Consequence for this plan |
|---|---|---|
| Object size | 5 TiB (single upload 5 GiB; multipart 4.995 TiB) | the Worker's 20 MB single-upload cap, not R2, is the local limit |
| Object key / metadata | 1,024 B / 8,192 B | generated keys and custom metadata must stay under |
| Concurrent writes to one key | 1 per second, then 429 | concurrent retries of the same object must not hammer the key |
| Bucket management | 50 ops/s | setup/teardown, not request load |
| Consistency | strong read-after-write, delete and list for Worker API bindings | a successful `put` is immediately readable; a failed/ambiguous put is the hard case |

Source: [R2 limits](https://developers.cloudflare.com/r2/platform/limits/) and
[R2 consistency](https://developers.cloudflare.com/r2/reference/consistency/).
The Worker upload path is a D1 reservation, an R2 `put`, a re-authentication
read, then a D1 `ready` update (`crates/fullboard/worker/src/storage/files/upload.rs:255-342`),
so a crash between R2 and D1 is an expected failure mode, not an edge case.

### 2.4 Durable Objects

| Limit | Value | Consequence for this plan |
|---|---|---|
| Requests per object | soft 1,000/s | one hot project's `Realtime` object is the bottleneck; 16 MQTT shards spread MQTT load |
| Storage per object | 10 GB SQLite-backed | per-project socket/subscription state is small, but cursor/state growth must be watched |
| Row / key+value | 8 MB | subscription arrays and presence payloads must stay bounded |
| WebSocket message | 32 MiB | the application caps inbound frames at 512,000 B (`crates/fullboard/worker/src/realtime.rs:30`) |
| CPU per request/message | 30 s default, configurable to 5 min | re-auth per event and event projection are the CPU-heavy paths |
| Hibernation | after ~10 s idle when eligible | in-memory state is discarded; storage survives; WebSockets stay connected under Hibernation API |
| Eviction | ~70-140 s idle, or runtime shutdown | sockets are terminated; clients must reconnect and re-subscribe |
| Sockets per object | application cap 2,048 per project; 128 guests/address; 32/user (`crates/fullboard/worker/src/realtime.rs:31,1240-1248`) | plan the WS mix below these caps |

Sources: [Durable Objects limits](https://developers.cloudflare.com/durable-objects/platform/limits/)
and [Durable Object lifecycle](https://developers.cloudflare.com/durable-objects/concepts/durable-object-lifecycle/).

### 2.5 Queues and Cron

| Limit | Value | Consequence for this plan |
|---|---|---|
| Message size | 128 KB | function inputs and messaging payloads must stay below; the code puts large function input in R2, not the message |
| Consumer batch | configured 20 messages / 5 s (`wrangler.toml:55-58`); platform max 100 / 60 s | a batch of 20 each doing a D1 batch stays inside the subrequest budget |
| Throughput | 5,000 msg/s per queue | a write that fans out 100 events consumes 100 of that budget |
| Retries | platform max 100; **no `max_retries` and no DLQ configured** | default retry policy applies, then the message is dropped; recovery is the D1 outbox/cron |
| Retention | up to 14 days (Free 24 h) | a long consumer outage can exceed retention |
| Backlog | 25 GB per queue | a poison consumer can fill the queue |
| Consumer duration | 15 min | the consumer must finish or be retried |
| Cron | every minute; ~45 tasks; 15 min wall time | maintenance competes with request traffic for the same D1 database |

Sources: [Queues limits](https://developers.cloudflare.com/queues/platform/limits/),
[Queues delivery guarantees](https://developers.cloudflare.com/queues/reference/delivery-guarantees/),
`docs/deployment.md` §5 and §10, `docs/operations.md` §5.

### 2.6 Code-imposed limits

| Limit | Value | Code |
|---|---|---|
| Single Storage upload | 20,000,000 B | `crates/fullboard/worker/src/storage/files/upload.rs:25-26` |
| Storage reservation | 15 min | `crates/fullboard/worker/src/storage/files/upload.rs:25` |
| Image preview source | 20,000,000 B; 50,000 px; 32 MiB pixel budget | `crates/fullboard/worker/src/storage/files/preview.rs:75-79` |
| List total | 5,000 rows scanned for `total` | `crates/fullboard/worker/src/catalog_page.rs:93-99` |
| Database batch | `_APP_LIMIT_DATABASE_BATCH`, default 100 | `crates/fullboard/worker/src/records/writes/bulk.rs:610` |
| GraphQL batch | default 10, capped 100 | `crates/fullboard/worker/src/graphql/schema.rs:105` |
| Realtime frame | 512,000 B | `crates/fullboard/worker/src/realtime.rs:30` |
| Realtime messages | 120/min per socket | `crates/fullboard/worker/src/realtime.rs:291` |
| Realtime project sockets | 2,048 | `crates/fullboard/worker/src/realtime.rs:31,384` |
| MQTT shards / connections | 16 shards; 2,048 sockets/shard; 32 connections/identity | `crates/fullboard/worker/src/mqtt.rs:26,95,105-114`; `crates/fullboard/worker/src/mqtt/auth.rs:95` |
| MQTT filters | 100/socket | `crates/fullboard/worker/src/mqtt.rs:284` |
| Messaging wakes per cron | 32 due + 32 plans + 32 native | `crates/fullboard/worker/src/messaging/dispatch.rs:37-110` |
| Function jobs per cron | 32 | `crates/fullboard/worker/src/project/function_executions/jobs.rs:120-175` |
| Outbox publish | 100 per project per write, 100 per cron | `crates/fullboard/worker/src/events.rs:254-282` |

---

## 3. Representative local profiles

Three profiles run against the same seeded image and the same route table. Each
uses isolated tenants and keys so a noisy tenant cannot accidentally borrow
another tenant's credentials.

### 3.1 Tenant and data shape

| Profile | Tenants | Users | Databases / collections | Records | Files | WS | MQTT |
|---|---:|---:|---|---:|---:|---:|---:|
| **Nominal** | 4 | 400 total | 4 DBs, 16 collections | 40,000 | 2,000 | 150 | 50 |
| **Peak** | 6 | 6,000 total | 6 DBs, 60 collections | 120,000 | 12,000 | 2,000 | 500 |
| **Noisy tenant** | 6 | 5,000 in noisy + 250 small | noisy: 1 DB, 1 hot collection + 4 cold; small: 1 DB, 4 collections | noisy 100,000; small 5,000 | noisy 20,000; small 500 | 1,500 noisy + 500 small | 200 noisy |

Tenant ids use a deterministic prefix (`perf-nominal-a`, `perf-peak-a`,
`perf-noisy`, `perf-noisy-small-1` …) so results can be compared across runs.
Each tenant has:

- one standard project key with all read/write scopes for setup and load;
- one read-only key (`documents.read`/`rows.read`, `files.read`,
  `messages.read`, `executions.read`) for read paths;
- 1–5 users with precomputed password hashes from the `users-sql` fixture path;
- one bucket with a 20,000,000 B `maximumFileSize`;
- one function and one deployment (JavaScript bundle) for execution load;
- one topic with subscribers and one local `appwrite` push provider. Do not use
  SMTP/SMS/FCM/APNs; their delivery is external.

The **noisy tenant** is deliberately asymmetric: one hot collection with
100,000 records, one unindexed sort attribute used by a share of list requests,
20 MB uploads, and 80% of the profile's write traffic. The other five tenants are
small and latency-sensitive; their p95 is the isolation gate.

### 3.2 Domain request mix

Percentages are shares of HTTP requests. WebSocket connections are additional
concurrency, not part of the HTTP percentage. Sub-shares are weights inside a
domain and are not required to add to exactly 100 after rounding.

| Domain | Nominal | Peak | Noisy | Representative calls |
|---|---:|---:|---:|---|
| Auth | 15% | 12% | 5% | login, register, session read, prefs update |
| Records | 48% | 54% | 67% | list, get, create, update, delete, query |
| Storage | 10% | 12% | 15% | bucket/file list, metadata, 1 MiB upload/download, 20 MiB multipart |
| Messaging | 10% | 10% | 5% | message create/list, topic/subscriber |
| Realtime | 12% | 7% | 5% | connect/reconnect, subscribe/unsubscribe, presence |
| Functions | 5% | 5% | 3% | execution create/list/get, deployment upload |

Sub-mix:

| Domain | Sub-operation | Nominal | Peak | Noisy |
|---|---|---:|---:|---:|
| Auth | login | 40 | 45 | 60 |
| Auth | register | 10 | 5 | 0 |
| Auth | session read | 40 | 40 | 20 |
| Auth | prefs/update | 10 | 10 | 20 |
| Records | list | 55 | 60 | 45 |
| Records | get | 20 | 20 | 15 |
| Records | create | 15 | 12 | 25 |
| Records | update | 7 | 6 | 10 |
| Records | delete | 3 | 2 | 5 |
| Storage | list/metadata | 70 | 70 | 80 |
| Storage | 1 MiB upload | 15 | 15 | 10 |
| Storage | 1 MiB download | 13 | 13 | 8 |
| Storage | 20 MiB multipart | 2 | 2 | 2 |
| Messaging | create message | 40 | 40 | 50 |
| Messaging | list messages | 40 | 40 | 30 |
| Messaging | topics/subscribers | 20 | 20 | 20 |
| Realtime | connect/reconnect | 50 | 40 | 50 |
| Realtime | subscribe/unsubscribe | 30 | 30 | 25 |
| Realtime | presence | 20 | 30 | 25 |
| Functions | create execution | 25 | 25 | 30 |
| Functions | list/get execution | 60 | 60 | 50 |
| Functions | deployment upload | 15 | 15 | 20 |

Only 25–30% of function-family calls create an execution. The resulting
execution rates are 45/min nominal, 300/min peak and 90/min noisy. The remaining
function calls exercise D1 list/get paths, which are cheaper and keep the queue
from being the only measured path.

### 3.3 Load schedule

| Profile | HTTP offered | WS | MQTT | Messages/min | Function exec/min | Storage bytes/min | Warmup + measure |
|---|---:|---:|---:|---:|---:|---:|---|
| **Nominal** | 60 RPS | 150 | 50 | 30 | 45 | 60 MB | 10 min + 20 min |
| **Peak** | 400 RPS | 2,000 | 500 | 300 | 300 | 600 MB | 10 min + 20 min |
| **Noisy tenant** | 200 RPS (160 noisy + 40 small) | 2,000 total | 200 | 120 | 90 | 1,000 MB | 10 min + 20 min |

Ramp linearly over the first 60 s of warmup, then hold. Do not run peak on the
same state as nominal: list caches, D1 pages, DO alarms and queue ledgers would
carry over and hide cold costs.

### 3.4 What each profile is meant to prove

| Profile | Primary question | Secondary questions |
|---|---|---|
| Nominal | Does a realistic mixed tenant stay inside the local envelope with no correctness loss? | Are auth, records, storage, messaging, realtime and functions all exercised under one load? Does the outbox drain? |
| Peak | Where does the shared D1 queue saturate first? | Does the queue consumer keep up? Do 2,000 sockets stay under the per-project cap? Does function execution starve REST? |
| Noisy tenant | Does one tenant's hot collection and 20 MB uploads degrade the other tenants? | Is there cross-tenant head-of-line blocking? Does the outbox amplify a write storm? Do small tenants stay inside their isolation gate? |

### 3.5 Cold and warm runs

- **Cold** — delete the state directory, apply migrations, seed, boot a fresh
  Miniflare process, then start load immediately. Measure the first 60 s
  separately (first request, first 20 requests, p95) and the full run. The list
  cache is empty, D1 pages are cold, DO state is inactive and the Worker isolate
  is new.
- **Warm** — boot and seed, then run 10 min at 25% of the profile rate before
  the measurement window. The list cache is populated for the hot queries, D1
  pages are resident, DO alarms have fired, and the isolate is warm. Use the
  same seed digest as the cold run.
- Local Miniflare cold start is **not** a Cloudflare cold start. It starts one
  workerd isolate on the local machine; the edge starts isolates per location and
  may reuse or evict them for reasons the local process cannot reproduce.

---

## 4. Route-to-resource map

The map below ties each profile's traffic to the actual module and to the
resource operations it triggers. D1 round-trip counts are typical, not
instrumented; they are derived from the code paths cited. Every authenticated
request starts with the project and credential reads in §1.2 and is not repeated
in each row.

### 4.1 Auth

| Route | Module | D1 | R2 / DO / Queue | Notes |
|---|---|---|---|---|
| `POST /v1/account` | `account.rs`, `account/authenticate.rs` | policy read; duplicate/count read; batch: user insert, session insert, outbox/audit insert | Queue after 2xx (`waitUntil`); no R2/DO | password hashing is CPU-heavy; user quota is checked inside the insert (`crates/fullboard/worker/src/account/authenticate.rs:390-440`) |
| `POST /v1/account/sessions`, `/sessions/email` | same | policy read; user read; attempt/reservation; batch: session insert, credential upgrade, audit/outbox | Queue after 2xx | the session cookie is the response contract; concurrent login may consume a reservation and conflict (`crates/fullboard/worker/src/account/authenticate.rs:300-370`) |
| `POST /v1/account/sessions/anonymous` | same | policy read; user insert; session insert; outbox | Queue after 2xx | console project refuses anonymous |
| `GET /v1/account`, `/prefs` | `account.rs` | session/user read only (after the access read) | none | cheap read used as the auth heartbeat in load |
| `PATCH /v1/account/prefs`, `/name`, `/email`, `/phone`, `/password` | `account/contact.rs`, `account/password_change.rs` | re-read session/profile/policy; batch update + audit/outbox | Queue after 2xx | password/email changes can revoke tokens; do not mix them into high-rate load without a separate tenant |
| `GET /v1/account/sessions`, `DELETE /v1/account/sessions/:id` | `account/sessions.rs` | session/user reads; delete + outbox | Queue after 2xx | session revocation is a correctness check, not a latency path |
| Realtime auth frames | `realtime.rs` | session/user read; membership roles read | DO `REALTIME` storage put for socket | every socket re-authenticates at 15 s (`AUTH_INTERVAL`) and on each event (`crates/fullboard/worker/src/realtime.rs:32,596-646`) |

### 4.2 Records

| Route | Module | D1 | R2 / DO / Queue | Notes |
|---|---|---|---|---|
| `GET /v1/{databases,tablesdb,documentsdb,vectorsdb}/:db/.../:collection/...` | `records.rs`, `catalog_page.rs` | access reads; schema read; optional list-cache read; page + count batch; cache write | Queue only on writes | list total scans at most 5,000 rows (`crates/fullboard/worker/src/catalog_page.rs:93-99`); `ttl` caches documents and total separately |
| `GET .../:recordId` | `records.rs` | access reads; schema read; one catalog row | none | relation expansion adds one query per related collection (`crates/fullboard/worker/src/records.rs:680-700`) |
| `POST ...` create | `records.rs`, `records/writes.rs` | access reads; schema read; snapshot read; batch: guard, insert, outbox, relation statements | Queue after 2xx (up to 100 events) | row + event are in the same batch (`crates/fullboard/worker/src/records/writes.rs:755-839`) |
| `PATCH/PUT .../:id` update/upsert | same | access reads; schema read; snapshot; batch: update, outbox, relation/upsert plan | Queue after 2xx | unique index collision is checked in the batch; concurrent writers retry once |
| `DELETE .../:id` | `records.rs`, `records/writes/deletes.rs` | snapshot; delete plan; batch: delete, outbox, cascade/relation cleanup | Queue after 2xx | cascade is bounded to depth 16; `restrict` returns 403 |
| `POST .../documents/query` | `records.rs`, `database_queries.rs` | access reads; query plan; page + count | none | query operators and sorts are the expensive path; use one slow query class in the noisy profile |
| Bulk create/update/delete | `records/writes/bulk.rs` | one batch per operation, bounded by `_APP_LIMIT_DATABASE_BATCH` (default 100) | Queue after 2xx | a bulk request is a single Worker invocation but many statements; D1 batch counts as one query |
| Deferred transaction commit | `transactions.rs`, `transactions/effects/*` | baseline/spec/plan reads; commit batch | Queue after 2xx | use a small transaction mix, not the dominant write class |

### 4.3 Storage

| Route | Module | D1 | R2 / DO / Queue | Notes |
|---|---|---|---|---|
| `GET/POST /v1/storage/buckets` | `storage.rs`, `storage/buckets.rs` | access reads; bucket list/create + outbox | Queue after create | bucket creation is a setup/admin path, not load |
| `GET/PUT/DELETE /v1/storage/buckets/:bucketId` | same | bucket read/update/delete + outbox | Queue after mutation | policy revision invalidates upload reservations |
| `GET /v1/storage/buckets/:bucketId/files` | `storage/files.rs` | access reads; file list page + count | none | file list is a catalog read |
| `POST .../files` single upload | `storage/files/upload.rs` | bucket read; reservation insert; re-auth read; ready update; outbox trigger | `FILES.put`; Queue after 2xx | 20 MB cap; body is buffered; on R2 error `abandon()` deletes the `uploading` row (`crates/fullboard/worker/src/storage/files/upload.rs:277-354`) |
| `POST .../files` with `Content-Range` | `storage/files/multipart.rs` | part rows; upload state; lock token; assembled ready row | R2 multipart `create/upload_part/complete/abort`; Queue after 2xx | parts are accepted out of order; same bytes resume, different bytes are refused |
| `GET .../download`, `/view` | `storage/files/delivery.rs` | file read; access; optional file-token read | `FILES.get` with Range; streaming body | binary response is `private, no-store`; a failed R2 get becomes 500 |
| `GET .../preview` | `storage/files/preview.rs` | file read | `FILES.get`; CPU image transform | 20 MB source, 32 MiB pixel budget, 50k px guards; AVIF/WebP encode is CPU-heavy |

### 4.4 Messaging

| Route | Module | D1 | R2 / DO / Queue | Notes |
|---|---|---|---|---|
| `POST /v1/messaging/messages/email`, `/sms`, `/push` | `messaging/messages.rs`, `messaging/messages/writes.rs` | access reads; sequence read; message insert; recipient/plan rows; outbox | Queue after 2xx (`dispatch::announce`); later queue `message_plan`; MQTT DO for push | provider credentials are sealed; email/SMS/push delivery is external |
| `GET /v1/messaging/messages`, `/:id`, `/:id/targets` | `messaging/messages.rs` | message list/page or one row; target rows | none | list is a catalog read with permission gate |
| `PATCH/DELETE /v1/messaging/messages/:channel/:id` | same | update/delete + outbox | Queue after 2xx | deleting a scheduled message cancels the plan |
| `GET/POST /v1/messaging/topics`, `.../:topicId/subscribers` | `messaging.rs`, `messaging/topics.rs`, `messaging/subscribers.rs` | topic/subscriber rows + sequence + outbox | Queue after mutation | high subscriber counts multiply recipient rows |
| `GET/POST /v1/messaging/providers` | `messaging/providers.rs` | provider catalog rows; sealed secrets | Queue after mutation | provider setup is admin/setup, not load |
| Queue `message_plan` consumer | `messaging/dispatch.rs` | claim batch; recipient pages (4 per wake); plan state | Queue consumer; provider/MQTT delivery | 32 wakes per cron; a slow provider holds the plan and delays later recipients |

### 4.5 Realtime

| Route | Module | D1 | R2 / DO / Queue | Notes |
|---|---|---|---|---|
| `GET /v1/realtime` upgrade | `lib.rs`, `realtime.rs` | project settings; session/key read; origin/platform reads; presence rows | DO `REALTIME` (`id_from_name(project)`), socket attachment + storage | one object per project; 2,048 sockets/project; 128 guests/address; 32/user |
| `subscribe` / `unsubscribe` frames | `realtime.rs`, `realtime/protocol.rs` | re-auth/project read when needed | DO storage get/put for subscription list; no queue | 120 messages/min per socket; 512,000 B frame cap |
| `presence` frame | `presences.rs` | presence upsert/renew; permission checks | DO storage + D1 `platform_presences`/`platform_presence_holds` | lease is 90 s; an evicted/hibernated object stops renewing |
| outbox pulse → event delivery | `events.rs`, `realtime.rs`, `realtime/delivery.rs` | outbox + ACL batch of 4; re-auth per event; presence renew | DO `fetch(PULSE)`; WebSocket send | if 4 events are returned, the next alarm is 200 ms; otherwise 15 s (`crates/fullboard/worker/src/realtime.rs:646`) |
| MQTT WebSocket upgrade | `mqtt.rs`, `mqtt/tcp.rs` | connection/lease/rate rows; D1 cursors | DO `MQTT` shard; 3 s alarm | 16 shards; 2,048 sockets/shard; 32 connections/identity |

### 4.6 Functions

| Route | Module | D1 | R2 / DO / Queue | Notes |
|---|---|---|---|---|
| `POST /v1/functions/:functionId/executions` | `project/function_executions.rs`, `jobs.rs` | compute resource read; execution insert; input GC insert; job insert; outbox insert batch | `FUNCTIONS.put` input JSON; Queue `function_project` after response | synchronous requests wait for the execution; asynchronous return a `scheduled` execution |
| `GET .../executions`, `.../executions/:id` | `project/function_executions.rs` | execution list/get; parent function read | none | logs/errors are masked for non-owner callers |
| `DELETE .../executions/:id` | same | stage outbox + delete batch; optional input cleanup | `FUNCTIONS.delete` input on cleanup | only terminal or unstarted executions are deletable |
| `POST /v1/functions/:functionId/deployments` | `project/compute.rs`, `project/compute/uploads.rs` | upload rows; build intent; deployment rows; outbox | `FUNCTIONS`/`BUILDS` multipart; Queue build wake | build execution is external to the request |
| Queue `function_project` consumer | `jobs.rs`, `compute_runtime.rs` | claim job; insert result; outbox; delete input | `FUNCTIONS.get` input/bundle; `BUILDS.get`; `COMPUTE_LOADER.load`; Queue retry/ack | user code runs in a dynamic Worker with the Worker CPU/memory limits |
| Cron function recovery | `jobs.rs::scheduled` | due jobs (32), expired started jobs (32), input GC (32) | Queue sends | a lost function wake is recovered by cron, not by a DLQ |

### 4.7 Cross-cutting outbox, queue and cron

- Every successful mutation may write `platform_outbox`; the trigger may also
  write `platform_realtime_acl` (`crates/fullboard/worker/migrations/0022_realtime.sql`).
- `publish_project()` selects up to 100 undelivered rows for the project after a
  write and sends one queue batch (`crates/fullboard/worker/src/events.rs:264-282`).
- The queue consumer processes each message with `message.ack()` or
  `message.retry()`; the event branch records `platform_event_log` and sets
  `dispatched_at` in one batch (`crates/fullboard/worker/src/events.rs:285-395`).
- The cron tick runs ~45 tasks (`docs/deployment.md` §10), including 13 bounded
  tasks tracked in `platform_worker_jobs`; a task failure is logged and does not
  stop later tasks (`crates/fullboard/worker/src/events.rs:35-182`).

---

## 5. Local harness plan

The harness is a **plan**, not an implemented script. It uses Node 24,
Miniflare's in-process API and the existing proof patterns. It does not modify
the Worker or `wrangler.toml`. If a file named below does not exist in the repo,
treat it as a proposed harness artefact, not as an existing test.

### 5.1 Prerequisites

- Free disk >= 30 GB before seeding (`df -h ~`); the repo's generated SQL, D1
  state and R2 objects are not committed.
- One `worker-build` at a time. The migration status explicitly says not to run
  two (`docs/migration-status.md` "Reproduction locale").
- `.dev.vars` copied from `crates/fullboard/worker/.dev.vars.example` with a
  synthetic test key, `AUTH_EMAIL_FROM`, and localhost domain values. Never
  commit it.
- No outbound network: use `outboundService` that returns 503, as the compute
  proof does (`crates/fullboard/migration/fixtures/compute-execution-proof.mjs:71-75`).
- Node 24 for `node:sqlite` and the built-in `fetch`; `ws` is already present in
  `crates/fullboard/worker/node_modules` (Miniflare dependency).

### 5.2 Build, migrate and seed

```sh
# [repo] build the candidate once; do not run two worker-builds concurrently
cd crates/fullboard/worker
RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
  worker-build --profile worker --out-dir build -- --locked
```

```sh
# [repo] cold nominal state; repeat per run with a distinct directory
RUN=/tmp/fullboard-perf/nominal-cold
PERF=crates/fullboard/migration/perf
rm -rf "$RUN"
mkdir -p "$RUN/sql"
cd crates/fullboard/worker
CI=1 npx wrangler d1 migrations apply fullboard-platform-local \
  --local --persist-to "$RUN"

# [repo] structural fixtures: projects, teams, users, databases, collections,
# records, storage metadata, messaging catalog, compute resources.
# $PERF/fixtures is a proposed fixture directory; the names below are profile
# inputs, not committed files.
cargo +1.99.1 run --locked --offline -p fullboard-migration -- \
  projects-sql < "../../$PERF/fixtures/nominal-projects.jsonl" > "$RUN/sql/projects.sql"
cargo +1.99.1 run --locked --offline -p fullboard-migration -- \
  users-sql < "../../$PERF/fixtures/nominal-users.jsonl" > "$RUN/sql/users.sql"
cargo +1.99.1 run --locked --offline -p fullboard-migration -- \
  databases-sql < "../../$PERF/fixtures/nominal-databases.jsonl" > "$RUN/sql/databases.sql"
cargo +1.99.1 run --locked --offline -p fullboard-migration -- \
  collections-sql < "../../$PERF/fixtures/nominal-collections.jsonl" > "$RUN/sql/collections.sql"
cargo +1.99.1 run --locked --offline -p fullboard-migration -- \
  records-sql < "../../$PERF/fixtures/nominal-records.jsonl" > "$RUN/sql/records.sql"
cargo +1.99.1 run --locked --offline -p fullboard-migration -- \
  storage-sql < "../../$PERF/fixtures/nominal-storage.jsonl" > "$RUN/sql/storage.sql"
cargo +1.99.1 run --locked --offline -p fullboard-migration -- \
  messaging-sql < "../../$PERF/fixtures/nominal-messaging.jsonl" > "$RUN/sql/messaging.sql"
cargo +1.99.1 run --locked --offline -p fullboard-migration -- \
  compute-sql < "../../$PERF/fixtures/nominal-compute.jsonl" > "$RUN/sql/compute.sql"

for file in projects users databases collections records storage messaging compute; do
  npx wrangler d1 execute fullboard-platform-local \
    --local --persist-to "$RUN" --file "$RUN/sql/$file.sql" --yes
done
```

`records-sql`, `storage-sql`, `messaging-sql` and `compute-sql` are existing
generator modes (`crates/fullboard/migration/src/main.rs:1352-1376`); the
fixture names above are proposed profile inputs, not existing files. For bulk
scale, generate the `.jsonl` deterministically (same ids and same order) and
write the SQL under the run directory, never under `docs/` or a tracked fixture
directory. `storage-objects` emits the R2 object manifest and keys
(`crates/fullboard/migration/src/storage.rs:100`), which the harness uses to
upload bytes to the local `FILES` bucket.

The seed must also insert:

- `platform_project_keys` rows for the read-only and write keys, with the
  SHA-256 digest of `standard_synthetic_<tenant>`;
- `platform_projects` rows with `rest_enabled=1`, `services` enabling the six
  measured services and `project_metadata` carrying `websocketEnabled=1`;
- one `platform_users` row per login user with a precomputed password hash (do
  not hash 6,000 passwords during the load run);
- one `platform_storage_buckets` row per tenant with `maximumFileSize` 20,000,000
  and permissions that allow the load key;
- one function/deployment per compute tenant and one messaging topic/provider.

The `health-proof.mjs` `seed()` function is the minimal reference for the
`platform_projects`/key/users shape (`crates/fullboard/migration/fixtures/health-proof.mjs:94-146`).
For a 100,000-record tenant, use direct `db.batch()` inserts or a generated SQL
file; do not send 100,000 HTTP creates.

### 5.3 Boot Miniflare on a fixed port

Use the same options as the proofs but bind a fixed port so the load generator
can reach it:

```js
// proposed: crates/fullboard/migration/perf/serve.mjs
import { createRequire } from "node:module";
import { resolve } from "node:path";

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const [bundle, state] = process.argv.slice(2); // build directory, persistence directory

const runtime = new Miniflare(convertV4MiniflareOptions({
  name: "fullboard", // the script name used by unsafeEvictDurableObject
  host: "127.0.0.1",
  port: 8787,
  modules: [
    { type: "ESModule", path: resolve(bundle, "index.js") },
    { type: "CompiledWasm", path: resolve(bundle, "index_bg.wasm") },
  ],
  modulesRoot: resolve(bundle),
  compatibilityDate: "2026-11-19",
  compatibilityFlags: ["enable_ctx_exports"],
  d1Databases: { PLATFORM: "00000000-0000-0000-0000-000000000000" },
  resourcePersistencePath: resolve(state),
  queueProducers: { EVENTS: "perf-events" },
  queueConsumers: { "perf-events": { maxBatchSize: 20, maxBatchTimeout: 5, maxRetries: 3 } },
  durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
  r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS", "AVATARS"],
  workerLoaders: { COMPUTE_LOADER: {} },
  bindings: {
    APP_LOCALE: "en",
    APP_STORAGE_ANTIVIRUS: "disabled",
    APP_STORAGE_SIGNATURE: "local",
    _APP_OPENSSL_KEY_V1: "synthetic-performance-key",
    _APP_DOMAIN: "127.0.0.1",
    _APP_CONSOLE_URL: "http://127.0.0.1:8787",
    AUTH_EMAIL_FROM: "noreply@example.test",
  },
  outboundService() { return new Response("outbound disabled", { status: 503 }); },
}));
```

This mirrors `health-proof.mjs:45-76`, `compute-execution-proof.mjs:30-76` and
`messaging-dispatch-proof.mjs:31-50`. `maxRetries: 3` matches the retry count
described in `docs/deployment.md` §5; it is harness configuration, not a change
to the tracked Worker config.

### 5.4 Load generator

Use Node 24 with `fetch` for HTTP and the installed `ws` package for WebSocket.
k6 is optional for HTTP-only runs; it is not installed on this machine, so the
Node harness is the primary runner.

Proposed runner files:

| File | Responsibility |
|---|---|
| `perf/serve.mjs` | boot Miniflare, print `READY <port>`, stay alive |
| `perf/seed.mjs` | apply/generate fixtures and insert deterministic tenants |
| `perf/load.mjs` | weighted HTTP mix, uploads, sessions, WebSocket clients |
| `perf/observe.mjs` | sample D1, R2, DO and queue state every 5 s |
| `perf/fault.mjs` | kill/restart, DO eviction, queue failure, R2 fault (if available) |
| `perf/report.mjs` | compute p50/p95/p99, error classes, throughput, queue lag, recovery |

`load.mjs` essentials:

```js
// proposed: weighted fetch loop; one worker per concurrency slot
const started = performance.now();
const response = await fetch(base + route.path, {
  method: route.method,
  headers: { ...route.headers, "x-perf-id": id, "x-appwrite-project": tenant },
  body: route.body,
});
const ms = performance.now() - started;
results.push({ id, tenant, route: route.name, status: response.status, ms });
```

Use a semaphore of `concurrency` slots, not `Promise.all` over the whole run.
For 400 RPS, 64 concurrent slots with a small think time is enough; for 20 MB
uploads, cap the upload class at 2–4 concurrent slots so the 128 MB isolate
budget is not the only thing measured.

Uploads:

- 1 MiB: build one random-ish `Buffer` per run and reuse it; the server still
  hashes and streams the bytes.
- 20 MiB: build one buffer per run and reuse it; send `multipart/form-data` with
  `file`, `fileId`, and the bucket id. The Worker rejects >20,000,000 B unless
  the request uses `Content-Range` (`crates/fullboard/worker/src/storage/files/upload.rs:42-86`).
- Do not use `unique()` as the file id for retry tests; use a deterministic id
  so `X-Appwrite-ID` can resume the same object.

WebSocket:

```js
// proposed: one ws client per connection; subscribe to the tenant's records
import WebSocket from "ws";
const ws = new WebSocket(`${wsBase}/v1/realtime?project=${tenant}`, {
  headers: { "x-appwrite-project": tenant, "x-appwrite-key": key },
});
ws.on("open", () => ws.send(JSON.stringify({
  type: "subscribe",
  data: { channels: [`databases.${database}.collections.${collection}.documents`] },
})));
```

Record `connected` frame time as connect latency. For event latency, write a
record with a unique `$id`, then measure `write response completed` to `event
frame with that $id`; this is the client-visible realtime delay. Do not use the
event's `timestamp` field as the send time; it is the outbox timestamp.

MQTT is optional in the first pass. Use the MQTT WebSocket subprotocol and
`connect` handlers from `messaging-dispatch-proof.mjs`; measure connect, publish,
subscribe and delivery separately. Do not put MQTT TCP/TLS 8883 in the local
profile; that path is blocked (§6.4).

Optional k6 command (only if k6 is installed):

```sh
k6 run \
  -e BASE_URL=http://127.0.0.1:8787 \
  -e PROFILE=nominal \
  -e TENANT=perf-nominal-a \
  crates/fullboard/migration/perf/load.js \
  --summary-export /tmp/fullboard-perf/nominal-warm/k6-summary.json
```

Autocannon is a lighter HTTP-only alternative for a quick auth/records smoke
run; it cannot drive WebSockets, uploads with `Content-Range`, or the queue
observations:

```sh
npx autocannon -c 64 -d 60 \
  -H "x-appwrite-project=perf-nominal-a" \
  -H "x-appwrite-key=standard_synthetic_perf-nominal-a" \
  "http://127.0.0.1:8787/v1/account"
```

### 5.5 Observations and metrics

Latency and throughput are computed by the harness, not by the Worker.

| Metric | Definition | Source |
|---|---|---|
| p50/p95/p99 | nearest-rank over successful requests, per route class and per tenant | harness result array |
| error rate | 5xx + 429 + network errors / attempted; expected 4xx reported separately | response status and fetch exception |
| HTTP throughput | completed responses / measured seconds | harness |
| write throughput | 2xx `POST/PUT/PATCH/DELETE` / s | harness |
| upload/download throughput | bytes/s and ops/s, split 1 MiB / 20 MiB | harness |
| WS connect | upgrade → `connected` frame | `ws` client |
| WS event | write response → matching event frame | `ws` client |
| queue lag | now − oldest pending, per ledger | D1 sampler |
| queue depth | pending count per ledger | D1 sampler |
| event throughput | new `platform_event_log` rows / s | D1 sampler |
| R2 success | 2xx put/get / attempted, plus object existence | harness + `getR2Bucket` |
| recovery time | fault-clear → p95 back to baseline, and queue back to baseline | harness + sampler |
| D1 integrity | `PRAGMA integrity_check` and row counts before/after | local SQLite / D1 |

Queue-lag SQL (run against the same local state; `created_at` is ISO text):

```sql
SELECT count(*) AS pending,
       CAST((julianday('now') - julianday(min(created_at))) * 86400 AS INTEGER) AS oldest_age_s
FROM platform_outbox
WHERE dispatched_at IS NULL;

SELECT status, count(*) AS n,
       CAST((unixepoch('subsec') * 1000 - min(dispatch_due_at_ms)) / 1000 AS INTEGER) AS oldest_due_s
FROM platform_messaging_messages
WHERE status IN ('scheduled', 'processing')
GROUP BY status;

SELECT count(*) AS due_jobs
FROM platform_function_jobs
WHERE started_at_ms IS NULL AND due_at_ms <= unixepoch('subsec') * 1000;

SELECT name, runs, failures, last_success_ms, last_error
FROM platform_worker_jobs
WHERE failures > 0 OR coalesce(last_error, '') <> '';
```

The `queue-count-*` commands are the operator-facing equivalent and are already
implemented in `crates/fullboard/migration/src/ops.rs:330-420`:

```sh
cargo +1.99.1 run --locked --offline -p fullboard-migration -- \
  queue-count-processing ./crates/fullboard/worker/node_modules/.bin/wrangler \
  crates/fullboard/worker/wrangler.toml /tmp/fullboard-perf/nominal-warm
```

### 5.6 Run matrix

| Run | Profile | State | Cold/warm | Duration | Purpose |
|---|---|---|---|---|---|
| P0 | Nominal | fresh | cold | 5 min | smoke, seed and harness sanity |
| P1 | Nominal | fresh | cold | 10 min | cold envelope |
| P2 | Nominal | P1 state | warm | 10 + 20 min | nominal envelope and queue drain |
| P3 | Peak | fresh | cold | 10 min | peak cold envelope |
| P4 | Peak | P3 state | warm | 10 + 20 min | peak saturation and queue consumer |
| P5 | Noisy | fresh | warm | 10 + 20 min | tenant isolation and head-of-line |
| R1 | Nominal | fresh | fault | 15 min | restart during write |
| R2 | Nominal | fresh | fault | 15 min | queue redelivery |
| R3 | Noisy | fresh | fault | 15 min | D1 contention |
| R4 | Nominal | fresh | fault | 15 min | R2 5xx (blocked locally) |
| R5 | Peak | warm | fault | 15 min | DO eviction (Realtime + MQTT) |
| R6 | Nominal | fresh | fault | 20 min | outbox backlog and cron catch-up |

Every run writes to a distinct state directory and a distinct result directory.
A warm run must reuse exactly the cold run's state directory; do not reseed it,
or the comparison is meaningless.

### 5.7 Report layout

```
/tmp/fullboard-perf/<run>/
  run.json                 # commit, bundle sha256, profile, cold/warm, seed sha256
  summary.json             # p50/p95/p99, errors, throughput, queue lag, recovery
  requests.jsonl           # one line per request (id, tenant, route, status, ms)
  d1-before.json           # counts, schema hash, integrity_check
  d1-after.json            # same, plus orphan/double-row checks
  queue-samples.jsonl      # every 5 s: outbox/messaging/function/webhook counts
  r2-manifest.json         # keys, sizes, sha256, existence after the run
  do-state.json            # socket ids, subscription keys, cursor values
  logs/serve.log
  logs/load.log
  report.md                # human summary; generated, never hand-edited
```

Do not put tokens, cookies or provider credentials in `requests.jsonl` or
`report.md`. Redact `x-appwrite-key`, `a_session_*`, `x-appwrite-jwt`, and
provider secrets.

---

## 6. Acceptance thresholds

### 6.1 Hard gates (all profiles)

These are correctness gates. A failure blocks the candidate regardless of
latency.

| Gate | Evidence |
|---|---|
| Zero lost acknowledged writes | every 2xx create/update has exactly one matching row and one outbox event; no row without an event when the route is event-emitting |
| Zero duplicate business effects | `platform_event_log.outbox_id` is unique; replaying a queue message does not create a second row/event; idempotent retries return the same result or a documented conflict |
| Zero cross-tenant reads/events | every returned `$databaseId`, `$collectionId`/`$tableId`, `bucketId`, `projectId` belongs to the caller; no WS event for another tenant/channel |
| Zero orphan `ready` files | every `platform_storage_files.state='ready'` has the expected R2 object; every successful upload has one `ready` row |
| Zero stuck uploads | no `state='uploading'` older than the 15 min reservation after the cleanup tick; no R2 object without a D1 row after GC |
| Queue drains | outbox pending < 100 at steady-state end; messaging no `failed` plans; function no expired started jobs; worker ledger no `failures >= 3` |
| D1 integrity | `PRAGMA integrity_check` returns `ok`; no half-applied transaction visible in `platform_transaction_*` |
| No unexpected 5xx | 0 in nominal; 0 outside injected fault windows in peak/noisy; expected 4xx are classified separately |
| Recovery | after fault clear, p95 returns to <= 1.5× warm baseline within 5 min and queue lag returns to baseline p95 within 10 min |

### 6.2 Latency and throughput envelopes

These are **diagnostic** local budgets. They are tighter than the production SLO
proposals in `docs/operations.md` §2.1 because there is no network between the
load generator and workerd. They are not customer commitments.

Route classes: `R` metadata read, `W` write, `U1`/`D1` 1 MiB upload/download,
`U20`/`D20` 20 MiB upload/download, `WS-C` connect, `WS-E` event delivery,
`FN-W` warm function, `FN-C` cold function, `Q` queue lag.

| Class | Nominal p95 / p99 | Peak p95 / p99 | Noisy p95 / p99 |
|---|---:|---:|---:|
| R | 80 / 200 ms | 200 / 500 ms | 250 / 600 ms |
| W | 120 / 300 ms | 300 / 800 ms | 500 / 1,200 ms |
| U1 | 400 / 900 ms | 800 / 1,800 ms | 1,000 / 2,500 ms |
| D1 | 300 / 700 ms | 600 / 1,500 ms | 800 / 2,000 ms |
| U20 | 2,000 / 4,000 ms | 4,000 / 8,000 ms | 6,000 / 12,000 ms |
| D20 | 1,500 / 3,000 ms | 2,500 / 6,000 ms | 4,000 / 10,000 ms |
| WS-C | 250 / 600 ms | 600 / 1,500 ms | 900 / 2,000 ms |
| WS-E | 200 / 500 ms | 500 / 1,200 ms | 800 / 2,000 ms |
| FN-W | 300 / 800 ms | 700 / 1,800 ms | 1,200 / 3,000 ms |
| FN-C | 1,500 / 3,000 ms | 3,000 / 6,000 ms | 4,000 / 8,000 ms |
| Q | 5 / 15 s | 15 / 60 s | 30 / 120 s |

Throughput and error gates:

| Profile | Completed HTTP floor | WS connect success | WS event within 2 s / 5 s / 10 s | Error rate |
|---|---:|---:|---:|---:|
| Nominal | >= 55 RPS of 60 offered | >= 99% | >= 99% within 2 s | < 0.1% |
| Peak | >= 360 RPS of 400 offered | >= 98% | >= 99% within 5 s | < 0.5% |
| Noisy | >= 180 RPS of 200 offered | >= 98% | >= 99% within 10 s | < 1% |

If the completed floor is missed while the harness CPU/event loop is saturated,
mark the run **harness-limited**, not a Worker failure. Re-run with more load
generator processes or fewer concurrent WebSockets; do not relax the gate.

Tenant isolation gate for the noisy profile:

- every small tenant's `R` and `W` p95 <= 1.5× its nominal p95;
- every small tenant's `R` and `W` p99 <= 2× its nominal p99;
- no small tenant sees a 5xx caused by the noisy tenant's traffic;
- the noisy tenant's own p95 may exceed the small-tenant value but must stay
  inside the Noisy column above.

Cold-run gate:

- first successful request <= 2 s;
- p95 of the first 20 requests <= 3 s;
- no 5xx in the first 60 s;
- cold p95 <= 2× warm p95 for the same route class. If it is higher, record the
  cold-start cost and open a separate investigation; do not average cold and
  warm together.

### 6.3 Recovery gates

| Fault | Recovery gate |
|---|---|
| Worker/Miniflare restart during a write | service answers 200 within 30 s of restart; no acknowledged write lost; in-flight non-acknowledged requests may fail and are reported separately |
| Queue consumer failure | redelivery observed within 60 s; after repair, the effect appears exactly once; outbox pending returns below 100 within 10 min |
| D1 contention | no 5xx; p99 <= 3× warm baseline during the contention window; writes remain atomic; queue drains after the noisy burst |
| R2 5xx (if injected) | failed request returns 5xx (not a false 2xx); no `ready` row without an object; retry succeeds; no orphan object after GC |
| DO eviction | reconnect within 10 s; subscriptions restored after client re-subscribe; presence expires within 90 s if not renewed; no duplicate event ids |
| Cron backlog | outbox drain rate >= 100 rows/min while backlog > 100; no `platform_worker_jobs.failures` growth; 1,000-row backlog clears within 15 min |

### 6.4 Blocked scenarios

These cannot be proven with local workerd/Miniflare. They must be recorded as
**blocked**, not failed and not passing.

| Scenario | Why local cannot prove it | What would unblock |
|---|---|---|
| Edge RTT, TLS, HTTP/2/3, 524, per-plan 413 | there is no Cloudflare edge or zone; loopback has no TLS or PoP | a promoted staging Worker and an external load generator |
| D1 read replication and primary failover | local D1 is one SQLite file; no replicas, bookmarks or regional routing | a remote D1 with Sessions API and replication enabled |
| R2 production 5xx/429 and same-key rate limiting | local R2 is a filesystem; no service-side error injection | a remote bucket and a reviewed fault-injection proxy, or an R2-compatible shim |
| Queue retry/backoff/retention and missing DLQ | Miniflare retries in-process; no platform backoff, retention deletion or DLQ | a remote queue with a poison message and a timed observation window |
| DO overload, placement, hibernation and eviction | Miniflare can evict on demand, but not reproduce placement, 1,000 req/s contention or 70–140 s idle eviction | a remote DO namespace with synchronized clients |
| Spectrum MQTT on 8883 with TLS | local TCP/WebSocket MQTT is not Spectrum | a Spectrum app and a real MQTT client |
| Cloudflare Access, custom hostnames, certificate issuance | these are account/zone features | a remote zone and Cloudflare for SaaS |
| Browser Rendering, email, SMS, OAuth, VCS, push | external providers or account services | provider sandboxes and captured responses |
| Worker CPU/memory billing and isolate eviction | local wall time is not billed CPU; one workerd process is not the edge scheduler | Workers Logs/Tail and the dashboard invocation metrics |
| Multi-colo fan-out and cross-tenant noisy neighbour at the edge | one local process, one D1 file, one machine | a multi-region staging deployment |
| WAF, abuse rate limits, bot management | not present locally | a remote zone with the production ruleset |

The local substitute for each blocked item is still useful: it proves the
application branch, the error mapping and the state cleanup. It does not prove
the platform timing.

---

## 7. Resilience scenarios and exact evidence

Run these after P2 (nominal warm) has established a baseline. Each scenario
starts from a clean state unless it explicitly reuses one, and each result is
appended to `report.md` with the run id, commit, seed digest and timestamps.

### 7.1 Restart during a write

**Purpose.** Prove that a kill between the D1 batch and the HTTP response does
not leave a half-written record, a half-written outbox event, or a `ready` file
without an object.

**Status.** Partial — proves the application's transaction boundary, not
Cloudflare's runtime shutdown or the edge's in-flight request handling.

**Method.**

1. Start `serve.mjs` as a child process with a fixed state directory.
2. Warm the tenant and choose one write class:
   - a record create with a unique `$id` and a large payload (near but below the
     2 MB row limit), or
   - a 20 MB `FILES` upload with a deterministic `fileId` and `X-Appwrite-ID`.
3. Send the request; when the harness has sent the body but before the response
   is read, `SIGKILL` the child (`process.kill(child.pid, "SIGKILL")`).
4. Restart `serve.mjs` on the same state. Do not reseed.
5. Retry the same request with the same id. For the upload, retry the same
   bytes and `Content-Range`/`X-Appwrite-ID`.
6. Wait for one cron tick (`__scheduled?cron=*+*+*+*+*`) or start the local
   scheduled handler as `docs/operations.md` §7.5 describes.

**Expected.**

- D1 batch is all-or-nothing: either the record + outbox both exist, or neither
  does. There is no row without its event.
- A killed upload leaves `state='uploading'` (or the object exists with the
  reservation row); it is not `ready` unless the D1 `ready` update committed.
- Retry with the same file id resumes or returns the documented conflict; it
  does not create a second `ready` row or a second object.
- The 15 min reservation and the storage GC eventually remove the abandoned D1
  row. The object may remain without a row because the current abandon path does
  not enqueue an R2 deletion; record it as an orphan-object finding rather than
  assuming cleanup. No `platform_storage_gc` row survives after the GC tick.

**Evidence.**

- `platform_data_records` count and the exact `$id` row;
- `platform_outbox` row for the same id and its `dispatched_at`;
- `platform_event_log` row;
- `platform_storage_files` row for the file id (`state`, `reserved_until_ms`,
  `object_key`);
- `platform_storage_gc` and `platform_storage_upload_gc` rows;
- R2 object list for the key, with size and SHA-256;
- `PRAGMA integrity_check`;
- serve log around the kill and the retry request log.

### 7.2 Queue redelivery

**Purpose.** Prove at-least-once handling: a consumer error retries, a dropped
message is recovered by the D1 outbox/cron, and the business effect is not
duplicated.

**Status.** Partial — Miniflare retries in-process; platform backoff, retention
and the absence of a DLQ are blocked (§6.4).

**Method.**

1. Boot Miniflare with `queueConsumers: { "perf-events": { maxBatchSize: 20,
   maxBatchTimeout: 5, maxRetries: 3 } }`.
2. Create a function execution whose `FUNCTIONS` input object is deliberately
   absent (seed `platform_function_jobs` but do not put the R2 input), or create
   a schema job whose linked collection is missing. The consumer path must return
   an error so `message.retry()` runs (`crates/fullboard/worker/src/events.rs:285-360`).
3. Observe the retry window and the eventual drop. Leave the outbox row
   `dispatched_at IS NULL`.
4. Restore the missing R2 object/dependency, trigger the cron, and let
   `publish_pending` re-enqueue.
5. Repeat the same message twice.

**Expected.**

- The consumer logs the branch-specific failure and retries; after the retry
  policy is exhausted the message is dropped, not silently acked.
- The outbox row remains pending and the cron republishes it.
- After repair, exactly one execution/outbox/event-log effect exists.
- A duplicate delivery does not create a second row/event.

**Evidence.**

- `platform_outbox` (`id`, `event`, `dispatched_at`);
- `platform_event_log` (`outbox_id`, `received_at`) and a uniqueness check;
- `platform_function_jobs` (`started_at_ms`, `due_at_ms`) and
  `platform_function_executions` status;
- `platform_schema_jobs` state and `platform_collection_schema` presence;
- queue samples (depth, oldest, retries if Miniflare exposes them);
- consumer logs with the message id and retry count;
- final row/event counts per tenant.

### 7.3 D1 contention

**Purpose.** Measure the shared-database head-of-line effect and prove that
writes stay correct when reads queue behind them.

**Status.** Partial — local D1 is one SQLite file; the application contention is
measured, but D1's production overload/replica path is blocked (§6.4).

**Method.**

1. Run the noisy profile's tenant A at 80% of 200 RPS with a write-heavy mix
   (45% of records calls are writes) and 50 concurrent clients.
2. Include a slow list class: `includeTotal=true`, `orderAsc` on the unindexed
   attribute, a page size that forces a scan, and a cache-busting query. Keep
   the query inside the D1 30 s limit and the 5,000-row total scan.
3. Simultaneously run the five small tenants at their nominal read mix.
4. Hold for 10 min; sample p95/p99 per tenant every 5 s.
5. After the burst, stop tenant A and measure recovery.

**Expected.**

- D1 serializes; small-tenant p95 degrades but stays inside the isolation gate.
- No 5xx. If D1 returns `overloaded`, the Worker maps it to 5xx; the harness
  records that as a hard-gate failure, not as a retry.
- Writes remain atomic and the outbox does not lose events.
- p99 returns to baseline within 5 min after tenant A stops.
- The list cache shows misses for the cache-busting query and hits for the hot
  query; a document write does not invalidate the list cache (documented
  behaviour, `docs/migration-status.md` "Cache de listes").

**Evidence.**

- per-tenant `requests.jsonl` percentiles;
- `EXPLAIN QUERY PLAN` output for the slow and hot list queries;
- `platform_list_cache` row count, `kind`, `privileged`, `expires_at_ms`;
- D1 error text from serve logs (`overloaded`, `too many requests`, timeout);
- `platform_data_records` and `platform_outbox` counts per tenant;
- `PRAGMA integrity_check`;
- recovery timestamp and the first sample below baseline.

### 7.4 R2 5xx

**Purpose.** Prove the upload/download paths do not report success when R2
fails, and that the reservation/cleanup path leaves no orphan.

**Status.** **Blocked in the current harness.** The Worker uses the native R2
binding, not `fetch`, so Miniflare's `outboundService` cannot intercept it. There
is no R2 fault-injection shim in the repository. Do not modify the Worker to add
one for this test; if a shim is added later, it must be a separate local tool
with its own review.

**Method if a shim exists.**

1. Fail 50% of `FILES.put` and `FILES.get` calls for 2 min with a 503 body.
2. Run the nominal upload/download mix at 25% rate.
3. Stop the fault, retry the failed requests with the same ids.
4. Run the cron storage GC.

**Expected.**

- A failed R2 `put` returns 5xx, `abandon()` removes the `uploading` row, and no
  `ready` row exists (`crates/fullboard/worker/src/storage/files/upload.rs:284-294`).
- A failed download returns 5xx; it does not return an empty/partial 200.
- A retry succeeds and creates exactly one `ready` row/object.
- **Orphan-object caveat.** If the R2 `put` succeeds but re-authentication or the
  D1 `ready` update fails, `abandon()` only deletes the D1 row
  (`crates/fullboard/worker/src/storage/files/upload.rs:345-353`); it does not
  enqueue an R2 deletion. Record any object left without a row as an
  orphan-object finding. The storage GC removes expired reservations and queued
  `platform_storage_gc` keys (`crates/fullboard/worker/src/storage/gc.rs:18-57`),
  not arbitrary objects that were never queued for deletion.

**Evidence.**

- request log with the injected R2 error code;
- `platform_storage_files` state/object key before and after;
- R2 object list and SHA-256;
- `platform_storage_gc` and `platform_storage_upload_gc`;
- `PRAGMA integrity_check`;
- retry result and final row/object counts.

### 7.5 Durable Object eviction

**Purpose.** Prove that socket state, subscriptions, presence leases and MQTT
cursors survive or recover predictably when a DO is evicted or hibernated.

**Status.** Partial — Miniflare evicts on demand; placement, overload and the
70–140 s idle eviction are blocked (§6.4).

**Method.**

1. Connect the peak profile's WebSocket clients to `Realtime` for one project
   and subscribe to a record channel. Confirm `connected` and a first event.
2. Use Miniflare's `unsafeEvictDurableObject("fullboard", "Realtime", { name:
   project, webSockets: "close" })` for the close case; repeat with
   `webSockets: "hibernate"` for the hibernation case
   (`crates/fullboard/worker/node_modules/miniflare/dist/src/index.d.ts:1357`).
   `"fullboard"` is the `name` set in the Miniflare options above; if the
   harness omits `name`, use the script name Miniflare reports instead.
3. Write records while the object is evicted, then reconnect and re-subscribe.
4. For MQTT, repeat against `mqtt-0` with a client that has subscribed to a
   topic; reconnect and re-subscribe.
5. Let the 90 s presence lease and one cron tick pass.

**Expected.**

- Close eviction terminates sockets; clients reconnect within 10 s.
- Hibernate eviction keeps sockets connected, discards in-memory state, rebuilds
  from DO storage on the next event, and does not duplicate events.
- Subscriptions are either still in DO storage or the client re-subscribes; the
  test records which contract holds.
- Presence without renewal expires at the 90 s lease; a renewed presence
  survives.
- MQTT cursors advance monotonically; no event is silently lost, and any
  at-least-once duplicate is recorded as a duplicate, not hidden.

**Evidence.**

- WebSocket close code/reason and reconnect timestamp per socket;
- event ids before/after; duplicate/loss list;
- `do-state.json`: socket ids, storage keys, subscription arrays, cursor values;
- `platform_presences` and `platform_presence_holds` rows;
- `platform_mqtt_cursors` and `platform_mqtt_connections` rows;
- DO/miniflare logs and alarm timestamps;
- final per-socket event count versus the number of writes.

### 7.6 Outbox backlog and cron catch-up

**Purpose.** Measure the recovery path that substitutes for a DLQ: a backlog is
drained at the documented rate and no event is lost.

**Status.** Partial — the cron and outbox behavior are real; remote queue
retention/backoff is blocked (§6.4).

**Method.**

1. Stop or fail the queue consumer (use a missing dependency or a paused
   consumer run).
2. Generate 1,000 outbox rows with a normal write mix.
3. Measure the backlog growth and the oldest age.
4. Restore the consumer and trigger cron ticks once per minute (or use the local
   `__scheduled` hook).
5. Measure the drain rate and the final `platform_event_log` count.

**Expected.**

- Cron publishes at most 100 rows/min; a write path may publish up to 100 for
  its project, so the exact drain rate depends on traffic.
- 1,000 rows clear within 15 min if no new writes arrive; with writes, the
  backlog must not grow without bound.
- Every outbox row has exactly one event-log row after the drain.
- `platform_worker_jobs` records the tick; no `failures` growth.

**Evidence.**

- `queue-samples.jsonl` (pending, oldest age, event-log rate);
- `platform_event_log` count and duplicate check;
- `platform_outbox` pending/oldest;
- `platform_worker_jobs` rows;
- serve log for the cron tick.

---

## 8. Risks and limits

### 8.1 Top risks

| # | Risk | Why it matters | First evidence to collect |
|---|---|---|---|
| K1 | **One shared D1 database, single-threaded** | every tenant and every request shares `PLATFORM`; a hot tenant's scan can delay every other tenant. D1 throughput is roughly `1 / query duration`, and the schema is not sharded per tenant | noisy-profile small-tenant p95; `EXPLAIN QUERY PLAN`; D1 error text |
| K2 | **Outbox/queue write amplification and no DLQ** | one write can enqueue up to 100 events; the queue has a 5,000 msg/s cap, batch 20, no `max_retries`/DLQ; recovery depends on cron at 100 rows/min | outbox pending/oldest; event-log rate; queue consumer logs |
| K3 | **R2 + D1 dual write** | upload does D1 reservation → R2 put → re-auth → D1 ready; a crash or R2 5xx can leave an `uploading` row or an orphan object | `platform_storage_files` state; R2 object list; GC rows |
| K4 | **Realtime hot project** | one DO per project, soft 1,000 req/s, 2,048 sockets; every pulse re-authenticates sockets and reads D1; a hot project can saturate its object and the shared D1 | WS event p95; DO request count; D1 reads per pulse |
| K5 | **Function cold start / Dynamic Worker** | user code runs in `COMPUTE_LOADER`; cold bundle load, 128 MB memory, 30 s CPU default; local Miniflare does not model edge cold start | FN-C p95; bundle load time; `platform_function_jobs` |
| K6 | **Cron has ~45 tasks in one tick** | maintenance, cleanup, mail and recovery compete with request traffic for D1; a silent task failure is only logged | `platform_worker_jobs`; cron wall time; queue lag during peak |
| K7 | **20 MB upload buffering** | form parsing + buffering + optional encryption + preview share the 128 MB isolate; concurrent 20 MB uploads can hit memory before CPU | upload p95/errors; Miniflare RSS; `Worker exceeded memory` logs if any |
| K8 | **Local numbers are not edge numbers** | no TLS, PoP, D1 replication, DO placement, real queue backoff or billed CPU; local success can hide a production failure | mark blocked scenarios; never publish local p95 as an SLO |

### 8.2 What the local campaign can and cannot conclude

**Can conclude:**

- the route is reachable and uses the expected D1/R2/DO/Queue branch;
- the application handles the failure path without a false 2xx;
- a D1 batch is atomic and the outbox is consistent;
- the queue consumer retries and the cron recovery path re-enqueues;
- the DO can rebuild from storage after eviction;
- a tenant's read/write path does not cross another tenant's data.

**Cannot conclude:**

- production latency, throughput or availability;
- D1 replication/failover behaviour;
- real R2 error rates or same-key rate limiting;
- real Queue retry/backoff/retention/DLQ behaviour;
- DO placement, overload or hibernation timing at the edge;
- billed CPU/memory compliance;
- Spectrum MQTT, Access, custom hostnames, certificates, Browser Rendering,
  email/SMS/OAuth/VCS delivery.

### 8.3 Non-goals

- No code change to make a fault injectable. The worker, config and scenarios
  stay untouched.
- No benchmark of the PHP reference. The A/B reference blockers are recorded in
  `docs/migration-status.md` ("Blocages externes") and are out of scope here.
- No production load test. A remote campaign needs credentials and resources
  that are absent (`docs/deployment.md` §16).
- No tuning of `wrangler.toml` or the D1 schema as part of this plan.

---

## 9. Execution checklist

1. Confirm `df -h ~` >= 30 GB and no other `worker-build` is running.
2. Build once; record the bundle SHA-256.
3. Create the four seed profiles (nominal, peak, noisy, fault) with deterministic
   ids; record each seed digest.
4. Run P0/P1/P2; stop on a hard-gate failure.
5. Run P3/P4 only if P2 passes; record the first saturation point.
6. Run P5; check the small-tenant isolation gate before looking at the noisy
   tenant's own p95.
7. Run R1–R3 and R5–R6; run R4 only if an R2 shim exists, otherwise mark
   **blocked**.
8. Re-run the failed run once on the same candidate to distinguish a flake from
   a regression. Do not average the two.
9. Write `report.md` with the profile table, threshold table, blocked list,
   top risks and the links to raw evidence.
10. Do not commit generated state, SQL, logs or secrets. Keep only this plan and
    the final report if the repository policy allows it.

---

## 10. Summary

| Profile | Offered HTTP | WS | Queue/msg | Function exec | Hard focus |
|---|---:|---:|---:|---:|---|
| Nominal | 60 RPS | 150 | 30/min | 45/min | mixed-path correctness and warm envelope |
| Peak | 400 RPS | 2,000 | 300/min | 300/min | D1 saturation, queue consumer, socket cap |
| Noisy tenant | 200 RPS (80% one tenant) | 2,000 | 120/min | 90/min | tenant isolation, hot collection, 20 MB uploads |

The plan is deliberately conservative: it gates on **zero lost writes, zero
cross-tenant leakage, zero false successes and a drainable queue** before it
looks at latency. The local latency numbers are useful for regression detection
only; the real edge, D1 replication, R2 5xx, Queue retry and DO eviction remain
blocked until a promoted staging environment exists.