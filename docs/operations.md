# Production operations runbook — Rust Worker on Cloudflare

| | |
|---|---|
| Scope | The Rust/Cloudflare target in `crates/fullboard/worker`, not the PHP/self-hosted stack |
| Branch | `work/migration-rust-cloudflare` |
| Snapshot | Working tree at 2026-11-25 00:30 UTC, HEAD `aaff04034b` (moved during the session), under active edit by other work |
| Worker | `fullboard` (`crates/fullboard/worker/wrangler.toml:1`) |
| Tooling assumed | Wrangler 4.166.0 (`crates/fullboard/worker/package.json:5`), worker-build 0.8.7, Rust 1.99.1 |
| Status | **Target-state runbook.** The tracked configuration is local-only: no production ingress, placeholder D1 id, `-local` resource names, no remote state. Remote commands are templates to run after the provisioning in [`docs/deployment.md`](deployment.md) §15. **None was executed for this document, and no deployment exists.** |
| Audience | On-call operator with Cloudflare account access and the secret store |

Line numbers are a snapshot of a tree that is being edited. Prefer the cited
symbol/function name when a line has moved. Repository paths are root-relative.

### What this refresh changed

The tree moved under the previous revision of this runbook. The corrections that
matter operationally:

| Area | Now | Old text |
|---|---|---|
| Cron matrix | **14** interval-gated tasks, single-flighted by the `cron.matrix` lease; `maintenance.outbox` runs **every minute**, and `schedules.run` is new | "~45 tasks", `maintenance.outbox` every 10 min |
| Task failure counter | `failures` increments on error and **decrements by one on every success** (still capped at 1000) | implied a monotonic counter |
| Webhook delivery | Drained by the **Cron tick** (`webhooks::drain` in `schedule()`), not only by an authenticated `/v1/webhooks` request | §10.4 said the cron never drains |
| Request correlation | Every response carries `x-request-id`; every 5xx emits one structured `http_error` JSON line | §10.1 said there were no request ids or structured fields |
| Outbox sweep | `platform_outbox` is the realtime resume journal; delivered rows are deleted after `_APP_MAINTENANCE_RETENTION_EVENTS` (7 d, floor 1 h) in batches of 5,000/min | not documented |
| Migration set | 129 files at 00:28 UTC, including **two files numbered `0141`** | 126 files |
| Operator CLI | 9 local commands in `crates/fullboard/migration/src/ops.rs`, all `--local` only | listed 7 |

Re-verify each row against the cited symbol before acting; the tree is still
moving.

## 0. Command conventions

- `[repo]` — runnable from the repository without Cloudflare credentials.
- `[remote]` — needs a Cloudflare token, account id and provisioned resources.
  Treat as **external**; this runbook did not run it.
- `[external]` — needs a third-party system (S3 client, password manager,
  provider console, pager, backup target).
- Commands that use the tracked config use its actual local names. Before
  running them against a promoted deployment, substitute:

```sh
# Tracked config (local)              # Promoted deployment (docs/deployment.md §15.2)
fullboard-platform-local               fullboard-platform
fullboard-events-local                 fullboard-events
fullboard-events-dlq-local             fullboard-events-dlq
fullboard-files-local                  fullboard-files
fullboard-functions-local              fullboard-functions
fullboard-sites-local                  fullboard-sites
fullboard-builds-local                 fullboard-builds
fullboard-avatars-local                fullboard-avatars
```

The stable binding names are `PLATFORM`, `FILES`, `FUNCTIONS`, `SITES`,
`BUILDS`, `AVATARS`, `COMPUTE_LOADER`, `AUTH_EMAIL`, `EVENTS`, `REALTIME` and
`MQTT` (`crates/fullboard/worker/wrangler.toml:34-96`). Use the binding where
Wrangler accepts it; use the database/bucket/queue name where it does not.

Run Wrangler from the Worker directory so it finds `wrangler.toml`,
`migrations/` and `.wrangler/state`:

```sh
cd crates/fullboard/worker
```

## 1. Service map and failure domains

### 1.1 What is deployed

| Binding | Type | Declared resource | Durable data | Primary code |
|---|---|---|---|---|
| `PLATFORM` | D1 | `fullboard-platform-local`, placeholder id | Every tenant row, outbox, ledgers, list cache, usage, worker-job ledger | `crates/fullboard/worker/src/health.rs`, `records/`, `account/` |
| `FILES` | R2 | `fullboard-files-local` | Storage-service objects, S3 objects, compute source uploads, avatar fallback | `src/storage/files/`, `src/s3.rs` |
| `FUNCTIONS` | R2 | `fullboard-functions-local` | Function build inputs | `src/project/function_executions/jobs.rs` |
| `SITES` | R2 | `fullboard-sites-local` | Static site assets and outputs | `src/static_sites/delivery.rs`, `src/compute_builds/` |
| `BUILDS` | R2 | `fullboard-builds-local` | Build artifacts, immutable Dynamic Worker bundles | `src/compute_builds/artifacts.rs`, `src/compute_runtime.rs` |
| `AVATARS` | R2 | `fullboard-avatars-local` | Avatar photos; falls back to `FILES` when absent | `src/avatars/photo.rs:383-386` |
| `COMPUTE_LOADER` | Worker Loader | beta binding | No storage | `src/compute_runtime.rs:334-337` |
| `AUTH_EMAIL` | Send Email | zone sender | Delivery state is in D1 producer tables | `src/email.rs:9-43` |
| `EVENTS` | Queue producer + consumer | `fullboard-events-local`; DLQ `fullboard-events-dlq-local` | Message body only; recovery is the D1 outbox | `src/events.rs` (`consume`) |
| `REALTIME` | Durable Object | class `Realtime` | Socket/filter state and alarms; ephemeral | `src/realtime.rs` |
| `MQTT` | Durable Object | class `MqttBroker` | Socket/filter state and alarms; 16 shards | `src/mqtt.rs` |
| cron | Trigger | `* * * * *` | `platform_worker_jobs` ledger (14 gated tasks + the `cron.matrix` lease) | `src/events.rs` `schedule()`, `src/workers/mod.rs` |

Webhook delivery is not a queue in this deployment: the same Cron tick calls
`webhooks::drain(&env, None)` before the gated matrix (`src/events.rs`
`schedule()`), and an authenticated `/v1/webhooks` request drains that project.

`AVATARS` is declared now, but `GET /v1/health/storage` still probes only the
four `BUCKETS` (`src/health.rs:36,119-152`). A broken avatar bucket is therefore
not visible on the health route; avatar reads fall back to `FILES`.

### 1.2 Durable versus reconstructible

| State | Durable where | Reconstructible? | Backup position |
|---|---|---|---|
| Tenant rows, users, teams, records, sessions | D1 `PLATFORM` | No | D1 export + time travel |
| Outbox, event log, webhook delivery ledger | D1 | Partly; delivered events are retained 7 days by default (`_APP_MAINTENANCE_RETENTION_EVENTS`, floor 1 h) | D1 |
| Realtime resume cursor | D1 `platform_outbox` | No; the journal is the outbox itself, pruned after the retention window | D1 |
| Storage object bytes and encryption envelope | R2 | No | External R2 copy, including custom metadata |
| Storage ownership and file metadata | D1 `platform_storage_files` | No | D1 |
| Realtime sockets and subscriptions | `REALTIME` DO | Yes, clients reconnect | No export; not required |
| MQTT sockets, filters, in-flight state | `MQTT` DO | Yes, clients reconnect; cursors are in D1 | No export; D1 covers cursors |
| Queue messages | Cloudflare Queues | Yes, from the D1 outbox / scheduled recovery | No queue archive; Cloudflare retention is 4 days (platform doc, not measured) |
| Cron task history | `platform_worker_jobs` | No | D1 |
| Usage events/gauges | D1 | No | D1, subject to retention |

**Single database, every tenant.** `PLATFORM` is one D1 database for all
projects (`wrangler.toml:16-20`; [`docs/deployment.md`](deployment.md) §4). There
is no per-tenant database, no read replica and no row-level security. Isolation
is enforced by `project_id` predicates and composite keys in SQL.

### 1.3 Single points of failure

1. **D1 `PLATFORM`** — every API path touches it; if it is unavailable, the
   product is unavailable. There is no local fallback.
2. **The secret `_APP_OPENSSL_KEY_V1`** — JWT signing, sealed auth secrets,
   project API keys, webhook secrets and storage object encryption all depend on
   it (`src/auth_secrets.rs:8-45`, `src/jwt.rs:16-59`,
   `src/storage/files/encryption.rs:90-145`). Losing it is data loss.
3. **The single queue `EVENTS`** — a stalled consumer delays events, builds,
   function wakes, messaging plans and realtime pulses; the cron outbox is the
   recovery path.
4. **The cron trigger** — one tick drives most maintenance. A silent cron
   failure is not visible to Cloudflare because the handler catches every task
   error (§7.1).

## 2. SLOs, health signals and alert thresholds

The repository defines **no SLO** and no alert configuration. The targets below
are proposed baselines for a promoted deployment; the "code threshold" column is
what the Worker can actually emit today. Do not present a proposed threshold as
an implemented one.

### 2.1 Proposed SLOs

| SLO | Target (proposed) | Primary signal | Code-emitted threshold | Alert proposal |
|---|---|---|---|---|
| API availability | 99.9% / 30 d | Worker 5xx rate and external probe | `/v1/health` always returns `200 pass`; it is not a dependency check | 5xx > 1% for 5 min, or external probe fails twice |
| D1 availability | 99.95% / 30 d | `GET /v1/health/db` | 500 when the `console` project row cannot be read (`src/health.rs:104-117`) | 3 consecutive failures |
| Object storage | 99.9% / 30 d | `GET /v1/health/storage` | 500 if any of `FILES`, `FUNCTIONS`, `SITES`, `BUILDS` fails write/read/delete (`src/health.rs:119-152`) | 2 consecutive failures |
| List cache | 99.9% / 30 d | `GET /v1/health/cache` | 500 on a failed D1 list-cache round trip | 2 consecutive failures |
| Realtime fan-out | 99.9% / 30 d | `GET /v1/health/pubsub` | 500 when the `REALTIME` pulse is refused | 2 consecutive failures |
| Event delivery | 99% within 5 min, 99.9% within 30 min | `platform_outbox` pending count | No code threshold; each tick publishes at most 100 `dispatched_at IS NULL` rows (`src/events.rs` `publish_pending`) | pending > 100 for 10 min, or any pending row older than 30 min |
| Cron execution | 99% of ticks | `platform_worker_jobs.last_success_ms` | `failures` increments on a task error and **decrements by one on every success**, capped at 1000 (`src/workers/ledger.rs`); the `cron.matrix` lease records which invocation owns the matrix | any `failures >= 3`, or stale > 2× interval |
| Messaging delivery | 99% accepted | `GET /v1/health/queue/failed/v1-messaging` | 503 `health_queue_size_exceeded` at `HEALTH_QUEUE_THRESHOLD`, default 5000 (`src/health.rs:12,382-404`) | any 503 |
| Transactional mail | 95% attempted within 15 min | `platform_worker_jobs` row `mail.backlog` and producer `delivery_state` | `mail.backlog` census every 24 h (`src/workers/mail.rs`) | backlog > 100 for 1 h, or any `failed` state |
| Webhooks | 99% delivered within 1 h or marked failed | `platform_webhook_deliveries.status` | Failed at `_APP_WEBHOOK_MAX_FAILED_ATTEMPTS`, default 10; webhook auto-disabled (`src/webhooks/delivery.rs:434-470`) | `failed > 0` for 1 h |
| Certificate | No expired serving certificate | `GET /v1/health/certificate` | 404 `health_certificate_expired` when `CERTIFICATE_VALID_TO < now` | 30/14/7 days before expiry |
| Auth | 99.9% | Login 5xx rate; JWT verification errors | No code threshold | 5xx > 1% for 5 min |

### 2.2 Code-emitted health signals

