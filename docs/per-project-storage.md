# Per-project storage — design (phase 2)

**Status:** decided by the owner on 2026-11-28 ("both, in order": D1 optimizations first,
then per-project storage). Stages 1 to 5 are implemented and proven; on Cloudflare every new
project gets its own store (§5).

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
