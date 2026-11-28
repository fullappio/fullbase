# Per-project storage — design (phase 2)

**Status:** proposal, decided by the owner on 2026-11-28 ("both, in order": D1 optimizations
first, then per-project storage). Nothing here is implemented yet.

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

## 5. Stages and evidence

| Stage | Content | Exit evidence |
|---|---|---|
| 0 | D1 optimizations (done: per-batch outbox, publish claims, isolate caches, 503 on overload) | k6 ramp and soak, `production-tests.md` §5 |
| 1 | Facade over `ctx.storage.sql`, `ProjectStore` class, routing, one project behind a flag | the whole local campaign and the A/B run with every partition's projects in stores |
| 2 | Records family (TablesDB, legacy, DocumentsDB, VectorsDB, transactions) and its outbox/realtime | `database-*` proofs and manifests in stores; k6 ramp error-free well beyond 75 req/s per project |
| 3 | Users, sessions, teams, storage, functions, messaging | full A/B in stores |
| 4 | Migration tooling, rollback drill, retention and deletion in stores | backup/restore drill per store |

Risks: Durable Object request limits per object (one hot project is still one object), storage
size per object (10 GB), joins between shared and store tables that the lint must find, and
operational tooling (`fullboard-migration` operator modes read D1 today).
