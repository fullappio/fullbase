# Per-project storage — design (phase 2)

**Status:** decided by the owner on 2026-11-28 ("both, in order": D1 optimizations first,
then per-project storage). Stages 1 to 5 are implemented and proven; on Cloudflare every new
project gets its own store (§5), its requests run in the Worker (§6), and its reads are served
by read replicas under leases, with realtime in its own object (§7). Measured ceilings: §8.

## 1. Why

One D1 database (`PLATFORM`) holds every tenant. D1 is a single-threaded SQLite primary: the
k6 runs on Cloudflare (`production-tests.md` §5) show the whole platform capped by it, not by
Workers:

| Run (Cloudflare, client in ZRH) | Error-free up to | Notes |
|---|---|---|
| Before optimizations (`fea8ab9902`) | ~58 req/s | ~35 successful req/s once overloaded |
| Caches + batched outbox (`639643fcf9`) | ~75 req/s | ~120 successful req/s once overloaded |
| 15-min soak at ~70 req/s (`4cb740a430`) | 0 % for 6 min, then 0.2–4.4 % | the edge of the ceiling |

Individual queries take 0.1–2 ms; the limit is the number of round trips the one primary can
take (about 450–500 a second). Read replicas do not help a client next to the primary (the
test client and the primary are both in Western Europe), and the Cache API is unavailable on
`workers.dev` (owner decision 13). The remaining lever is to stop sharing one database.

## 2. Target

Each project gets a `ProjectStore` Durable Object with SQLite storage, holding the
project-scoped tables. The shared D1 keeps only what spans projects. A Durable Object is
single-threaded too, but it is one per project, its SQLite is in-process (no network round trip
per statement), and projects scale out independently.

| Stays in D1 (`PLATFORM`) | Moves to the project's `ProjectStore` |
|---|---|
| `platform_projects`, organizations and teams of the console project, console users, sessions and memberships, project deletion jobs, proxy rules and hostname lookups, the project-key index (digest → project) | databases, collections and schema, records, relations and transactions, buckets and file metadata, project users, sessions, identities and targets, teams and memberships of the project, functions, sites, deployments and executions, messaging, webhooks, the project's outbox and event log, usage gauges |

## 3. How the existing code runs inside a store

The Rust handlers talk to D1 through `env.d1("PLATFORM")` (196 call sites). A store does not
rewrite them; it runs the same handlers with a different binding:

1. The Worker resolves the project (header, path or host) and forwards the request to
   `ProjectStore(project)`.
2. `ProjectStore` (JavaScript, in `entry.mjs`) calls the wasm `fetch` with an `env` whose
   `PLATFORM` is a facade class named `D1Database` (the name `worker` checks) over
   `ctx.storage.sql`: `prepare` / `bind` / `first` / `all` / `run`, and `batch` as one
   `transactionSync`.
3. A statement that only names store tables runs locally. A statement that names a shared
   table goes to the real D1 binding. The facade decides from the table names in the SQL.

The one hard case is a statement that joins both: the `project::GRANTED` predicate joins the
console session and membership (shared) into record, user and storage queries (store). The plan
is to authorize first — evaluate the console grant against D1 once per request in the Worker —
and pass the result into the store as a signed, request-scoped proof, so store statements only
check the proof's project and role. Every such join is listed by the migration lint before it
moves (§5).

## 4. Data migration

Per project, behind a flag in `platform_projects`:

1. Create the store, apply the store schema (the project-scoped subset of
   `worker/migrations/`, kept in step by the replay proof).
2. Copy the project's rows from D1 in id order (the importers already emit per-project SQL),
   while new writes go to D1 and are replayed from the outbox cursor.
3. Flip the flag; requests for the project go to the store. Keep the D1 rows read-only for a
   rollback window, then delete them through the project-deletion path.

A project can move back by the reverse copy. Console and cross-project views (organization
usage, project lists) read the shared tables and aggregate store summaries pushed on write.

## 4b. Stage 2 decisions (from stage 1)

