# Capacity and cost model — Rust/Cloudflare target

**Status.** Read-only analysis of the Cloudflare target in
[`rfc/migration-rust-cloudflare.md`](../rfc/migration-rust-cloudflare.md) and
[`docs/architecture.md`](architecture.md), written 2026-11-24. It does not
change code, configuration, migrations or another document. This analysis made
no commit.

**No remote account or production metrics were used.** This workspace has no
Cloudflare account credentials, no `wrangler whoami`, and no production D1, R2,
Queues or Durable Object metrics. The local `.wrangler` state is disposable and
does not describe production. Every workload figure below is an estimate built
from the schema and code paths in this repository; every platform ceiling is
cited from Cloudflare's published documentation. No price quote or total bill
is asserted.

**Legend.**

| Mark | Meaning |
|---|---|
| **[CF]** | Published Cloudflare limit or billing rate, cited in the text. |
| **[M]** | Measured locally in this workspace on 2026-11-24 by replaying all 113 migrations into SQLite 3.45.1 with 4 KiB pages. A basis for estimates, **not** a D1 measurement. |
| **[E]** | Estimate derived from [CF], [M], or constants in the Rust source. Treat as a planning number, not a guarantee. |

Unless stated otherwise, 1 GB = 10^9 bytes and 1 MB = 10^6 bytes (the billing
convention used by the cited Cloudflare pricing pages).

---

## 1. Published limits mapped to this Worker

### 1.1 Workers runtime

