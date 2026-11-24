# Architecture — Rust/Cloudflare port

**Snapshot.** Branch `work/migration-rust-cloudflare`, commit `6c23a13169`, working tree
under active edit. The PHP tree (`src/`, `app/`, `apps/console`) is the behavioural
reference; it is not executed by the Cloudflare deployment. The Rust request-serving
component is `crates/fullboard/worker`.

**Scope.** This document describes the system that runs on Cloudflare: the Worker entry
point, request lifecycle, module layout, data plane, trust boundaries, and build/deploy
shape. It does not restate the reference API or the migration contract registry.

**Short version.** One Worker serves every tenant. D1 is the system of record, R2 stores
objects, Durable Objects own realtime connections, a single Queue carries deferred work,
and a one-minute Cron trigger performs recovery, cleanup and scheduled work. Event-emitting
mutations write their outbox row in the same D1 batch; the outbox is the event feed for
realtime and the source of function events, the webhook ledger and audit metadata. There
is no per-project database, bucket, queue or Worker.

---

## 1. System shape

| Component | Binding / artifact | Role |
|---|---|---|
| Worker | `fullboard`, `crates/fullboard/worker/entry.mjs` | HTTP, WebSocket, queue and scheduled handlers for all tenants |
| D1 | `PLATFORM` | Single relational database holding every project, user, record, file row, event and job |
| R2 | `FILES`, `FUNCTIONS`, `SITES`, `BUILDS`, `AVATARS` | File bytes, function inputs, static assets, build artifacts, profile photos |
| Durable Objects | `REALTIME`, `MQTT` | Per-project realtime fan-out and sharded MQTT broker state |
| Queue | `EVENTS` | Deferred event fan-out, builds, function executions, schedules and messaging plans |
| Cron | `* * * * *` | Pruning, outbox recovery, GC, mail, proxy reconciliation, scheduled jobs |
| Worker Loader | `COMPUTE_LOADER` | Dynamic Workers execution for Functions and SSR Sites |
| Send Email | `AUTH_EMAIL` | Transactional account, MFA and team mail |
| Cloudflare for SaaS | Custom Hostnames API | Optional customer domains through `APP_PROXY_*` |

The runtime configuration is
[`crates/fullboard/worker/wrangler.toml`](../crates/fullboard/worker/wrangler.toml); the
binding inventory and production prerequisites are audited in
[`docs/deployment.md`](deployment.md).

```mermaid
flowchart TD
    C[Client / SDK / Console] --> E[Cloudflare edge]
    E --> W[Worker fetch]
    W --> P[Host proxy / custom domain]
    P -->|API host| O[CORS and origin]
    O --> D[Dispatch]
    D --> M[Module handler]
    M --> DB[(D1 PLATFORM)]
    M --> R2[(R2 buckets)]
    M --> DO[(Durable Objects)]
    M --> Q[[Queue EVENTS]]
    DB --> OUT[platform_outbox]
    OUT --> Q
    Q --> QC[Queue consumer]
    QC --> RT[Realtime pulse]
    QC --> FN[Function event jobs]
    QC --> MG[Messaging plans]
    QC --> BD[Deployment builds]
    DB --> CRON[Cron every minute]
    CRON --> OUT
```

The workspace also contains non-deployed components: the reusable `crates/utopia/*`
libraries, `crates/support/php-std`, the `utopia` PHP extension
([`crates/extension`](../crates/extension)), and the local migration/parity CLI
([`crates/fullboard/migration`](../crates/fullboard/migration)).

---

## 2. Request lifecycle

The order below is the order in
[`crates/fullboard/worker/src/lib.rs`](../crates/fullboard/worker/src/lib.rs). It differs
from a conventional gateway order: host-based proxy routing happens **before** CORS and
before API dispatch, because custom-domain requests are not API requests.

### 2.1 Fetch entry and host proxy

1. `#[event(fetch)] fetch` first calls `project::proxy::route_host`.
2. `route_host` reads `platform_proxy_rules` for the request host. It ignores the
   deployment's own hosts and `/.well-known/acme-challenge`.
3. A matching rule is served before the API:
   - a `redirect` rule returns its stored `Location` (301/302/307/308);
   - a `site` deployment is served from R2 by `static_sites::respond`;
   - a `function` deployment is routed to `compute_runtime::function_domain`;
   - an inactive rule returns 404, and a project with the `proxy` service disabled
     returns the service-disabled error.
4. `proxy` is also where domain ownership, TLS state and Cloudflare Custom Hostname
   reconciliation live; the API side only manages rule metadata.

### 2.2 WebSocket and MQTT entry

Before CORS:

- `/v1/mqtt`, `/mqtt`, or `/` with `Sec-WebSocket-Protocol: mqtt` is forwarded to the
  `MqttBroker` Durable Object.
- `/v1/realtime` with a WebSocket upgrade is forwarded to the `Realtime` Durable Object.
- `OPTIONS` requests are answered by `Cors::preflight`.

A non-upgrade request to either endpoint receives 426 rather than an API error.

### 2.3 CORS and origin policy

`cors::Cors::inspect` runs for every non-preflight API request:

1. It derives the target project from the last `project` query value, else
   `X-Appwrite-Project`, else `console`.
2. It derives `admin` mode from `mode=admin` / `X-Appwrite-Mode`, or from a named project
   that differs from the target.
3. Allowed hosts are assembled from `_APP_DOMAIN`, `_APP_CONSOLE_DOMAIN`,
   `_APP_MIGRATION_HOST`, `_APP_CONSOLE_URL`, local loopback hosts, the project's
   registered platforms, and a matching custom-domain rule.
4. An origin is allowed when it matches a host, when it is an OAuth callback POST, or when
   the request carries a valid project key (the server-SDK path). A rejected origin gets
   403 `general_unknown_origin`.
5. `Cors::apply` sets the allow/expose headers, credentials, `Vary: Origin`, `Server:
   Appwrite`, `nosniff`, and HSTS on HTTPS. A matching origin is reflected; otherwise
   `Access-Control-Allow-Origin` is absent.