| Route | Success | Failure the code actually returns | Notes |
|---|---|---|---|
| `GET /v1/health` | `{"name":"http","status":"pass","ping":0}` | none | Static. Never use as readiness. |
| `GET /v1/health/version` | `{"version":"2.7.2"}` | none | Static `API_VERSION` (`src/http.rs:5`), **not** a build SHA. |
| `GET /v1/health/db` | 200 with `Console.DB (PLATFORM)` | 500 `general_server_error` | Reads `platform_projects.id='console'`. |
| `GET /v1/health/storage` | 200 with elapsed ms | 500 | Probes four buckets with `.fullboard/health/<random>`. |
| `GET /v1/health/cache` | 200 | 500 `Cache failure on: cache` | Inserts/deletes a `platform_list_cache` row. |
| `GET /v1/health/pubsub` | 200 | 500 `Pubsub failure on: realtime` | Calls `realtime::pulse(env,"console")`. |
| `GET /v1/health/time` | 200 with equal readings | none | Synthetic: `diff` is 0 by construction (`src/health.rs` `time()`). Do not use for clock drift. |
| `GET /v1/health/certificate` | 200 certificate fields | 404 `health_invalid_host` / `health_certificate_expired` | Env metadata only; nothing is dialled. |
| `GET /v1/health/anti-virus` | `{"status":"disabled"}` | 500 `Antivirus is not available` | Any value other than `disabled` without a scanner fails. |
| `GET /v1/health/geo` | 200 | 500 `Geo service is not configured` / unreachable | Optional. |
| `GET /v1/health/usage` | 200 `Usage.D1` | 500 | Aggregate reads over four tables. |
| `GET /v1/health/stats` | 200 storage/cache gauges | 500 | D1 aggregate reads; not a liveness probe. |
| `GET /v1/health/queue/videos` | `{"size":0}` | none | No video queue exists. |
| `GET /v1/health/queue/failed/:name` | `{"size":N}` | 400 invalid name; 503 at threshold | Only `v1-messaging` has a real failed store; the other 14 names report 0 (`src/health.rs:14-31,380-410`). |

`GET /v1/health` is deliberately dependency-free. An external monitor should
probe `/v1/health/db`, `/v1/health/storage`, `/v1/health/cache` and
`/v1/health/pubsub` separately, at 1–5 minute intervals.