| Problem found | Decision |
|---|---|
| Routing must not cost a D1 query per request | the store flag lives on `platform_projects`; the Worker keeps the set of store projects for 60 s per isolate, and a migration switches a project only after a 60 s drain |
| `project::GRANTED` joins the console session, membership and team (shared) into store statements | before forwarding an admin-mode request, the Worker reads those rows from D1 in one batch and the store upserts them into its own copies, so the predicate runs unchanged; a missing row deletes the copy |
| The store's outbox ids mean nothing to the queue consumer, which reads D1 | a store dispatches its own outbox from a Durable Object alarm through an exported Rust function, instead of the queue |
| The `Realtime` object reads the outbox from D1 | for a store project the store object serves the realtime socket itself, extending the Rust `Realtime` class with the store binding |

## 5. Stages and evidence

| Stage | Content | Exit evidence |
|---|---|---|
| 0 | D1 optimizations (done: per-batch outbox, publish claims, isolate caches, 503 on overload) | k6 ramp and soak, `production-tests.md` §5 |
| 1 | **Done (`a9311c62b3`).** Facade over `ctx.storage.sql` and `ProjectStore` (`worker/project_store.mjs`): the 132 D1 migrations apply to a store unchanged, and the unchanged Rust handlers answer identically from a store | `project-store-proof.mjs`: TablesDB schema, rows, queries, upsert, delete, transaction, users, bucket and file match the D1 path; no row crosses stores |
| 2 | **Done (`25b94600ca`, deployed as `7dbe57a8`).** Routing in `entry.mjs`, adoption of new projects (`_APP_PROJECT_STORAGE` = `d1`, `store` or `prefix:<text>`), console projection, row sync, wipe on delete, store-local queue and realtime | `project-store-routing-proof.mjs` (7 scenarios through the real `entry.mjs`); k6 on Cloudflare: error-free to ~215 req/s on two stores versus ~59 on D1 (`production-tests.md` §5.5) |
| 2b | Store gaps: Cron work per store (retention, schedules, webhook drain, scheduled messages), the runtime gateway binding inside a store, store-aware operator modes | a proof per Cron family in a store |
| 2 | Records family (TablesDB, legacy, DocumentsDB, VectorsDB, transactions) and its outbox/realtime | `database-*` proofs and manifests in stores; k6 ramp error-free well beyond 75 req/s per project |
| 3 | Users, sessions, teams, storage, functions, messaging | full A/B in stores |
| 4 | **Done (`8c14bf833f`, `34c1bbe0c6`).** Cron-driven, resumable move of an existing project (`platform_store_migrations`, 0204): 503 window, foreign-key ordered copy with dependents, switch, D1 cleanup; a failure before the switch wipes the store and leaves the project on D1 | `project-store-migration-proof.mjs`; a 5,330-row move on Cloudflare with identical reads (`production-tests.md` §5.6) |
| 5 | **Done (2026-11-28, owner decision 15).** Every new project in a store (`_APP_PROJECT_STORAGE = store`); the existing test projects were deleted instead of moved. The router reads each project's storage (`953be2b2`) | `production-tests.md` §5.7: 86/86 API, 33/33 Console, k6 error-free to ~223 req/s on two stores |

Risks: Durable Object request limits per object (one hot project is still one object), storage
size per object (10 GB), joins between shared and store tables that the lint must find, and
operational tooling (`fullboard-migration` operator modes read D1 today).

## 6. Worker execution (2026-11-28)