The origin parser deliberately rejects control characters, backslashes and userinfo
before host matching ([`crates/fullboard/worker/src/origin.rs`](../crates/fullboard/worker/src/origin.rs)).
CORS is not the authorization boundary: it decides whether a browser origin may read the
response, while the module still authorizes the credential.

### 2.4 Dispatch

`dispatch` checks GraphQL first, then realtime, then REST. `dispatch_rest` is a manual,
ordered chain of `matches` / `Route::lookup` calls; there is no generated router or route
table. The first match wins. The order in `lib.rs` matters: for example, console project
routes are checked before the general project route, `storage::push` before `storage`, and
`transactions` before `records`.

Major families in dispatch order:

- service routers: embeddings, avatars, alerts, S3, VCS, migrations, notifications,
  reviews, usage, videos;
- console routes, OIDC/OAuth2 test mocks, project directory (`/v1/projects`,
  `/v1/organization/...`), project settings and compute;
- messaging, presences, teams, account;
- catalog/schema writes, storage, transactions, records, collections, databases;
- locale, health, mock, webhooks;
- 404 fallback.

GraphQL is dispatched before REST, but its resolvers re-enter `dispatch_rest` with a
synthetic request; see §4.

### 2.5 Authorization and handler

Every module begins with one of two patterns:

- `access::require` / `access::require_project` for the project API. This loads the
  `platform_projects` row, checks API and service enablement for non-key credentials,
  resolves a standard key, JWT or session, checks scopes, and checks account state
  (blocked, password reset, MFA factors). The project-key branch returns before the
  service/protocol checks; see R3 in §8.
- A module-local `Grant::authenticate` for console/admin or service-specific routes. It
  calls `project::console_proof` when `admin_mode` is set, or resolves a standard key and
  its scopes otherwise.

Handlers then use prepared D1 statements and `db.batch` for atomic multi-statement
changes. R2, Durable Object and Queue calls are made directly from the handler. Responses
are JSON models matching the reference shape; errors are built by `http::error`.

### 2.6 Response and outbox publication

After the handler returns:

1. CORS headers are applied.
2. For a 2xx `POST`, `PUT`, `PATCH` or `DELETE`, `context.wait_until` runs after the
   response is sent:
   - it calls `events::publish_project` to enqueue undelivered `platform_outbox` rows for
     the project;
   - for GraphQL and messaging writes it also calls `messaging::dispatch::announce` so due
     message plans are queued immediately.
3. Failures in this post-response work are logged, not returned to the client. The
   one-minute Cron republishes any outbox rows that remain undispatched.

For a mutation that emits an event, the outbox row is written in the same D1 batch,
either directly or by a trigger. That is the core consistency rule for published events:
**a committed event-emitting mutation has its outbox row, and a rolled-back mutation has
neither**. Mutations that do not publish an event simply have no outbox row.

### 2.7 Worked example: a record write

1. `POST /v1/tablesdb/{databaseId}/tables/{tableId}/rows` reaches `records::Route`.
2. `access::require` authorizes the caller and resolves the project.
3. The handler writes `platform_data_records`, advances
   `platform_record_sequences`, and inserts the outbox row plus realtime ACL snapshot in
   one D1 batch.
4. The API returns the record model.
5. The post-response task publishes the outbox row to `EVENTS`.
6. The queue consumer schedules matching function events, pulses realtime for the project,
   and records the event in `platform_event_log` before setting `dispatched_at`.
7. Webhook delivery rows were fanned out by the outbox trigger; their delivery pass is a
   separate concern (§3.4).

---

## 3. Background execution

There is no separate worker container, scheduler container or cron host. All background
work is either the queue consumer, the scheduled handler, or a Durable Object alarm in the
same Worker.

### 3.1 Queue consumer

`#[event(queue)] events::consume` handles a batch of up to 20 messages
(`max_batch_timeout = 5`). The message body is a `Delivery` union with one of:

- `message_plan` — prepare or advance a messaging delivery;
- `build` — run a native Functions/Sites build;
- `function_schedule` — wake a recurring function schedule;
- `function_project` + `id` — run a queued function execution;
- `schema: true` — apply a schema job;
- plain outbox `id` — fan out the event to function event jobs, pulse realtime, write
  `platform_event_log`, and mark the outbox row dispatched.

Every branch calls `ack` on success and `retry` on error. The queue has no dead-letter
queue and no explicit `max_retries`; after Cloudflare's default retries the message is
discarded, and the Cron's outbox/build/function recovery paths are the safety net.

### 3.2 Cron scheduler

`#[event(scheduled)] events::schedule` runs every minute. One tick does two kinds of work:

1. Direct calls, each individually error-logged so one failure cannot stop the rest:
   presence, transaction-operation, filtered-operator and list-cache pruning; pending
   outbox and schema publication; messaging announcement and push-ledger pruning; MQTT
   connection pruning; storage and build-object GC; expired messaging targets; auth
   attempt, device, passkey, OAuth2 and session/ephemeral-key pruning; pending MFA,
   account-token and team-invitation mail; proxy custom-hostname reconciliation; site-log
   and function-execution pruning; function-event pruning; recurring function discovery;
   function-job dispatch; native-build recovery.
2. The interval-gated matrix in
   [`crates/fullboard/worker/src/workers/mod.rs`](../crates/fullboard/worker/src/workers/mod.rs):
   session/file-token/export/deployment/cancelled-upload deletion, abandoned
   transactions, outbox/refresh-nonce/delivery-plan/usage-event retention, certificate
   maintenance, resource stats and mail backlog.

Each gated task records `last_started_ms`, `last_finished_ms`, `last_success_ms`, `runs`,
`failures`, `observed`, `cursor` and `last_error` in `platform_worker_jobs`. The ledger is
what makes a one-minute trigger affordable: tasks that are not due are skipped before
their body runs. It is also the only durable record of a cron failure; the Worker has no
`[observability]` block.

### 3.3 Durable Object alarms

- `Realtime` runs `deliver` on an alarm every 15 seconds when idle, or every 200 ms while
  a backlog is draining. It also runs on an explicit `/internal/realtime/pulse` call from
  the queue consumer.
- `MqttBroker` runs a 3-second maintenance alarm: lease/session checks, keep-alive,
  subscription cursor flush and expiry.