Every response also carries an `x-request-id` header (the caller's id when it is
a bounded, log-safe token, otherwise a generated `req_…`). The same id appears in
the single structured line a 5xx emits ([§10.1](#101-logs)), so a probe failure
can be tied to a log entry without application-level tracing.

### 2.3 Cron task signals and stale thresholds

`platform_worker_jobs` has one row per gated task, with `last_started_ms`,
`last_finished_ms`, `last_success_ms`, `runs`, `failures`, `observed`,
`cursor` and `last_error` (`crates/fullboard/worker/migrations/0119_worker_jobs.sql`),
plus the lease columns `lease_token`, `lease_until_ms` and `revision`
(`migrations/0137_worker_cron.sql`). Intervals come from the `workers::run(...)`
calls in `src/events.rs` `schedule()`.

| Task | Interval | Stale threshold (2×) |
|---|---:|---:|
| `schedules.run` | 1 min | 2 min |
| `maintenance.outbox` | 1 min | 2 min |
| `deletes.sessions` | 10 min | 20 min |
| `deletes.file_tokens` | 10 min | 20 min |
| `database.transactions` | 10 min | 20 min |
| `maintenance.refresh_nonces` | 10 min | 20 min |
| `stats.resources` | 10 min | 20 min |
| `deletes.exports` | 1 h | 2 h |
| `deletes.deployments` | 1 h | 2 h |
| `deletes.canceled_uploads` | 1 h | 2 h |
| `maintenance.delivery_plans` | 1 h | 2 h |
| `maintenance.usage_events` | 1 h | 2 h |
| `certificates.hostnames` | 1 h | 2 h |
| `mail.backlog` | 24 h | 48 h |

The reserved `cron.matrix` row is the lease, not a task: `lease_token` names the
invocation that owns the matrix and `lease_until_ms` bounds the claim, so an
overlapping Cron invocation skips the whole matrix instead of repeating the work.
A stale holder's `release` updates nothing. `revision` fences cursor writes so a
delayed run cannot move a newer cursor backwards.

The other cron work is **not** in the ledger: presence, transaction-operation and
filtered-operator pruning, list-cache pruning, outbox publication, **webhook
drain**, messaging announce, push-ledger pruning, MQTT pruning, schema
publication, storage and build GC, messaging-target expiry, auth counters,
devices, passkeys, OAuth2 flows and proofs, project sessions, ephemeral project
keys, pending MFA/account/team mail, MFA pruning, proxy reconciliation, site-log
and function-execution pruning, function-event pruning, recurring discovery,
function-job dispatch, native build recovery and migration jobs. Those only log
on failure. If the ledger has no row for a failure, inspect `wrangler tail`.

### 2.4 Account-level alarms for D1, R2 and Queues

No alarm, notification or dashboard is declared in the repository.
`[observability]` does enable Workers Logs and a 10% trace sample
(`crates/fullboard/worker/wrangler.toml:16-32`; [`docs/observability.md`](observability.md)),
but it declares no alert delivery, and persisted logs/traces require Workers
Paid. Configure the account's notification channel externally, using these
signals:

| Plane | Cloudflare-side signal | Code-side proxy | Suggested trigger |
|---|---|---|---|
| D1 | D1 error rate, query latency, database size | `/v1/health/db`; `wrangler d1 info`; `wrangler d1 insights` | Any 5xx probe, or size growth without a matching release |
| R2 | R2 4xx/5xx, operation count, stored bytes | `/v1/health/storage`; `wrangler r2 bucket info`; GC errors in `wrangler tail` | Any probe failure, or repeated `Failed to collect deleted file objects` |
| Queues | Backlog, oldest message age, retries | `platform_outbox` pending; `wrangler queues info` | Backlog > 100 or oldest > 5 min |
| Workers | Request 5xx, CPU, duration, exceptions | `wrangler tail --status error` | 5xx > 1% for 5 min |
| Durable Objects | DO errors, storage errors | `/v1/health/pubsub`; `wrangler tail` | 2 consecutive failures |

Cloudflare's own D1/R2/Queues dashboards are the only source for infrastructure
metrics; the Worker does not export metrics to any observability backend.

## 3. D1: backup, restore, time travel and migration rollback

### 3.1 What a backup must contain

A platform backup is the `PLATFORM` database, not a project export. It includes
`platform_projects`, tenant rows, `platform_outbox`, `platform_event_log`,
`platform_worker_jobs`, `platform_storage_files`, `d1_migrations`, the FTS5
table `platform_record_search` and every trigger. Per-project JSON/CSV exports
via `/v1/migrations/json/exports` are **not** a disaster-recovery backup: they
export a project's database/bucket data into a storage file and do not capture
users, sessions, project settings, keys or the platform ledgers
(`src/migrations.rs` `Route::Export`, `src/migrations/transfer.rs`).

### 3.2 Export a logical backup

**External** — needs `CLOUDFLARE_API_TOKEN` / `CLOUDFLARE_ACCOUNT_ID` and the
remote database. Run from `crates/fullboard/worker`.

```sh
STAMP=$(date -u +%Y%m%dT%H%M%SZ)
mkdir -p /tmp/fullboard-backup
npx wrangler d1 export fullboard-platform-local \
  --remote \
  --output "/tmp/fullboard-backup/fullboard-platform-${STAMP}.sql" \
  --compatibility=d1
```

The tracked database name is `fullboard-platform-local`
(`wrangler.toml:18`). Replace it with the provisioned production name. Keep the
`--compatibility=d1` dump: `sqlite3_cli_only` is not importable into D1
(`wrangler d1 export --help`, Wrangler 4.166.0). This is a logical dump, not a
physical snapshot; writes during the export can race it. Record the bookmark
from `time-travel info` and treat the dump as an approximation of that point.

A schema-only companion is useful for drift review:

```sh
npx wrangler d1 export fullboard-platform-local \
  --remote --no-data \
  --output "/tmp/fullboard-backup/schema-${STAMP}.sql" \
  --compatibility=d1
```

**Sensitivity.** The dump contains password hashes, sealed project keys, sealed
OAuth/VCS tokens, webhook secrets and session digests. Encrypt it before it
leaves the machine, for example with `age` or `gpg` (`[external]`), and store it
in the backup bucket with restricted access:

```sh
age -r "$BACKUP_AGE_RECIPIENT" \
  -o "/tmp/fullboard-backup/fullboard-platform-${STAMP}.sql.age" \
  "/tmp/fullboard-backup/fullboard-platform-${STAMP}.sql"
shred -u "/tmp/fullboard-backup/fullboard-platform-${STAMP}.sql"
```

Upload and retention are external:

```sh
aws s3 cp "/tmp/fullboard-backup/fullboard-platform-${STAMP}.sql.age" \
  "s3://<backup-bucket>/d1/${STAMP}/fullboard-platform.sql.age" \
  --endpoint-url "https://<ACCOUNT_ID>.r2.cloudflarestorage.com" --region auto
```

Suggested policy: hourly time travel is the short-horizon recovery; one logical
export per day, 7 daily / 4 weekly / 12 monthly copies. Record the export time
and the D1 bookmark (`wrangler d1 time-travel info PLATFORM --json`) beside the
file.

### 3.3 Verify a backup before trusting it

**External/local** — dump into a scratch SQLite file, never into `PLATFORM`:

```sh
python3 - <<'PY'
import sqlite3, pathlib, sys
dump = pathlib.Path("/tmp/fullboard-backup/fullboard-platform-<stamp>.sql")
db = sqlite3.connect("/tmp/fullboard-backup/verify.sqlite")
db.executescript(dump.read_text())
print("integrity:", db.execute("PRAGMA integrity_check").fetchone()[0])
print("tables:", db.execute("SELECT count(*) FROM sqlite_master WHERE type='table'").fetchone()[0])
print("projects:", db.execute("SELECT count(*) FROM platform_projects").fetchone()[0])
print("migrations:", db.execute("SELECT count(*) FROM d1_migrations").fetchone()[0])
PY
```

Acceptance: `integrity_check` returns `ok`, the table count is non-zero, the
`console` project exists, and the `d1_migrations` count matches the migration
file count in `crates/fullboard/worker/migrations` (129 at this snapshot; count
the files — two are numbered `0141`, so the count and the highest number do not
agree either). If the local SQLite build lacks FTS5, the `platform_record_search`
virtual table will fail; treat that as a verification-tool limitation, not a
backup failure, and verify the same dump by importing it into a scratch D1
database instead.

### 3.4 Restore into a scratch D1 database

**External** — create a new database; never import a full dump over a live
database with existing tables.

```sh
npx wrangler d1 create fullboard-platform-restore
npx wrangler d1 execute fullboard-platform-restore \
  --remote --file "/tmp/fullboard-backup/fullboard-platform-<stamp>.sql" --yes
npx wrangler d1 execute fullboard-platform-restore \
  --remote --command "SELECT count(*) AS projects FROM platform_projects; SELECT count(*) AS migrations FROM d1_migrations;" --yes
```

Then verify the application against the scratch database in a staging Worker by
pointing its `PLATFORM` binding at the new `database_id`. That is a reviewed
config change outside this document. Cut over only after `/v1/health/db`,
`/v1/health/storage`, login and one tenant read succeed. Delete the scratch
database when done: `npx wrangler d1 delete fullboard-platform-restore`.

### 3.5 In-place point-in-time restore (Time Travel)

**External**, destructive. Wrangler 4.166.0 supports a **30-day** window
(`wrangler d1 time-travel restore --help`).

```sh
npx wrangler d1 time-travel info PLATFORM \
  --timestamp=2026-11-24T21:00:00Z --json
npx wrangler d1 time-travel restore PLATFORM \
  --timestamp=2026-11-24T21:00:00Z --json
```

What this does and does not do:

- It restores the **whole database**, every tenant and every table, to the
  chosen point. Writes after that point are lost.
- It also restores `d1_migrations`, so the schema may be older than the
  currently deployed Worker. Run `npx wrangler d1 migrations list PLATFORM
  --remote` and apply pending migrations before serving traffic.
- It is not a per-tenant restore. There is no per-tenant time travel.
- It does not restore R2 objects or Durable Object storage. R2 must be restored
  separately (§4); DO state is reconstructed by clients (§6).

Acceptance after an in-place restore: `/v1/health/db` 200, `d1_migrations`
matches the expected release, `platform_projects` contains `console`, and a
known tenant read matches the restore point. Record the new bookmark returned by
`time-travel restore`.

### 3.6 Migration rollback constraints

Wrangler exposes only `migrations create`, `list` and `apply`; there is **no
down/rollback command** (`wrangler d1 migrations --help`, Wrangler 4.166.0).
D1 migrations are forward-only. `apply` captures a D1 backup before applying
(the Wrangler help says so); that is an extra safety net, not a replacement for
the independent export in §3.2.

| Constraint | Consequence | Rule |
|---|---|---|
| Files are tracked by filename in `d1_migrations` | Renaming or renumbering an applied file makes Wrangler run it again | Never rename an applied migration |
| Gaps are harmless | Current tree has 129 files, 14 gaps (`0102`, `0115`, `0116`, `0117`, `0120`–`0129`) and two files numbered `0141` | Do not fill gaps by renumbering; add the next number. Resolve the duplicate `0141` before a remote apply |
| No down migrations | A bad schema change cannot be reverted by Wrangler | Prefer expand/contract: additive migration → deploy compatible code → destructive cleanup later |
| Historical files already `DROP TABLE` | `0027_account_tokens.sql:35` drops `platform_email_tokens`; `0049_project_variables.sql:38` drops `platform_compute_variables`; `0026_email_login_tokens.sql:32` drops a previous table | A code rollback across these migrations can query a table that no longer exists |
| Time travel is whole-database | Restoring schema also restores every tenant's data to that point | Use only with an accepted, platform-wide RPO |
| A failed apply rolls back that file | Wrangler's help states the failed migration is rolled back and the previous successful migration remains applied | Still inspect `d1_migrations` and the error before retrying; do not delete rows to “clean up” |

Decision tree:

1. **Bad code, schema compatible** → `wrangler rollback` (code only).
2. **Bad additive migration, old code still compatible** → roll back code, keep
   the additive schema.
3. **Destructive migration already applied** → forward fix with a new
   migration. Do not roll back code to a version that needs the dropped object.
4. **Bad data write or bad migration within 30 days, platform-wide rollback
   acceptable** → Time Travel to before the change, then re-apply the correct
   migrations.
5. **Bad data, only one tenant affected** → no built-in per-tenant restore;
   extract the tenant's rows from a scratch restore and repair with a reviewed
   script.

### 3.7 Acceptance checks

```sh
# [remote]
npx wrangler d1 migrations list PLATFORM --remote          # no pending files
npx wrangler d1 execute PLATFORM --remote --command \
  "SELECT count(*) AS applied FROM d1_migrations; SELECT max(name) AS last FROM d1_migrations;" --yes
npx wrangler d1 execute PLATFORM --remote --command \
  "SELECT name,last_success_ms,last_error FROM platform_worker_jobs ORDER BY name;" --yes
npx wrangler d1 info fullboard-platform-local --json       # size and state
```

Pass criteria: no pending migration, `d1_migrations` count equals the file count
of the release, `platform_worker_jobs` has no unexpected `last_error`, and
`/v1/health/db` is 200.

### 3.8 Local backup/restore drill (executed)

[`docs/backup-drill.md`](backup-drill.md) runs
`crates/fullboard/migration/backup-local.sh` against a seeded Miniflare state and
records a full round trip. The parts that transfer to an incident:

- The harness backs up the D1 SQLite file with the SQLite online-backup API, so a
  writer does not have to be stopped; it also snapshots the Miniflare R2 tree,
  including `_mf_objects` custom metadata, and writes SHA-256 checksums for every
  payload file.
- Commands: `backup <state-dir> <output-dir>` (flags `--no-wrangler`,
  `--no-verify`), `verify <backup-dir>`, `restore <backup-dir> <state-dir>`
  (flag `--force`), `tables <state-dir>`.
- Restore into a non-empty state is **refused without `--force`**; a corrupted
  manifest fails `verify`. Both negatives are exercised in the drill.
- The drill's recorded run pinned **124** migrations (last file
  `0139_compute_deployment_lookup.sql`) at its own snapshot and passed. That is
  the harness being validated, not a production backup: it reads and writes local
  paths only, never calls Cloudflare, and does not cover D1 Time Travel, remote
  R2 copies or object locks ([`docs/backup-drill.md`](backup-drill.md) §4).
- Do not present this drill as evidence that a **remote** backup/restore works.
  The remote procedure is §3.2–§3.5 above and has never been executed.

## 4. R2: versioning position, lifecycle and restore

### 4.1 What R2 holds and what D1 holds

R2 stores bytes only. D1 owns the file identity, bucket, permissions, size,
signature and object key:

- `platform_storage_files(project_id, bucket_id, id, object_key, state, response)`
  with `object_key` **UNIQUE** (`migrations/0013_storage.sql:11-25`).
- `platform_storage_buckets` owns the bucket generation and policy.
- `platform_storage_gc` is the deletion queue; `storage::collect_garbage`
  deletes at most 100 keys per cron tick, after checking that no file, upload
  part or archive part still references the key (`src/storage/gc.rs:19-51`).
- Object keys are random and **not prefixed by project**:
  `fullboard/files/<mutation-token>` for the Storage service
  (`src/storage/files/upload.rs:239`), `compute-source/<unique>` for compute
  uploads (`src/project/compute/uploads.rs:154`). Tenant ownership is only the
  D1 row.

### 4.2 Versioning position

There is **no object-versioning path in this deployment**:

- The Worker never overwrites a key for a new upload; it mints a new
  `object_key` and inserts a new `platform_storage_files` row.
- R2 lifecycle/lock rules are not declared in `wrangler.toml`. No code reads an
  R2 object version; the only version it reads is the encryption key version in
  the object's custom metadata.
- A lost or overwritten object is recovered from an external backup, not from a
  Cloudflare version history.

Implication: object keys are effectively immutable, which makes incremental
copies safe, but there is no “undelete” after `platform_storage_gc` runs.

### 4.3 Lifecycle and lock rules

**External** — audit the live rules before every restore or GC incident:

```sh
npx wrangler r2 bucket lifecycle list fullboard-files-local
npx wrangler r2 bucket lifecycle list fullboard-functions-local
npx wrangler r2 bucket lifecycle list fullboard-sites-local
npx wrangler r2 bucket lifecycle list fullboard-builds-local
npx wrangler r2 bucket lifecycle list fullboard-avatars-local
npx wrangler r2 bucket lock list fullboard-files-local
```

Pass criteria: no lifecycle rule expires or transitions the object prefixes the
Worker depends on (`fullboard/files/`, `compute-source/`, build/site prefixes)
unless the same retention is intentional in D1. A lifecycle expiry bypasses
`platform_storage_gc` and leaves D1 rows pointing at missing objects; a download
then returns `404 storage_file_not_found` (`src/storage.rs:159-161`), or a 500
if the object is still present but cannot be decrypted.

Bucket lock is also external state. A lock that covers live objects prevents
`platform_storage_gc` from deleting them; the cron logs
`Failed to collect deleted file objects` every tick. Do not enable a lock on a
live data bucket to “protect” it without accepting that GC is blocked; use a
separate backup bucket.

### 4.4 Back up objects

**External** — use an S3-compatible client that preserves user metadata. R2
objects written with encryption carry the wrapped file key in custom metadata;
without it the ciphertext cannot be decrypted (§4.5).

```sh
# One-time remote definitions (example names; not created by this repo)
#   r2:      https://<ACCOUNT_ID>.r2.cloudflarestorage.com
#   backup:  the independent backup target

rclone copy r2:fullboard-files-local      backup:fullboard-backups/files/$(date -u +%Y/%m/%d)/      --metadata --fast-list
rclone copy r2:fullboard-functions-local  backup:fullboard-backups/functions/$(date -u +%Y/%m/%d)/  --metadata --fast-list
rclone copy r2:fullboard-sites-local      backup:fullboard-backups/sites/$(date -u +%Y/%m/%d)/      --metadata --fast-list
rclone copy r2:fullboard-builds-local     backup:fullboard-backups/builds/$(date -u +%Y/%m/%d)/     --metadata --fast-list
rclone copy r2:fullboard-avatars-local    backup:fullboard-backups/avatars/$(date -u +%Y/%m/%d)/    --metadata --fast-list
```

Use `copy`, not `sync`, for append-only snapshots; `sync` would delete backup
objects. `--metadata` is required: a plain byte copy that drops
`open-ssl-cipher` / `open-ssl-key` / `open-ssl-version` produces unreadable
encrypted files.

Order matters for a coordinated backup:

1. Record the D1 bookmark (`time-travel info`).
2. Export D1 (§3.2).
3. Copy R2 objects.
4. Record the time window. D1 is the manifest: objects not referenced by the
   D1 backup are allowed to be garbage; objects referenced but missing from the
   R2 copy are a restore gap.

There is no maintenance/quiesce mode in this Worker. Backups are not a single
atomic snapshot across D1 and R2; document the skew and verify referential
integrity after a restore.

### 4.5 Restore an object

Two cases:

**A. The D1 file row is intact, the R2 bytes are missing.** Restore the object
to the exact `platform_storage_files.object_key`, preserving custom metadata:

```sh
# [external] rclone remote-to-remote copy preserves metadata
rclone copyto \
  backup:fullboard-backups/files/<date>/fullboard/files/<key> \
  r2:fullboard-files-local/fullboard/files/<key> \
  --metadata
```

Alternative with AWS CLI (`[external]`), which also supports metadata copy:

```sh
aws s3api copy-object \
  --bucket fullboard-files-local \
  --key "fullboard/files/<key>" \
  --copy-source "fullboard-backups/files/<date>/fullboard/files/<key>" \
  --metadata-directive COPY \
  --endpoint-url "https://<ACCOUNT_ID>.r2.cloudflarestorage.com" --region auto
```

**Do not use `wrangler r2 object put` for an encrypted object.** Its options
include content type/encoding/cache control, but no custom metadata
(`wrangler r2 object put --help`, Wrangler 4.166.0). A `put` restore drops the
`open-ssl-*` metadata and the file becomes undecryptable.

**B. The D1 file row is gone too.** Restoring bytes alone is not enough: the API
looks up the row by `(project_id, bucket_id, id)` and will return 404. Restore
the D1 row and the object together, or re-upload through the Storage API (which
creates a new id and object key). For an exact-id recovery, restore the row from
the D1 backup, restore the object to its old key, and ensure no
`platform_storage_gc` row deletes it. Prefer a full D1+R2 restore over ad-hoc
row surgery.

### 4.6 Acceptance checks

```sh
# [remote] object-level checks
npx wrangler r2 bucket info fullboard-files-local --json
npx wrangler r2 object get fullboard-files-local/fullboard/files/<key> \
  --remote --file /tmp/restored-object

# [external] metadata check (must show open-ssl-cipher/key/version)
aws s3api head-object \
  --bucket fullboard-files-local \
  --key "fullboard/files/<key>" \
  --endpoint-url "https://<ACCOUNT_ID>.r2.cloudflarestorage.com" --region auto

# [external] inventory comparison: object count vs ready file rows
aws s3 ls "s3://fullboard-files-local/fullboard/files/" --recursive --summarize \
  --endpoint-url "https://<ACCOUNT_ID>.r2.cloudflarestorage.com" --region auto
npx wrangler d1 execute PLATFORM --remote --command \
  "SELECT count(*) AS ready_files FROM platform_storage_files WHERE state='ready';" --yes
```

The object count should be at least the ready-file count; extra objects are
orphans awaiting `platform_storage_gc`, and missing objects are a restore gap.

- `GET /v1/health/storage` returns 200 (four probed buckets).
- A download through the API returns the original bytes; for a single-part
  upload, the MD5 of the downloaded plaintext equals `response.signature` in
  `platform_storage_files`.
- For an encrypted object, `head-object` shows `open-ssl-cipher:
  aes-256-gcm-segmented`, `open-ssl-key` and `open-ssl-version`; the API can
  decrypt it with the `_APP_OPENSSL_KEY_V{version}` secret.
- `SELECT count(*) FROM platform_storage_gc WHERE remove_after_ms <=
  unixepoch('subsec')*1000;` trends to 0 after a cron tick.

### 4.7 What the local drill proves about metadata

[`docs/backup-drill.md`](backup-drill.md) §2.4 compares the restored Miniflare R2
tree object by object, including custom metadata, against the source state; its
fixture writes an object whose only payload is `k=v` metadata to prove the
metadata survives a copy. That validates the **harness** and the metadata format
the Worker reads (`open-ssl-cipher` / `open-ssl-key` / `open-ssl-version`), not
the remote procedure in §4.4: `rclone`/`aws s3api copy-object` against R2 and the
`--metadata` behaviour of a real bucket remain unexecuted here.

## 5. Queues: retry, DLQ and replay

### 5.1 Declared topology

`EVENTS` is both producer and consumer of `fullboard-events-local`, with
`max_batch_size = 20`, `max_batch_timeout = 5`, `max_retries = 5` and
`dead_letter_queue = "fullboard-events-dlq-local"`
(`wrangler.toml:69-80`). The message body is
`Delivery { id, schema, function_project, function_schedule, build, message_plan }`
(`src/events.rs`).

Producer call sites, all in `src/events.rs`: `publish_pending` (outbox flush),
`publish_schema_pending`, `send_function_execution`/`send_function_executions`,
`defer_function_schedule`, `send_message_plans`, `publish_project` and
`send_builds`.

Webhook deliverables are **not** queued: the Cron tick calls
`webhooks::drain(&env, None)` before the gated matrix, so a due webhook retries
on the next tick even if the project never calls `/v1/webhooks`.

### 5.2 Retry semantics

- Every consumer branch calls `message.retry()` on a handler error and
  `message.ack()` on success (`src/events.rs` `consume`).
- The consumer declares `max_retries = 5` and a dead-letter queue
  (`wrangler.toml:79-80`). After five failed attempts Cloudflare moves the body
  to `fullboard-events-dlq-local`; the DLQ has no consumer and no alarm, so a
  message there stays until an operator inspects or purges it.
- A malformed message logs `Invalid platform event delivery` and is not
  explicitly acked or retried (`src/events.rs` `consume`). Treat it as dropped
  when the batch returns.
- The outbox path acks only after both writes succeed: the consumer inserts
  `platform_event_log(outbox_id, received_at)` with `ON CONFLICT (outbox_id) DO
  NOTHING`, then copies that timestamp into `platform_outbox.dispatched_at` in
  the same D1 batch. A failure before the batch leaves the row pending.
- A wake that exhausts its retries (or a malformed one) is recovered by the next
  cron tick, not by the queue:

| Wake | Recovery path |
|---|---|
| Outbox event | `publish_pending` selects up to 100 `dispatched_at IS NULL` rows each minute (`src/events.rs`) |
| Schema job | `publish_schema_pending` republishes `platform_schema_jobs` |
| Messaging plan | `dispatch::announce` each cron |
| Build | `compute_builds::scheduled` each cron |
| Function schedule | `recurring::scheduled` each cron |
| Function execution | `function_executions::jobs::scheduled` each cron |
| Webhook delivery | `webhooks::drain(&env, None)` each cron |

The recovery table remains authoritative even with the DLQ: the DLQ is a parking
lot for exhausted messages, not a replay log. The queue has no archive, and an
acked message is gone. Cloudflare Queues retention (4 days per
[`docs/observability.md`](observability.md) §5.2 — platform documentation, not
measured here) also bounds how long a parked message survives.

### 5.3 DLQ status

**Declared, not provisioned.** `wrangler.toml:80` names
`fullboard-events-dlq-local` as `dead_letter_queue`, but the queue does not
exist and nothing consumes it or alerts on it. Create
`fullboard-events-dlq` before deploying a production consumer
([`docs/observability.md`](observability.md) §5). Wrangler's deploy preflight
does not check the `dead_letter_queue` value, so a missing queue fails while the
consumer is created, not at config validation.

Do not treat the DLQ as the recovery path: the D1 outbox and the cron recovery
in §5.2 remain authoritative. [`docs/observability.md`](observability.md) §5.3
explains why no consumer is bound to it: the single `#[event(queue)]` handler
never inspects the queue name, so a DLQ consumer would re-execute the original
body. If the DLQ is promoted to an operational replay path, it needs that guard
plus its own alarm; this runbook does not cover that target state.

### 5.4 Replay procedures

**Automatic replay.** Do nothing: leave `dispatched_at IS NULL`; the next cron
tick re-enqueues up to 100 rows. This is the correct response to a transient
queue or D1 failure.

**Operator replay of a genuinely lost outbox event.** Only for a row with **no**
`platform_event_log` record. Replaying a row that already has an event-log entry
re-runs function dispatch and the realtime pulse before the log conflict is
ignored (`src/events.rs` `consume`).

```sh
# [remote] inspect first
npx wrangler d1 execute PLATFORM --remote --command \
  "SELECT o.id,o.project_id,o.event,o.dispatched_at,
          (SELECT count(*) FROM platform_event_log l WHERE l.outbox_id=o.id) AS logged
   FROM platform_outbox o WHERE o.id=<id>;" --yes

# [remote] only when logged = 0
npx wrangler d1 execute PLATFORM --remote --command \
  "UPDATE platform_outbox SET dispatched_at=NULL WHERE id=<id>;" --yes
```

The next cron tick publishes it. Watch `wrangler tail` and the outbox row.

**Bulk replay of failed webhooks/VCS jobs.** The repository's operator tool is
local-only and intentionally excludes events and messaging:

```sh
# [repo] from the repository root; local D1 only.
# The engine always passes `d1 execute fullboard-platform-local --local`
# (crates/fullboard/migration/src/ops.rs, Engine::run).
cargo +1.99.1 run --locked --offline -p fullboard-migration -- \
  queue-retry ./crates/fullboard/worker/node_modules/.bin/wrangler \
  crates/fullboard/worker/wrangler.toml \
  crates/fullboard/worker/.wrangler/state \
  all --limit 100
```

`queue-retry` accepts `webhooks`, `vcs` or `all` and a `--limit` of 1–1000
(default 100). It resets, per table:

| Target | Reset |
|---|---|
| `platform_webhook_deliveries` | `status='pending'`, `attempts=0`, `response_status=NULL`, `error=''`, `next_attempt_at_ms=now` |
| `platform_vcs_jobs` | `status='pending'`, `attempts=0`, `available_at_ms=now`, `updated_at=<iso>` |

It refuses events and messaging with an explicit error, and does not re-enable a
webhook disabled by its own failure threshold. There is no remote mode. For a
remote retry, run the equivalent `UPDATE` through `wrangler d1 execute` with the
same columns.

**Messaging.** Do not replay a `message_plan` by resetting rows blindly. The
source comment is explicit: messaging retries would send duplicate mail
(`crates/fullboard/migration/src/ops.rs` `retry_targets`). Re-drive via the normal
API or wait for `dispatch::announce`.

### 5.5 Backlog containment

```sh
# [remote]
npx wrangler queues info fullboard-events-local
npx wrangler queues info fullboard-events-dlq-local
npx wrangler queues consumer list fullboard-events-local
npx wrangler d1 execute PLATFORM --remote --command \
  "SELECT count(*) AS pending, min(id) AS oldest FROM platform_outbox WHERE dispatched_at IS NULL;" --yes
```

- `wrangler queues info` (4.166.0) prints queue ids and producer/consumer names
  but **no backlog depth**; read depth and oldest-message age from the Dashboard
  or account analytics ([`docs/observability.md`](observability.md) §5.2).
- The D1 outbox is the depth signal you can query: `pending` should return to 0;
  the cron publishes at most 100 rows per minute.
- After five failed attempts a message moves to `fullboard-events-dlq-local`.
  Inspect the DLQ before purging it; the DLQ is not replayed automatically and
  has no consumer or alarm.
- Webhook and VCS failures are visible in their own tables even when the queue is
  healthy: `platform_webhook_deliveries.status='failed'` and
  `platform_vcs_jobs.status='failed'`. The local `queue-count-failed` command
  reports both ([Appendix A](#appendix-a--command-reference)).
- If a poison message causes repeated retries, pause delivery, capture the
  message/error, then resume:
  ```sh
  npx wrangler queues pause-delivery fullboard-events-local
  npx wrangler queues resume-delivery fullboard-events-local
  ```
- `npx wrangler queues purge fullboard-events-local` is **not** a replay and not
  a backup. It discards queued work; only use it when the D1 outbox/scheduled
  recovery can reconstruct every message, and record the action.
- `npx wrangler queues delete` is destructive to the binding; never as an
  incident action.

### 5.6 Acceptance checks

- `wrangler queues info` shows an active consumer and the expected producer
  (backlog depth comes from the Dashboard, not from this command).
- `SELECT count(*) FROM platform_outbox WHERE dispatched_at IS NULL` is 0 (or
  < 100 during a burst) and is decreasing.
- `platform_event_log` receives new rows; `dispatched_at` is set.
- `/v1/health/queue/failed/v1-messaging` returns 200 with `size` below the
  threshold.
- No repeated `Failed to ...` lines in `wrangler tail`.

## 6. Durable Objects: storage and recovery

### 6.1 `REALTIME`

- One object per project: `env.durable_object("REALTIME")?.id_from_name(&project)`
  (`src/realtime.rs:236,246`). There is no global realtime object.
- State is `State::storage()` KV entries for sockets/subscriptions plus alarms;
  it is connection state, not user data (`src/realtime.rs:270,350,426`).
- `wrangler deploy` applies the `realtime-v1` migration; the tag is append-only
  and the class name is part of the storage identity. Never rename the class or
  edit `realtime-v1`; add a new tag/class instead
  ([`docs/deployment.md`](deployment.md) §9).

### 6.2 `MQTT`

- 16 shards derived in code: `mqtt-<random % 16>` (`src/mqtt.rs:91,SHARDS`).
  Shards are global, not per project; the identity and project checks happen
  inside the object.
- State is socket/filter state in DO storage plus a 3 s alarm
  (`src/mqtt.rs:108-114,190-197`). Durable cursors, connection leases and rate
  counters are in D1 (`platform_mqtt_connections`, `platform_mqtt_cursors`,
  `platform_mqtt_rates`; `migrations/0073_mqtt_sessions.sql`).
- Same DO rules as `REALTIME`: `mqtt-v1` is append-only; never rename
  `MqttBroker`.

### 6.3 Backup position

There is **no D1-style export for Durable Object storage** in this deployment,
and no application endpoint to dump it. Do not invent one. The state is
reconstructible:

- Realtime clients reconnect and resubscribe; presence is re-established.
- MQTT clients reconnect, re-authenticate and resume from D1 cursors.
- A deploy does not erase DO storage. A class rename/delete migration would
  delete it; do not perform one during an incident.

If DO storage is lost, the recovery is operational, not a restore: verify
`/v1/health/pubsub`, watch clients reconnect, and check
`platform_mqtt_connections`/`platform_mqtt_cursors` are still present in D1.

### 6.4 Acceptance checks

```sh
# [remote]
curl -s "$BASE/v1/health/pubsub"
npx wrangler tail fullboard --search "Durable Object"   # [external]
npx wrangler d1 execute PLATFORM --remote --command \
  "SELECT count(*) AS connections FROM platform_mqtt_connections;" --yes
```

Pass: `health/pubsub` 200, clients reconnect, MQTT connection rows appear and
expire normally, and no DO exception loop in the tail.

## 7. Cron and worker failure handling

### 7.1 The scheduler is one minute, not one job

`[triggers] crons = ["* * * * *"]` (`wrangler.toml:63-64`) runs
`#[event(scheduled)]` in `src/events.rs` `schedule()`. One tick performs the 32
un-gated sweeps first, then the 14-task interval-gated `platform_worker_jobs`
matrix.

### 7.2 Every task error is swallowed

`workers::run` catches the task error, logs
`Scheduled task <name> failed: ...`, records `failures`/`last_error` and lets the
next task run (`src/workers/mod.rs`). The un-gated tasks in `events.rs` use the
same `if let Err(error) = ... { console_error! }` pattern. The scheduled handler
therefore returns success even when every task failed. Consequences:

- Cloudflare will not retry the cron invocation and cannot alert on its failure.
- The only durable evidence is `platform_worker_jobs` (gated tasks) and
  `wrangler tail` (everything).
- The Worker declares Workers Logs with `persist = true`, but that retention
  needs Workers Paid; `wrangler tail` is still the only live capture during an
  incident (§10.1).
- `failures` is a decaying counter: it increments on error and decrements by one
  on each success, so a task that recovered but still shows `failures=2` is not
  necessarily broken. Check `last_error` and `last_success_ms` together.
- Only one invocation owns the matrix (`cron.matrix` lease, 10-minute claim
  renewed before each task). A second overlapping tick skips instead of racing.

### 7.3 A failed gated task waits for its interval

`run` writes `last_started_ms` before the task and `last_finished_ms` after it,
including on error (`src/workers/ledger.rs`). A failed 1-hour task will not retry
for an hour. A crash that prevents `finish` leaves the old `last_started_ms`, so
the task is due again on the next tick. To force a retry without waiting:

```sh
# [remote] force the next tick to consider a one-hour task due
npx wrangler d1 execute PLATFORM --remote --command \
  "UPDATE platform_worker_jobs SET last_started_ms=0 WHERE name='certificates.hostnames';" --yes
```

Do not bother forcing the two minute-interval tasks (`schedules.run`,
`maintenance.outbox`); they are due on the next tick anyway. Only force a task
after the underlying cause is fixed; the tasks are idempotent, so a repeat run is
safe, but a still-broken task will simply fail again and consume the interval.

### 7.4 Triage queries

```sh
# [remote] tasks currently failing or stale
npx wrangler d1 execute PLATFORM --remote --command \
  "SELECT name,failures,runs,last_started_ms,last_finished_ms,last_success_ms,last_error
   FROM platform_worker_jobs WHERE failures>0 ORDER BY failures DESC;" --yes

# stale against the 2x thresholds in §2.3 (milliseconds)
npx wrangler d1 execute PLATFORM --remote --command \
  "SELECT name, (CAST(unixepoch('subsec')*1000 AS INTEGER)-last_success_ms)/60000 AS stale_min
   FROM platform_worker_jobs
   WHERE last_success_ms IS NOT NULL
     AND CAST(unixepoch('subsec')*1000 AS INTEGER)-last_success_ms >
       CASE
         WHEN name IN ('schedules.run','maintenance.outbox') THEN 2*60*1000
         WHEN name IN ('deletes.sessions','deletes.file_tokens','database.transactions',
                       'maintenance.refresh_nonces','stats.resources')
           THEN 20*60*1000
         WHEN name = 'mail.backlog' THEN 48*60*60*1000
         ELSE 2*60*60*1000
       END;" --yes

# the lease holder, if a tick seems to run nothing
npx wrangler d1 execute PLATFORM --remote --command \
  "SELECT name,lease_token,lease_until_ms,revision,last_started_ms,last_error
   FROM platform_worker_jobs WHERE name='cron.matrix';" --yes

# outbox backlog (the queue's real depth signal)
npx wrangler d1 execute PLATFORM --remote --command \
  "SELECT count(*) AS pending, min(id) AS oldest FROM platform_outbox WHERE dispatched_at IS NULL;" --yes
```

The `WHEN name IN (...)` list must be kept in step with §2.3; it is a query, not
a stored schema, so a new task falls into the `ELSE` two-hour bucket until edited.

### 7.5 Local reproduction

```sh
# [repo]
cd crates/fullboard/worker
npx wrangler dev --test-scheduled
curl -s 'http://127.0.0.1:8787/__scheduled?cron=*+*+*+*+*'
```

The local scheduler uses the local D1/R2/queue/DO state under
`crates/fullboard/worker/.wrangler/state` ([`docs/deployment.md`](deployment.md)
§14.5). Local cron is only fired by the URL; `wrangler dev` does not run it on a
timer.

### 7.6 HTTP and queue worker failures

- `fetch` maps a dispatch error to a generic 500 `general_server_error`
  (`src/lib.rs` `handle_request`) **and** emits the structured `http_error` line
  with the route, method, status, request id, duration and category (§7.7). The
  response body is deliberately opaque; the log line is the evidence.
- `context.wait_until` enqueue failures log
  `Failed to enqueue ...; Cron will retry` (`src/lib.rs` `handle_request`).
- Queue handler failures log the branch-specific message and retry (§5.2).
- Health probes are still the primary availability signal: some 5xx responses are
  produced before the log call (for example a CORS denial path or a panic), so
  absence of a tail line does not prove the request succeeded.

### 7.7 Structured 5xx line and correlation

Every fetch response carries `x-request-id` (`src/http.rs`
`with_request_id`). A 5xx emits **one** line via `http::log_server_error`:

```json
{"event":"http_error","route":"/v1/health","method":"GET","status":503,"request_id":"req_0123","duration_ms":42,"error_category":"upstream"}
```

- The field set is closed and asserted by unit tests in `src/observability.rs`;
  the line never carries a message, a header value, a query value or a body.
- `route` is the path with query string and fragment removed, truncated and
  sanitized (`observability::redact_route`); unsafe characters are dropped, not
  escaped.
- `request_id` is the caller's `x-request-id` when it is 1–128 bytes of
  `[A-Za-z0-9._:-]`, otherwise a `cf-ray` value when it matches the Cloudflare
  shape, otherwise a generated `req_<32 hex>`; a CSPRNG failure degrades to
  `req_unknown` rather than failing the request.
- `error_category` is one of `internal`, `database`, `storage`, `queue`,
  `upstream`, `timeout`. The current fetch wiring always passes `internal`; the
  finer categories are for call sites that opt in.

Query it live:

```sh
# [external] only the structured error lines
npx wrangler tail fullboard --format=json --search '"event":"http_error"'
```

## 8. Secrets and key rotation

### 8.1 Inventory

Mandatory:

| Secret / var | Read at | Why it is mandatory |
|---|---|---|
| `_APP_OPENSSL_KEY_V1` | `src/auth_secrets.rs:31-37`, `src/jwt.rs:16-59`, `src/storage/files/encryption.rs:95-145` | JWT HS256, sealed auth secrets, project API keys, webhook secrets, storage object encryption |
| `_APP_OPENSSL_KEY_CURRENT` | `src/auth_secrets.rs:39-45`, `src/jwt.rs:16-41` | Version used for new seals/signatures; defaults to 1 |
| `_APP_OPENSSL_KEY_OLDEST` | `src/jwt.rs:23-41` | Lower bound of accepted JWT keys; defaults to 1 |
| `AUTH_EMAIL_FROM` | `src/email.rs:9-12` | Without it `Mailer::new` returns `None` and mail routes answer 503 (`src/account/email_tokens.rs:147-149`) |

Provider/feature secrets (all optional until the feature is enabled; full table
in [`docs/deployment.md`](deployment.md) §12): `APP_PROXY_API_TOKEN`,
`_APP_REVIEWS_SECRET`, `_APP_NOTIFICATIONS_TRACKING_SECRET`,
`_APP_PWNED_PASSWORDS_DSN`, `_APP_VCS_GITHUB_PRIVATE_KEY`,
`_APP_VCS_*_CLIENT_SECRET`, `_APP_VCS_*_WEBHOOK_SECRET`,
`_APP_VCS_ORIGIN_PRIVATE_KEY`, `_APP_VCS_ENTIRE_PRIVATE_KEY`.

Never in production: `_APP_MOCK_OIDC_PRIVATE_JWK` (development mock only), and
do not set the fixture origins `APP_OAUTH2_FIXTURE_ORIGIN`,
`APP_SMTP_DNS_FIXTURE_ORIGIN`, `APP_PROXY_FIXTURE_ORIGIN`.

Secrets survive deploys; `[vars]` do not. Wrangler's default `keep_vars = false`
means a deploy removes vars not present in the config
([`docs/deployment.md`](deployment.md) §12). Record the var set before every
deploy.

### 8.2 `_APP_OPENSSL_KEY_V1` rotation

The code supports multiple versions, but **no re-seal or re-encrypt job exists**.
Adding a new key is safe; removing an old key is safe only after every value
that names it has been rewritten.

1. Generate the new key (`openssl rand -base64 48` or the password manager's
   generator), store it in the password manager, then load it without echoing it
   into shell history:
   ```sh
   # [external] read without echo; paste the value from the password manager
   read -r -s NEW_KEY
   printf '%s' "$NEW_KEY" | npx wrangler secret put _APP_OPENSSL_KEY_V2
   unset NEW_KEY
   npx wrangler secret list
   ```
2. Set `_APP_OPENSSL_KEY_CURRENT=2` in the deployment's `[vars]` (or as a
   secret if that is how this deployment stores it) and deploy. Do **not** set
   it before V2 exists: `Keys::current` fails and new JWTs cannot be issued
   (`src/jwt.rs:16-21`). Never set `_APP_OPENSSL_KEY_OLDEST` above the highest
   `_APP_OPENSSL_KEY_V{n}` that exists; `Keys::accepted` starts at `OLDEST` and
   stops at the first missing version, so that state rejects every JWT.
3. Keep `_APP_OPENSSL_KEY_V1` and `_APP_OPENSSL_KEY_OLDEST=1`. Existing JWTs
   verify with V1; new JWTs sign with V2. Sealed values and storage objects
   record their own version and still open with V1.
4. Re-seal/re-encrypt before dropping V1:
   - Sealed values are written with the current version on every write
     (`src/auth_secrets.rs:8-13`). There is no batch re-seal. Enumerate the
     tables that hold sealed values and force a rewrite through their API, or
     accept keeping V1 indefinitely.
   - Storage objects carry `open-ssl-version`; a new upload uses the current
     version (`src/storage/files/upload.rs:215-223`). Existing objects are not
     rewritten. There is no re-encryption job.
5. Drop V1 only after a full audit shows no sealed value or object names
   version 1, and after `_APP_OPENSSL_KEY_OLDEST=2` (which stops accepting
   V1-signed JWTs). Dropping it earlier makes those values unreadable.

**Emergency split.** If V1 is suspected compromised, you can stop accepting
V1-signed JWTs immediately by setting `_APP_OPENSSL_KEY_OLDEST=2` while keeping
V1 present for sealed values and storage objects. Old sessions/tokens fail
verification; users must re-authenticate. Sealed data remains readable, but it
is still exposed if the attacker has the V1 secret — rotate every sealed value
and plan a storage rewrite.

### 8.3 Provider key rotation

These are single-value secrets with no dual-acceptance window in the Worker.
Rotate during a maintenance window, update both sides, and verify with a real
flow.

| Secret | Rotation order | Acceptance |
|---|---|---|
| `APP_PROXY_API_TOKEN` | Create the new Cloudflare API token → put the secret → wait one `certificates.hostnames` tick → revoke the old token | `platform_worker_jobs` row `certificates.hostnames` has a recent `last_success_ms`; custom-hostname rules reconcile |
| `_APP_REVIEWS_SECRET` | Update the review service and the Worker in the same window | Review-service smoke call returns 200, not 401 `Invalid reviews secret` |
| `_APP_NOTIFICATIONS_TRACKING_SECRET` | Put the new secret; old tracking links become invalid | A fresh tracking pixel resolves; accept old-link loss |
| `_APP_PWNED_PASSWORDS_DSN` | Rotate at the provider → put the secret | Password policy check succeeds; no `pwned` errors |
| `_APP_VCS_GITHUB_PRIVATE_KEY` | Add the new key to the GitHub App → put the secret → verify token issuance → remove the old key | A GitHub App flow issues an installation token; no signature errors |
| `_APP_VCS_*_CLIENT_SECRET` | Rotate at the provider → put the secret | OAuth authorize/callback succeeds in staging |
| `_APP_VCS_*_WEBHOOK_SECRET` | Update provider and Worker in the same window | Provider delivery log shows 2xx; Worker has no `Invalid webhook payload signature` (`src/vcs.rs:4018`) |

There is no secret version history in Wrangler. Keep the previous value in the
password manager until the new one is verified; “rollback” is re-putting the old
value.

### 8.4 Compromise procedure

1. **Contain.** Disable the affected project's REST surface while investigating:
   ```sh
   # [remote] per project; reversible
   npx wrangler d1 execute PLATFORM --remote --command \
     "UPDATE platform_projects SET rest_enabled=0 WHERE id='<project>';" --yes
   ```
2. **Rotate signing.** Add V2, set CURRENT=2, set OLDEST=2 (§8.2). Keep V1 only
   for data that needs it.
3. **Revoke sessions.** Set `sessions_invalidated_at_ms` to now; every existing
   session is older than the marker and fails
   (`src/project.rs:580,623`). The next `project::prune_sessions` tick deletes
   them.
   ```sh
   # [remote] all projects; scope to one project if the blast radius is known
   npx wrangler d1 execute PLATFORM --remote --command \
     "UPDATE platform_projects SET sessions_invalidated_at_ms=CAST(unixepoch('subsec')*1000 AS INTEGER);" --yes
   ```
4. **Rotate project API keys.** They are sealed with the instance key
   (`src/project/keys.rs:292`); a V1 compromise exposes them. Revoke/recreate
   through the project keys API; there is no bulk CLI.
5. **Rotate provider secrets** in §8.3 that were reachable.
6. **Storage.** If V1 is compromised, every encrypted object wrapped with V1 is
   exposed. There is no re-encryption tool; downloading and re-uploading through
   the API creates new keys/rows, or restore from a backup and rewrite. Treat
   ciphertext confidentiality as lost until rewritten.
7. **Verify.** Old JWTs return 401, old sessions return 401, a new login works,
   a new project key works, and `health/db`/`health/storage` are 200.

### 8.5 Acceptance checks

```sh
# [remote]
npx wrangler secret list
npx wrangler d1 execute PLATFORM --remote --command \
  "SELECT count(*) AS old_sealed FROM platform_webhooks WHERE secret LIKE '%\"version\":1%';" --yes
```

Pass: the expected secret names exist, `_APP_OPENSSL_KEY_CURRENT` matches an
available secret, a new JWT verifies, an old encrypted file still downloads, and
the version-1 sealed count is understood (it will be non-zero until every value
is rewritten).

## 9. Deployment, versioning and rollback

### 9.1 Pre-deploy gates

There is no Cloudflare deployment workflow in `.github/workflows`; deployment is
manual. Before deploying:

```sh
# [repo]
cd crates/fullboard/worker

# 1. The build exists and no source is newer than the built wasm (docs/deployment.md F15)
test -f build/index_bg.wasm
test -z "$(find src -name '*.rs' -newer build/index_bg.wasm -print -quit)"

# 2. Bundle size: under the paid 10 MiB limit; over the free 3 MiB limit
gzip -c build/index_bg.wasm | wc -c

# 3. Config schema only, without the custom build (docs/deployment.md §14.6)
W=/tmp/fullboard-config-check
rm -rf "$W"; mkdir -p "$W"
sed '/^\[build\]/,/^$/d' wrangler.toml > "$W/wrangler.toml"
ln -s "$PWD/entry.mjs" "$PWD/build" "$PWD/migrations" "$PWD/node_modules" "$W/"
(cd "$W" && ./node_modules/.bin/wrangler deploy --dry-run --no-bundle --outdir "$W/out")
```

Also confirm:

- `crates/fullboard/migration/provision-cloudflare.sh --check` exits 0 (it
  currently exits 2 on this tree: no credentials, placeholder D1 id, no ingress,
  8/8 `-local` names). `--dry-run` prints the exact ordered commands.
- Production resource names and the real `database_id` are in the reviewed
  config; the tracked config still has `-local` names and a zero UUID
  (`wrangler.toml:5-38`).
- `_APP_OPENSSL_KEY_CURRENT` points at a secret that exists.
- No fixture origin or mock variable is set.
- No two migration files share a number
  (`ls migrations/*.sql | cut -d_ -f1 | sort | uniq -d` is empty). The tree had
  two `0141` files at 00:28 UTC.
- The release's new migrations are additive-first; destructive cleanup is a
  later release ([`docs/deployment.md`](deployment.md) §15.5).

### 9.2 Deploy

```sh
# [external] from crates/fullboard/worker, with production credentials
# This order is for additive migrations. For a destructive cleanup, deploy the
# compatible code first and apply that migration afterwards (expand/contract).
npx wrangler d1 migrations list PLATFORM --remote
npx wrangler d1 migrations apply PLATFORM --remote --force
npx wrangler deploy
npx wrangler deployments list --name fullboard --json
npx wrangler tail fullboard
```

`deploy` runs the `[build]` command (`wrangler.toml:8-9`), uploads the bundle,
applies the two Durable Object migration tags and starts the cron. Expect roughly
5.5 MiB gzipped of Wasm ([`docs/deployment.md`](deployment.md) §15.6).

### 9.3 Version identity

- `wrangler deployments list` shows the 10 most recent deployments;
  `wrangler versions list` shows the 10 most recent versions.
- `wrangler versions view <id>` shows the version details.
- `GET /v1/health/version` is **not** a build identity: it returns the hardcoded
  `API_VERSION = "2.7.2"` (`src/http.rs:5`). It cannot distinguish two deploys of
  the same API version.
- The repository has no build SHA injection or release tag env. Record the
  `wrangler deployments list --json` output and the git commit in the change
  ticket.

### 9.4 Rollback matrix

| Change | Code rollback with `wrangler rollback` | Schema/data rollback | Notes |
|---|---|---|---|
| Worker code only | Yes | N/A | Preferred |
| Additive D1 migration + compatible old code | Yes | Keep schema | Old code must tolerate extra tables/columns |
| Destructive D1 migration | No, unless old code is compatible | Forward fix or Time Travel | No down migrations |
| Durable Object class/tag rename | No | New tag/class; data is not moved automatically | Never rename `Realtime`/`MqttBroker` |
| R2 lifecycle deletion | No | Restore objects from backup | No object version history |
| Secret rotation | No | Re-put the old value from the vault | Secrets are not versioned by Wrangler |
| Bad data write | No | Time Travel or selective repair | Whole-database impact |

```sh
# [external]
npx wrangler deployments list --name fullboard --json
npx wrangler rollback <version-id> --name fullboard --message "incident <id>" --yes
npx wrangler deployments status --name fullboard
```

`wrangler rollback` restores code, not D1, R2 or Durable Object storage
([`docs/deployment.md`](deployment.md) §15.8). A rollback across a destructive
migration is unsafe; use the decision tree in §3.6.

### 9.5 Vars and secrets after a rollback

- `[vars]` travel with the deployed version; a rollback can change them. A
  deploy with `keep_vars = false` deletes vars missing from the config. Compare
  the var set before and after.
- Secrets are account-level and are **not** rolled back. Re-check
  `wrangler secret list` and the affected flows.
- Do not assume `wrangler rollback` reverts a Durable Object migration tag.

### 9.6 Post-deploy acceptance

```sh
# [external]
BASE=https://<api-host>
curl -s "$BASE/v1/health/version"
curl -s "$BASE/v1/health"
curl -s "$BASE/v1/health/db"
curl -s "$BASE/v1/health/storage"
curl -s "$BASE/v1/health/cache"
curl -s "$BASE/v1/health/pubsub"
curl -s "$BASE/v1/locale"
curl -si "$BASE/v1/health" | grep -i '^x-request-id:'
npx wrangler d1 execute PLATFORM --remote --command \
  "SELECT name,last_success_ms,last_error FROM platform_worker_jobs ORDER BY name;" --yes
```

Pass: the health routes are 200, `/v1/locale` returns the configured locale,
every response carries `x-request-id`, `platform_worker_jobs` shows a successful
tick within two minutes and contains all 14 task names plus `cron.matrix`, and
the first post-deploy cron did not log a schema error. If
`platform_worker_jobs` does not exist, migration `0119_worker_jobs.sql` was not
applied; if the lease columns do not exist, `0137_worker_cron.sql` was not
applied; every cron tick will log a failure until they are.

## 10. Observability

### 10.1 Logs

- `[observability]` is declared (`crates/fullboard/worker/wrangler.toml:16-32`;
  [`docs/observability.md`](observability.md)): Workers Logs with
  `invocation_logs = true`, `persist = true`, and query-string redaction.
  Retention requires Workers Paid; with a free plan there is still no
  post-hoc log history. No Logpush destination or external sink is configured.
- Live logs: `npx wrangler tail fullboard --format=json` (`[external]`). Start
  it before making changes; it is the only live capture and works on every plan.
- **Structured 5xx line (wired).** `http::log_server_error` emits one JSON object
  per 5xx: `event=http_error`, `route`, `method`, `status`, `request_id`,
  `duration_ms`, `error_category` ([§7.7](#77-structured-5xx-line-and-correlation)).
  This supersedes the previous revision's statement that there were no request
  ids or structured fields. [`docs/observability-code.md`](observability-code.md)
  still says the wiring is not applied; the code in `src/lib.rs` and `src/http.rs`
  is authoritative.
- Filter examples:
  ```sh
  npx wrangler tail fullboard --status error
  npx wrangler tail fullboard --format=json --search '"event":"http_error"'
  npx wrangler tail fullboard --search "Scheduled task"
  npx wrangler tail fullboard --search "Failed to"
  npx wrangler tail fullboard --format=json > /tmp/fullboard-tail.ndjson
  ```
- Not every 5xx reaches the log call: a CORS denial is returned before dispatch,
  and a panic aborts the handler. Absence of a line does not prove the request
  succeeded; keep the health probes as the primary signal.
- Free-text `console_error!` lines (scheduler tasks, queue consumer, `wait_until`
  enqueue) are unstructured and carry no request id. For an incident note the
  timestamp, route, project header, response body and, when present, the
  `x-request-id` value.

### 10.2 Traces

None at the application level. `[observability.traces]` enables invocation
trace events with a 10% head sample and `persist = true`
(`crates/fullboard/worker/wrangler.toml:29-32`), but the Rust Worker has no
OpenTelemetry, no spans and no trace ids of its own. Traces show the invocation,
not the internal steps; there is nothing to query for a sub-request root cause.
The structured `http_error` line is the only per-request evidence this Worker
produces. The D1 ledgers (`platform_worker_jobs`, `platform_outbox`,
`platform_event_log`, `platform_webhook_deliveries`, `platform_migrations`) are
the closest durable execution history.

### 10.3 Metrics

- Infrastructure metrics: Cloudflare dashboard for Workers, D1, R2, Queues and
  Durable Objects (`[external]`).
- Application health: the routes in §2.2.
- Application ledgers: `platform_worker_jobs`, `platform_outbox`,
  `platform_event_log`, `platform_messaging_delivery_plans`,
  `platform_webhook_deliveries`, producer `delivery_state` columns.
- Usage metrics in `platform_usage_events`/`platform_usage_gauges` are tenant
  usage, not operational metrics. Do not use them as a health signal.
- D1 query analysis: `npx wrangler d1 insights PLATFORM --time-period=1d`
  (experimental, `[external]`).
- D1 size/state: `npx wrangler d1 info fullboard-platform-local --json`
  (`[external]`).

### 10.4 Known blind spots

1. Logs persist only on Workers Paid; without it, a post-hoc incident has no
   Worker log history. No external log destination or pager integration exists.
2. No application trace correlation beyond the `x-request-id` header and the
   single `http_error` line; child operations inside a request are not linked.
3. No alert configuration in the repository.
4. `/v1/health` is dependency-free and always passes.
5. `/v1/health/version` is a static API version, not a build id.
6. Health/storage does not probe `AVATARS`.
7. Monitor/alert records under `/v1/monitors` have no evaluator in this
   deployment: the API stores and acknowledges alerts, but nothing schedules an
   evaluation (`src/alerts.rs`; `events.rs` and `workers/` never call an
   evaluator). Do not rely on them for paging.
8. Webhooks now drain on the Cron tick **and** on an authenticated `/v1/webhooks`
   request (`src/events.rs` `schedule()` → `crate::webhooks::drain`). The
   remaining gap is that repeated failures still auto-disable the webhook
   (`src/webhooks/delivery.rs`); re-enabling is manual.
9. The cron handler never fails the invocation, so Cloudflare cannot alert on a
   failed tick (§7.2).
10. The outbox retention sweep deletes delivered rows after 7 days (floor 1 h).
    A realtime client resuming with a cursor older than the retained window
    restarts from the oldest surviving row; there is no longer-history replay.

## 11. Tenant isolation checks

### 11.1 Isolation model

- **D1:** one database. Every tenant-scoped table carries `project_id`; most
  composite-key tables also enforce it with a foreign key, while some ledgers
  (for example `platform_outbox` and `platform_event_log`) carry it without an
  FK. There is no row-level security; every query must filter.
  `platform_projects` is the tenant registry and seeds only `console`
  (`migrations/0001_platform.sql:1-7`).
- **R2:** one bucket per resource type; object keys are random and not
  tenant-prefixed. Ownership is only the D1 row (`platform_storage_files`).
  A leaked object key is not directly fetchable without the bucket credential,
  but it is not a tenant boundary by itself.
- **Realtime:** one DO per project (`id_from_name(&project)`), so the object id
  is the tenant boundary.
- **MQTT:** 16 global shards, not per project; identity and project checks are
  inside the object, and durable cursors are keyed by `(project_id,user_id,...)`.
- **Queue:** one queue; the body carries `function_project` or an outbox id that
  resolves to `project_id`. The queue is internal; do not expose a producer.
- **Console:** the request project defaults to `console` when neither the
  `project` query parameter nor `X-Appwrite-Project` is present
  (`src/access.rs:291-301`). The query parameter wins over the header. Confirm
  your edge/WAF requires the header on tenant hosts, or accept that a missing
  header is a console-scoped request.

### 11.2 SQL invariants (read-only)

Run against a scratch restore first; these are aggregate scans and the project
has no read replica.

```sql
-- Every row belongs to a real project.
SELECT 'users' AS check_name, count(*) AS failures
FROM platform_users x LEFT JOIN platform_projects p ON p.id=x.project_id
WHERE p.id IS NULL
UNION ALL
SELECT 'teams', count(*) FROM platform_teams x
LEFT JOIN platform_projects p ON p.id=x.project_id WHERE p.id IS NULL
UNION ALL
SELECT 'sessions', count(*) FROM platform_sessions x
LEFT JOIN platform_projects p ON p.id=x.project_id WHERE p.id IS NULL
UNION ALL
SELECT 'records', count(*) FROM platform_data_records x
LEFT JOIN platform_projects p ON p.id=x.project_id WHERE p.id IS NULL
UNION ALL
SELECT 'buckets', count(*) FROM platform_storage_buckets x
LEFT JOIN platform_projects p ON p.id=x.project_id WHERE p.id IS NULL
UNION ALL
SELECT 'files', count(*) FROM platform_storage_files x
LEFT JOIN platform_projects p ON p.id=x.project_id WHERE p.id IS NULL
UNION ALL
SELECT 'messages', count(*) FROM platform_messaging_messages x
LEFT JOIN platform_projects p ON p.id=x.project_id WHERE p.id IS NULL
UNION ALL
SELECT 'webhooks', count(*) FROM platform_webhooks x
LEFT JOIN platform_projects p ON p.id=x.project_id WHERE p.id IS NULL;
```

```sql
-- A session cannot point at another project's user.
SELECT count(*) AS sessions_cross_project
FROM platform_sessions s
LEFT JOIN platform_users u
  ON u.project_id=s.project_id AND u.id=s.user_id
WHERE u.id IS NULL;

-- A file cannot point at another project's bucket generation.
SELECT count(*) AS files_cross_project
FROM platform_storage_files f
LEFT JOIN platform_storage_buckets b
  ON b.project_id=f.project_id AND b.id=f.bucket_id AND b.generation=f.bucket_generation
WHERE b.id IS NULL;

-- A record cannot point at another project's collection.
SELECT count(*) AS records_cross_project
FROM platform_data_records r
LEFT JOIN platform_collection_catalog c
  ON c.project_id=r.project_id AND c.database_id=r.database_id AND c.id=r.collection_id
WHERE c.id IS NULL;

-- One object key must never be claimed by two projects.
SELECT object_key, count(DISTINCT project_id) AS owners
FROM platform_storage_files
GROUP BY object_key
HAVING count(DISTINCT project_id) > 1;
```

Acceptance: every count is 0 and the object-key query returns no rows. Any
non-zero result is a sev-1 isolation finding until proven otherwise.

### 11.3 Read-only cross-tenant smoke

Use two projects with read-scoped keys and a read endpoint. The exact keys are
not printed; load them from the secret store.

```sh
# [external] expected 401/403, never 200
curl -s -o /dev/null -w '%{http_code}\n' \
  -H "X-Appwrite-Project: $PROJECT_A" \
  -H "X-Appwrite-Key: $KEY_B" \
  "$BASE/v1/databases"

# expected 401/403
curl -s -o /dev/null -w '%{http_code}\n' \
  -H "X-Appwrite-Project: $PROJECT_B" \
  -H "X-Appwrite-JWT: $JWT_A" \
  "$BASE/v1/databases"
```

Pass: the crossed key/JWT is rejected; the same credential against its own
project succeeds. Repeat for a file download (`/v1/storage/buckets/<bucket>/files/<file>`)
and a record read if the keys have the scopes.

The repository's tenant-isolation contracts are in
`crates/fullboard/migration/scenarios/` (`account-lifecycle.json`,
`bulk-records.json`, `messaging-message-read.json`, `realtime-admin-impersonation.json`,
`deployment-downloads.json`, and others with `*_tenant_*`/`*_isolation` ids).
They are proof manifests, not a production runner; use them to design the
staging smoke, not as a remote command.

### 11.4 Operational checks

- Confirm no unexpected project row exists:
  `SELECT id FROM platform_projects ORDER BY id;` — expected `console` plus the
  tenant ids you created.
- Confirm the console-only env lists are intentional:
  `_APP_CONSOLE_TRUSTED_PROJECTS`, `_APP_CONSOLE_HOSTNAMES`,
  `_APP_CONSOLE_SCHEMA` ([`docs/deployment.md`](deployment.md) §11.2).
- Confirm `AVATARS` fallback: if the bucket is absent, avatar photos land in
  `FILES`; that is a data-location difference, not a cross-tenant leak.
- Confirm no project has `rest_enabled=0` or `account_enabled=0` without a
  ticket; those are containment switches, not normal state.

## 12. Incident runbook

### 12.1 Severity

| Severity | Examples | First action |
|---|---|---|
| SEV1 | Cross-tenant read/write, auth bypass, `_APP_OPENSSL_KEY_V1` compromise, platform-wide data loss | Contain, preserve evidence, page security/owner |
| SEV2 | D1 unavailable, storage unavailable, queue stalled platform-wide, total API 5xx | Declare, freeze deploys, restore the failing plane |
| SEV3 | One cron task failing, mail/webhook backlog, one bucket/avatar degraded | Ticket, monitor, fix in business hours |

### 12.2 First 10 minutes

1. Record UTC start time, reporter, affected route/project, and the last deploy
   time.
2. Freeze deploys and schema changes.
3. Start evidence capture before changing anything:
   ```sh
   # [external]
   npx wrangler deployments list --name fullboard --json > /tmp/incident-deployments.json
   npx wrangler versions list --name fullboard --json > /tmp/incident-versions.json
   npx wrangler secret list > /tmp/incident-secrets.txt
   npx wrangler tail fullboard --format=json > /tmp/incident-tail.ndjson
   ```
4. Probe the dependency health routes (§2.2) and `/v1/health/version`.
5. Check `platform_worker_jobs` and the outbox (§7.4).
6. Check whether the incident correlates with the last deploy, a migration, a
   secret rotation or a lifecycle/lock change.

### 12.3 Symptom → action

| Symptom | Likely plane | Action |
|---|---|---|
| Every route 500, `/v1/health/version` still 200 | D1 or Worker dispatch | `/v1/health/db`; `wrangler d1 info`; `d1 insights`; check last deploy; rollback code if correlated |
| `/v1/health/db` 500 | D1 | Check Cloudflare D1 status, database size/state; do not restore until evidence is captured; if D1 is down, wait for the platform, there is no local fallback |
| `/v1/health/storage` 500 | R2 | Check the four probed buckets and `AVATARS` separately; check lifecycle/lock rules; check GC errors in tail; restore missing objects (§4.5) |
| Storage reads 404 but health passes | R2 object missing or D1 row missing | Check `platform_storage_files.object_key`; `wrangler r2 object get`; restore bytes + metadata or row + bytes (§4.5) |
| `/v1/health/cache` 500 | D1 list cache | Check D1; the cache is not a separate service |
| `/v1/health/pubsub` 500 | `REALTIME` DO | Check DO errors in tail; clients reconnect; no DO export exists |
| Login/JWT 401 after a secret change | Key version mismatch | `wrangler secret list`; verify `_APP_OPENSSL_KEY_CURRENT` has a matching `_APP_OPENSSL_KEY_V{n}`; restore the previous CURRENT immediately |
| Mail routes 503 | `AUTH_EMAIL_FROM` or Email Sending | Set/verify the sender var; check the zone sender verification; inspect `delivery_state` |
| Queue backlog grows | Consumer or D1 | `queues info`; tail the consumer error; check outbox; pause only for a poison loop |
| Cron ledger stale | Scheduled task | Read `last_error`; fix cause; force `last_started_ms=0`; check un-gated tasks in tail |
| Webhooks stop | Auto-disabled after repeated failures, or the project has no due work | Check `platform_webhook_deliveries.status`; the Cron tick drains due deliveries, so no request is needed to trigger a retry; re-enable the webhook after the cause is fixed |
| Disk/DB growth | D1/R2 retention | Check `wrangler d1 info`, R2 size, `platform_outbox`, `platform_usage_events`, `platform_storage_gc`; do not delete ledger rows ad hoc |
| Cross-tenant data | Isolation bug or compromised key | SEV1: disable affected projects (`rest_enabled=0`), preserve evidence, rotate keys/sessions, run §11.2 |

### 12.4 Recovery objectives (proposed)

| Data | RPO | RTO | Basis |
|---|---|---|---|
| D1, Time Travel path | 5 min | 1–2 h | Continuous bookmarks within the 30-day window; whole-database restore |
| D1, logical export path | 24 h | 4 h | Latest verified export; scratch restore and cutover |
| R2 objects | 24 h | 4 h | Daily external copy; per-object restore is faster |
| Durable Object state | 0 (ephemeral) | minutes | Clients reconnect; no restore |
| Secrets | 0 (password manager) | minutes | Re-put from the vault; no Wrangler history |

These are proposed; the repository contains no backup schedule or RPO/RTO
commitment. Ratify them before advertising an availability target.

### 12.5 Data-loss decisions

| Situation | Preferred recovery | Cost |
|---|---|---|
| D1 logical corruption, within 30 days, platform-wide rollback acceptable | Time Travel to before the change | All writes after the point are lost, all tenants |
| D1 corruption older than 30 days, or selective repair | Restore the latest export into a scratch DB; extract/repair; cut over | RPO = export age; manual reconciliation |
| R2 object missing, D1 row intact | Copy the object back with metadata | Single object; no D1 impact |
| R2 object + D1 row missing | Restore both from a coordinated backup | Tenant data loss back to backup |
| One tenant corrupted | No per-tenant restore; extract that tenant's rows from a scratch restore and repair | Manual, reviewed script |
| DO state lost | Reconnect clients; no restore | Realtime/MQTT sessions drop; no durable user data |

Never run a Time Travel restore or a full import until the current D1 state has
been exported for evidence.

### 12.6 Recovery validation

1. `/v1/health/db`, `/v1/health/storage`, `/v1/health/cache`,
   `/v1/health/pubsub` are 200.
2. `d1_migrations` has no pending file; `platform_worker_jobs` shows a
   successful tick.
3. A known tenant read returns the expected value; a crossed key is still
   rejected (§11.3).
4. A storage download returns the expected bytes/signature.
5. A queue/outbox replay reaches `dispatched_at`; no duplicate user-visible
   event is observed.
6. Old sessions/JWTs are rejected if rotation was part of the response.
7. The next cron tick has no `last_error` for the affected task.

### 12.7 Post-incident

- Record timeline, root cause, blast radius, data-loss window, and the exact
  version/secret/migration state.
- Add a regression test at the library level if the bug is in `src/` (not an
  HTTP action; see `AGENTS.md` test rules).
- Add a migration only as a forward fix; never rewrite an applied file.
- Update this runbook if a command, threshold or binding changed.
- If logs were missing, check the `[observability]` settings and the Workers plan
  entitlement (persisted logs are Paid-only); this runbook does not edit
  `wrangler.toml`.

## 13. Gaps and assumptions

### 13.1 Blocking assumptions

1. **No production deployment exists in this tree.** The config is local-only:
   `workers_dev=false`, `preview_urls=false`, no route, zero UUID, `-local`
   names, no production secrets ([`docs/deployment.md`](deployment.md) §1,
   §15.1-15.8). Every `[remote]` command is target-state.
2. **One D1 database for all tenants.** There is no per-tenant database,
   replica, failover or row-level security. A D1 restore is platform-wide.
3. **The instance key is irreplaceable.** Losing `_APP_OPENSSL_KEY_V1` makes
   sealed values and encrypted storage unreadable; there is no recovery tool.
4. **R2 has no version history in this deployment.** Restore is an external
   copy, and custom metadata must be preserved.
5. **No DO export.** Realtime/MQTT state is reconstructible by reconnect, not
   backed up.
6. **Workers Paid is required.** The bundle is over the free 3 MiB limit and
   under the paid 10 MiB limit ([`docs/deployment.md`](deployment.md) §3).

### 13.2 Material gaps

1. `[observability]` enables Workers Logs and a 10% trace sample, but there is no
   alert delivery or external destination, and persistence requires Workers
   Paid.
2. `max_retries = 5` and a DLQ are declared, but neither queue exists yet and the
   DLQ has no consumer or alarm; recovery still relies on the outbox/scheduled
   paths.
3. No down migrations; Time Travel is whole-database and 30 days.
4. No re-seal/re-encrypt job for old key versions.
5. Webhooks now drain on the Cron tick as well as on request, but repeated
   failures auto-disable the webhook and re-enabling is manual.
6. `/v1/monitors` has no evaluator; monitor records do not page.
7. `/v1/health` is dependency-free; `/v1/health/version` is a static API
   version, not a build SHA.
8. `AVATARS` is declared but not probed by `/v1/health/storage`.
9. The `fullboard-migration` operator commands (`doctor`, `queue-count-failed`,
   `queue-count-processing`, `queue-count-success`, `queue-retry`,
   `maintenance`, `stats-resources`, `usage-setup`, `vars`) always pass
   `d1 execute fullboard-platform-local --local --persist-to <state>` and
   hardcode the local database name (`crates/fullboard/migration/src/ops.rs`,
   `Engine::run`); there is no remote mode and no `--remote` flag.
10. There is no CI deploy workflow; deployment and rollback are manual.
11. The migration inventory in [`docs/deployment.md`](deployment.md) now matches
    the tree at 00:28 UTC: **129** files through `0142`, `AVATARS` declared,
    14 gaps at `0102`, `0115`-`0117` and `0120`-`0129`, and **two files numbered
    `0141`**. Re-count before using the appendix; the duplicate must be resolved
    before a remote apply.
12. `request_project` defaults to `console` when no project is named; the query
    parameter wins over the header (`src/access.rs`).
13. `docs/observability-code.md` still describes the request-id/5xx log wiring as
    "not applied"; the wiring is in the tree (§10.1). Treat the code as
    authoritative and the document as stale.
14. Only the local backup drill has been executed
    ([`docs/backup-drill.md`](backup-drill.md)); no remote D1 export, R2 copy or
    Time Travel restore has ever run.

### 13.3 Non-gaps (do not “fix” in an incident)

- `GET /v1/health` returning 200 is intentional; it is a liveness route, not a
  readiness route.
- `GET /v1/health/time` reporting `diff: 0` is intentional; Workers have no UDP
  NTP and this deployment has no second time source.
- Empty queue sizes for the 14 non-messaging names in
  `/v1/health/queue/failed/:name` are intentional; only `v1-messaging` has a
  failed store.
- Avatar fallback to `FILES` is intentional when `AVATARS` is absent.
- The `realtime-v1`/`mqtt-v1` tags are append-only; do not “clean them up”.

## Appendix A — command reference

All paths assume `cd crates/fullboard/worker` unless stated. The
`fullboard-migration` rows run from the **repository root** and use paths
relative to it. `[external]` means Cloudflare credentials or a third-party tool
are required.

| Task | Command |
|---|---|
| Local migrations list | `npx wrangler d1 migrations list PLATFORM --local` |
| Local migrations apply | `npx wrangler d1 migrations apply PLATFORM --local --force` |
| Remote migrations list | `npx wrangler d1 migrations list PLATFORM --remote` |
| Remote migrations apply | `npx wrangler d1 migrations apply PLATFORM --remote --force` |
| D1 export | `npx wrangler d1 export fullboard-platform-local --remote --output=<file> --compatibility=d1` |
| D1 schema export | `npx wrangler d1 export fullboard-platform-local --remote --no-data --output=<file> --compatibility=d1` |
| D1 import (scratch) | `npx wrangler d1 execute fullboard-platform-restore --remote --file=<file> --yes` |
| D1 info | `npx wrangler d1 info fullboard-platform-local --json` |
| D1 insights | `npx wrangler d1 insights PLATFORM --time-period=1d` |
| Time-travel info | `npx wrangler d1 time-travel info PLATFORM --timestamp=<t> --json` |
| Time-travel restore | `npx wrangler d1 time-travel restore PLATFORM --timestamp=<t> --json` |
| R2 bucket info | `npx wrangler r2 bucket info fullboard-files-local --json` |
| R2 lifecycle list | `npx wrangler r2 bucket lifecycle list fullboard-files-local` |
| R2 lock list | `npx wrangler r2 bucket lock list fullboard-files-local` |
| R2 object get | `npx wrangler r2 object get fullboard-files-local/<key> --remote --file=<file>` |
| Queue info | `npx wrangler queues info fullboard-events-local` |
| DLQ info | `npx wrangler queues info fullboard-events-dlq-local` |
| Queue consumer list | `npx wrangler queues consumer list fullboard-events-local` |
| Queue pause | `npx wrangler queues pause-delivery fullboard-events-local` |
| Queue resume | `npx wrangler queues resume-delivery fullboard-events-local` |
| Deployments | `npx wrangler deployments list --name fullboard --json` |
| Deployment status | `npx wrangler deployments status --name fullboard` |
| Versions | `npx wrangler versions list --name fullboard --json` |
| Rollback | `npx wrangler rollback <version-id> --name fullboard --yes` |
| Tail | `npx wrangler tail fullboard --format=json` |
| Tail errors | `npx wrangler tail fullboard --status error` |
| Secrets list | `npx wrangler secret list` |
| Secret put | `npx wrangler secret put <NAME>` |
| Local doctor | `cargo +1.99.1 run --locked --offline -p fullboard-migration -- doctor ./crates/fullboard/worker/node_modules/.bin/wrangler crates/fullboard/worker/wrangler.toml crates/fullboard/worker/.wrangler/state` |
| Local queue counts (failed) | `… queue-count-failed <wrangler> <config> <state>` |
| Local queue counts (in flight) | `… queue-count-processing <wrangler> <config> <state>` |
| Local queue counts (settled) | `… queue-count-success <wrangler> <config> <state>` |
| Local queue retry | `… queue-retry <wrangler> <config> <state> all --limit 100` (targets `webhooks`, `vcs`, `all`; limit 1–1000, default 100) |
| Local maintenance | `… maintenance <wrangler> <config> <state> --batch 500 --retention-days 7` (batch 1–5000, retention 1–3650 days) |
| Local resource stats | `… stats-resources <wrangler> <config> <state> --limit 20 [--after <project-id>]` (limit 1–500) |
| Local usage tables | `… usage-setup <wrangler> <config> <state>` |
| Local vars audit | `… vars <wrangler> <config> <state>` (names and set/unset only, never values) |
| Local backup | `crates/fullboard/migration/backup-local.sh backup <state-dir> <output-dir>` (`--no-wrangler`, `--no-verify`) |
| Local backup verify | `crates/fullboard/migration/backup-local.sh verify <backup-dir>` |
| Local restore | `crates/fullboard/migration/backup-local.sh restore <backup-dir> <state-dir>` (`--force` to overwrite a non-empty state) |

In the `…` rows, the full prefix is
`cargo +1.99.1 run --locked --offline -p fullboard-migration --` and the three
positional arguments are the Wrangler binary, the Wrangler config and the local
state directory, in that order. Every command writes one JSON record to stdout
and exits non-zero on a failed statement.

The `fullboard-migration` commands are local-only by construction; do not
present them as production remediation. For production, use the equivalent
`npx wrangler d1 execute PLATFORM --remote --command "...";`.

`maintenance` deletes D1 rows only and reports `r2GcPending.storageR2` /
`r2GcPending.uploadR2`; the Worker's R2 collector still removes the objects.
`queue-count-*` reports durable ledger rows, not transient broker depth, and the
outbox appears only in the success counts because it has no failure/claim marker.

## Appendix B — source index

| Topic | Repository evidence |
|---|---|
| Bindings, cron, queue, DO tags | `crates/fullboard/worker/wrangler.toml:1-96` |
| Deployment audit and production ordering | `docs/deployment.md` §1-16 |
| Binding matrix and blockers | `docs/deployment.md` §2, §13 |
| D1 migrations and rollback statement | `docs/deployment.md` §4, §15.5, §15.8 |
| Queue retry/outbox | `crates/fullboard/worker/src/events.rs` (`consume`, `publish_pending`) |
| Cron ledger and matrix lease | `crates/fullboard/worker/src/workers/mod.rs`, `workers/ledger.rs`, `migrations/0119_worker_jobs.sql`, `migrations/0137_worker_cron.sql` |
| Cron retention sweeps | `crates/fullboard/worker/src/workers/maintenance.rs` |
| Health routes and thresholds | `crates/fullboard/worker/src/health.rs` |
| Request id and structured 5xx log | `crates/fullboard/worker/src/observability.rs`, `src/http.rs` (`log_server_error`, `with_request_id`), `src/lib.rs` (`fetch`) |
| Secrets and rotation | `crates/fullboard/worker/src/auth_secrets.rs`, `jwt.rs`, `storage/files/encryption.rs`, `docs/deployment.md` §12 |
| Storage GC | `crates/fullboard/worker/src/storage/gc.rs`, `migrations/0013_storage.sql` |
| Webhook drain and retry | `crates/fullboard/worker/src/events.rs` (`schedule`), `webhooks.rs`, `webhooks/delivery.rs` |
| Project export/import | `crates/fullboard/worker/src/migrations.rs`, `src/migrations/transfer.rs`, `src/migrations/jobs.rs` |
| Operator CLI | `crates/fullboard/migration/src/ops.rs` |
| Local backup harness and drill | `crates/fullboard/migration/backup-local.sh`, `docs/backup-drill.md` |
| Tenant isolation contracts | `crates/fullboard/migration/scenarios/` |
| Local reproduction | `docs/deployment.md` §14 |
| External blockers | `docs/migration-status.md` “Blocages externes” |

## Appendix C — runbook variables

Set these in the incident shell (values from the secret store; never commit
them):

```sh
BASE=https://<api-host>
DB=fullboard-platform-local          # promoted: fullboard-platform
QUEUE=fullboard-events-local         # promoted: fullboard-events
R2_FILES=fullboard-files-local       # promoted: fullboard-files
PROJECT_A=<project-a-id>
PROJECT_B=<project-b-id>
KEY_A=<project-a-read-key>
KEY_B=<project-b-read-key>
JWT_A=<project-a-jwt>
BACKUP_AGE_RECIPIENT=<age-public-key>
```