A store project's request runs the Rust handlers in the stateless Worker, which Cloudflare
scales out on its own; only its SQL reaches the store, over Durable Object RPC (`runInWorker`,
`RemoteD1`). The store stays the project's single writer but spends a statement's time per
call instead of a request's handler time. `_APP_STORE_EXECUTION = object` restores the earlier
mode (the store runs the handlers). A store claims and queues its own outbox rows in the call
that wrote them (`publishOutbox`), so a write costs one call to the store, not three
(`_APP_STORE_PUBLISHES`, set on the Worker's store binding only).

## 7. Read replicas, leases and the realtime object (2026-11-28)

`_APP_STORE_READ_REPLICAS = N` gives each store project N replica objects (`<project>#r<i>`).

| Piece | Behaviour | Code |
|---|---|---|
| Change capture | triggers `_cc_<table>_{i,u,d}` log every changed row of a mirrored table in `_changelog` | `installChangeCapture` |
| Primary-only tables | the event pipeline's tables (outbox, delivery log, function event origins and payloads, realtime ACL, delete plan) are not mirrored; a statement naming one runs on the primary. They were 8 of the 9 rows a row update shipped | `PRIMARY_ONLY_TABLES` |
| Shipping | each replica has its own chain; a shipment carries the current state of each changed row, shared by replicas at the same position and bounded to 2,000 log entries | `replicate`, `shipTo`, `shipment` |
| Applying | a replica writes only the columns that changed; its tables carry no foreign key (its first copy is paged while the primary writes) | `applyRows`, `rebuildReplicaSchema` |
| Routing | every read-only statement of any request goes to a random replica; writes and mixed batches go to the primary | `readOnly`, `RemoteD1` |
| Consistency | a shipment that reaches the primary's position grants a read lease (`_APP_STORE_REPLICA_LEASE_MS`, 1 s in production, 250 ms by default). A replica reads only within its lease less 50 ms and otherwise renews it from the primary, which also returns what it lacks. A write waits, per replica, for its shipment or for the end of the last lease granted before it, so a read from any isolate sees every write that has answered; a slow replica delays a write by at most one lease. A restarted primary treats every replica as leased for one lease. Reads also name the log position their own request reached | `grant`, `leaseDeadline`, `leased`, `renew` |
| Scaling | `_APP_STORE_READ_REPLICAS` is the maximum. With `_APP_STORE_REPLICAS_MIN` below it, the primary counts the reads its replicas report (with each acknowledgement and renewal) and keeps enough replicas for `_APP_STORE_REPLICA_TARGET_RPS` reads a second each, with 50 % headroom: a new replica takes its first copy before readers are told about it, the count goes down after a minute below it (`_APP_STORE_SCALE_DOWN_AFTER_MS`), a retired replica is refused leases and refuses reads, and the Worker, which learns the active count from every answer, reads again on an active replica (replica 0 last). Production: 16 replicas (the 4-to-16 autoscaling held ~449 req/s against ~614 fixed, `production-tests.md` §5.8) | `rescale`, `replicaLimits`, `RemoteD1.read` |
| Session mode | `_APP_STORE_CONSISTENCY = session` (off in production, see `production-tests.md` §5.8): writes do not wait for replicas; each client (its credential's digest, its address when anonymous) has a bookmark, its last write's position, in `StoreBookmarks` (32 objects per project), remembered before a writing request answers, also under any session or JWT the response issued; a read names it, and a replica behind it pulls or the read goes to the primary. Replicas apply shipments in 200 ms batches and the primary ships at most every 50 ms | `sessionConsistency`, `StoreBookmarks`, `clientKey`, `writeKeys` |
| Realtime | a store project's sockets live in `ProjectRealtime` (`PROJECT_REALTIME`), the Rust `Realtime` class over the store (reads on a replica, writes and event tables on the primary), as `REALTIME` does on D1 | `projectRealtimeClass`, `RealtimeRoute` |

Evidence: `project-store-replica-proof.mjs` (every write visible to the next read; replicas
mirror the primary; event tables stay on the primary; with replicas slower than a lease, a read
sent straight to a replica still sees every answered write, and the scenario fails when the
write does not wait for leases; a read burst adds a replica and idleness retires it, whose
renewals are then refused). `project-store-routing-proof.mjs` opens a socket through the
real entry and receives a row event from `ProjectRealtime`.

Diagnostics: `_APP_STORE_TIMING = enabled` adds `x-fullboard-store-timing` (calls, milliseconds
and rows read on the primary and on the replica, before the response); `_APP_STORE_SQL_PROFILE
= <rows>` logs the text of every store statement that reads at least that many rows (no bound
values).

## 8. Per-project ceilings on Cloudflare and what bounds them

`production-tests.md` §5.8 has the runs. The k6 mix is about 72 % reads and 28 % writes, with
a realtime socket, on one project with 16 replicas.

| Bound | Measured | Cause |
|---|---|---|
| Error-free mix, one project | from ~140 req/s (morning) to ~541 req/s | each step in §5.8 |
| Writes alone (rows.create, closed loop) | ~230 a second, no error | the primary's durable commit: every answer waits for its write to be confirmed, so a single writer's throughput is bounded even below full CPU |
| Primary CPU per write in the mix | about 2–3 ms | SQL, change capture, shipping, the queue consumer (wasm) |
| Reads | grow with replicas | each replica serves its share; its answers also wait for its own durable applies |

What remains to raise one project's ceiling further: splitting a project's writes over several
primaries (per-table sharding, owner decision of 2026-11-28). The replica count already follows
the read load (§7).