- MQTT-over-TCP is not a Durable Object alarm; the `#[event(connect)]` handler runs a
  receive loop with a `Delay`-based maintenance interval.

### 3.4 What is not yet background

Webhook delivery is the notable gap. The outbox trigger in migration `0106_webhooks.sql`
creates `platform_webhook_deliveries` rows, and `webhooks::delivery::drain` can process
them, but `events.rs` does not call `drain`, and no Cron task does. The only current call
site is an authenticated `/v1/webhooks` request
([`crates/fullboard/worker/src/webhooks.rs`](../crates/fullboard/worker/src/webhooks.rs)).
Until the documented one-line hook lands in the consumer or scheduler, webhook deliveries
for a project with no webhook API traffic remain pending.

---

## 4. Module map

All paths are under `crates/fullboard/worker/src/` unless stated otherwise. “Entry” names
the function or router that `dispatch_rest` calls; submodules are reached from there.

| Module | Responsibility | Entry point |
|---|---|---|
| `account` | Signup, login, anonymous sessions, session listing/revocation, MFA, passkeys, OAuth2/OIDC login, identities, email/phone tokens, devices, LDAP, JWT issuance, server-side users, account preferences and abuse counters | `account::matches_route` / `account::respond`; `account/{authenticate,sessions,mfa,passkeys,oauth2,users,jwts,...}.rs` |
| `teams` | Teams, memberships, invitations, roles and team preferences | `teams::Route::lookup`; `teams/memberships.rs` |
| `project` | Project settings, auth policies, services, platforms, API keys, OAuth2 providers, custom proxy rules, variables, site logs, function executions, compute control plane, project directory (organizations/projects) | `project::Route::lookup`; `project/directory.rs`; `project/{keys,platforms,policies,proxy,compute,function_executions}.rs` |
| `records` (databases) | Four database families (`databases`, `tablesdb`, `documentsdb`, `vectorsdb`), catalogs, attributes/columns, indexes, rows/documents, queries, relations, cascade, transactions, list cache and attribute encryption | `collections::Route`, `databases::Route`, `records::Route`, `transactions::Route`, `schema_writes::Route`, `catalog_writes::Route`; `records/*.rs`, `database_queries.rs` |
| `storage` + `s3` | Buckets, files, multipart, range delivery, previews, compression, at-rest encryption, file tokens, push uploads and the S3-compatible gateway | `storage::Route`, `storage::push::Route`, `storage::tokens::Route`, `s3::matches` / `s3::respond` |
| `messaging` | Topics, subscribers, targets, providers, messages, delivery plans, SMTP/SMS/push adapters and MQTT push | `messaging::Route`, `messaging::{targets,providers,messages}::Route`; `messaging/dispatch.rs` |
| `realtime` | WebSocket subscriptions, event filtering, presence, admin/impersonation modes and outbox resume cursors | `realtime::matches` / `forward`; `Realtime` DO; `presences::Route` |
| `mqtt` | MQTT 3.1.1/5.0 packet handling, WebSocket and TCP transports, auth, subscriptions, QoS cursors and push delivery | `mqtt::matches` / `forward`; `MqttBroker` DO; `#[event(connect)]` in `lib.rs` |
| `graphql` | Dynamic schema built from reference SDK metadata; operations resolved through the REST handlers; batch/depth/complexity limits | `graphql::matches` / `respond`; `graphql/{schema,transport,limits}.rs` |
| `compute` | Functions/Sites resources, deployments, uploads, native builds, static site delivery, Dynamic Workers execution, execution logs, ephemeral runtime keys and the runtime gateway | `project::compute::Route`; `compute_builds.rs`; `compute_runtime.rs`; `static_sites.rs`; `project/function_executions.rs` |
| `console` | Console catalogs (scopes, OAuth providers, SDK versions), variables/resources, email templates, alert unsubscribe, redirects and console administration | `console::Route::lookup`; `console/{redirects,templates,alerts}.rs`; `project/directory.rs` |

### 4.1 Service modules added in the port

| Prefix | Module | Notes |
|---|---|---|
| `/v1/alerts`, `/v1/monitors` | `alerts.rs` | Alert list/update and usage/HTTP/DNS/TCP/SMTP monitor writes; D1 tables `platform_monitors`, `platform_monitor_alerts` |
| `/v1/avatars/*` | `avatars.rs` | Bundled/generated avatars, remote icons, QR, user/team photos in `AVATARS` or `FILES` |
| `/v1/embeddings/text` | `embeddings.rs` | Forwards text batches to `_APP_EMBEDDING_ENDPOINT`; no local model |
| `/v1/health*` | `health.rs` | D1, R2, cache, pub/sub, time, certificate, antivirus, usage, stats, queue and geo probes |
| `/v1/locale*` | `locale.rs` | Locale/country/continent catalogs, compiled from the reference translations |
| `/v1/migrations*` | `migrations/` | Imports/exports (JSON/CSV), Appwrite/Firebase/NHost/Supabase provider jobs, retry/delete |
| `/v1/notifications*` | `notifications.rs` | Console notification center and signed tracking-pixel logo |
| `/v1/presences*` | `presences.rs` | Presence resources backed by `platform_presences` and socket holds |
| `/v1/reviews*`, `/v1/reports*` | `reviews.rs` | Code-review API and advisor reports; internal reports require `_APP_REVIEWS_SECRET`; no review engine runs here |
| `/v1/usage*` | `usage.rs` | Usage events/gauges from D1 and live request/log tables; no ClickHouse |
| `/v1/vcs/*` | `vcs.rs` | GitHub/GitLab/Gitea/Bitbucket/Origin/Entire installations, repositories, webhooks and callbacks |
| `/v1/videos*` | `videos.rs` | Video resources, renditions, captions, timelines and playback metadata; no transcoder |
| `/v1/webhooks*` | `webhooks.rs` | Webhook CRUD, signing secrets and the delivery ledger |
| `/v1/mock*`, `/v1/mock/tests/general/oauth2*` | `mock.rs`, `oauth2_mock.rs`, `oidc_mock.rs` | Development-only fixtures; mutating mocks require `_APP_ENV=development` |