| Limit | Published value | How this target uses it |
|---|---|---|
| CPU per HTTP invocation | 30 s default, 5 min max on Workers Paid | One Worker serves API, queue consumer, Cron, WebSockets and builds. A normal API request is cheap; a build, image transform or archive import is not. [CF] |
| Memory per isolate | 128 MB, including Wasm | Uploads, image previews, builds and downloaded archives are buffered whole ([R11](architecture.md#8-architectural-risks)). A 32 MiB build source plus 40 MiB expanded tree is already ~56% of the isolate. [CF] |
| Subrequests per invocation | 10,000 paid / 50 free | D1 calls, R2 calls and Queue sends count. A list page with relations can approach 1,000 D1 queries (see §4.5). [CF] |
| Simultaneous outgoing connections | 6 | The queue consumer processes its batch sequentially; each message's D1 work shares these six slots. [CF] |
| Worker size | 64 MiB uncompressed | Bundle measured at 17,677,085 B raw / 5,734,840 B gzip in [`docs/deployment.md`](deployment.md); under the limit. [CF] |
| Startup time | 1 s | A cold isolate must parse the 17.7 MiB bundle. [CF] |
| Request body | Plan-dependent: 100 MB Free/Pro, 200 MB Business, up to 5 GB Enterprise | File uploads are capped at 20 MB single / 5 MB multipart part in code, below the plan limit. [CF] |
| Response body | No enforced limit | Large list responses and file ranges are not bounded by the platform, only by memory. [CF] |
| Log data | 256 KB per request | A single large error or record dump can exhaust logging for that request. [CF] |

Sources: <https://developers.cloudflare.com/workers/platform/limits/>,
<https://developers.cloudflare.com/workers/platform/pricing/>.

### 1.2 D1 (`PLATFORM`)

| Limit | Published value | Consequence here |
|---|---|---|
| Maximum database size | **10 GB**, cannot be increased | One database holds every tenant, every record, file row, outbox event, list-cache page, site log and function execution. This is the primary hard ceiling. [CF] |
| Storage per account | 1 TB paid | Not binding before the 10 GB per-database ceiling. [CF] |
| Databases per account | 1,000,000 paid; first 100,000 included | Sharding is possible on the platform, but this Worker has one binding and no tenant routing. [CF] |
| Queries per invocation | 1,000 paid / 50 free | A 25-row page with 40 relation columns would exceed 1,000 before the HTTP response is built. [CF] |
| Simultaneous D1 connections | 6 per invocation | The Worker opens one `PLATFORM` binding and reuses it. [CF] |
| Row / string / BLOB size | 2,000,000 bytes (2 MB) | A record whose JSON response approaches 2 MB cannot be stored; a list-cache row over 2 MB fails silently as a miss. [CF] |
| SQL statement length | 100,000 bytes (100 KB) | Schema values and staged imports are split; `platform_record_import_parts` exists for this reason. [CF] |
| Bound parameters | 100 per query | Bulk writes use `json_each(?)` rather than 1,000 binds. [CF] |
| Columns per table | 100 | Widest table is `platform_monitors` at 43 columns. [CF] |
| Compound-select terms | 5 | The union views stay at 2–3 terms. [CF] |
| Query duration | 30 s | A plan/recipient cascade or project delete that touches millions of rows can hit this. [CF] |
| Query result | 50 MB | Page limit is 5,000 rows, so a 10 KB document would already return 50 MB. [CF] |
| Throughput model | One database is single-threaded: max ≈ 1 / query duration queries per second (1 ms → ~1,000 q/s; 100 ms → ~10 q/s) | A normal project API request performs at least two D1 queries (project + handler or credential), so the practical request ceiling is below the query ceiling. [CF] |

Sources: <https://developers.cloudflare.com/d1/platform/limits/>,
<https://developers.cloudflare.com/d1/platform/pricing/>.

D1 billing metrics are rows read, rows written and GB-month stored. The paid
included allowances are 25 billion rows read, 50 million rows written and 5 GB
stored per month; the published overage rates are on the cited pricing page. A
row is one row regardless of size, but an index write is an additional row, and
trigger-driven changes count. [CF]

### 1.3 R2 (`FILES`, `FUNCTIONS`, `SITES`, `BUILDS`, `AVATARS`)

| Limit | Published value | Consequence here |
|---|---|---|
| Objects per bucket | Unlimited | Object count is not a platform ceiling; the D1 rows that authorize objects are. [CF] |
| Object size | 5 TiB | The 20 MB single-upload cap in code is far below it. [CF] |
| Single-part upload | 5 GiB | The Worker caps a single part at 20 MB (`SINGLE_UPLOAD_LIMIT`, `storage/files/upload.rs:26`). [CF] |
| Multipart parts | 10,000 | Code caps at 10,000 chunks of 5 MB (`upload_range.rs`), so a nominal 50 GB maximum per object from the client side. [CF] |
| Object key length | 1,024 bytes | Keys are opaque tokens or content addresses; no issue. [CF] |
| Object metadata | 8,192 bytes | Encryption envelope and content metadata fit; do not add large metadata. [CF] |
| Concurrent writes to the same key | 1 per second | Random object keys avoid this; re-uploading the same avatar or site asset key too fast returns 429. [CF] |
| Bucket management operations | 50 per second per bucket | Not on the request path; only deploy/config. [CF] |

Sources: <https://developers.cloudflare.com/r2/platform/limits/>,
<https://developers.cloudflare.com/r2/pricing/>.

R2 bills storage in GB-month plus Class A (mutating: `PutObject`, `ListObjects`,
multipart create/complete) and Class B (reading: `GetObject`, `HeadObject`)
operations. Egress is free. Static site traffic and function bundle loads are
Class B operations per request (§1.9, §4.4). [CF]

### 1.4 Durable Objects (`REALTIME`, `MQTT`)

| Limit | Published value | Consequence here |
|---|---|---|
| Storage per object | 10 GB | `Realtime` stores socket attachments and subscription lists; one object per project. [CF] |
| Key + value size | 8 MB | A subscription list is capped at 100 entries per frame, far below. [CF] |
| WebSocket message | 32 MiB received | The Worker caps a realtime frame at 512 KB (`FRAME_BYTES`, `realtime.rs:30`). [CF] |
| Requests per object | ~1,000/s soft, single-threaded | `Realtime` serializes every pulse and every socket attachment update. [CF] |
| CPU per request | 30 s default, 5 min configurable | A pulse that re-authenticates 2,000 sockets can exhaust CPU before wall time. [CF] |
| Classes per account | 500 paid | Two classes used (`Realtime`, `MqttBroker`). [CF] |

Sources: <https://developers.cloudflare.com/durable-objects/platform/limits/>,
<https://developers.cloudflare.com/durable-objects/platform/pricing/>.

`Realtime` names one object per project (`realtime.rs:236,246`); `MqttBroker`
uses 16 global shards (`mqtt.rs:26,90`), not per-project shards. DO billing
meters requests (HTTP, RPC, WebSocket messages at a 20:1 ratio, alarms),
duration in GB-s while active, and SQLite rows/storage. [CF]

### 1.5 Queues (`EVENTS`)

| Limit | Published value | Consequence here |
|---|---|---|
| Message size | 128 KB | Messages carry ids/wakes, not record payloads, so the id-only `Delivery` union stays small. [CF] |
| Consumer batch | up to 100; configured `max_batch_size = 20`, `max_batch_timeout = 5` | 20 messages per invocation; each does at least one D1 batch. [CF] |
| `sendBatch` | 100 messages or 256 KB | `publish_project` sends at most 100 outbox ids. [CF] |
| Message throughput | 5,000 messages/s per queue | Above what one D1 database can process; D1 is the real ceiling. [CF] |
| Retention | up to 14 days (4 days default) | A queue outage longer than the configured retention loses the wake; the D1 outbox is the recovery source. [CF] |
| Backlog | 25 GB per queue | A high-fan-out messaging campaign can approach this before D1 does. [CF] |
| Retries | 100 max; no DLQ and no `max_retries` set here | A poison message is retried then dropped; Cron recovery is the safety net. [CF] |
| Concurrent consumers | 250 | Builds and messaging can occupy consumer slots. [CF] |
| Consumer duration | 15 min | A build that runs longer is killed; the lease expires and the build is retried. [CF] |

Sources: <https://developers.cloudflare.com/queues/platform/limits/>,
<https://developers.cloudflare.com/queues/platform/pricing/>.

Queues bills one operation per 64 KB written, read or deleted; a message
normally costs three operations (write, read, delete). [CF]

### 1.6 Cron

| Limit | Published value | Consequence here |
|---|---|---|
| Schedule granularity | Five-field cron; `* * * * *` is the finest expression, i.e. **1 minute** | Every sweep, outbox catch-up and schedule planner runs at most once a minute. [CF] |
| Wall time | 15 min per invocation | A tick with ~45 tasks that each do D1 work must finish inside this. [CF] |
| CPU time | 5 min for intervals under 1 h; 15 min for intervals of 1 h or more | The 1-minute tick gets 5 min CPU, not 15. [CF] |
| Triggers per account | 1,000 paid | One trigger used. [CF] |

Source: <https://developers.cloudflare.com/workers/configuration/cron-triggers/>.

### 1.7 Email (`AUTH_EMAIL`)

| Limit | Published value | Consequence here |
|---|---|---|
| Recipients per email | 50 | The Worker sends one recipient per email. [CF] |
| Message size | 25 MiB including attachments | HTML templates are far below. [CF] |
| Custom header size | 16 KB | Not a constraint. [CF] |
| Daily sending limit | Account-specific, starts conservative and scales with reputation | There is no fixed number to plan against; a large invite or verification burst can hit `E_DAILY_LIMIT_EXCEEDED`. [CF] |

Source: <https://developers.cloudflare.com/email-service/platform/limits/>.

### 1.8 Worker Loaders / Dynamic Workers (`COMPUTE_LOADER`)

| Limit | Published value | Consequence here |
|---|---|---|
| Concurrent Dynamic Workers per Worker request | 4 | A function/site invocation uses one; nested fan-out is bounded at four. [CF] |
| Concurrent per Durable Object | 10 | Not used by this Worker's execution path. [CF] |
| CPU / subrequests | Inherits Workers plan limits; custom `limits.cpuMs` / `subRequests` can lower them | A guest function can consume the parent's 128 MB and 5 min CPU budget unless limited. [CF] |

Source: <https://developers.cloudflare.com/dynamic-workers/platform/limits/>.

The retrieved page publishes the concurrency limits only; bundle size/count and a
separate price are not published there. The parent isolate's 128 MB and the
four-concurrent-worker limit are therefore the planning caps for guest
execution, plus the guest CPU limit configured per invocation. [CF]/[E]

### 1.9 What is *not* a limit

- **No per-tenant quota exists in the Worker.** One D1 database, one queue, one
  Worker and one R2 namespace serve every project. `project_id` is the only
  tenant key; there is no database-level row security. [architecture.md §5.1](architecture.md#51-d1-topology-and-tenant-model)
- **No edge cache on API or static-site responses.** The only application cache
  is `platform_list_cache` in D1, opt-in via `ttl` (0–86,400 s); record writes
  do not invalidate it (catalog changes delete the affected rows). Static sites
  are served from R2 through the Worker, not from the Cloudflare cache
  (`static_sites.rs:70-86`). [architecture.md §5.7](architecture.md#57-cache)
- **No per-project Worker or Durable Object shard for MQTT.** `Realtime` is
  per project, but MQTT is 16 global shards (`mqtt.rs:26,90`).

### 1.10 Application-level body limits

These are code constants, not Cloudflare limits; they bound what one request can
carry before the platform limits above apply. All values **[E]**.

| Surface | Limit | Source |
|---|---|---|
| Storage single upload | 20 MB | `storage/files/upload.rs:26` (`SINGLE_UPLOAD_LIMIT`) |
| Storage multipart part | 5 MB, 10,000 parts | `upload_range.rs:1-2` |
| Compute source archive | 32 MiB compressed, 40 MiB expanded, 512 paths | `compute_builds/archive.rs:11-13` |
| Function execution input | 10 MB | `project/function_executions/create.rs:25` |
| GraphQL input / output / upload | 512 KB / 4 MB / 20 MB | `graphql.rs:26-28` |
| Realtime frame | 512 KB, 100 subscriptions, 100 channels | `realtime.rs:30,466-478` |
| Realtime rate | 120 messages/minute/socket | `realtime.rs:291` |
| S3 PUT / list | 32 MB / 10,000 keys | `s3.rs:38-40` |

These caps mean a request can be well inside the Cloudflare request-body limit
and still be rejected by the Worker, or buffered at a size that pressures the
128 MB isolate.

---

## 2. Measured schema and row footprint

All values in this section are **[M]**: a local SQLite replay of
`crates/fullboard/worker/migrations/` on 2026-11-24, 4 KiB pages, after `VACUUM`.
They are not D1 page measurements, but they are the best local basis for the
estimates in §3.

### 2.1 Baseline

| Measure | Value |
|---|---:|
| Migration files | 113 |
| Logical tables | 144 |
| FTS5 virtual tables | 13 (65 shadow tables) |
| Views | 21 |
| Triggers | 160 |
| Explicit indexes | 171 |
| Empty database with all migrations | **2,560,000 bytes (2.56 MB)** |
| Widest table | `platform_monitors`, 43 columns |
| Tables with `project_id` | 133 of 144 |

The replay stopped once on a duplicate `CREATE TABLE platform_video_profiles`
block in `0111_project_platform.sql` (the same table is created by
`0107_videos.sql`). The measurement was completed by removing that duplicate
statement **in a temporary copy only**; no repository file was changed. Treat
the migration replay as needing a fix before it can be used as a clean production
gate. The empty-database figure excludes the duplicate index only, which is
negligible at this scale.

### 2.2 Measured row sizes

| Table | Sample JSON | Bytes per row after `VACUUM` | Notes |
|---|---:|---:|---|
| `platform_data_records` | 353 B | 604 B | Small document, table + primary index + order index |
| `platform_data_records` | 1,416 B | 2,200 B | Medium document; overflow pages amplify |
| `platform_data_records` | 15,365 B | 16,542 B | Near the practical 2 MB limit, row overhead is ~8% |
| `platform_outbox` | 353 B payload | 540 B | Audit + event journal |
| `platform_outbox` | 1,416 B payload | 2,076 B | Same amplification as records |
| `platform_realtime_acl` | 2 ACL roles | 80 B | One row per record/file/presence event |
| `platform_list_cache` | 25 × 353 B docs | 9,318 B | 8,875 B of JSON + ~443 B overhead |
| `platform_usage_gauges` | scalar | 102 B | 14 gauges per project per changed sweep |
| `platform_sessions` | one session | 356 B | Secret digest + timestamps |
| `platform_messaging_delivery_recipients` | one target | 246 B | One row per recipient per message |
| `platform_site_logs` | 445 B log | 637 B | One row per static-site request |
| `platform_record_search` (FTS5) | 10 terms | 160 B | 10,000 rows measured; text-dependent |

### 2.3 D1 footprint formula

For planning, the D1 footprint of a tenant is:

```
D1 bytes ≈ 2.56 MB baseline
         + Σ record rows      (JSON + 250–800 B overhead, measured)
         + Σ FTS rows         (~160 B per 10-term row; text-dependent)
         + Σ 7-day outbox     (events/day × 7 × ~0.54–2.1 KB)
         + Σ list cache       (~0.44 KB per cached page + documents JSON)
         + Σ site/function logs (retained 14 days; ~0.64 KB per site request)
         + users, sessions, memberships, catalog, compute, messaging rows
```

The outbox and the two request-log tables are the three largest non-record
consumers, and all three are driven by request volume rather than by stored
content. A tenant can have few records and still fill D1 with traffic.

### 2.4 Records-only ceilings at 10 GB

These ignore outbox, logs, cache and every other table, so they are upper
bounds. [E]

| Stored record size | Implied rows before 10 GB |
|---|---:|
| 0.76 KB (0.35 KB JSON + FTS) | ~13.0 million |
| 2.36 KB (1.4 KB JSON + FTS) | ~4.2 million |
| 2.96 KB (1.5 KB JSON + FTS) | ~3.4 million |
| 16.7 KB (15 KB JSON + FTS) | ~0.6 million |

With the request-log and outbox load of the large profile in §3, the practical
record ceiling falls to roughly **2.2 million** (est.).

---

## 3. Tenant profiles

### 3.1 Assumptions

- Profiles are **per tenant**, where a tenant is one organization with one or
  more Appwrite projects. The platform runs all tenants in one D1 database.
- Average record JSON: 0.35 KB (small), 1.2 KB (medium), 1.5 KB (large). Row
  overhead and FTS come from §2.2/§2.3; these are estimates, not measured
  production documents.
- Mutations are ~20% of API requests; each mutation writes ~8 D1 rows including
  indexes, triggers, outbox and ACL (est.).
- Average Worker CPU is 8 ms per request (est.); builds are separately counted.
- Function executions are 10,000/month (small), 100,000/month (medium) and
  1,000,000/month (large); each retains a ~0.7 KB execution row for 14 days.
- One outbox event per mutation, retained 7 days. One site-log row per static
  pageview and one function-execution row per execution, retained 14 days.
- "Messages" means messaging messages created per month, not recipients. A
  single message to 1 million subscribers is one message and one million
  recipient rows.

### 3.2 Workload profile

| Profile | Projects | Users | Records | Files / R2 bytes | Messages / mo | Realtime sockets | Builds / mo | Requests / mo | Events / day | Site pageviews / mo |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Small self-hosted | 1 | 1,000 | 100,000 | 2,000 / 2 GB | 10,000 | 100 | 30 | 250,000 | 10,000 | 100,000 |
| Medium | 5 | 25,000 | 1,000,000 | 20,000 / 50 GB | 200,000 | 500 | 200 | 5,000,000 | 50,000 | 1,000,000 |
| Large | 20 | 100,000 | 1,500,000 | 100,000 / 500 GB | 2,000,000 | 2,000 | 1,000 | 30,000,000 | 100,000 | 10,000,000 |

All values **[E]**. "Files" counts ready `platform_storage_files` rows; R2 bytes
is the stored object volume, not the sum of `sizeActual` alone.

Per-project averages: small 1 project; medium 200,000 records, 5,000 users,
4,000 files, 100 sockets, 40 builds; large 75,000 records, 5,000 users, 5,000
files, 100 sockets, 50 builds. The large tenant is wide rather than deep: it has
many small projects, not one huge project. A *single* large project with 2,000
sockets or 5 million records breaks different limits (§4.3, §4.1).

### 3.3 Storage and platform fit

| Profile | Est. D1 used | D1 % of 10 GB | Est. D1 breakdown | R2 stored | Queue ops / mo | DO requests / mo |
|---|---:|---:|---|---:|---:|---:|
| Small | 0.19 GB | 1.9% | records 76 MB, outbox 38 MB, site logs 30 MB, other 46 MB | 2 GB | 0.9 M | 0.18 M |
| Medium | 3.5 GB | 35% | records 2.4 GB, outbox 245 MB, site logs 297 MB, exec logs 35 MB, cache/other 0.5 GB | 50 GB | 4.5 M | 0.9 M |
| Large | 8.8 GB | 88% | records 4.2 GB, outbox 560 MB, site logs 2.97 GB, exec logs 350 MB, cache/other 0.7 GB | 500 GB | 9.0 M | 3.5 M |

All values **[E]**, from §2.3 and the workload table. Queue operations assume
three operations per message. DO requests assume 5,760 `Realtime` alarm
invocations per active project per day (one every 15 s, `realtime.rs:32`) plus
pulses; they exclude MQTT alarms. See §6 for the billing-unit model.

**The large profile is at the wall.** 8.8 GB leaves ~1.2 GB. At 100,000
events/day the outbox sweep can remove only 72,000/day (§4.2), so the outbox
grows by ~28,000 rows/day, or ~22 MB/day at 0.8 KB/row. Headroom is exhausted in
roughly **55 days** without a traffic change. Doubling the site to 20 million
pageviews adds ~3 GB more (to ~6 GB of retained `platform_site_logs`) and
exceeds 10 GB immediately (est.).

**The practical record ceiling is lower than the records-only one.** Records-only
capacity is ~4.2 million medium documents, but the large profile's request logs
and outbox consume 3.9 GB before records. Practical ceiling for that workload is
~2.2 million records (est.).

### 3.4 Per-request consumption

All values **[E]**. "Statements" counts D1 statements, including the
authentication queries; a `db.batch()` counts as one query against the 1,000
query/invocation limit but still executes every statement.

| Request path | D1 statements | Rows read | Rows written | R2 ops | Queue messages | Notes |
|---|---:|---:|---:|---:|---:|---|
| Guest read (public record/file) | 2 | 2–5 | 0 | 0–1 | 0 | Project lookup + handler |
| Session read | 3–4 | 5–20 | 0 | 0–1 | 0 | `access.rs:322`, `session.rs:85-101`; membership role subquery |
| Console/admin read | 4–6 | 20–100 | 0 | 0–1 | 0 | `project::GRANTED` joins console team/membership |
| Record create | 5–13 | 5–20 | 4–12 | 0 | 1 | One batch: guard, write, outbox, relations (`records/writes.rs:760-835`); triggers add FTS/sequence/ACL |
| Record list, 25 + total | 4 | up to 5,025 | 0–2 | 0 | 0 | `count(*)` is capped at 5,000 (`catalog_page.rs:93-99`); cache writes only if `ttl > 0` |
| Record list, 25 + total + 3 many-to-many | ~79 | 5,025 + edges | 0–2 | 0 | 0 | One extra query per record per many-to-many relationship (`records.rs:656-694`) |
| File upload ≤20 MB | 4–6 | 3–10 | 2–3 | 1 put | 1 | Single request; larger files use multipart parts |
| File download | 3–4 | 3–6 | 0 | 1–2 get | 0 | Range requests may issue multiple gets (`storage/files/delivery.rs`) |
| Static site GET | 3 | 3–6 | 1 | 1 get | 0 | Domain rule + asset lookup + `platform_site_logs` insert (`compute_runtime.rs:64-97`, `static_sites.rs:70-86`, `site_logs.rs:178-225`) |
| Function execution | 5–8 | 10–30 | 4–6 | 1 get | 1 | Bundle read + verify from `BUILDS` (`compute_runtime.rs:255-270`); guest CPU is additional |
| Message send, per 64 recipients | 2–3 pages | 64 | 64–128 | 0 | 1 per 256 recipients | `PAGE = 64`, `PAGES_PER_WAKE = 4` (`messaging/dispatch/recipients.rs:9`, `dispatch.rs:16`) |
| Realtime event, per matched socket | 1 pulse per 4 events + 1 auth per socket | 4 + sockets | 0 | 0 | 0 | `delivery::BATCH = 4`; `self.viewer()` re-queries D1 per matching socket (`realtime.rs:646-688`) |
| Cron tick | 10–50 | 50–500 | 0–1,400 | 0–2 | 0 | ~45 tasks; most are interval-gated; `stats.resources` writes 14 gauges per project |

---

## 4. Scaling bottlenecks and hard limits

Ordered by how soon they bind on the profiles above. Each item separates a
**platform** ceiling ([CF]) from a **current implementation** ceiling ([E] from
code constants), because the second can be raised by code without changing
Cloudflare.

### 4.1 D1 is one single-threaded 10 GB database

**Limit.** 10 GB per database, not increaseable; one database is single-threaded;
throughput is approximately `1 / average query duration` queries per second. [CF]

**Evidence.** `wrangler.toml` declares one `PLATFORM` binding; every table is in
`crates/fullboard/worker/migrations/`; `platform_data_records` is one shared
table for every project/database/collection (`0009_data_records.sql`);
`platform_outbox`, `platform_list_cache`, `platform_site_logs`,
`platform_function_executions` and the FTS shadow tables share the same file.

**Impact.** A hot tenant's writes, a large list count, a record backfill or a
project delete all serialize on the same database. At a 5 ms average query, the
whole platform is capped near 200 queries/s; because a normal project API
request performs at least two D1 queries, the request ceiling is roughly
**50–100 requests/s** before queueing and overload (est.). A 30 s project or
collection delete that cascades millions of rows blocks or times out other
tenants.

**Early signal.** D1 `overloaded` errors, p95 query latency, database size
crossing 7 GB.

**Direction.** Per-tenant or per-shard D1 databases behind a routing layer, or a
move of high-volume derived data (site logs, executions, usage events) out of
D1. This is an architecture change, not a configuration change.

### 4.2 The outbox retention sweep caps sustainable events at 72,000/day

**Limit. [E]** `maintenance.outbox` runs every 10 minutes and deletes at most
500 rows (`workers/maintenance.rs:21,34-55`; `events.rs:157`). That is
**500 × 6 × 24 = 72,000 dispatched events/day** in steady state.

**Evidence.** `BATCH: i32 = 500`; interval `10 * workers::MINUTE`; retention
default 7 days (`EVENT_RETENTION`). The sweep only deletes rows with
`dispatched_at` set and no `platform_function_event_payloads` reference.

**Impact.** Any tenant or platform above 72k events/day accumulates outbox rows
without bound even though each row is "expired". At 540 B/row, 100k events/day
adds ~15 MB/day net. At 1 million events/day it adds ~540 MB/day and fills a
10 GB database in ~18 days (est.). The outbox is also the realtime resume
journal and the audit trail; deleting faster is not free. Because
`platform_outbox.id` is `INTEGER PRIMARY KEY` without `AUTOINCREMENT`, a fully
pruned outbox can restart ids and hide events from a client holding an old
cursor ([`docs/data-model.md` §6.3](data-model.md#63-schema-risks)).

`maintenance.usage_events` has the same shape: 2,000 rows per hour = **48,000
rows/day** (`workers/maintenance.rs:22,102-116`) for a series retained 180 days.
Once the missing usage writer lands, a request volume above 48k usage events/day
makes `platform_usage_events` grow without bound, because the sweep only offsets
48k rows/day.

**Early signal.** `SELECT count(*) FROM platform_outbox WHERE dispatched_at IS NULL`
and the daily dispatched count; both should stay under the sweep ceiling.

**Direction.** Batch size or interval change (code), or archive dispatched
events to R2/analytics and keep only the realtime window in D1.

### 4.3 Realtime fan-out re-authenticates every socket on every matching event

**Limit. [CF]/[E]** One `Realtime` object per project, 2,048 connections
(`realtime.rs:31`, a code cap), ~1,000 requests/s soft, single-threaded, 128 MB.

**Evidence.** A pulse reads up to 4 outbox rows (`delivery::BATCH = 4`,
`realtime/delivery.rs:12`). For each event, for each socket whose subscriptions
match, the code calls `self.viewer(...)`, which calls `session::resolve_jwt` and
therefore D1 (`realtime.rs:646-688`, `realtime.rs:73`). It also serializes the
socket attachment and writes it back (`store.set_alarm` and
`serialize_attachment`).

**Impact.** With 1,000 matching sockets and one event, that is 1,000 D1 auth
queries for a single event. If each query takes 1 ms, 1,000 queries/s is the
entire single-threaded D1 capacity (§4.1). A 2,048-socket project receiving one
matching event/s can saturate the platform's database by itself. The DO also
serializes 2,048 attachment updates per event, so the DO becomes CPU-bound
before the network does (est.).

**Early signal.** `platform_presences` count per project approaching 1,500;
D1 read latency spikes correlated with realtime traffic; DO CPU/error rate.

**Direction.** Cache viewer authorization for a short TTL inside the DO, batch
the per-socket revalidation, or move the resume/authorization check out of the
per-event loop. Currently every event pays it.

### 4.4 Static sites and functions write a D1 row on every request

**Limit. [E]** `platform_site_logs` and `platform_function_executions` each prune
at most 1,000 rows per minute (`project/site_logs.rs:245-259`,
`project/function_executions.rs:315-329`, called every Cron tick). That is
**1.44 million rows/day** each.

**Evidence.** `static_sites.rs:70-86` resolves the domain, looks up the asset in
`platform_site_assets`, reads R2, then calls `target.append(...)` before
returning. `append` inserts a full JSON log row (`site_logs.rs:178-225`). There
is no edge cache and no sampling. Function executions create a row, a job row
and an outbox event per execution.

**Impact.** A static site with 10 million pageviews/month produces ~30 million
D1 statements (domain rule + asset lookup + log insert), ~10 million D1 log
inserts and ~10 million R2 Class B gets per month. Retained 14 days, the logs
are ~4.67 million rows × 637 B = **~3.0 GB of D1** (est.). Site TTFB also
includes the log insert, so a 100-pageview/s burst means ~100 serialized D1
writes/s just for logging. This is the largest non-record D1 consumer in the
large profile.

**Early signal.** `platform_site_logs` rows/day > 1M, oldest row older than 14
days after a sweep, or page latency correlated with log-table growth.

**Direction.** Sample or buffer site/function logs outside the request path
(Queue or R2/analytics), or serve static assets from Cloudflare cache/static
assets instead of a Worker + D1 lookup per request.

### 4.5 List reads amplify: 5,000-row count, 5,000-page limit, N+1 relations

**Limit. [CF]/[E]** The query parser allows `limit` up to 5,000
(`database_queries.rs:554-560`); default is 25. `count(*)` is capped at 5,000
(`catalog_page.rs:93-99`). Pagination offset is unbounded in the parser.

**Evidence.** `records.rs:656-694` runs one `platform_record_relations` query
per many-to-many relationship column per record in the page. A 25-row page with
3 such columns is ~75 extra queries; a 100-row page is ~300; a 5,000-row page
would exceed the 1,000 D1 queries/invocation limit before relations finish.

**Impact.** A single `limit=5000&total=true` request can read 5,000 rows, run
5,000 relation lookups and build a response near the 50 MB result ceiling. With
`ttl > 0`, the documents half is cached, but the cache row can exceed 2 MB at
~1,600 medium documents (1.2 KB each) and then fails silently as a miss
(`records/cache.rs:99-175`).

**Early signal.** `platform_list_cache` row count and `length(documents)`;
`X-Appwrite-Cache: miss` rate; D1 rows read per list endpoint.

**Direction.** Cap `limit`, cap relation expansion for large pages, and cache
relation edges or page fragments instead of N+1 queries.

### 4.6 Queue recovery is 100 events/minute and can duplicate work

**Limit. [E]** `publish_pending` selects at most 100 undispatched outbox rows
per Cron tick (`events.rs:257-258`), i.e. **100/min = 144,000/day**. `publish_project`
also selects up to 100 pending rows per mutation (`events.rs:266-273`).

**Evidence.** The normal path sends the mutation's events immediately in
`wait_until`; the Cron is the recovery path. If a project has a backlog, every
new mutation re-selects and re-sends up to 100 already-pending events.

**Impact.** A one-hour queue outage with 100,000 pending events takes ~16.7
hours to drain at 100/min. During a backlog, each mutation can enqueue 100
messages, so the queue sees O(pending) amplification rather than O(1). The
consumer has no DLQ and no `max_retries` (`wrangler.toml:51-58`); a message that
keeps failing is dropped and recovered only by Cron.

**Early signal.** `platform_outbox` pending count and oldest id; queue backlog
and oldest message age.

**Direction.** Raise the recovery batch, drain per project with a cursor, and
avoid re-sending rows already in flight (a claimed/lease column).

### 4.7 Messaging fan-out is bounded by 64-recipient pages and plan cascades

**Limit. [E]** Each plan wake advances at most 4 pages of 64 recipients = **256
recipients per queue message** (`dispatch.rs:16`,
`dispatch/recipients.rs:9`). MQTT native delivery is 12 recipients per wake
(`dispatch/mqtt.rs:13`). `announce` runs three 32-row queries per tick
(`dispatch.rs:45,57,79`). Plans are pruned at 500/hour = 12,000 plans/day
(`workers/maintenance.rs:80-98`).

**Evidence.** Recipients are one row each in
`platform_messaging_delivery_recipients` (246 B measured, plus indexes). Plan
deletion cascades all recipient rows in one `DELETE`.

**Impact.** A 1-million-recipient message creates ~1 million recipient rows
(~246 MB plus indexes, est.) and ~3,906 queue messages. It is feasible over
time, but one such campaign is a multi-hour D1 write burst, and deleting the
plan can cascade a million rows in one statement, approaching the 30 s query
limit. More than 12,000 messages/day leaves the delivery journal behind even if
each message is terminal.

**Early signal.** Recipient rows per message, non-terminal plan age, oldest
`touched_at_ms`, prune backlog.

**Direction.** Chunk plan deletion, store recipients outside D1 for very large
campaigns, or stream delivery from a queue without materializing every
recipient.

### 4.8 Builds are memory- and CPU-heavy in a 128 MB isolate

**Limit. [E]/[CF]** Source archive 32 MiB, expanded 40 MiB, 512 paths
(`compute_builds/archive.rs:11-13`). Queue consumer wall time 15 min, CPU 30 s
default / 5 min max, memory 128 MB. [CF]

**Evidence.** The archive is downloaded from R2, buffered, decompressed and
parsed in memory; the output is written back to R2. There is no disk. A large
archive plus JSON/stack can approach the isolate limit ([R11](architecture.md#8-architectural-risks)).

**Impact.** An assumed 30 s build consumes 30,000 CPU ms. **1,000 builds/month
at an assumed 30 s each consumes the entire 30 million CPU-ms monthly
allowance** (est.). A burst of 100 builds is 3 million CPU ms, and the queue
consumer concurrency (250) is not the constraint; CPU and memory are. A failed
build retries after a 120 s lease (`LEASE_MS`) and can repeat the CPU cost.

**Early signal.** Build lease age > 5 min, build queue depth, build failure
rate, CPU time per build.

**Direction.** Offload builds to a container/Workflow or a dedicated Worker with
streaming extraction; cap build concurrency per tenant.

### 4.9 Cron's one-minute floor and 32-row schedulers

**Limit. [CF]/[E]** Cron granularity is one minute. Function schedule planning
selects 32 rows per tick (`function_executions/recurring.rs:69`); function job
dispatch selects 32 per tick (`jobs.rs:125`); build recovery selects 100 per
tick (`compute_builds.rs:84`); stats covers 50 projects per 10-minute run
(`workers/stats.rs:34`).

**Impact.** 32 schedules/min = **46,080 scheduled function wakes/day**; 32
jobs/min = 46,080 recovery dispatches/day. A tenant with 1,000 functions on a
one-minute schedule needs 1.44 million wakes/day, 31× the planner ceiling. The
stats sweep covers 7,200 projects/day, so a 100,000-project platform has
two-week-old gauges.

**Early signal.** `platform_function_schedules.cursor_ms` lag, due rows older
than 1 minute, `platform_worker_jobs` stale for `stats.resources`.

**Direction.** Batch schedule discovery (one query for all due rows), or shard
schedules across Queue messages; Cron is not a scheduler for per-minute
fan-out at this scale.

### 4.10 Transactional mail is limited to 16 pending messages per tick

**Limit. [E]** `account/email_tokens/delivery.rs:59` and
`account/mfa/delivery.rs:49` select `LIMIT 16` pending messages per Cron tick.
At one tick/minute that is **23,040 messages/day**. Inline sends are not queued
and are not subject to this limit, but retries and scheduled verification mail
are.

**Impact.** A 100,000-user onboarding or invitation burst cannot drain through
the retry path in a day. The Cloudflare daily sending quota is account-specific
and can reject earlier (`E_DAILY_LIMIT_EXCEEDED`). [CF]

**Early signal.** `platform_account_tokens` `delivery_state = 'sending'` or
`uncertain`, mail backlog count, any `failed` state.

**Direction.** Raise the batch, or move mail to a Queue consumer with its own
concurrency and provider rate limit.

### 4.11 Durable Object alarms and MQTT shards are shared cost centers

**Limit. [CF]/[E]** One DO per project for realtime; 16 global MQTT shards; 2,048
WebSocket sockets per shard/object (code cap); ~1,000 req/s per object.

**Evidence.** Realtime sets a 15 s alarm (`realtime.rs:32`) and pulses every
200 ms while a backlog exists (`realtime.rs:646`). MQTT sets a 3 s maintenance
alarm (`mqtt.rs:27`) and accepts up to 2,048 WebSocket sockets per shard
(`mqtt.rs:104`).

**Impact.** 5,760 realtime alarms/day per active project = 172,800/month.
Six active projects consume the 1 million included DO requests before any user
event (est.). Each active MQTT shard has 28,800 alarms/day (one every 3 s); all
16 shards is 460,800/day (13.8 million/month). MQTT connections are spread
randomly across the 16 shared shards, so a hot tenant consumes capacity across
all of them rather than owning one; a hot realtime project hits its own 2,048
cap and returns "Too many open connections" (`realtime.rs:384`).

**Early signal.** DO request/error rate, realtime connections per project,
`platform_mqtt_connections` per project, alarm duration.

**Direction.** Longer idle alarm interval, hibernation-friendly event delivery,
per-project MQTT sharding or connection quotas.

### 4.12 R2 and Worker memory constraints

- **R2 objects are unlimited, operations are not free.** Every file download is
  a Class B get; every function execution reads its bundle from `BUILDS`; every
  static pageview reads one asset. A 10M-pageview site is 10M Class B
  operations/month, exactly the free tier's 10M included (est., §6). [CF]
- **Same-key writes are limited to 1/s.** Random file keys avoid it; fixed
  avatar/site keys can hit 429 on rapid overwrite. [CF]
- **Worker memory is 128 MB.** A 20 MB single upload plus encryption/compression
  buffers, a 32 MB build archive plus 40 MB expanded tree, or an image preview
  can approach it. Streaming is not used for these paths ([R11](architecture.md#8-architectural-risks)). [CF]
- **D1 row 2 MB.** A record JSON near 2 MB cannot be stored, and a list-cache
  row over 2 MB silently misses (§4.5). [CF]

### 4.13 Trigger write amplification

There are 160 triggers and 171 explicit indexes. A record insert fires the
sequence trigger, FTS triggers, realtime ACL trigger and outbox trigger, and
maintains the primary key plus the order index. D1 counts each changed row,
including trigger changes (`crates/fullboard/worker/src/workers/mod.rs` note in
[`docs/data-model.md`](data-model.md#53-triggers)). The measured 604 B row for a
353 B document includes the table and its indexes; the write count is higher
than one. Plan **4–12 rows written per record mutation** (est.), not one.

### 4.14 Hot tenant and blast radius

| Shared resource | Isolation | What a hot tenant can do |
|---|---|---|
| D1 `PLATFORM` | `project_id` predicate only | Saturate query throughput, fill 10 GB, make every tenant slow or fail |
| Queue `EVENTS` | project-tagged messages, one consumer | Fill the 25 GB backlog, starve builds/mail/realtime wakes |
| `Realtime` DO | one per project | Hit its own 2,048 cap; its pulses can still saturate D1 for everyone |
| `MqttBroker` | 16 global shards | Occupy a shard shared with other tenants, up to 2,048 sockets |
| R2 buckets | shared bucket namespace | Drive Class B operation volume and GC backlog |
| Cron | one trigger, ~45 tasks | One slow sweep delays every other sweep in the same tick |

There is no per-tenant CPU, memory, row or operation quota in the Worker. The
only per-tenant capacity cap is the realtime connection count.

---

## 5. Observability plan

### 5.1 Signals available today

| Signal | Source | What it answers |
|---|---|---|
| Process health | `/v1/health`, `/v1/health/db`, `/v1/health/storage`, `/v1/health/cache`, `/v1/health/pubsub` | Is D1/R2/cache/DO reachable? Not a capacity signal. |
| Cron ledger | `platform_worker_jobs` | Last start/finish/success, runs, failures, observed rows, cursor, last error per gated task |
| State gauges | `platform_usage_gauges` | 14 per-project counts: users, teams, sessions, databases, collections, documents, buckets, files, storage, functions, sites, deployments, messages, topics |
| Event series | `platform_usage_events` | Per-project metric series; **no Worker writer today**, so empty unless imported |
| Outbox | `platform_outbox` | Pending events, oldest age, dispatch/retention backlog |
| Queue | `wrangler queues info` / `consumer list` | Backlog, oldest message, retry rate |
| D1 | `wrangler d1 info` / `wrangler d1 insights` / Cloudflare analytics | Database size, rows read/written, query latency |
| R2 | `wrangler r2 bucket info` / dashboard | Stored bytes, operation counts |
| DO | dashboard metrics / `wrangler tail` | Requests, errors, duration, storage |
| GC ledgers | `platform_storage_gc`, `platform_storage_upload_gc`, `platform_compute_build_objects` | R2 deletions waiting to run |
| Delivery ledgers | `platform_messaging_delivery_plans`, `_recipients`, `platform_webhook_deliveries` | Fan-out progress and backlog |

The repository has no `[observability]` block, no alert configuration and no
metric export (`wrangler.toml:1-74`; [`docs/operations.md` §10.4](operations.md#104-known-blind-spots)).
`platform_worker_jobs` is the only durable record of a Cron failure. [E]

### 5.2 Queries to run

**D1 size attribution** (approximate; add 50–100% for indexes, FTS and page
overhead, and use `wrangler d1 info` for the real size):

```sql
SELECT 'platform_data_records' AS table_name, count(*) AS rows,
       sum(length(response)) AS json_bytes FROM platform_data_records
UNION ALL SELECT 'platform_outbox', count(*), sum(length(payload)) FROM platform_outbox
UNION ALL SELECT 'platform_list_cache', count(*), sum(coalesce(length(documents),0)) FROM platform_list_cache
UNION ALL SELECT 'platform_site_logs', count(*), sum(length(response)) FROM platform_site_logs
UNION ALL SELECT 'platform_function_executions', count(*), sum(length(response)) FROM platform_function_executions;
```

**Outbox age and drain headroom:**

```sql
SELECT count(*) AS pending,
       min(id) AS oldest_id,
       min(created_at) AS oldest_created_at,
       (julianday('now') - julianday(min(created_at))) * 1440 AS oldest_minutes
FROM platform_outbox
WHERE dispatched_at IS NULL;

SELECT count(*) AS dispatched_today
FROM platform_outbox
WHERE dispatched_at >= strftime('%Y-%m-%dT%H:%M:%fZ','now','start of day');
```

**Cron health:**

```sql
SELECT name, runs, failures, observed, last_error,
       (CAST(unixepoch('subsec')*1000 AS INTEGER) - last_success_ms) / 60000 AS stale_minutes
FROM platform_worker_jobs
ORDER BY stale_minutes DESC;
```

**Realtime and MQTT presence:**

```sql
SELECT project_id, count(*) AS presences
FROM platform_presences GROUP BY project_id ORDER BY presences DESC LIMIT 20;

SELECT project_id, count(*) AS mqtt_connections
FROM platform_mqtt_connections GROUP BY project_id ORDER BY mqtt_connections DESC LIMIT 20;
```

Neither table is a socket count: `platform_presences` only covers sockets that
asked for presence, and `platform_mqtt_connections` is the MQTT lease table. The
actual `Realtime` socket count lives in DO storage and has no query API. This is
a blind spot.

**Request-log headroom:**

```sql
SELECT count(*) AS rows, min(created_at_ms) AS oldest_ms
FROM platform_site_logs;
SELECT count(*) AS rows, min(created_at_ms) AS oldest_ms
FROM platform_function_executions;
```

**Messaging fan-out:**

```sql
SELECT project_id, message_id, count(*) AS recipients
FROM platform_messaging_delivery_recipients
GROUP BY project_id, message_id ORDER BY recipients DESC LIMIT 10;

SELECT project_id, message_id, phase, cursor,
       (CAST(unixepoch('subsec')*1000 AS INTEGER) - touched_at_ms) / 1000 AS age_seconds
FROM platform_messaging_delivery_plans
WHERE phase NOT IN ('ready','failed')
ORDER BY touched_at_ms LIMIT 20;
```

**GC backlog:**

```sql
SELECT count(*) AS pending, min(remove_after_ms) AS oldest_ms FROM platform_storage_gc;
SELECT count(*) AS pending, min(cleanup_from_ms) AS oldest_ms FROM platform_compute_build_objects;
```

### 5.3 Thresholds

These are proposed operating thresholds, not implemented alerts. They are tied
to observed tables or Cloudflare metrics, not to a fabricated SLO.

| Signal | Warning | Critical | Why |
|---|---:|---:|---|
| D1 database size | 7.0 GB (70%) | 8.5 GB (85%); 9.5 GB emergency | 10 GB is hard and not increaseable [CF] |
| D1 p95 query duration | 50 ms | 200 ms | Single-thread throughput degrades with duration [CF] |
| D1 `overloaded` errors | any in 5 min | > 1% of queries | Queueing has already begun [CF] |
| Outbox pending | > 100 | > 1,000 or oldest > 30 min | Cron drains at 100/min [E] |
| Outbox dispatched/day | > 60,000 | > 72,000 | Retention sweep ceiling [E] |
| Queue backlog | > 1,000 or oldest > 5 min | > 10,000 or oldest > 30 min | Queue retention is finite; D1 outbox is the source [CF] |
| `platform_site_logs` inserts/day | > 1M | > 1.44M | Prune ceiling [E] |
| `platform_function_executions`/day | > 1M | > 1.44M | Prune ceiling [E] |
| Realtime sockets/project | > 1,500 | > 2,000 | 2,048 cap [E from code] |
| MQTT connections/shard | > 1,800 | > 2,048 | 2,048 cap [E from code] |
| DO errors / `health/pubsub` failures | 2 consecutive | sustained > 5 min | DO unavailable or overloaded [E] |
| Build lease age | > 5 min | > 15 min | Build recovery and 120 s lease [E] |
| Build failure rate | > 10% | > 25% | CPU/memory or archive rejection [E] |
| Non-terminal message plan age | > 1 h | > 6 h | 256 recipients/wake [E] |
| Recipient rows per message | > 1M | > 5M | Plan delete cascade and D1 size [E] |
| Mail backlog | > 100 | > 500 or any `failed` | 16/tick retry path [E] |
| R2 GC due | > 0 for 15 min | > 0 for 1 h | Deleted bytes still billed [E] |
| `stats.resources` staleness | > 20 min | > 2 h | 50 projects/10 min [E] |
| Worker 5xx rate | > 1% for 5 min | > 5% | General availability [E] |
| Cron tick missing | > 2 min | > 10 min | 1-minute floor [CF] |

### 5.4 Gaps in the current instrumentation

1. **No per-request D1 attribution.** The Worker does not read or log D1
   `meta.rows_read` / `rows_written`, so a hot route or project cannot be
   identified from the database. D1 analytics is per database, not per tenant.
2. **`platform_usage_events` has no writer.** The request-level usage series is
   absent; `/v1/usage` reads imported or empty data. The expected pipeline is
   not in this tree ([`docs/data-model.md` §4.3](data-model.md#43-usage)).
3. **`platform_monitor_usage_metrics` has no writer.** Monitor series are empty
   unless imported.
4. **`platform_usage_gauges` is state, not traffic.** It is written every 10
   minutes for 50 projects per run, only when a value changes; it cannot show a
   traffic spike within the interval.
5. **No `[observability]` block.** Workers Logs, Cron alerts and tail-based
   alerting are external configuration; `platform_worker_jobs` and
   `wrangler tail` are the only in-repo signals.
6. **No socket count API.** DO storage is not queryable from D1; only presence
   and MQTT lease approximations exist.
7. **No R2 object inventory in D1.** `platform_storage_files` covers storage
   files, not every R2 object in `SITES`/`BUILDS`; GC ledgers are the only
   deletion view.
8. **No billing export in the repository.** Cost must be assembled from the
   Cloudflare dashboard/GraphQL analytics and the formulas in §6.

---

## 6. Cost model

### 6.1 Billing units and published list rates

Rates below are the published list prices retrieved on 2026-11-24, for the
Workers Paid plan unless noted. They are cited, not invented, and are not a
quote: verify them before using them in a budget. [CF]

| Product | Billable unit | Included / free allowance | Published list rate |
|---|---|---:|---|
| Workers | Requests | 10 M/month | $0.30 per additional million |
| Workers | CPU time | 30 M CPU-ms/month | $0.02 per additional million CPU-ms |
| D1 | Rows read | 25 B/month | $0.001 per additional million rows |
| D1 | Rows written | 50 M/month | $1.00 per additional million rows |
| D1 | Storage | 5 GB-month | $0.75 per GB-month |
| D1 | Databases | 100,000 | $0.10 per additional database/month |
| R2 | Storage | 10 GB-month free tier (Standard) | $0.015 per GB-month |
| R2 | Class A operations | 1 M/month free tier | $4.50 per additional million |
| R2 | Class B operations | 10 M/month free tier | $0.36 per additional million |
| Queues | Standard operations | 1 M/month | $0.40 per additional million |
| Durable Objects | Requests | 1 M/month | $0.15 per additional million |
| Durable Objects | Duration | 400,000 GB-s/month | $12.50 per additional million GB-s |
| Durable Objects | SQL rows read/written | 25 B / 50 M per month | Same as D1 |
| Durable Objects | SQL storage | 5 GB-month | $0.20 per GB-month |
| Email | Sends | Account-specific daily quota | No fixed public unit rate retrieved |
| Worker Loaders | Dynamic Worker usage | Not separately modelled | No separate published rate page retrieved |

The Workers Paid plan has a $5/month minimum. R2 egress is free. Queue
operations are counted per 64 KB written/read/deleted; a normal message is three
operations. DO requests include HTTP, RPC, WebSocket messages (20:1 billing
ratio) and alarms. [CF]

Sources:
<https://developers.cloudflare.com/workers/platform/pricing/>,
<https://developers.cloudflare.com/d1/platform/pricing/>,
<https://developers.cloudflare.com/r2/pricing/>,
<https://developers.cloudflare.com/queues/platform/pricing/>,
<https://developers.cloudflare.com/durable-objects/platform/pricing/>.

### 6.2 Estimated billable quantities

All values **[E]**. These are quantities, not dollars.

| Unit | Small | Medium | Large |
|---|---:|---:|---:|
| Worker requests / month | 250,000 | 5,000,000 | 30,000,000 |
| Worker CPU-ms / month (8 ms avg) | 2,000,000 | 40,000,000 | 240,000,000 |
| D1 rows read / month (4/request) | 1,000,000 | 20,000,000 | 120,000,000 |
| D1 rows written / month (20% × 8) | 400,000 | 8,000,000 | 48,000,000 |
| D1 storage (GB) | 0.19 | 3.5 | 8.8 |
| R2 storage (GB) | 2 | 50 | 500 |
| R2 Class B ops / month | 125,000 | 1,250,000 | 10,600,000 |
| Queue operations / month | 900,000 | 4,500,000 | 9,000,000 |
| DO requests / month | 180,000 | 900,000 | 3,500,000 |
| Build CPU-ms / month | 600,000 | 5,000,000 | 30,000,000 |
| Email sends / month | 5,000 | 50,000 | 500,000 |

Queue operations assume `events/day × 30 × 3`; messaging wakes and builds add
to this. DO requests assume 5,760 alarms/project/day (172,800/month) plus pulses,
excluding MQTT. D1 writes assume every mutation writes 8 rows; a batch with
relations or triggers can be higher.

### 6.3 What dominates the bill

1. **Builds.** At an assumed 30 s CPU each, 1,000 builds/month = 30,000,000
   CPU-ms, which is the entire included Workers CPU allowance. A 60 s build
   doubles it. This is the largest controllable CPU line and the one most likely
   to produce a surprise invoice.
2. **Durable Object alarms.** 5,760 alarms/day/project is 172,800 requests per
   month. Six active realtime projects consume the 1 M included DO requests
   before any user event. MQTT adds 28,800 alarms/day per active shard.
3. **Static site traffic.** 10 M pageviews = 10 M R2 Class B + ~30 M D1
   statements (domain + asset + log), and ~3 GB of retained D1 logs. It is the
   most expensive per-pageview request path in the system.
4. **Outbox events.** 10,000 events/day = 900,000 queue operations/month,
   almost the entire included 1 M. 100,000/day = 9 M operations, 9× included.
5. **D1 storage.** It has no overage: 10 GB is a hard stop, so the cost is
   operational (sharding or deleting data), not a bill line. At 8 rows per
   mutation, the 50 M included writes cover ~6.25 M mutations/month (~208k/day,
   ~2.4/s average); the large profile's 48 M is close. Above that, D1 overage
   starts at $1 per million rows, but the 10 GB and single-thread limits bind
   earlier (est.).
6. **Email.** Daily quota is account-specific; a large onboarding burst can be
   rejected before any cost is incurred.

### 6.4 Cost formulas

```
Workers      = max(0, requests - 10M) × $0.30/M
             + max(0, cpu_ms - 30M) × $0.02/M

D1           = max(0, rows_read  - 25B) × $0.001/M
             + max(0, rows_written - 50M) × $1.00/M
             + max(0, storage_gb - 5) × $0.75
             + max(0, databases - 100,000) × $0.10

R2           = max(0, storage_gb - 10) × $0.015
             + max(0, class_a - 1M) × $4.50/M
             + max(0, class_b - 10M) × $0.36/M

Queues       = max(0, operations - 1M) × $0.40/M
             operations ≈ messages × 3 × ceil(message_bytes / 64KB)

Durable      = max(0, requests - 1M) × $0.15/M
Objects      + max(0, gb_seconds - 400,000) × $12.50/M
             + SQL rows/storage at the D1 rates
             gb_seconds ≈ active_seconds × 0.128 GB
```

These formulas are arithmetic on the cited rates. They do not include the $5
minimum, taxes, Enterprise terms, or any discount. No total is computed here
because the workload inputs are estimates and the rates change.

---

## 7. Limits of this analysis and open questions

- **No production measurements.** All profile volumes are estimates. The only
  measured numbers are local SQLite row sizes and the empty-schema size; D1 page
  layout, WAL, FTS shadow pages and D1's own overhead can differ.
- **No per-tenant traffic split.** The platform has no per-project request
  counters today. A real capacity plan needs either the missing usage pipeline
  or Cloudflare analytics with project attribution.
- **The migration replay is not clean.** `0111_project_platform.sql` duplicates
  `platform_video_profiles` from `0107_videos.sql`. The measurement worked
  around it in a temporary copy. A production migration gate should resolve
  this before the final campaign.
- **D1 50 MB result and 2 MB row limits interact with list pages.** The exact
  page size at which a response fails depends on document size; the estimates
  here use 1.2–1.5 KB documents.
- **Queue and DO limits are per account/product, not per tenant.** A noisy
  tenant consumes the shared allowance; there is no per-project quota to model.
- **Email daily quota is not public as a number.** Plan for rejection and
  backoff, not for a fixed send rate.
- **Dynamic Workers pricing is not separately published** in the pages
  retrieved; treat guest function CPU as Workers CPU and verify with the
  account's bill.

### Decision summary

| Question | Answer (est.) |
|---|---|
| How many medium records fit in one D1 database? | ~4.2 M records alone; ~2.2 M with the large profile's logs/outbox |
| What is the sustainable event rate? | ~72,000 outbox events/day with the current 500/10 min sweep |
| What is the realtime ceiling per project? | 2,048 sockets, but D1 re-auth per matching socket makes ~1 event/s at 1,000 sockets a platform-wide risk |
| What is the static-site ceiling? | ~1.44 M log rows/day before the prune falls behind; 10 M pageviews/month already costs ~3 GB D1 |
| What is the build ceiling? | ~1,000 builds/month at 30 s CPU consumes the included Workers CPU; memory caps concurrent archive size |
| What breaks first at scale? | D1 size and single-thread throughput, then outbox retention, then realtime fan-out |