`health` and `locale` are dispatched with their own scope checks; the rest follow the
same `access::require` or `Grant` pattern as the core modules.

---

## 5. Data plane

### 5.1 D1 topology and tenant model

There is one D1 database, `PLATFORM`, for every tenant. `platform_projects` is the tenant
root; it is seeded with the `console` project in migration `0001_platform.sql`. A second
project is a second row, not a second database.

- Domain tables carry `project_id` as the first key column, usually in a composite primary
  key `(project_id, ...)` and in foreign keys that cascade from `platform_projects`,
  `platform_collection_catalog` or `platform_storage_buckets`.
- The `console` project is the control-plane tenant. Organizations are **not** a separate
  table: they are `platform_teams` rows with `project_id = 'console'`. A project points at
  its organization through `project_metadata.teamId` and `teamInternalId`; console
  membership roles then grant cross-project access through `project::GRANTED`.
- Some tables are intentionally global or cross-tenant: `platform_outbox`,
  `platform_event_log`, `platform_storage_gc`, `platform_compute_build_objects`,
  `platform_worker_jobs`. They carry `project_id` where the owner matters but do not
  cascade from a project.
- Project deletion is a single `DELETE FROM platform_projects` guarded by `GRANTED`; D1
  cascades tenant rows. R2 objects are not deleted by the foreign key: storage and build
  deletion rows feed `platform_storage_gc` / `platform_compute_build_objects`, and the
  Cron collectors remove objects in batches of at most 100.

There is **no database row-level security**. Isolation is the `project_id` predicate in
every tenant-scoped statement plus the SQL authorization predicate (`project::GRANTED`)
or a module-specific grant. That makes the SQL itself the security boundary (see §6.1 and
R2 in §8).

### 5.2 Schema conventions

The dedicated data-model reference,
[`docs/data-model.md`](data-model.md), inventories the logical tables, views, FTS5 tables,
triggers and indexes and explains the persistence conventions. This document does not
duplicate those volatile counts: the migration files are canonical and the tree is under
active edit. Conventions:

- `STRICT` tables and `CHECK (json_valid(...) AND json_type(...))` are used for JSON
  columns, with a small number of documented exceptions.
- The public API model is stored as a JSON `response`/`document` column, while columns
  needed for ordering, lookup, expiry or scope are projected beside it. Examples:
  `platform_projects` (`auth_policy`, `services`, `project_metadata`),
  `platform_collection_catalog.response`, `platform_data_records.response`,
  `platform_storage_files.response`.
- Triggers maintain derived state: outbox insertion, audit metadata, per-project
  sequences (`platform_record_sequences`, `platform_user_sequences`,
  `platform_team_sequences`), FTS5 rows, bucket totals, realtime ACL snapshots and
  presence release.
- Full-text search uses `platform_record_search` and the catalog-specific FTS5 tables
  (`platform_users_search`, `platform_projects_search`, `platform_compute_search`,
  messaging, proxy, alerts, teams). The query compiler scopes a `search` filter to the
  fulltext index that declares the attribute.
- Query filters, sorting, cursors and totals are compiled in
  [`database_queries.rs`](../crates/fullboard/worker/src/database_queries.rs); unsupported
  query features are rejected with an explicit 400 or 501 rather than silently downgraded.

### 5.3 Migrations and lifecycle

- Migrations are numbered SQL files in
  [`crates/fullboard/worker/migrations/`](../crates/fullboard/worker/migrations/), applied
  by Wrangler and tracked in `d1_migrations`.
- There are 113 files, `0001`–`0119`, with authoring gaps at `0102`, `0104`, `0113`,
  `0115`, `0116` and `0117`. Do not renumber: Wrangler tracks applied files by name.
- There are no down migrations. Additive changes are applied before the code deploy;
  destructive changes must follow an expand/contract sequence.
- The local Miniflare database in this working tree has **99 applied migrations** (last
  `0099_list_cache.sql`), so 14 files are pending locally. The deployment audit describes
  an earlier 112-file inventory; the directory is the source of truth.
- Applying migrations before the Worker serves traffic is mandatory: routes and the Cron
  handler assume the current schema. If `0119_worker_jobs.sql` is missing, the scheduler
  logs failures on every tick until the migration is applied.
- A clean replay must be verified before the first remote apply. At this snapshot
  `0107_videos.sql` and `0111_project_platform.sql` both declare
  `platform_video_profiles`, so a from-scratch replay fails on the second definition.
  `docs/data-model.md` records a clean replay from an earlier state; the duplicate must
  be resolved before deployment.

### 5.4 R2 buckets

| Binding | Contents | Key shape (examples) |
|---|---|---|
| `FILES` | Storage service objects, S3 objects, migration transfers, compute source staging, avatar fallback | `fullboard/files/{random-token}`, `compute-source/{random-token}` |
| `FUNCTIONS` | Function execution input bodies | `function-execution-inputs/{project}/{execution}.json` |
| `SITES` | Static site assets and site build outputs | `site-deployments/{project}/{site}/{deployment}/{asset-set}/{path}` |
| `BUILDS` | Dynamic Worker bundles and build archives | `worker-deployments/{project}/{kind}/{resource}/{deployment}/{sha}.json` |
| `AVATARS` | User/team photos; `AVATARS` is optional and falls back to `FILES` | `_photos/{userId}/{photoId}`, `_photos_teams/{teamId}/{photoId}` |

R2 is not partitioned per tenant. The D1 row is the authorization record; object keys are
opaque or content-addressed. Bulk deletion goes through the GC ledgers, never through a
client-supplied key; avatar replacement also deletes its previous object directly. Build
objects are verified by SHA-256 and length before a Dynamic Worker is loaded.

### 5.5 Durable Objects

- `Realtime` — one object per project, named by the project ID. It stores socket
  attachments (identity, admin membership, impersonation target, key digest, guest ID,
  cursor, rate counters) and per-socket subscription lists in Durable Object storage.
  Event payloads come from D1, not from object storage.
- `MqttBroker` — 16 shards selected in code, named `mqtt-{0..15}`. Each object holds up to
  2048 WebSocket connections and socket state (identity, client ID, protocol version,
  keep-alive, packet limits, subscription filters, encrypted partial-packet fragment).
- Both are SQLite-backed classes declared with `new_sqlite_classes` and append-only
  migration tags (`realtime-v1`, `mqtt-v1`). Renaming a class or changing its storage kind
  requires a new tag; editing an existing tag breaks deployed objects.
- Durable Objects hold coordination state only. D1 remains the source of truth for
  sessions, outbox events, presence rows and MQTT cursors; a reconnect resumes from D1.

### 5.6 Queues and outbox

`platform_outbox` is the transactional event journal:

- `id`, `project_id`, `actor_id`, `event`, `audit_event`, `audit_resource`, `payload`,
  `created_at`, `dispatched_at`, `realtime_only`.
- The row is inserted by a mutation's D1 batch, directly or by a trigger. Many modules
  also stage `platform_realtime_acl` in the same batch (parent ACL, child security,
  resource version, hidden fields).
- `events::publish_project` / `publish_pending` enqueue up to 100 undispatched rows.
- The consumer inserts `platform_event_log(outbox_id)` with `ON CONFLICT DO NOTHING`, then
  updates `dispatched_at`. This makes duplicate queue deliveries observable but harmless
  for the event log; downstream function and messaging tables have their own unique keys.
- Retention is seven days after dispatch, with `platform_function_event_payloads` holding
  a row back until its function job is done.

`EVENTS` is also used for delayed messages: function schedules are planned about 60
seconds ahead, and messaging wakes are delayed to their `dispatch_due_at_ms` inside a
one-Cron window. A message that exhausts retries is recovered by the Cron's outbox,
build, function-job or delivery-plan sweeps, not by a dead-letter queue.

### 5.7 Cache

The Worker uses neither the Cache API nor Workers KV for API responses. The only
application cache is the D1-backed `platform_list_cache`:

- one row per list response half (`documents` or `total`);
- the key hashes project, database, collection, family, caller roles, caller privilege,
  exact query list, `includeTotal`, schema revision, collection permissions and
  `documentSecurity`;
- TTL is the request `ttl`, bounded to 0–86400 seconds;
- the cache is skipped for transactions, relation expansion and any collection with an
  encrypted attribute;
- writes intentionally do not invalidate the rows, so a list can serve stale data until
  its TTL expires; the response advertises `X-Appwrite-Cache: hit|miss`.

Health `GET /v1/health/cache` exercises this table, not an edge cache.

### 5.8 Encryption

There are three distinct encryption paths, all keyed from the same instance secret family
`_APP_OPENSSL_KEY_V{version}`:

1. **JWT signing** — HS256 with the current key, accepting the current key plus every
   configured version from `_APP_OPENSSL_KEY_OLDEST` upward while the secret exists. A
   token is capped at one hour, with a 60-second clock skew, `nbf` support and a strict
   `alg`/`kid` check.
2. **Sealed secrets** — `auth_secrets::seal/open` uses AES-256-GCM with a JSON envelope
   (`version`, `nonce`, `data`). Associated data binds the ciphertext to project, user,
   purpose and record, so a sealed row cannot be transplanted to another tenant or
   purpose. Used for MFA/OTP material, OAuth2 credentials, project key retrieval, webhook
   secrets, VCS tokens, compute variables and MQTT packet fragments.
3. **Stored objects**:
   - Storage files use a per-file random 32-byte key, wrapped with
     `SHA-256(_APP_OPENSSL_KEY_V{version})`, and segmented AES-256-GCM (64 KiB segments,
     `nonce | ciphertext | tag`, AAD = version + segment index + last flag). The envelope
     is R2 custom metadata (`open-ssl-cipher`, `open-ssl-key`, `open-ssl-version`).
     Order is strip metadata → compress → encrypt; reads decrypt → decompress.
   - Encrypted database attributes use the reference's `Legacy` AES-128-GCM envelope
     (`data`, `method`, `iv`, `tag`, `version`) so imported ciphertext remains readable.
     Reads decrypt only attributes the schema marks `encrypt`; the list cache is skipped
     for those collections.

### 5.9 Secrets and configuration

Worker `[vars]` are plaintext and visible in deployments; secrets are separate bindings.
The current configuration declares only `APP_LOCALE`, `APP_STORAGE_ANTIVIRUS` and
`APP_STORAGE_SIGNATURE` as vars. Required secrets include:

- `_APP_OPENSSL_KEY_V1` (mandatory; JWT, sealing and storage encryption);
- `_APP_OPENSSL_KEY_V{N}` and `_APP_OPENSSL_KEY_OLDEST` during rotation;
- `APP_PROXY_API_TOKEN` for Custom Hostnames;
- `_APP_REVIEWS_SECRET`, `_APP_NOTIFICATIONS_TRACKING_SECRET`, `_APP_PWNED_PASSWORDS_DSN`;
- VCS private keys/client/webhook secrets per provider.

Secrets survive deploys; vars are removed unless kept. The repository `.env` is for the
PHP Compose reference and is not read by the Worker; `.dev.vars` is the local Worker
mechanism ([`crates/fullboard/worker/.dev.vars.example`](../crates/fullboard/worker/.dev.vars.example)).
There is no per-tenant key or KMS: one Worker instance can decrypt every tenant's sealed
data and storage objects.

---

## 6. Trust boundaries and isolation

### 6.1 Project / tenant boundary

The project is the isolation unit:

- API requests select a project by `X-Appwrite-Project` (or the `project` query/route
  parameter); the default is `console`.
- A standard project key is bound to exactly one project and must carry a matching
  project header.
- Session cookies are named `a_session_{project}` and contain `{id, secret}`; the secret
  is stored as a SHA-256 digest and the session row is project-scoped.
- Every tenant-scoped row read or written includes `project_id`; composite foreign keys
  cascade on project deletion.
- Cross-project access exists only through the `console` project's membership model,
  never through a project credential.

The boundary is structural in the schema but procedural in the query layer: `project_id`
must appear in every source and every subquery. There is no database policy engine that
adds it automatically.

### 6.2 Console and admin

`console` is a normal project row with special semantics:

- Console sessions are `platform_sessions` rows with `project_id = 'console'`.
- `project::console_proof` accepts only a console session cookie/header. It rejects any
  `X-Appwrite-Key`, `X-Appwrite-JWT`, `Authorization` or impersonation header, so admin
  mode cannot be combined with a project credential.
- Admin mode is triggered by `mode=admin` (query or `X-Appwrite-Mode`) or by a named
  project different from the target.
- `project::GRANTED` joins the console session to the target project's
  `project_metadata.teamId`, the console team, the membership and its roles, and checks
  the project's `$permissions` read grants. It also verifies the session is current and
  not invalidated, the user is enabled, password-reset-free and MFA-complete.
- Organizations are console teams; a user can be a member of several. Project creation,
  transfer, stage/schedule and organization keys are handled by `project/directory.rs`
  and always require `project == "console"` plus a confirmed membership.
- Console catalogs, redirects and email templates are served by `console.rs`; they do not
  serve the console UI bundle. `apps/console` remains a separate Bun/TanStack app.

### 6.3 Credentials and scopes

| Credential | Proof | Capabilities |
|---|---|---|
| Guest | no credential | public/health/graphql/locale reads, record and file reads allowed by permissions, OAuth callbacks |
| User session | `a_session_{project}` cookie, `X-Appwrite-Session`, or fallback cookie | account, teams, allowed records/files, realtime, messaging subscriptions; MFA factors and blocked state enforced |
| User JWT | `X-Appwrite-JWT`, HS256, project-bound or legacy session-bound | same user, no session cookie; JWT + session in one request is 403 |
| Standard project key | `X-Appwrite-Key: standard_...` | scopes in the key row; never account/MFA/targets-write; project header must match |
| Ephemeral / dynamic key | signed HS256 grant (`purpose`, project, scopes, jti, expiry) | runtime-scoped; not admin-capable; project header must match; grant is verified before the key row |
| Console session | console cookie only | admin mode over a target project through membership roles |
| Module secret | e.g. `X-Appwrite-Reviews-Secret`, notification tracking token | internal service calls, not a project user |

Project keys store only a SHA-256 digest for lookup and an AES-GCM sealed copy for the
create/rotate response. The `track` flag records SDK access; an expired key is refused
before scopes are considered. Scope names are mapped to the project's published scope
catalog; `Scope::names()` allows aliases such as `rows.read` / `documents.read` and
`tables.read` / `collections.read`.

The S3-compatible gateway authenticates AWS Signature V4 with the project ID as the access
key ID and a standard project key secret, opened from its sealed copy. It allows 15
minutes of clock skew, caps presigned URLs at seven days, and enforces the storage scopes
of the signing key on every operation.

### 6.4 Impersonation

Impersonation is a console/admin feature, not a second login:

- Account and realtime impersonation require the caller's user profile to have
  `impersonator: true`.
- The target is selected by `X-Appwrite-Impersonate-User-Id`, `-Email` or `-Phone`
  (or the matching query parameter).
- Account identity reads are scoped to the target; targeted account mutations are
  rejected with `user_impersonation_read_only` before they reach the handler.
- Server-side user reads redact credentials for session callers and for key callers
  that present an impersonation user ID.
- Realtime re-resolves the caller and target on every delivery. An admin-mode socket
  keeps the console membership roles it was opened with; if the target, membership, team
  or role set changes, the socket closes. A non-admin impersonated socket uses the target
  user's roles and subscriber ID, and cannot re-authenticate while impersonating.
- A header on a caller that is not an impersonator is not trusted: read paths ignore it,
  while targeted mutations are refused. A blocked target returns 403, an unknown target or
  one from another project returns 401.

### 6.5 Functions and Sites runtime boundary

Functions and Sites run as untrusted Dynamic Workers:

- The guest bundle is read from `BUILDS` or `SITES` and verified by SHA-256/length.
- It receives its own `env`: decrypted resource/project variables plus rebuilt
  `APPWRITE_FUNCTION_*` / `APPWRITE_SITE_*` system values. Secrets are decrypted only for
  the current deployment and project.
- The incoming request is sanitized: all `x-appwrite-*` headers and fallback cookies are
  removed, session cookies (`a_session_*`, `a_jwt_console`) are stripped, and only the
  execution/trigger/user headers are added back.
- Each execution gets an ephemeral key in `X-Appwrite-Key`. The key is a signed grant with
  the runner scopes, a project check and an expiry 60 seconds beyond the execution
  timeout (capped at one day); D1 stores only its fingerprint.
- `globalOutbound` is the `RuntimeGateway` entrypoint, not the public internet. The
  gateway accepts only the instance origin, a `/v1/` path, no admin mode, no `CONNECT`, no
  `Upgrade`, no project mismatch, and rejects `/v1/projects*` management routes. The guest
  can still call the project API with its ephemeral key, subject to that key's scopes.
- The gateway wrapper is injected by `entry.mjs` as `APPWRITE_RUNTIME_GATEWAY`; it exists
  only because `entry.mjs` wraps the generated Rust entrypoint.

### 6.6 File, avatar and webhook egress

Inbound file delivery is authorized by the file's bucket/file permissions or a signed
file token; range, compression and decryption happen after that check. Uploads enforce a
size limit, extension/MIME checks, optional metadata stripping, optional gzip, optional
SVG sanitization, and optional antivirus (currently disabled).

Outbound fetches are the higher-risk direction:

- **Avatars** accept only absolute HTTP(S) URLs on a known public suffix or a public IP;
  private/loopback/link-local/documentation/multicast ranges are refused. Redirects are
  followed manually and every target is revalidated; bodies and time are bounded. The
  Workers runtime resolves and connects in one step, so the code documents a residual
  DNS-rebinding gap.
- **Webhooks** require a public suffix-style host (IP literals, single-label hosts and
  reserved suffixes refused; local request-catcher names allowed only in development).
  Delivery rechecks the URL, uses a 15-second timeout and a 5 MB response cap, signs
  `url + body` with HMAC-SHA1, strips credentials from logs, and retries with exponential
  backoff up to `_APP_WEBHOOK_MAX_FAILED_ATTEMPTS`.
- **VCS** tokens are sealed, provider webhooks are verified before any D1 write, and
  provider callbacks use the registered client credentials.
- **Custom hostnames** call the Cloudflare API with a zone-scoped token. Domain disposition
  rejects deployment hosts, reserved roots/labels and the deny list; ownership is proven
  with DNS TXT/CNAME inspection and, when enabled, a Cloudflare custom-metadata claim.
- **Migrations** validate provider endpoints and database hosts as public before
  connecting; **SMTP** validates hostnames/IPs and refuses private ranges; **embeddings**
  posts only to the configured endpoint.

### 6.7 Compute and data-plane isolation summary

| Surface | Isolation mechanism | Shared failure domain |
|---|---|---|
| Project data | `project_id` keys + SQL grant predicates | one D1 database |
| Objects | per-object key + D1 row check | one R2 bucket per class |
| Realtime | one DO per project | one DO per project (hot project can saturate it) |
| MQTT | 16 DO shards + project-scoped D1 rows | a shard can serve several projects |
| Functions/Sites | Dynamic Worker isolate + scoped env + ephemeral key + gateway | Worker Loader account binding |
| Queue | project-tagged messages | one queue and one consumer |
| Cache | per-caller key includes roles and schema revision | one D1 table |
| Secrets | one instance key family for all tenants | one Worker secret set |

---

## 7. Build and deploy

### 7.1 Workspace

- [`Cargo.toml`](../Cargo.toml) is a Rust 2024 workspace: `crates/utopia/*` (generic
  libraries), `crates/support/php-std` (PHP value/hash semantics), `crates/extension`
  (the `utopia` PHP extension), and `crates/fullboard/*` (the Worker and migration CLI).
- The Worker crate is a `cdylib` targeting `wasm32-unknown-unknown`
  ([`crates/fullboard/worker/Cargo.toml`](../crates/fullboard/worker/Cargo.toml)).
- The PHP extension is not part of the Cloudflare deployment. It exists so the PHP
  reference can run the Rust implementations of selected Utopia libraries; CI builds it
  and runs its parity corpus.
- Build pins: Rust 1.99.1 in the Worker build command, `worker-build` 0.8.7, Wrangler
  4.166.0, compatibility date `2026-11-19`, flag `enable_ctx_exports`; the workspace MSRV
  is 1.97. `entry.mjs` wraps the generated `build/worker/shim.mjs`, exports `AppwriteApi`
  and `RuntimeGateway`, and re-exports the `Realtime` / `MqttBroker` Durable Objects.

### 7.2 Build-time generation

`crates/fullboard/worker/build.rs` reads the PHP reference tree with tree-sitter and
writes generated Rust/JSON inputs:

- compute model metadata and the runtime catalog;
- console project/organization scopes, OAuth provider catalog and SDK versions;
- GraphQL route/model/argument metadata;
- locale/geo translations and authentication phrase lists.

This is why a Worker build needs the PHP configuration sources, not only `crates/`. A
change to reference route metadata or config requires a rebuild; a missing reference file
fails the build rather than producing a partial schema.

### 7.3 Local loop

```sh
# from the repository root
cargo +1.99.1 build --locked --offline -p fullboard-migration
cd crates/fullboard/worker
npm ci --ignore-scripts --no-audit --no-fund
RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
  worker-build --profile worker --out-dir build -- --locked
npx wrangler d1 migrations apply PLATFORM --local
npx wrangler dev
```

Local state lives under `crates/fullboard/worker/.wrangler/state/v3/`; R2, D1 and Durable
Objects are emulated by Miniflare. The local D1 in this tree is behind the migration
directory; apply pending migrations before testing recent routes or the Cron handler.
`wrangler dev` uses `.dev.vars`, not the root `.env`.

### 7.4 Production sequence

The full audit is [`docs/deployment.md`](deployment.md); the order is:

1. **Provision** D1, the five R2 buckets, the `EVENTS` queue, Durable Objects (created by
   deploy), Email Sending and Dynamic Workers access. Optional: Cloudflare for SaaS zone
   for custom hostnames.
2. **Configure** the real D1 id/name, production bucket/queue names and an API
   route/custom domain. The checked-in config is local-only: `-local` resources, a zero
   UUID and no ingress, so deploying it unchanged cannot work.
3. **Load secrets**: at minimum `_APP_OPENSSL_KEY_V1`; optional feature secrets.
4. **Apply D1 migrations** with `wrangler d1 migrations apply PLATFORM --remote` before
   the first request. There are no down migrations.
5. **Deploy** with `wrangler deploy`. The `[build]` command runs `worker-build`, bundles
   `entry.mjs` with the generated `build/worker/shim.mjs`, applies the two Durable Object
   migration tags and starts the Cron.
6. **Verify** `/v1/health/version`, `/v1/health`, `/v1/health/db`, `/v1/health/storage`,
   `/v1/health/cache`, `/v1/health/pubsub`, `platform_worker_jobs`, and the applied
   migration count.
7. **Rollback** is `wrangler rollback` for code only; D1 schema changes are not rolled back.

### 7.5 CI

[`.github/workflows/ci.yml`](../.github/workflows/ci.yml) builds the PHP extension and runs
`cargo fmt`, `cargo clippy`, and workspace tests excluding the extension. It does not
build or deploy the Worker bundle, does not apply D1 migrations, and does not execute the
Cloudflare/Miflare proofs. The Worker build in `wrangler.toml` is therefore the first
full-bundle gate for a deployment, and the local proof campaigns in the migration CLI are
the behavioural gate.

---

## 8. Architectural risks

Evidence paths in this table are relative to `crates/fullboard/worker` unless prefixed
with `docs/`.

| # | Risk | Why it matters | Evidence |
|---|---|---|---|
| R1 | One D1 database and one schema for every tenant | A hot tenant, a large record table, a runaway outbox or a schema change affects all projects; D1 capacity and write latency are platform-wide | `wrangler.toml`; `migrations/0001_platform.sql`; `docs/deployment.md` §4 |
| R2 | Authorization is hand-written SQL, not row-level security | A missing `project_id` or `GRANTED` predicate is a cross-tenant read/write; the boundary depends on every module and subquery | `project.rs` `GRANTED`; `access.rs`; per-module SQL |
| R3 | Project-key branch returns before API/service enablement checks | A standard key can reach a service a session cannot when the module does not re-check `rest_enabled`/`services`; this is a policy inconsistency unless every key-facing route re-checks the project flags | `access.rs` key branch before `service_enabled` / protocol checks |
| R4 | Webhook drain has no queue or Cron call | Webhook deliveries stay pending until an authenticated `/v1/webhooks` request, so a project with no webhook API traffic never delivers | `webhooks/delivery.rs`; `webhooks.rs` interim drain |
| R5 | Queue has no DLQ and no explicit max retries | A poisonous message is dropped after default retries; recovery depends on the one-minute Cron and the outbox/ledger, so delivery can lag and a failed Cron leaves work stuck | `wrangler.toml` queue block; `events.rs`; `workers/ledger.rs` |
| R6 | One instance key family protects JWT, sealed secrets and storage | Key loss or a rotation mistake makes tokens, MFA/OAuth secrets and encrypted objects unreadable across every tenant; the checked-in `.env` key is a rejected placeholder | `auth_secrets.rs`; `jwt.rs`; `storage/files/encryption.rs`; `docs/deployment.md` §12 |
| R7 | Dynamic Workers and `enable_ctx_exports` are beta surfaces | Without the loader, Function/Site execution cannot load a bundle and fails; egress confinement depends on the `entry.mjs` gateway wrapper and the adapter's compatibility date | `entry.mjs`; `compute_runtime.rs`; `compute_runtime/gateway.rs`; `wrangler.toml` |
| R8 | Custom-hostname ownership depends on the claim metadata flag | With `APP_PROXY_CLAIM_METADATA` disabled, `owns()` is always false: an existing Cloudflare hostname with no stored provider id is treated as occupied, and interrupted-create cleanup refuses to delete it | `project/proxy/edge.rs`; `project/proxy/jobs.rs`; `0037_proxy_hostname_ownership.sql` |
| R9 | Outbound URL checks cannot pin DNS at connect time | Avatar, webhook, SMTP and migration endpoints validate public hosts, but Workers resolves and connects in one step; DNS rebinding remains a residual SSRF path | `avatars/generated.rs` module note; `webhooks/url.rs`; `migrations/providers.rs` |
| R10 | Build and deploy are coupled to the PHP reference tree and local config | `build.rs` parses PHP config, the deploy config still names local resources, the local D1 is 14 migrations behind, and CI does not build the Worker; a deployment can ship stale code or fail on a missing table | `build.rs`; `wrangler.toml`; `.github/workflows/ci.yml`; `.wrangler` state |
| R11 | Whole objects and archives are buffered in memory | Uploads, image transforms, builds and downloads load bytes into the isolate; a large file or archive can hit CPU/memory limits even within the nominal request size | `storage/files/upload.rs`; `compute_builds.rs`; `avatars/photo.rs` |
| R12 | The Worker is a modular monolith with no per-service isolation | A route bug, a CPU-heavy image request or a Durable Object hot project shares the Worker and its secrets with every tenant; there is no separate service to fail over | `lib.rs`; `wrangler.toml`; `docs/deployment.md` |
| R13 | Console UI, MQTT TCP ingress and observability are outside this Worker | The Worker serves console APIs/redirects but not the Bun UI; TCP MQTT needs Spectrum; failures are only in Worker logs, `platform_worker_jobs` and `wrangler tail` | `console/redirects.rs`; `mqtt/tcp.rs`; `docs/deployment.md` §10, §16 |
| R14 | The migration set is not cleanly replayable at this snapshot | A fresh replay fails because `0107_videos.sql` and `0111_project_platform.sql` both create `platform_video_profiles`; the first remote apply cannot be trusted until the conflict is resolved and all 113 files replay | `migrations/0107_videos.sql`; `migrations/0111_project_platform.sql`; `docs/data-model.md` |

Risks R1–R6 are architectural and should be addressed before treating the deployment as
multi-tenant production. R7–R14 are deployment, operational or product gaps that the
final local campaign must either prove or explicitly mark unproven.

---

## 9. References

| Document | Role |
|---|---|
| [`rfc/migration-rust-cloudflare.md`](../rfc/migration-rust-cloudflare.md) | Delivery decision, reference commit, implementation log, final campaign and deployment plan |
| [`docs/deployment.md`](deployment.md) | Binding matrix, compatibility pins, D1/Queue/R2/DO/Cron details, secrets, production commands and blockers |
| [`docs/data-model.md`](data-model.md) and [`crates/fullboard/worker/migrations/`](../crates/fullboard/worker/migrations/) | Canonical data-model reference: logical tables, views, FTS5, triggers, indexes, retention and schema risks; migrations are the executable schema |
| [`docs/migration-status.md`](migration-status.md) | Contract registry counts, committed batches, current wave and external blockers |
| [`docs/operations.md`](operations.md) | Production runbook: service/failure map, SLOs, D1 backup/restore/time travel, R2 lifecycle, queue replay, secret rotation |
| [`docs/config-coverage.md`](config-coverage.md) | Configuration/catalogue coverage proof and mismatch matrix |
| [`docs/console-api-coverage.md`](console-api-coverage.md) | Console call sites served by the Worker and remaining gaps |
| [`docs/e2e-coverage.md`](e2e-coverage.md) | Reference E2E suites mapped to Rust scenarios and proof artifacts |
| [`crates/fullboard/worker/src/lib.rs`](../crates/fullboard/worker/src/lib.rs) | Request, queue and scheduled entry points; dispatch order |
| [`crates/fullboard/worker/src/events.rs`](../crates/fullboard/worker/src/events.rs) | Outbox publication, queue consumer and Cron matrix |
| [`crates/fullboard/worker/src/access.rs`](../crates/fullboard/worker/src/access.rs) and [`session.rs`](../crates/fullboard/worker/src/session.rs) | Credential resolution, scopes, session and JWT rules |
| [`crates/fullboard/worker/wrangler.toml`](../crates/fullboard/worker/wrangler.toml) | Runtime bindings, build command and Durable Object tags |