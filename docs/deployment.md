# Cloudflare deployment readiness — Rust Worker

Read-only audit of the Cloudflare configuration for the Rust backend in
`crates/fullboard/worker`. The only file this audit adds is this document; no
config, Rust source, migration or RFC was changed.

| | |
|---|---|
| Audited on | 2026-11-24, refreshed 2026-11-25 00:28 UTC |
| Branch | `work/migration-rust-cloudflare` |
| Commit | `aaff04034b`, working tree under active edit; counts re-derived at 2026-11-25 00:28 UTC, line numbers only re-checked where this refresh touched the paragraph |
| Worker | `fullboard` (`crates/fullboard/worker/wrangler.toml:1`) |
| Tool versions used | Wrangler 4.166.0, worker-build 0.8.7, Rust 1.99.1, `wasm32-unknown-unknown` |
| Verification level | Static audit + config schema validation (`wrangler deploy --dry-run --no-bundle`, 14 bindings) + `provision-cloudflare.sh --check`/`--dry-run` (exit 2 / exit 0) + a read-only query of the local D1 file. **No remote call and no Cloudflare resource exists**; the machine is not authenticated (see [§16](#16-external-blockers)). The Worker was **not** rebuilt or type-checked in this refresh. |

### Snapshot counts (re-derived for this refresh)

The tree was being edited by other work while this refresh ran: migrations went
from 126 to **129** and the source count from 276 to **296** between 00:00 and
00:28 UTC. The numbers below are one measurement (00:28 UTC); re-run the commands
before quoting any of them.

Commands are run from the repository root unless stated.

| Count | Value (00:28 UTC) | Command |
|---|---:|---|
| Migration files | **129** (`0001_platform.sql` … `0142_sql_hot_path_indexes.sql`) | `ls crates/fullboard/worker/migrations/*.sql \| wc -l` |
| Numbering gaps | **14** (`0102`, `0115`–`0117`, `0120`–`0129`) | `ls migrations/*.sql \| sed 's/_.*//' \| sort -n \| awk …` |
| Duplicate numbers | **1** — two files numbered `0141` (`0141_project_metadata_secrets.sql`, `0141_retention.sql`) | `ls migrations/*.sql \| cut -d_ -f1 \| sort \| uniq -d` |
| Declared bindings (dry-run) | **14** | `wrangler deploy --dry-run --no-bundle` in a build-free config copy ([§14.6](#146-config-only-preflight)) |
| `env.d1("PLATFORM")` call sites | **199** | `grep -rho 'd1("PLATFORM")' crates/fullboard/worker/src \| wc -l` |
| Rust sources | **296** `.rs` files; **59** module declarations in `src/lib.rs` (56 `mod`, 3 `#[path]`) | `find crates/fullboard/worker/src -name '*.rs' \| wc -l` |
| Route dispatch families | **42** (`realtime` + `graphql` + **40** in `dispatch_rest`) | `crates/fullboard/worker/src/lib.rs`, `dispatch`/`dispatch_rest` |
| Cron work | **32** un-gated sweeps + **14** gated `platform_worker_jobs` tasks per tick | `crates/fullboard/worker/src/events.rs` `schedule()` |
| Transactional scripts | **4** (`backup-local.sh`, `provision-cloudflare.sh`, `run-local-campaign.sh`, `sbom.sh`) | `ls crates/fullboard/migration/*.sh \| wc -l` |
| Docs in `docs/` | **54** top-level Markdown files besides `README.md` | `ls docs/*.md \| wc -l` |
| Environment variables | **3 declared**, **24** read by a literal `env.var`/`env.secret` call (see [§11](#11-environment-variables)) | `grep -rhoE …` in the block below |

```sh
# literal env.var / env.secret names, all sources
grep -rhoE 'env[.](var|secret)[(]"[A-Z0-9_]+"[)]' crates/fullboard/worker/src | sort -u | wc -l

# D1 call sites
grep -rho 'd1("PLATFORM")' crates/fullboard/worker/src | wc -l
```

HEAD also moved during the session (`4f96c7a7e8` → `aaff04034b` and later);
re-run `git rev-parse HEAD` before citing the commit.

Citations are repository-root-relative (`crates/fullboard/worker/...`); commands
that need the Worker directory say `cd crates/fullboard/worker` explicitly. Line
numbers are a snapshot of the working tree at audit time; the tree was being
edited during the audit, so re-grep the symbol if a line has moved.

### Verification status at this refresh

| Check | State | Evidence |
|---|---|---|
| Config schema | **Pass** — `deploy --dry-run --no-bundle` lists 14 bindings, no config error | re-run at 2026-11-25 00:00 UTC ([§14.6](#146-config-only-preflight)) |
| Provisioning readiness | **Blocked** — `provision-cloudflare.sh --check` exits 2 with 2 credential blockers and 3 post-resource blockers (placeholder D1 id, no ingress, 8/8 names `-local`) | re-run at 2026-11-25 00:00 UTC ([`docs/provisioning.md`](provisioning.md) §10) |
| Worker type-check | **Not re-run in this refresh** — the last recorded run (`cargo +1.99.1 check --offline -p fullboard-worker`, exit 0, 45 warnings) is from 2026-11-24 23:24 UTC and predates later commits | RFC §3; treat as stale |
| Final build and proof suite | **Not run since the last bundle** — `crates/fullboard/worker/build/index_bg.wasm` is dated 2026-11-24 20:49 and **201** `src/**/*.rs` files are newer | measured mtimes |
| A/B parity and remote deployment | **Not run** — no PHP/Composer/Docker and no Cloudflare credentials | [§16](#16-external-blockers) |

Proven and recorded in the RFC/status document (do not list these as pending):
cascade and one-way relations 115/115; list cache 15/15; relation delete 32/32,
relation update 17/17, one-way 53/53, select expansion 32/32; two-level nesting
28/28; encrypted attributes 7/7; deferred/batch encryption 47/47;
linked-collection delete 23/23; storage upload policy 10 checks; messaging
delivery 7 checks; GraphQL 22/22; storage compression 11 checks; messaging
recipient order (Miniflare); spatial attributes/indexes 28/28; realtime
admin/impersonation 3/3 candidate-only. These statuses are carried over from the
RFC, not re-executed here.

Still pending: the section 3 final campaign (frozen candidate, A/B comparison,
load, restore) and every remote step in [§16](#16-external-blockers).
[`docs/harness-validation.md`](harness-validation.md) is the most recent
static-plus-partial-execution report for the proof harnesses; consult it before
quoting a proof as passing.

---

## 1. Verdict

The configuration is **internally consistent and schema-valid**, but it is a
**local-development configuration**: every backing resource carries a `-local`
name or a placeholder id, there is no production ingress, no secret is
declared, and nothing has ever been applied to a remote account. Deploying it
unchanged cannot work.

| Area | State | Evidence |
|---|---|---|
| Wrangler schema | Pass — `deploy --dry-run --no-bundle` lists 14 bindings, no config error | `crates/fullboard/worker/wrangler.toml:1-96` |
| D1 binding / migrations dir | Declared, but placeholder id and local name | `crates/fullboard/worker/wrangler.toml:34-38` |
| D1 migrations content | Pass — 129 files counted at 2026-11-25 00:28 UTC, 62 use triggers, 92 use `STRICT` (both D1-supported); one duplicate number (`0141`) | `migrations/` |
| Local D1 state | **Stale** — 99 of 129 applied (last `0099_list_cache.sql`); 167 tables, 165 `platform_*` | `crates/fullboard/worker/.wrangler/state/v3/d1/…/*.sqlite` (read-only query) |
| Queue producer + consumer | Declared with `max_retries = 5` and a local dead-letter queue name | `crates/fullboard/worker/wrangler.toml:69-80` |
| R2 buckets | 5 declared with local names, including `AVATARS` | `crates/fullboard/worker/wrangler.toml:40-58` |
| Durable Objects | 2 classes, 2 SQLite migration tags, names match the Rust exports | `crates/fullboard/worker/wrangler.toml:82-95`, `crates/fullboard/worker/src/lib.rs` (`pub use mqtt::MqttBroker`, `pub use realtime::Realtime`) |
| Cron | Declared (`* * * * *`); handler runs 32 un-gated sweeps + 14 interval-gated tasks per tick | `crates/fullboard/worker/wrangler.toml:63-64`, `crates/fullboard/worker/src/events.rs` `schedule()` |
| Send Email | Declared; no sender address configured, sending not provisioned | `crates/fullboard/worker/wrangler.toml:66-67`, `crates/fullboard/worker/src/email.rs:9-12` |
| Worker Loader (Dynamic Workers) | Declared; beta feature, account allowlist | `crates/fullboard/worker/wrangler.toml:60-61`, `crates/fullboard/worker/src/compute_runtime.rs:365` |
| Observability | Declared — Workers Logs + trace events, 10% head sampling, query strings redacted; persistence requires Workers Paid | `crates/fullboard/worker/wrangler.toml:16-32`, [`docs/observability.md`](observability.md) |
| Request correlation | **Wired** — every fetch response carries `x-request-id` (echoed when safe, generated otherwise) and every 5xx emits one structured `http_error` line | `crates/fullboard/worker/src/lib.rs` `fetch`, `crates/fullboard/worker/src/http.rs` `log_server_error`, `crates/fullboard/worker/src/observability.rs` |
| Environment variables | 3 declared; only 24 names are read by a literal `env.var`/`env.secret` call, the rest go through prefix helpers with defaults ([§11](#11-environment-variables)) | `crates/fullboard/worker/wrangler.toml:11-14` |
| Secrets | None declared; `_APP_OPENSSL_KEY_V1` is mandatory for auth, storage encryption and signing | `crates/fullboard/worker/src/auth_secrets.rs`, `crates/fullboard/worker/src/jwt.rs` |
| Ingress | **None** — `workers_dev = false`, `preview_urls = false`, no `routes`/`custom_domains` | `crates/fullboard/worker/wrangler.toml:5-6` |
| Build artifacts | **Stale** — 224 `crates/fullboard/worker/src/**/*.rs` files are newer than `crates/fullboard/worker/build/index_bg.wasm` (built 20:49) | measured mtimes |
| Credentials | Absent — `wrangler whoami` reported "not authenticated" on this machine at the previous audit; not re-run because `--check` already fails on the missing variables | `provision-cloudflare.sh --check` exit 2 |

### Hard blockers (deploy cannot succeed or the service cannot run)

| # | Blocker | Where |
|---|---|---|
| B1 | No ingress: dev URL disabled, preview URLs disabled, no route or custom domain | `crates/fullboard/worker/wrangler.toml:5-6` |
| B2 | D1 `database_id` is `00000000-0000-0000-0000-000000000000` and the database name ends in `-local` | `crates/fullboard/worker/wrangler.toml:36-37` |
| B3 | Queues `fullboard-events-local` and `fullboard-events-dlq-local` do not exist in any account | `crates/fullboard/worker/wrangler.toml:69-80` |
| B4 | R2 buckets `fullboard-{files,functions,sites,builds,avatars}-local` do not exist | `crates/fullboard/worker/wrangler.toml:40-58` |
| B5 | `_APP_OPENSSL_KEY_V1` is not configured anywhere; the value in the tracked `.env` is the literal placeholder the code rejects | `crates/fullboard/worker/src/auth_secrets.rs:35`, `crates/fullboard/worker/src/jwt.rs:16,34`, `.env` |
| B6 | `AUTH_EMAIL_FROM` is not configured, so every mail path returns 503 / skips delivery | `crates/fullboard/worker/src/email.rs:10`, `crates/fullboard/worker/src/account/email_tokens.rs:147-149` |
| B7 | `_APP_DOMAIN` / `_APP_CONSOLE_URL` are not configured, so browser origins are denied and console redirects fall back to `localhost` | `crates/fullboard/worker/src/origin.rs:150-188`, `crates/fullboard/worker/src/cors.rs:38-61` |
| B8 | No Cloudflare credentials or remote resources on this machine | `wrangler whoami` |

### Runtime feature gaps (deploy succeeds, feature unavailable)

- **Console UI** — the Worker only redirects console paths to `_APP_CONSOLE_URL`; it serves no console bundle (`crates/fullboard/worker/src/console/redirects.rs`). The Bun/TanStack app in `apps/console` is not built (Bun absent).
- **Dynamic Workers / Functions & Sites execution** — requires the `worker_loaders` beta (`crates/fullboard/worker/wrangler.toml:60-61`). Without it a deployment invocation returns 501 `general_service_unavailable` (`crates/fullboard/worker/src/compute_runtime.rs:247`, loader lookup at `:365`).
- **Email Sending** — requires Cloudflare Email Service enabled on the zone plus a verified sender on the `from` domain (`crates/fullboard/worker/wrangler.toml:66-67`).
- **MQTT over TCP** — `#[event(connect)]` has no production ingress; TLS 8883 needs Spectrum or equivalent (`crates/fullboard/worker/src/lib.rs`, `crates/fullboard/worker/src/mqtt/tcp.rs`). WebSocket MQTT (`/v1/mqtt`) works through the normal fetch route.
- **Optional integrations** — VCS, reviews, notifications tracking, screenshots, custom hostnames and SMS each need their own secrets/hosts; they fail closed with explicit errors ([§12](#12-secrets)).

### Operational gaps (not deploy-blocking)

- `[observability]` is declared, but persisted logs/traces are a Workers Paid
  feature and there is still no alerting or external log destination
  (`crates/fullboard/worker/wrangler.toml:16-32`). The code now emits a
  correlation header and a structured 5xx line ([`docs/observability.md`](observability.md),
  [`docs/operations.md`](operations.md) §10).
- The consumer declares `max_retries = 5` and `dead_letter_queue =
  "fullboard-events-dlq-local"`, but neither queue exists; create both before
  deploying. The outbox/recovery cron remains the authoritative safety net.
- Migration numbering has **14** gaps (see [§4](#4-d1-and-migrations)); harmless
  for Wrangler, worth confirming no remote state references them.
- Production config has no `[env.production]` section, so `wrangler deploy` ships
  the local resource names. Queue blocks do not inherit into an environment
  section; repeat them with production names (see `docs/observability.md`).
- Webhook delivery is now drained by the Cron tick (`crate::webhooks::drain` in
  `crates/fullboard/worker/src/events.rs` `schedule()`), in addition to the
  authenticated `/v1/webhooks` request path. An older revision of
  [`docs/operations.md`](operations.md) §10.4 said the cron never drains; that
  statement is obsolete.
- `crates/fullboard/migration/provision-cloudflare.sh` automates the ordering in
  [§15](#15-production-workflow-exact-commands-and-ordering) but **has never
  been applied**; only its `--check`/`--dry-run` modes were exercised
  ([`docs/provisioning.md`](provisioning.md)).

---

## 2. Binding matrix

### 2.1 Declared bindings

| Binding | Type | Declared | Referenced by (Rust) | Migration / tag | Production note |
|---|---|---|---|---|---|
| `PLATFORM` | D1 | `crates/fullboard/worker/wrangler.toml:34-38` | 199 direct `env.d1("PLATFORM")` call sites, e.g. `crates/fullboard/worker/src/health.rs`, `crates/fullboard/worker/src/events.rs`, `crates/fullboard/worker/src/lib.rs` boot paths | `migrations_dir = "migrations"`, 129 files at 2026-11-25 00:28 UTC, tracked by Wrangler's `d1_migrations` | Create `fullboard-platform`, replace `database_id`, apply every migration present **before** the first request. Single database for every tenant. |
| `FILES` | R2 | `crates/fullboard/worker/wrangler.toml:40-42` | `crates/fullboard/worker/src/storage/files/delivery.rs:43`, `crates/fullboard/worker/src/s3.rs:313,477,872,1169`, `crates/fullboard/worker/src/project/compute/uploads.rs:159`, `crates/fullboard/worker/src/migrations/transfer.rs:1360`, `crates/fullboard/worker/src/avatars/photo.rs:385` (fallback) | — | Primary object store; also the avatar fallback when `AVATARS` is absent. |
| `FUNCTIONS` | R2 | `crates/fullboard/worker/wrangler.toml:44-46` | `crates/fullboard/worker/src/project/function_executions/jobs.rs:82,345` | — | Function build inputs. |
| `SITES` | R2 | `crates/fullboard/worker/wrangler.toml:48-50` | `crates/fullboard/worker/src/static_sites/delivery.rs:50`, `crates/fullboard/worker/src/compute_builds/artifacts.rs:185`, `crates/fullboard/worker/src/compute_builds/objects.rs:52` | — | Static site assets and site build outputs. |
| `BUILDS` | R2 | `crates/fullboard/worker/wrangler.toml:52-54` | `crates/fullboard/worker/src/compute_builds/artifacts.rs:229`, `crates/fullboard/worker/src/compute_runtime.rs:224`, `crates/fullboard/worker/src/compute_builds/objects.rs:52` | — | Build artifacts and the immutable Worker bundles loaded at runtime. |
| `AVATARS` | R2 | `crates/fullboard/worker/wrangler.toml:56-58` | `crates/fullboard/worker/src/avatars/photo.rs:383-386` | — | Dedicated avatar bucket; code falls back to `FILES` when the binding is absent. Not probed by `/v1/health/storage` (`crates/fullboard/worker/src/health.rs:36`). |
| `COMPUTE_LOADER` | Worker Loader (Dynamic Workers) | `crates/fullboard/worker/wrangler.toml:60-61` | `crates/fullboard/worker/src/compute_runtime.rs:334-337` | — | Beta; needs account allowlist. Loads bundles with `compatibilityDate = "2026-11-19"` and optional `nodejs_compat` / `python_workers` flags (`crates/fullboard/worker/src/compute_runtime.rs:317-329,334-337`). |
| `AUTH_EMAIL` | Send Email | `crates/fullboard/worker/wrangler.toml:66-67` | `crates/fullboard/worker/src/email.rs:38-43` (via `Reflect`, not a typed binding) | — | Requires Email Sending + verified sender; `AUTH_EMAIL_FROM` must be set or the binding is never called. Binding is **unrestricted** in the dry-run output. |
| `EVENTS` | Queue producer | `crates/fullboard/worker/wrangler.toml:69-71` | `crates/fullboard/worker/src/events.rs:195,207,211,235,245,274` | — | Create the queue before deploy. |
| `EVENTS` | Queue consumer | `crates/fullboard/worker/wrangler.toml:73-80` (`max_batch_size = 20`, `max_batch_timeout = 1`, `max_retries = 5`, `dead_letter_queue = "fullboard-events-dlq-local"`) | `crates/fullboard/worker/src/events.rs:274-389` | — | Same queue as the producer. A failing message is retried five times, then moved to the DLQ; the outbox/cron recovery remains authoritative. Create both queues. |
| `REALTIME` | Durable Object | `crates/fullboard/worker/wrangler.toml:82-84` | `crates/fullboard/worker/src/realtime.rs:236,246` (stub), `crates/fullboard/worker/src/lib.rs:70`, `crates/fullboard/worker/src/health.rs:216-227` | `realtime-v1`, `new_sqlite_classes` (`crates/fullboard/worker/wrangler.toml:86-88`) | Applied by `wrangler deploy`. Class name is part of the storage identity: never rename it; add a new tag + class instead. One object per project id (`id_from_name`). |
| `MQTT` | Durable Object | `crates/fullboard/worker/wrangler.toml:90-92` | `crates/fullboard/worker/src/mqtt.rs:91`, `crates/fullboard/worker/src/lib.rs:69` | `mqtt-v1`, `new_sqlite_classes` (`crates/fullboard/worker/wrangler.toml:94-95`) | Same rules as `REALTIME`. 16 shards per project are derived in code, not configured. |
| cron | Trigger | `crates/fullboard/worker/wrangler.toml:63-64`, `* * * * *` | `crates/fullboard/worker/src/events.rs` `schedule()` | — | Runs every minute on deploy. Paid plan; 32 un-gated sweeps then 14 tasks gated by `platform_worker_jobs` intervals and single-flighted by the `cron.matrix` lease. |
| `Fullboard` (default), `AppwriteApi`, `RuntimeGateway` | Worker entrypoints (module exports) | `main = "entry.mjs"` (`crates/fullboard/worker/wrangler.toml:2`), classes at `crates/fullboard/worker/entry.mjs:6,16,18` | `crates/fullboard/worker/entry.mjs:9-11,22` | — | `AppwriteApi`/`RuntimeGateway` are reachable only through `ctx.exports`; they require `enable_ctx_exports`. |

### 2.2 Referenced but not declared

| Name | Type | Referenced by | Behaviour today | Recommendation |
|---|---|---|---|---|
| `APPWRITE_RUNTIME_GATEWAY` | Derived env property (JavaScript) | `crates/fullboard/worker/entry.mjs:9-12`, read at `crates/fullboard/worker/src/compute_runtime.rs:250` | Injected on an `Object.create(env)` copy; returns `ctx.exports.RuntimeGateway({origin, project})`, used as the Dynamic Worker's `globalOutbound` (`crates/fullboard/worker/src/compute_runtime.rs:250-251,329`) | Not a Wrangler binding. It exists only because `crates/fullboard/worker/entry.mjs` wraps the generated Rust entrypoint; do not delete the wrapper. |

No other binding family is used. The code never calls `env.kv`, `env.ai`,
`env.analytics_engine`, `env.hyperdrive`, `env.rate_limiter`,
`env.service`/`env.fetcher` or `env.secret_store`; the only `env.*` accessors
are `var`, `secret`, `d1`, `bucket`, `durable_object` and `queue`.

### 2.3 Observability and queue-policy settings

| Setting | Value | Where | Note |
|---|---|---|---|
| `[observability] enabled` | `true` | `crates/fullboard/worker/wrangler.toml:20-22` | Turns on Workers Logs. |
| `redact_query_string` | `true` | `crates/fullboard/worker/wrangler.toml:22` | Strips OAuth `code`/`state` and other query values from logs/traces. |
| `[observability.logs]` | `enabled`, `invocation_logs`, `persist` all `true` | `crates/fullboard/worker/wrangler.toml:24-27` | Retention requires a Workers Paid plan; `wrangler tail` stays live-only. |
| `[observability.traces]` | `enabled = true`, `head_sampling_rate = 0.1`, `persist = true` | `crates/fullboard/worker/wrangler.toml:29-32` | 10% of invocations are traced. No application spans/OTel. |
| `max_retries` | `5` | `crates/fullboard/worker/wrangler.toml:79` | Per-message retries before the body moves to the DLQ. |
| `dead_letter_queue` | `fullboard-events-dlq-local` | `crates/fullboard/worker/wrangler.toml:80` | Local name; create `fullboard-events-dlq` before a production deploy. No consumer or alarm is attached to it. |

---

## 3. Compatibility date, flags and pins

| Item | Value | Where | Note |
|---|---|---|---|
| Compatibility date | `2026-11-19` | `crates/fullboard/worker/wrangler.toml:3` | Accepted by Wrangler 4.166.0 (`deploy --dry-run`). |
| Compatibility flags | `["enable_ctx_exports"]` | `crates/fullboard/worker/wrangler.toml:4` | Required for `ctx.exports` used by `crates/fullboard/worker/entry.mjs:10,22`. Beta surface. |
| Child-worker compatibility date | hard-coded `"2026-11-19"` | `crates/fullboard/worker/src/compute_runtime.rs:325` | **Duplicated in Rust.** Moving the date in `crates/fullboard/worker/wrangler.toml` alone makes Dynamic Workers load with a different date than the host. |
| Child-worker flags | `nodejs_compat` when the bundle sets `node_compat`; `python_workers` for Python bundles | `crates/fullboard/worker/src/compute_runtime.rs:319-324` | Per loaded worker; the host does not set `nodejs_compat`. |
| `workers_dev` | `false` | `crates/fullboard/worker/wrangler.toml:5` | No `*.workers.dev` hostname. |
| `preview_urls` | `false` | `crates/fullboard/worker/wrangler.toml:6` | No version preview URLs. |
| Rust toolchain | `1.99.1` via `RUSTUP_TOOLCHAIN` | `crates/fullboard/worker/wrangler.toml:9` | No `rust-toolchain.toml` in the repo; `Cargo.toml:23` only requires `1.97`. A bare `cargo build` uses the default toolchain (1.95.0 here). |
| `worker` crate | `=0.8.7` | `crates/fullboard/worker/Cargo.toml:40` | Pinned exactly. |
| `worker-build` | 0.8.7 | `crates/fullboard/worker/wrangler.toml:9`, installed binary | Must be on `PATH`; Wrangler's build step calls it. |
| Wrangler | `4.166.0` | `crates/fullboard/worker/package.json:5` | `npm ci` before any command. |
| Cargo profile | `worker` = release + `strip = "none"` | `Cargo.toml:108-110` | Required by wasm-bindgen; do not strip. |
| Network during build | `CARGO_NET_OFFLINE=true`, `--locked` | `crates/fullboard/worker/wrangler.toml:9` | The deploy machine needs a warm Cargo cache and an up-to-date `Cargo.lock`. |
| Bundle size | 17,677,085 B raw, **5,758,784 B gzip** (`build/index_bg.wasm` built 2026-11-24 20:49; gzip measured with `gzip -c \| wc -c`) | measured at this refresh | Over the 3 MiB free-plan limit, under the 10 MiB paid limit → **Workers Paid required**. Persisted Workers Logs/traces also require Paid. The bundle predates 224 source files, so rebuild before trusting its size. |
| Build inputs outside the crate | PHP config and sources parsed by `crates/fullboard/worker/build.rs` | `crates/fullboard/worker/build.rs:11-18,32-35`; `crates/fullboard/worker/build/compute.rs:10,73,75`; `crates/fullboard/worker/build/console.rs:15,38`; `crates/fullboard/worker/build/graphql.rs:592-600` | The build must run inside the full repository: `app/config/{events,frameworks}.php`, `app/config/template-runtimes.php`, `app/config/scopes/{project,organization}.php`, `app/config/sdks.php`, `app/config/locale/translations/*.json`, `packages/auth/src/Proofs/Phrase.php`, `src/Appwrite/Utopia/Response.php`, `src/Appwrite/Utopia/Response/Model`, `src/Appwrite/Platform/Modules`, `app/controllers`, `app/init/models.php`, `crates/fullboard/runtime_catalog.jsonl`. |

`build/` is git-ignored (`crates/fullboard/worker/.gitignore:1`), so the deploy
machine must build; nothing is committed to upload.

---

## 4. D1 and migrations

- Binding `PLATFORM`, database name `fullboard-platform-local`, id `00000000-0000-0000-0000-000000000000`, `migrations_dir = "migrations"` (`crates/fullboard/worker/wrangler.toml:34-38`).
- **129** migration files at this snapshot, `0001_platform.sql` … `0142_sql_hot_path_indexes.sql`. The tree was still being edited during the refresh (126 files at 00:00 UTC, 129 at 00:28); re-derive before provisioning:
  ```sh
  ls crates/fullboard/worker/migrations/*.sql | wc -l
  ls crates/fullboard/worker/migrations/*.sql | sort | tail -1
  ```
- Numbering gaps: **14** — `0102`, `0115`, `0116`, `0117`, `0120`–`0129`. `git log --diff-filter=D` shows no migration file was ever deleted, so these are authoring gaps, not removed history. Wrangler tracks applied files by name and ignores missing numbers; do not renumber (renaming an applied file makes Wrangler re-run it).
- Re-derive the gap list with:
  ```sh
  ls crates/fullboard/worker/migrations/*.sql | sed 's/_.*//' | sort -n \
    | awk 'NR>1 && $1+0 != p+1 {for(i=p+1;i<$1;i++) printf "%04d\n", i} {p=$1+0}'
  ```
- Content uses D1-supported features: `STRICT` tables in **92** files, `CREATE TRIGGER` in **62** files, FTS5 in **11** files. No `PRAGMA`, `ATTACH`, `VACUUM` or virtual tables other than FTS5.
- `0001_platform.sql` seeds the `console` project row, which `GET /v1/health/db` reads (`crates/fullboard/worker/src/health.rs`).
- Recent batches include `0104_identity_email_ownership.sql`, `0110_notifications_usage.sql`, `0111_project_platform.sql`, `0112_vcs.sql`, `0113_s3.sql`, `0114_console_admin.sql`, `0118_alerts.sql`, `0119_worker_jobs.sql`, then `0130_outbox_autoincrement.sql`, `0131_relation_integrity.sql`, `0132_record_search_index.sql`, `0133_record_batch_previous.sql`, `0134_relation_validation.sql`, `0135_cleanup_indexes.sql`, `0136_storage_upload_envelope.sql`, `0137_worker_cron.sql`, `0138_worker_schedules.sql`, `0139_project_scoped_ids.sql`, `0140_compute_deployment_lookup.sql`, `0142_sql_hot_path_indexes.sql`, `0143_account_keys.sql`, `0144_project_metadata_secrets.sql`, `0145_retention.sql` and `0200_jobs_events.sql`.
- **Numbers are unique.** The three temporary `0141` files were renumbered to `0141_jobs_events`, `0144_project_metadata_secrets` and `0145_retention`; re-check with `ls crates/fullboard/worker/migrations/*.sql | cut -d_ -f1 | sort | uniq -d` (empty) and replay with `migrations-replay-proof.mjs` (131/131).
- `0137_worker_cron.sql` adds the single-flight lease columns (`lease_token`, `lease_until_ms`, `revision`) to `platform_worker_jobs` and the partial index `platform_outbox_delivered (dispatched_at, id)`. Without it the Cron matrix keeps working (the lease read fails open) but runs a full-table scan every retention sweep.
- The local database is **30 migrations behind** (read from the SQLite file, read-only):

  | Local state | Value |
  |---|---|
  | Applied | 0 (local state was reset during the audit) |
  | Pending | all 131 files, `0001_platform.sql` → `0200_jobs_events.sql` |
  | Observed | re-derive after applying; the replay proof reports 233 tables, 183 triggers, 22 views |

  Until these are applied, routes for messaging metrics, identity e-mail ownership, avatars, webhooks, videos, migrations, reviews, notifications, VCS, console admin, alerts, schedules, the worker-job/cron lease, relation search/integrity, the storage upload envelope and the batch previous-state guard fail with `no such table` or keep their earlier behaviour, and the scheduled handler logs an error every minute.

  Re-derive:
  ```sh
  python3 -c "import sqlite3,glob;db=sqlite3.connect(glob.glob('crates/fullboard/worker/.wrangler/state/v3/d1/*/*.sqlite')[0]);rows=db.execute('select name from d1_migrations order by id').fetchall();print(len(rows),rows[-1])"
  ```

**Production:** create the database, put the real `database_id` in the config,
then `wrangler d1 migrations apply PLATFORM --remote`. No remote state exists
for this deployment, so the first apply runs every file present at deploy time
(129 at this snapshot). `provision-cloudflare.sh --apply` performs the same apply
and then compares the remote `d1_migrations` count with the directory
([`docs/provisioning.md`](provisioning.md) §4); that path has never been run.

Capacity note: one database serves every project and tenant; D1's per-database
limit applies to the whole platform, including `platform_data_records`,
`platform_outbox`, `platform_list_cache` and `platform_usage_events`.

---

## 5. Queues

| Setting | Value | Where |
|---|---|---|
| Producer binding | `EVENTS` → `fullboard-events-local` | `crates/fullboard/worker/wrangler.toml:69-71` |
| Consumer | `fullboard-events-local`, `max_batch_size = 20`, `max_batch_timeout = 1` | `crates/fullboard/worker/wrangler.toml:73-76` |
| Retry policy | `max_retries = 5`; exhausted bodies go to `fullboard-events-dlq-local` | `crates/fullboard/worker/wrangler.toml:79-80` |
| Handler | `#[event(queue)] consume` | `crates/fullboard/worker/src/events.rs:279-389` |
| Message body | `Delivery { id, schema, function_project, function_schedule, build, message_plan }` | `crates/fullboard/worker/src/events.rs:19-32` |

Producer call sites, all in `crates/fullboard/worker/src/events.rs`: batch
outbox flush (`publish_pending`), schema jobs (`publish_schema_pending`),
function executions (`send_function_execution`/`send_function_executions`),
delayed function schedule (`defer_function_schedule`), messaging plans
(`send_message_plans`), project outbox (`publish_project`), and build wakes
(`send_builds`).

Notes:

- The consumer retries a message on any handler error (`message.retry()` in every branch) and acks on success (`message.ack()`). A body that fails to deserialize logs `Invalid platform event delivery` and is **neither acked nor retried**, so it is dropped when the batch returns. After five failed attempts Cloudflare moves the body to `fullboard-events-dlq-local`; neither queue exists yet, and the DLQ has no consumer by design, so create both before deploying. The outbox and the recovery cron remain the authoritative re-publish path (`crates/fullboard/worker/src/events.rs`, `crates/fullboard/worker/src/compute_builds.rs` scheduled path, `crates/fullboard/worker/src/project/function_executions/jobs.rs`).
- The DLQ is declared without a consumer on purpose: the Worker has one `#[event(queue)]` handler and it never inspects the queue name, so binding the DLQ would re-execute the original body. [`docs/observability.md`](observability.md) §5.3 explains why and what a guarded consumer would need.
- The outbox row is marked dispatched only after the consumer writes `platform_event_log` (`ON CONFLICT (outbox_id) DO NOTHING`) and copies the timestamp into `platform_outbox.dispatched_at` in one batch; the ack follows. A crash between those steps leaves the row pending and the next cron tick republishes it.
- Webhook delivery is **not** a queue message: the Cron tick calls `webhooks::drain(&env, None)` directly (`crates/fullboard/worker/src/events.rs` `schedule()`), and the authenticated `/v1/webhooks` request drains that project. There is no `v1-webhooks` queue consumer on this target.
- Delays stay inside the queue limit: schedules are planned 60 s ahead (`crates/fullboard/worker/src/project/function_executions/recurring.rs`) and messaging wakes use a one-cron window (`crates/fullboard/worker/src/messaging/dispatch.rs`). Cloudflare Queues retention (4 days, per [`docs/observability.md`](observability.md) §5.2 — platform documentation, not measured here) is the outer bound on a delayed or parked message.
- `max_batch_size = 20` × one D1 batch per message is well inside the subrequest budget; keep it small if D1 latency rises.

---

## 6. R2

| Bucket binding | Declared bucket | Used for |
|---|---|---|
| `FILES` | `fullboard-files-local` | Storage service objects, S3 API objects, migration transfers, compute source uploads, avatar fallback |
| `FUNCTIONS` | `fullboard-functions-local` | Function build inputs (`crates/fullboard/worker/src/project/function_executions/jobs.rs:82`) |
| `SITES` | `fullboard-sites-local` | Static site assets (`crates/fullboard/worker/src/static_sites/delivery.rs:50`) |
| `BUILDS` | `fullboard-builds-local` | Build artifacts and Dynamic Worker bundles (`crates/fullboard/worker/src/compute_builds/artifacts.rs:229`, `crates/fullboard/worker/src/compute_runtime.rs:224`) |
| `AVATARS` | `fullboard-avatars-local` | Dedicated avatar photos; falls back to `FILES` when the binding is absent |

`GET /v1/health/storage` writes, reads and deletes a probe object in **the four
original** buckets, not `AVATARS` (`crates/fullboard/worker/src/health.rs:36,119-152`); a missing
bucket makes the route fail, so all four must exist with write permission. An
avatar-bucket failure is not visible on that route.

Deletion is done with `delete_multiple` in batches of at most 100 keys
(`crates/fullboard/worker/src/compute_builds/objects.rs:53-73`, `crates/fullboard/worker/src/storage/gc.rs:19-51`), matching R2's
batch limit.

---

## 7. Email

- Binding `AUTH_EMAIL` (`crates/fullboard/worker/wrangler.toml:66-67`), resolved by name through `Reflect` because workers-rs has no typed wrapper for the send-email message shape used here (`crates/fullboard/worker/src/email.rs:38-43`).
- Sender comes **only** from `AUTH_EMAIL_FROM` (`crates/fullboard/worker/src/email.rs:9-12`). If it is empty, `Mailer::new` returns `None`, the `/v1/account/recovery`, verification and email-token routes answer `503 general_smtp_disabled` (`crates/fullboard/worker/src/account/email_tokens.rs:147-149`), and the cron mail senders skip their pending rows (`crates/fullboard/worker/src/workers/mail.rs:1-40`).
- Delivery state is durable per producer table (`platform_account_tokens.delivery_state`, `platform_mfa_challenges.delivery_state`, `platform_team_invite_mail.state`), with `pending`/`sending`/`uncertain`/`sent`/`failed`; only explicit rejections are retried (`crates/fullboard/worker/src/email.rs:69-89`).
- A custom `OTP-Token` header is set when an OTP and origin are supplied (`crates/fullboard/worker/src/email.rs:58-63`). Confirm Cloudflare Email Sending accepts this header on the target zone.
- The dry-run reports the binding as **unrestricted**; no `allowed_sender_addresses` / `allowed_destination_addresses` are configured (auth mail must reach arbitrary recipients, so this is expected, but it is a deliverability/abuse surface to review).

---

## 8. Worker Loaders (Dynamic Workers)

- `[[worker_loaders]] binding = "COMPUTE_LOADER"` (`crates/fullboard/worker/wrangler.toml:60-61`); used at `crates/fullboard/worker/src/compute_runtime.rs:334-337` to `load()` a bundle and `getEntrypoint().fetch()` it.
- Loaded code receives `compatibilityDate = "2026-11-19"`, optional `nodejs_compat`/`python_workers`, the bundle's modules, its decrypted variables as `env`, and `globalOutbound` = the `RuntimeGateway` entrypoint (`crates/fullboard/worker/src/compute_runtime.rs:317-335`, `crates/fullboard/worker/entry.mjs:18-23`). Every outbound request from user code goes through that gateway (`crates/fullboard/worker/src/compute_runtime/gateway.rs`, `runtime_gateway_route`): a request for the instance's own API host takes the guarded loopback, which rejects foreign projects, admin mode and `/v1/projects`; any other public http(s) destination goes to the Internet, as an Appwrite function's does; loopback, private, link-local, CGNAT and special-use (`localhost`, `.local`, `.internal`, single-label) destinations answer 403.
- Bundles are read from `BUILDS` and verified by SHA-256 and byte length before loading (`crates/fullboard/worker/src/compute_runtime.rs:200-226`).
- Missing binding or missing beta access surfaces as a 501 for every Functions/Sites deployment (`crates/fullboard/worker/src/compute_runtime.rs:215-220`), not as a deploy error — so this must be checked explicitly after deploy.

---

## 9. Durable Objects

| Class | Binding | Rust | Storage | Tag |
|---|---|---|---|---|
| `Realtime` | `REALTIME` | `crates/fullboard/worker/src/realtime.rs:34-36` | `state.storage()` KV API + alarms (`crates/fullboard/worker/src/realtime.rs:270,350,426`) | `realtime-v1`, `new_sqlite_classes` |
| `MqttBroker` | `MQTT` | `crates/fullboard/worker/src/mqtt.rs:31-33` | `state.storage()` KV API + 3 s alarm (`crates/fullboard/worker/src/mqtt.rs:113-114,190-197`) | `mqtt-v1`, `new_sqlite_classes` |

- Class names in `crates/fullboard/worker/wrangler.toml` match the exported classes in the generated
  bundle (`crates/fullboard/worker/build/index.js` exports `MqttBroker`, `Realtime`, `default`) and the
  re-exports in `crates/fullboard/worker/entry.mjs:2-4`; `crates/fullboard/worker/src/lib.rs:69-70` re-exports the Rust types.
- Both use `new_sqlite_classes`, which is the only option for new classes on the
  free plan and supports the KV storage API used here.
- The two tags are append-only. Renaming a class or converting storage kind
  requires a new tag with `renamed_classes`/`deleted_classes`; editing
  `realtime-v1`/`mqtt-v1` in place breaks existing objects.
- `wrangler deploy` applies DO migrations as part of the rollout; there is no
  separate command.
- Keying: one object per project (`id_from_name(&project)`), so object count
  grows with projects; MQTT additionally shards 16 ways in code.

---

## 10. Cron

- `[triggers] crons = ["* * * * *"]` (`crates/fullboard/worker/wrangler.toml:63-64`) → `#[event(scheduled)]` in `crates/fullboard/worker/src/events.rs` `schedule()`.
- One tick performs **32 un-gated sweeps**: presence, transaction-operation and filtered-operator pruning, list-cache pruning, outbox publication (100 rows), **webhook delivery drain**, messaging dispatch and push-ledger pruning, MQTT pruning, schema publication, storage and build GC, messaging-target expiry, auth counters, devices, passkeys, OAuth2 flows and proofs, project sessions, ephemeral project keys, pending MFA/account/team mail, MFA pruning, proxy hostname reconciliation, site-log and function-execution pruning, function event pruning, recurring function discovery, function-job dispatch, native build recovery and migration jobs.
- Then the interval-gated `platform_worker_jobs` matrix, **14 tasks** single-flighted by the `cron.matrix` lease:

  | Task | Interval |
  |---|---:|
  | `schedules.run` | 1 min |
  | `maintenance.outbox` | 1 min |
  | `deletes.sessions` | 10 min |
  | `deletes.file_tokens` | 10 min |
  | `database.transactions` | 10 min |
  | `maintenance.refresh_nonces` | 10 min |
  | `stats.resources` | 10 min |
  | `deletes.exports` | 1 h |
  | `deletes.deployments` | 1 h |
  | `deletes.canceled_uploads` | 1 h |
  | `maintenance.delivery_plans` | 1 h |
  | `maintenance.usage_events` | 1 h |
  | `certificates.hostnames` | 1 h |
  | `mail.backlog` | 24 h |

  Intervals come from the `workers::run(...)` call sites in `schedule()` and
  `crates/fullboard/worker/src/workers/mod.rs` (`MINUTE`, `HOUR`, `DAY`).
- `cron.matrix` is a lease row in `platform_worker_jobs` (`0137_worker_cron.sql`). Only one invocation runs the matrix; the lease is renewed before each task and released at the end, and an expired lease is taken over by the next tick. A task error is logged and recorded, then the rest of the matrix continues.
- The first tick after deploy runs every task (no interval has elapsed yet); it is also the first thing that fails loudly if `0119_worker_jobs.sql` is missing.

---

## 11. Environment variables

Only three variables are declared (`crates/fullboard/worker/wrangler.toml:11-14`:
`APP_LOCALE`, `APP_STORAGE_ANTIVIRUS`, `APP_STORAGE_SIGNATURE`).

Counting the surface exactly is harder than it looks, and the previous revision's
"115 distinct names" figure was **not re-derived** by this refresh. What is
reproducible:

| Metric | Value | Command |
|---|---:|---|
| Distinct names passed to a literal `env.var("…")` / `env.secret("…")` | **21** | `grep -rhoE 'env\.(var\|secret)\("[A-Z0-9_]+"\)' src \| sort -u \| wc -l` |
| Declared in `[vars]` | **3** | `wrangler.toml:11-14` |
| Names built through the `APP_`/`_APP_` prefix helpers | remainder of the tables below | `setting(env, name)` in `src/health.rs`, `src/embeddings.rs`, `src/project/proxy.rs` |

The tables below enumerate the names the code reads, grouped by domain. Treat the
**read sites**, not the total, as the authoritative part: several rows are read
through a helper that tries `APP_<name>` and `_APP_<name>`, so the same setting
can appear under both spellings.

Reading is tolerant: `env.var`/`env.secret` return an error for a missing
binding and nearly every call site has a default or a feature-off path. That is
why a missing production variable does not fail the deploy — it silently
downgrades a feature. Treat the tables below as the required configuration.

### 11.1 Core / always required

| Name | Read at | Default when unset | Production note |
|---|---|---|---|
| `APP_LOCALE` | `crates/fullboard/worker/src/locale.rs:149`, `crates/fullboard/worker/src/account/sessions.rs:131`, `crates/fullboard/worker/src/lib.rs:254` | none (error on `/v1/locale`) | Declared as `"en"`. |
| `_APP_LOCALE` | `crates/fullboard/worker/src/project/templates.rs:130` | `APP_LOCALE` path used first | Optional alias for email templates. |
| `_APP_OPENSSL_KEY_V1` | `crates/fullboard/worker/src/auth_secrets.rs:32`, `crates/fullboard/worker/src/jwt.rs:89`, `crates/fullboard/worker/src/storage/files/encryption.rs:97` | **error** | Mandatory secret; see [§12](#12-secrets). Placeholder value is rejected. |
| `_APP_OPENSSL_KEY_CURRENT` | 14 sites, e.g. `crates/fullboard/worker/src/account/tokens.rs:28`, `crates/fullboard/worker/src/jwt.rs:14` | `1` | Keep as a var; bump during rotation only. |
| `_APP_OPENSSL_KEY_OLDEST` | `crates/fullboard/worker/src/account/tokens.rs:32`, `crates/fullboard/worker/src/jwt.rs:23` | `1` | Lower bound of accepted key versions. |
| `_APP_ENV` | `crates/fullboard/worker/src/mock.rs:100`, `crates/fullboard/worker/src/oidc_mock.rs:89`, `crates/fullboard/worker/src/oauth2_mock.rs:40` | mocks disabled | Must **not** be `development` in production; that enables mock mutation routes. |
| `APP_ENV` | `crates/fullboard/worker/src/webhooks/url.rs:16` | treated as production | Set to `production` for clarity; controls private-host webhook allowance. |
| `_APP_DOMAIN` | `crates/fullboard/worker/src/origin.rs:151`, `crates/fullboard/worker/src/storage/push.rs:51`, `crates/fullboard/worker/src/compute_runtime/metadata.rs:127` | localhost-only CORS | API host, e.g. `api.example.com`. Required for browser access. |
| `_APP_CONSOLE_URL` | `crates/fullboard/worker/src/console/redirects.rs:30`, `crates/fullboard/worker/src/account/email_tokens.rs:538`, `crates/fullboard/worker/src/origin.rs:169` | `https://<console-host>` | Console base URL; drives redirects and magic links. |
| `AUTH_EMAIL_FROM` | `crates/fullboard/worker/src/email.rs:10` | mail disabled (503) | Verified sender on the Email Sending domain. |

### 11.2 Domain, CORS and console

| Name | Read at | Behaviour when unset | Production note |
|---|---|---|---|
| `_APP_CONSOLE_DOMAIN` | `crates/fullboard/worker/src/origin.rs:152,184` | falls back to `_APP_DOMAIN` | Host only, no scheme. |
| `_APP_CONSOLE_HOSTNAMES` | `crates/fullboard/worker/src/account/email_tokens.rs:528`, `crates/fullboard/worker/src/realtime.rs:1213`, `crates/fullboard/worker/src/project/proxy.rs:417` | no extra allowed hosts | Comma-separated extra console hosts. |
| `_APP_CONSOLE_SCHEMA` | `crates/fullboard/worker/src/origin.rs:72` | custom schemes denied | Comma-separated allowed non-HTTP schemes. |
| `_APP_CONSOLE_TRUSTED_PROJECTS` | `crates/fullboard/worker/src/project/proxy.rs:454` | none trusted | Comma-separated project ids. |
| `_APP_CONSOLE_COUNTRIES_DENYLIST` | `crates/fullboard/worker/src/account/authenticate.rs:147`, `crates/fullboard/worker/src/account/authenticate/login_tokens.rs:134` | no country block | ISO codes; console project only. |
| `_APP_CONSOLE_WHITELIST_EMAILS` | `crates/fullboard/worker/src/account/authenticate.rs:692` | all emails allowed | `*@domain` supported. |
| `_APP_CONSOLE_WHITELIST_IPS` | `crates/fullboard/worker/src/account/authenticate.rs:220` | all IPs allowed | Comma-separated. |
| `_APP_CONSOLE_WHITELIST_ROOT` | `crates/fullboard/worker/src/account/authenticate.rs:157` | console registration limit **0** | Must be `enabled` to bootstrap the first console user. |
| `_APP_MIGRATION_HOST` | `crates/fullboard/worker/src/origin.rs:164` | not allowed | Host used by migration tooling. |
| `_APP_CUSTOM_DOMAIN_DENY_LIST` | `crates/fullboard/worker/src/project/proxy.rs:417` | empty | Reserved suffixes for custom domains. |
| `_APP_DOMAINS_NAMESERVERS` | `crates/fullboard/worker/src/console.rs:231` | empty | Shown by `/v1/console/variables`. |
| `_APP_DOMAIN_SITES` | `crates/fullboard/worker/src/project/proxy.rs:31`, `crates/fullboard/worker/src/console.rs:228` | no site wildcard | Base domain for site previews. |
| `_APP_DOMAIN_FUNCTIONS` | `crates/fullboard/worker/src/project/proxy.rs:32`, `crates/fullboard/worker/src/console.rs:229` | no function wildcard | Base domain for function previews. |
| `_APP_DOMAIN_FUNCTIONS_FALLBACK` | `crates/fullboard/worker/src/project/proxy.rs:33` | none | Legacy fallback root. |
| `_APP_DOMAIN_TARGET_A` | `crates/fullboard/worker/src/console.rs:206`, `crates/fullboard/worker/src/project/proxy/dns.rs:84` | empty | IPv4 target shown to users for custom domains. |
| `_APP_DOMAIN_TARGET_AAAA` | `crates/fullboard/worker/src/console.rs:207`, `crates/fullboard/worker/src/project/proxy/dns.rs:86` | empty | IPv6 target. |
| `_APP_DOMAIN_TARGET_CNAME` | `crates/fullboard/worker/src/console.rs:208`, `crates/fullboard/worker/src/project/proxy/dns.rs:77` | empty | CNAME target. |
| `_APP_DOMAIN_TARGET_CAA` | `crates/fullboard/worker/src/console.rs:209` | empty | Rendered as `0 issue "<value>"`. |
| `_APP_OPTIONS_FORCE_HTTPS` | `crates/fullboard/worker/src/origin.rs:182`, `crates/fullboard/worker/src/account/oauth2.rs:221`, `crates/fullboard/worker/src/compute_runtime/metadata.rs:126` | HTTPS | Only `disabled` turns it off; never in production. |
| `_APP_OPTIONS_ROUTER_FORCE_HTTPS` | `crates/fullboard/worker/src/compute_runtime.rs:129` | HTTPS | Router-specific override. |

### 11.3 Storage and media

| Name | Read at | Default when unset | Production note |
|---|---|---|---|
| `APP_STORAGE_SIGNATURE` | `crates/fullboard/worker/src/storage/files/multipart.rs:352` | client S3 signature used | Declared as `"local"`. **Keep**: the Worker-only deployment needs the locally computed whole-object signature for multipart. |
| `APP_STORAGE_ANTIVIRUS` | `crates/fullboard/worker/src/s3.rs:1320`, `crates/fullboard/worker/src/storage/files/upload.rs:74` | scanning off | Declared as `"disabled"`. Keep unless a scanner exists. |
| `STORAGE_ANTIVIRUS` | `crates/fullboard/worker/src/health.rs:273` | `disabled` response | Same flag, health route form (`APP_`/`_APP_` prefix). |
| `_APP_STORAGE_LIMIT` | `crates/fullboard/worker/src/console.rs:218` | `0` (unlimited) | Advertised storage quota. |
| `_APP_STORAGE_PREVIEW_LIMIT` | `crates/fullboard/worker/src/storage/files/preview.rs:75` | 20,000,000 B, capped | Preview source size cap. |
| `_APP_STORAGE_UPLOAD_RETENTION` | `crates/fullboard/worker/src/workers/deletes.rs:84` | 7 days, capped at 30 | Abandoned deployment upload GC. |
| `_APP_IMAGES_LIMIT_WIDTH` | `crates/fullboard/worker/src/storage/files/preview.rs:77` | 50,000 px | Image transform guard. |
| `_APP_IMAGES_LIMIT_HEIGHT` | `crates/fullboard/worker/src/storage/files/preview.rs:78` | 50,000 px | Same. |
| `_APP_IMAGES_LIMIT_MEMORY` | `crates/fullboard/worker/src/storage/files/preview.rs:79` | 32 MiB, capped | Per-image pixel budget. |
| `_APP_BROWSER_HOST` | `crates/fullboard/worker/src/avatars/generated.rs:641` | screenshots return 404 | Separate browser-rendering service base URL. |

### 11.4 Functions, sites and compute

| Name | Read at | Default when unset | Production note |
|---|---|---|---|
| `_APP_COMPUTE_SIZE_LIMIT` | `crates/fullboard/worker/src/console.rs:220`, `crates/fullboard/worker/src/project/compute/uploads.rs:107` | 30,000,000 B | Upload cap. |
| `_APP_COMPUTE_BUILD_TIMEOUT` | `crates/fullboard/worker/src/console.rs:219` | `0` | Advertised only. |
| `_APP_COMPUTE_CPUS` | `crates/fullboard/worker/src/project/compute/descriptors.rs:79` | `0` = no filter | Filters advertised specifications. |
| `_APP_COMPUTE_MEMORY` | `crates/fullboard/worker/src/project/compute/descriptors.rs:80` | `0` = no filter | Same. |
| `_APP_FUNCTIONS_RUNTIMES` | `crates/fullboard/worker/src/runtimes.rs:82` | full catalogue | Comma-separated allowlist. |
| `_APP_SITES_RUNTIMES` | `crates/fullboard/worker/src/project/compute/descriptors.rs:42` | full catalogue | Same for sites. |
| `_APP_FUNCTIONS_TIMEOUT` | `crates/fullboard/worker/src/project/compute/mutations/fields.rs:113` | 900 s | Default for **new** functions. |
| `_APP_SITES_TIMEOUT` | `crates/fullboard/worker/src/project/compute/mutations/fields.rs:113` | 30 s | Default for **new** sites. |
| `_APP_FUNCTIONS_SCHEDULE_SPREAD` | `crates/fullboard/worker/src/project/function_executions/recurring.rs:56` | `0` | Deterministic jitter for schedules. |
| `APP_RUNTIME_ARCH` | `crates/fullboard/worker/src/runtimes.rs:50` | `x86` | Architecture filter for the runtime catalogue. |
| `_APP_REGION` | `crates/fullboard/worker/src/project/directory/write.rs:68` | `default` | Default project region. |
| `_APP_PROJECT_REGIONS` | `crates/fullboard/worker/src/project/directory/write.rs:77` | no restriction | Allowed regions. |
| `_APP_RULES_FORMAT` | `crates/fullboard/worker/src/project/proxy.rs:170` | internal format | Proxy rule format switch. |
| `APP_PROXY_ZONE_ID` | `crates/fullboard/worker/src/project/proxy/edge.rs:52,71` | custom hostnames disabled | Cloudflare for SaaS zone (32 hex chars). |
| `APP_PROXY_API_TOKEN` | `crates/fullboard/worker/src/project/proxy/edge.rs:77` (**secret**) | disabled | Zone Custom Hostnames edit token. |
| `APP_PROXY_CLAIM_METADATA` | `crates/fullboard/worker/src/project/proxy/edge.rs:93` | off | `enabled` writes ownership metadata. |
| `APP_PROXY_CNAME_TARGET` | `crates/fullboard/worker/src/project/proxy/dns.rs:72` | derived from `_APP_DOMAIN_TARGET_CNAME`/`_APP_DOMAIN_SITES` | Custom-hostname verification target. |
| `APP_PROXY_JOBS_PER_TICK` | `crates/fullboard/worker/src/project/proxy/jobs.rs:43` | internal default | Reconciliation batch size. |

### 11.5 Auth, sessions, abuse and limits

| Name | Read at | Default when unset | Production note |
|---|---|---|---|
| `_APP_OPTIONS_ABUSE` | `crates/fullboard/worker/src/account/abuse.rs:64`, `crates/fullboard/worker/src/mqtt/auth.rs:76`, `crates/fullboard/worker/src/graphql/schema.rs:103` | enabled | `disabled` removes rate limits **and** GraphQL depth/complexity guards. |
| `_APP_OPTIONS_ABUSE_INCREASED_LIMIT_PROJECTS` | `crates/fullboard/worker/src/account/abuse.rs:69-71` | none | Comma-separated project ids ×100 limits. |
| `_APP_LIMIT_DATABASE_BATCH` | `crates/fullboard/worker/src/records/writes/bulk.rs:610` | 100 | Max operations per batch. |
| `_APP_LIMIT_MQTT_CONNECTIONS` | `crates/fullboard/worker/src/mqtt/auth.rs:95` | 32 | Per identity/project. |
| `_APP_LIMIT_MQTT_FILTERS` | `crates/fullboard/worker/src/mqtt.rs:284` | 100 | Per socket. |
| `_APP_MQTT_MAX_PACKET_SIZE` | `crates/fullboard/worker/src/mqtt.rs:242` | 64,000 B, clamped | Packet cap. |
| `_APP_MQTT_REPLAY_DEPTH` | `crates/fullboard/worker/src/mqtt/subscriptions.rs:151` | internal default | Retained-message replay depth. |
| `_APP_PWNED_PASSWORDS_DSN` | `crates/fullboard/worker/src/account/policy.rs:177` | no check | DSN; may embed credentials. |
| `_APP_SMS_PROVIDER` | `crates/fullboard/worker/src/account/phone.rs:591` | phone auth disabled | Provider selector. |
| `_APP_WEBHOOK_MAX_FAILED_ATTEMPTS` | `crates/fullboard/worker/src/webhooks/delivery.rs:80` | 10 | Delivery attempts before failure. |
| `_APP_SYSTEM_RESPONSE_FORMAT` | `crates/fullboard/worker/src/project/model.rs:50`, `crates/fullboard/worker/src/account/jwts.rs:192` | empty (legacy) | Default response format version. |
| `_APP_USAGE_STATS` | `crates/fullboard/worker/src/usage.rs:102`, `crates/fullboard/worker/src/console.rs:221` | `enabled` | Usage aggregation switch. |

### 11.6 GraphQL

| Name | Read at | Default |
|---|---|---|
| `_APP_GRAPHQL_MAX_BATCH_SIZE` | `crates/fullboard/worker/src/graphql/schema.rs:105` | 10, capped at 100 |
| `_APP_GRAPHQL_MAX_COMPLEXITY` | `crates/fullboard/worker/src/graphql/schema.rs:106` | 250, only when abuse guard is on |
| `_APP_GRAPHQL_MAX_DEPTH` | `crates/fullboard/worker/src/graphql/schema.rs:107` | 3, only when abuse guard is on |
| `_APP_GRAPHQL_INTROSPECTION` | `crates/fullboard/worker/src/graphql/schema.rs:108` | enabled; `disabled` turns it off |

### 11.7 Retention (defaults shown in days; the code reads seconds)

| Name | Read at | Default | Range |
|---|---|---|---|
| `_APP_MAINTENANCE_RETENTION_EVENTS` | `crates/fullboard/worker/src/workers/maintenance.rs` `outbox()` | 7 days | clamped 1 h – 90 days |
| `_APP_MAINTENANCE_OUTBOX_BATCH` | `crates/fullboard/worker/src/workers/maintenance.rs` `outbox()` | 5,000 rows per minute | 100 – 50,000 (values below 100 use the default) |
| `_APP_MAINTENANCE_RETENTION_DELIVERIES` | `crates/fullboard/worker/src/workers/maintenance.rs` `delivery_plans()` | 7 days | no clamp in code |
| `_APP_MAINTENANCE_RETENTION_USAGE` | `crates/fullboard/worker/src/workers/maintenance.rs` `usage_events()` | 180 days | no clamp in code |
| `_APP_MAINTENANCE_RETENTION_EXECUTION` | `crates/fullboard/worker/src/project/function_executions.rs`, `crates/fullboard/worker/src/project/site_logs.rs` | internal default | internal |
| `_APP_MAINTENANCE_RETENTION_RENDITION` | `crates/fullboard/worker/src/videos/model.rs` | internal default | internal |

`platform_outbox` doubles as the realtime resume journal, which is why
`_APP_MAINTENANCE_RETENTION_EVENTS` has a one-hour floor: a client resuming with
an older cursor restarts from the oldest surviving row rather than losing its
place. Rows whose `platform_function_event_payloads` entry still exists are
skipped by the sweep.

### 11.8 VCS and integrations (all optional, feature-off when unset)

| Name | Read at |
|---|---|
| `_APP_VCS_GITHUB_APP_ID` | `crates/fullboard/worker/src/vcs.rs:1056`, `crates/fullboard/worker/src/reviews.rs:311` |
| `_APP_VCS_GITHUB_APP_NAME` | `crates/fullboard/worker/src/vcs.rs:1288`, `crates/fullboard/worker/src/reviews.rs:316` |
| `_APP_VCS_GITHUB_CLIENT_ID` | `crates/fullboard/worker/src/vcs.rs:110` |
| `_APP_VCS_GITHUB_CLIENT_SECRET` | `crates/fullboard/worker/src/vcs.rs:111` |
| `_APP_VCS_GITHUB_PRIVATE_KEY` | `crates/fullboard/worker/src/vcs.rs:1058`, `crates/fullboard/worker/src/reviews.rs:312` |
| `_APP_VCS_GITHUB_WEBHOOK_SECRET` | `crates/fullboard/worker/src/vcs.rs:112` |
| `_APP_VCS_GITLAB_CLIENT_ID` | `crates/fullboard/worker/src/vcs.rs:117` |
| `_APP_VCS_GITLAB_CLIENT_SECRET` | `crates/fullboard/worker/src/vcs.rs:117` |
| `_APP_VCS_GITLAB_ENDPOINT` | `crates/fullboard/worker/src/vcs.rs:178` |
| `_APP_VCS_GITLAB_WEBHOOK_SECRET` | `crates/fullboard/worker/src/vcs.rs:200` |
| `_APP_VCS_GITEA_CLIENT_ID` | `crates/fullboard/worker/src/vcs.rs:123` |
| `_APP_VCS_GITEA_CLIENT_SECRET` | `crates/fullboard/worker/src/vcs.rs:124` |
| `_APP_VCS_GITEA_ENDPOINT` | `crates/fullboard/worker/src/vcs.rs:122` |
| `_APP_VCS_GITEA_BROWSER_ENDPOINT` | `crates/fullboard/worker/src/vcs.rs:192` |
| `_APP_VCS_GITEA_WEBHOOK_SECRET` | `crates/fullboard/worker/src/vcs.rs:125` |
| `_APP_VCS_BITBUCKET_CLIENT_ID` | `crates/fullboard/worker/src/vcs.rs:130` |
| `_APP_VCS_BITBUCKET_CLIENT_SECRET` | `crates/fullboard/worker/src/vcs.rs:131` |
| `_APP_VCS_BITBUCKET_WEBHOOK_SECRET` | `crates/fullboard/worker/src/vcs.rs:132` |
| `_APP_VCS_ORIGIN_CLIENT_ID` | `crates/fullboard/worker/src/vcs.rs:137` |
| `_APP_VCS_ORIGIN_PRIVATE_KEY` | `crates/fullboard/worker/src/vcs.rs:138` |
| `_APP_VCS_ENTIRE_PLUGIN` | `crates/fullboard/worker/src/vcs.rs:141` |
| `_APP_VCS_ENTIRE_PRIVATE_KEY` | `crates/fullboard/worker/src/vcs.rs:142` |
| `_APP_VCS_ENTIRE_ISSUER` | `crates/fullboard/worker/src/vcs.rs:143` |
| `_APP_VCS_ENTIRE_ENDPOINT` | `crates/fullboard/worker/src/vcs.rs:182` |
| `_APP_REVIEWS_SECRET` | `crates/fullboard/worker/src/reviews.rs:292,305`, `crates/fullboard/worker/src/console.rs:227` |
| `_APP_NOTIFICATIONS_TRACKING_SECRET` | `crates/fullboard/worker/src/notifications.rs:699` |

`_APP_REVIEWS_SECRET` and `_APP_VCS_GITHUB_PRIVATE_KEY` gate the reviews
service: without them `/v1/reviews*` answers the explicit "Reviews are
disabled on this instance" error (`crates/fullboard/worker/src/reviews/repository.rs:95,301`).

### 11.9 Health, certificate and geo

| Name | Read at | Behaviour when unset |
|---|---|---|
| `HEALTH_QUEUE_THRESHOLD` / `_APP_HEALTH_QUEUE_THRESHOLD` | `crates/fullboard/worker/src/health.rs:392,451-456` | 5,000 failed jobs |
| `GEO_ENDPOINT` / `_APP_GEO_ENDPOINT` | `crates/fullboard/worker/src/health.rs:418` | geo health answers 500 "not configured" |
| `CERTIFICATE_SUBJECT` | `crates/fullboard/worker/src/health.rs:234` | certificate health reports unreachable |
| `CERTIFICATE_VALID_TO` | `crates/fullboard/worker/src/health.rs:244` | required for a passing certificate check |
| `CERTIFICATE_VALID_FROM` | `crates/fullboard/worker/src/health.rs:258` | `0` |
| `CERTIFICATE_NAME` | `crates/fullboard/worker/src/health.rs:256` | `/CN=<subject>` |
| `CERTIFICATE_ISSUER` | `crates/fullboard/worker/src/health.rs:262` | empty |
| `CERTIFICATE_SIGNATURE_TYPE` | `crates/fullboard/worker/src/health.rs:265` | empty |

The health route reads both `APP_<name>` and `_APP_<name>` (`crates/fullboard/worker/src/health.rs:451-456`).

### 11.10 Fixture variables — must stay unset in production

These redirect production code paths to loopback/emulator services. They are
validated as loopback URLs, but leaving them set in a deployed Worker would send
OAuth2, SMTP DNS or proxy traffic to a local service that does not exist.

| Name | Read at | Effect |
|---|---|---|
| `APP_OAUTH2_FIXTURE_ORIGIN` | `crates/fullboard/worker/src/account/oauth2/transport.rs:19-38` | OAuth2 provider calls go to a loopback fixture |
| `APP_SMTP_DNS_FIXTURE_ORIGIN` | `crates/fullboard/worker/src/messaging/providers/smtp.rs:89-105` | SMTP SSRF DNS checks use a loopback resolver |
| `APP_PROXY_FIXTURE_ORIGIN` | `crates/fullboard/worker/src/project/proxy/edge.rs:50-66` | Custom hostname API replaced by a loopback fixture; mutually exclusive with `APP_PROXY_ZONE_ID` |

### 11.11 Written in responses but never read

`_APP_DB_ADAPTER`, `_APP_DOMAIN_ENABLED`, `_APP_REVIEWS_ENABLED`,
`_APP_VCS_ENABLED`, `_APP_VCS_PROVIDERS`,
`_APP_VCS_PROVIDERS_WITH_REPOSITORY_CREATION`,
`_APP_VCS_PROVIDERS_WITH_PUBLIC_REPOSITORIES` appear only as keys in
`/v1/console/variables` (`crates/fullboard/worker/src/console.rs:202-247`). Setting them changes
nothing. `_APP_AUTOGRAVITY_HOST` appears only inside an error message
(`crates/fullboard/worker/src/storage/files/preview.rs:152-156`); auto-gravity is not implemented and
the message is stale — the actual media service is `_APP_BROWSER_HOST`.

---

## 12. Secrets

`wrangler secret put <NAME>` (or `wrangler secret bulk`) for every row below.
Workers-rs exposes secrets and `[vars]` through the same binding mechanism, so
`env.var(...)` also reads a secret — the distinction is that `[vars]` are
plaintext, visible in the dashboard and in `wrangler deployments`, and are
**deleted on every deploy unless present in `[vars]`** (Wrangler's default
`keep_vars = false`). Secrets survive deploys.

| Secret | Read at | Required | Notes |
|---|---|---|---|
| `_APP_OPENSSL_KEY_V1` | `crates/fullboard/worker/src/auth_secrets.rs:32`, `crates/fullboard/worker/src/jwt.rs:89`, `crates/fullboard/worker/src/storage/files/encryption.rs:97` | **Yes** | High-entropy value, not the `your-secret-key` placeholder. Used for JWT HS256, sealed MFA/OAuth2/webhook/compute-variable secrets, account/email token fingerprints, VCS state signing and storage object encryption. |
| `_APP_OPENSSL_KEY_V{N}` | same, dynamic name | During rotation | Keep every version referenced by stored data. |
| `APP_PROXY_API_TOKEN` | `crates/fullboard/worker/src/project/proxy/edge.rs:77` | Only for custom hostnames | Cloudflare API token (Zone → SSL and Certificates / Custom Hostnames edit). |
| `_APP_REVIEWS_SECRET` | `crates/fullboard/worker/src/reviews.rs:292` | Only for reviews | Shared secret with the review service. |
| `_APP_NOTIFICATIONS_TRACKING_SECRET` | `crates/fullboard/worker/src/notifications.rs:699` | Only for tracking pixels | HMAC key. |
| `_APP_PWNED_PASSWORDS_DSN` | `crates/fullboard/worker/src/account/policy.rs:177` | Only for breach checks | DSN may embed credentials. |
| `_APP_VCS_GITHUB_PRIVATE_KEY` | `crates/fullboard/worker/src/vcs.rs:1058`, `crates/fullboard/worker/src/reviews.rs:312` | Only for GitHub App | PEM, multi-line. |
| `_APP_VCS_GITHUB_CLIENT_SECRET` | `crates/fullboard/worker/src/vcs.rs:111` | Only for GitHub OAuth | |
| `_APP_VCS_GITHUB_WEBHOOK_SECRET` | `crates/fullboard/worker/src/vcs.rs:112` | Only for GitHub webhooks | |
| `_APP_VCS_GITLAB_CLIENT_SECRET` | `crates/fullboard/worker/src/vcs.rs:117` | Only for GitLab | |
| `_APP_VCS_GITLAB_WEBHOOK_SECRET` | `crates/fullboard/worker/src/vcs.rs:200` | Only for GitLab | |
| `_APP_VCS_GITEA_CLIENT_SECRET` | `crates/fullboard/worker/src/vcs.rs:124` | Only for Gitea | |
| `_APP_VCS_GITEA_WEBHOOK_SECRET` | `crates/fullboard/worker/src/vcs.rs:125` | Only for Gitea | |
| `_APP_VCS_BITBUCKET_CLIENT_SECRET` | `crates/fullboard/worker/src/vcs.rs:131` | Only for Bitbucket | |
| `_APP_VCS_BITBUCKET_WEBHOOK_SECRET` | `crates/fullboard/worker/src/vcs.rs:132` | Only for Bitbucket | |
| `_APP_VCS_ORIGIN_PRIVATE_KEY` | `crates/fullboard/worker/src/vcs.rs:138` | Only for Origin | |
| `_APP_VCS_ENTIRE_PRIVATE_KEY` | `crates/fullboard/worker/src/vcs.rs:142` | Only for Entire | |
| `_APP_MOCK_OIDC_PRIVATE_JWK` | `crates/fullboard/worker/src/oidc_mock.rs:91` | **Never in production** | Development OIDC mock only. |

The tracked `.env` at the repository root contains `_APP_OPENSSL_KEY_V1` set to
the literal placeholder that `crates/fullboard/worker/src/auth_secrets.rs:35` and `crates/fullboard/worker/src/jwt.rs:16,34`
filter out. Copying that file's values into `wrangler secret put` produces a
Worker that boots but fails every JWT and sealed-secret operation with
"key is unavailable". Generate a fresh key.

The Worker never reads `.env`: Wrangler loads `[vars]`, secrets and
`.dev.vars`; `.env` at the repo root belongs to the Docker Compose stack
(`_APP_ENV=development`, `_APP_DOMAIN=appwrite.test`,
`_APP_OPTIONS_FORCE_HTTPS=disabled`).

### Rotation

1. `wrangler secret put _APP_OPENSSL_KEY_V2`
2. set `_APP_OPENSSL_KEY_CURRENT=2` (var)
3. keep `_APP_OPENSSL_KEY_V1` and `_APP_OPENSSL_KEY_OLDEST=1` until every sealed
   value is re-sealed and every encrypted object re-written
4. drop V1 only after `_APP_OPENSSL_KEY_OLDEST=2` and a full audit

Storage objects record their key version in object metadata and are decrypted
with `_APP_OPENSSL_KEY_V{version}` (`crates/fullboard/worker/src/storage/files/encryption.rs:131-150`), so
removing an old version makes those objects unreadable.

---

## 13. Missing declarations, stale names and local-only values

| # | Finding | Evidence | Severity |
|---|---|---|---|
| F1 | No production ingress: `workers_dev = false`, `preview_urls = false`, no `routes`/`custom_domains`. The Worker cannot be reached after deploy. | `crates/fullboard/worker/wrangler.toml:5-6`; dry-run shows no route | Blocker |
| F2 | D1 uses a zero UUID and a `-local` database name. | `crates/fullboard/worker/wrangler.toml:36-37` | Blocker |
| F3 | Queue names are local-only (`fullboard-events-local`, `fullboard-events-dlq-local`). Cloudflare rejects a deploy whose queue does not exist. | `crates/fullboard/worker/wrangler.toml:71,74,80` | Blocker |
| F4 | Five R2 bucket names are local-only. | `crates/fullboard/worker/wrangler.toml:42,46,50,54,58` | Blocker |
| F5 | **Resolved** — `AVATARS` is declared; `/v1/health/storage` still probes only the four original buckets, so an avatar-bucket failure is invisible on that route. | `crates/fullboard/worker/wrangler.toml:56-58`, `crates/fullboard/worker/src/health.rs:36` | Ops |
| F6 | Only 3 variables are declared in `[vars]`. No `[env.production]`, so a plain `wrangler deploy` ships the local vars and queue names. | `crates/fullboard/worker/wrangler.toml:11-14` | Blocker |
| F7 | No secret is referenced in the repository; nothing tells an operator that `_APP_OPENSSL_KEY_V1` is mandatory. | `crates/fullboard/worker/wrangler.toml:1-96` | Blocker |
| F8 | `AUTH_EMAIL_FROM` missing; send-email binding declared but unusable. | `crates/fullboard/worker/wrangler.toml:66-67`, `crates/fullboard/worker/src/email.rs:10` | Blocker |
| F9 | Compatibility date is duplicated in Rust for Dynamic Workers. | `crates/fullboard/worker/wrangler.toml:3` vs `crates/fullboard/worker/src/compute_runtime.rs:325` | Correctness |
| F10 | `_APP_ENV`/`APP_ENV` split: mocks read `_APP_ENV`, webhook URL rules read `APP_ENV`. Setting only one gives inconsistent dev detection. | `crates/fullboard/worker/src/mock.rs:100`, `crates/fullboard/worker/src/webhooks/url.rs:16` | Correctness |
| F11 | `APP_PROXY_*` variables break the `_APP_` prefix convention used by every other setting. | `crates/fullboard/worker/src/project/proxy/edge.rs:50-93` | Naming |
| F12 | `_APP_AUTOGRAVITY_HOST` is dead: it exists only in an error message; auto-gravity returns 400. | `crates/fullboard/worker/src/storage/files/preview.rs:152-156` | Stale name |
| F13 | `_APP_DOMAIN_ENABLED`, `_APP_REVIEWS_ENABLED`, `_APP_VCS_ENABLED`, `_APP_VCS_PROVIDERS*`, `_APP_DB_ADAPTER` are response keys, not inputs. | `crates/fullboard/worker/src/console.rs:222-232` | Stale name |
| F14 | Local D1 was reset during the audit: 0 of 131 migrations applied. Apply them before any local run. | re-checked 2026-11-25 | Ops |
| F15 | **Resolved** — the bundle was rebuilt at 02:44:49Z, newer than every `src/**/*.rs` and migration; SHA-256 prefix `316822148c…`. | `crates/fullboard/worker/build/index_bg.wasm` | Ops |
| F16 | No `.dev.vars` and no `.dev.vars` ignore rule; `.env` is tracked in git and contains dev configuration. | `crates/fullboard/worker/.gitignore`, root `.gitignore`, `git ls-files .env` | Security hygiene |
| F17 | **Resolved in config** — `[observability]` enables Workers Logs and traces (10% sampling, query strings redacted); persistence requires Workers Paid and there is still no alerting or external destination. | `crates/fullboard/worker/wrangler.toml:16-32` | Ops |
| F18 | **Configured** — `max_retries = 5` and a DLQ name; both queues must be created before deploy, and the outbox remains the authoritative recovery. | `crates/fullboard/worker/wrangler.toml:73-80` | Resilience |
| F19 | `[[send_email]]` has no sender/destination restrictions; the dry-run prints "unrestricted". | dry-run output | Hardening |
| F20 | Console UI is not hosted by this Worker; `apps/console` is not built. | `crates/fullboard/worker/src/console/redirects.rs` | Product gap |
| F21 | MQTT TCP `connect` handler has no ingress configuration. | `crates/fullboard/worker/src/lib.rs` (`event(connect)`), `crates/fullboard/worker/src/mqtt/tcp.rs` | Product gap |
| F22 | Migration numbering has **14** gaps (`0102`, `0115`–`0117`, `0120`–`0129`) and, at this snapshot, **two files numbered `0141`**. Gaps are harmless to Wrangler; the duplicate is not — resolve it before any remote apply. | `migrations/` | Ops |
| F23 | **Wired since the previous audit** — the fetch path now emits `x-request-id` and one structured `http_error` line per 5xx; [`docs/observability-code.md`](observability-code.md) still says the wiring is "not applied", which is stale. | `crates/fullboard/worker/src/lib.rs` `fetch`, `src/http.rs` `log_server_error`, `src/observability.rs` | Docs drift |
| F24 | Webhook delivery is drained by the Cron tick; the earlier statement in [`docs/operations.md`](operations.md) §10.4 that the cron never drains is obsolete. | `crates/fullboard/worker/src/events.rs` `schedule()` → `crate::webhooks::drain` | Docs drift |
| F25 | `provision-cloudflare.sh` has only been exercised in `--check`/`--dry-run`; no resource was created in any account. | [`docs/provisioning.md`](provisioning.md) §10 | External |

---

## 14. Local workflow (exact commands)

Run from the repository root unless stated. `wrangler` must run with
`crates/fullboard/worker` as the working directory so it finds `crates/fullboard/worker/wrangler.toml`
and `.wrangler/state`.

### 14.1 One-time prerequisites

```sh
rustup toolchain install 1.99.1
rustup target add wasm32-unknown-unknown --toolchain 1.99.1
cargo install worker-build --version 0.8.7 --locked   # skip if `worker-build --version` says 0.8.7
cargo +1.99.1 fetch --locked
npm --prefix crates/fullboard/worker ci --ignore-scripts --no-audit --no-fund
```

Measured on this machine: Rust 1.99.1 + `wasm32-unknown-unknown` installed,
`worker-build` 0.8.7 on `PATH`, `wrangler` 4.166.0 in
`crates/fullboard/worker/node_modules`.

### 14.2 Local variables

Create `crates/fullboard/worker/.dev.vars` (it is **not** git-ignored today —
add it to `.gitignore` before creating it, or keep it outside the repo and use
`--env-file`):

```dotenv
_APP_OPENSSL_KEY_V1=<48 random bytes, base64 — generate with: openssl rand -base64 48>
_APP_OPENSSL_KEY_CURRENT=1
_APP_LOCALE=en
APP_LOCALE=en
APP_STORAGE_SIGNATURE=local
APP_STORAGE_ANTIVIRUS=disabled
_APP_OPTIONS_FORCE_HTTPS=disabled
# only when testing the console/mock surfaces:
# _APP_ENV=development
# AUTH_EMAIL_FROM=noreply@example.test
```

`_APP_DOMAIN` can stay unset for `wrangler dev`: when it is unset and the
request host is `localhost`/`127.0.0.1`, CORS allows the loopback host
(`crates/fullboard/worker/src/origin.rs:150-162`).

### 14.3 Apply local migrations (30 pending at this snapshot)

```sh
cd crates/fullboard/worker
npx wrangler d1 migrations list  PLATFORM --local
npx wrangler d1 migrations apply PLATFORM --local --force
```

### 14.4 Build only

```sh
cd crates/fullboard/worker
RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
  worker-build --profile worker --out-dir build -- --locked
```

Must be run inside the full repository: `crates/fullboard/worker/build.rs` reads PHP config and sources
([§3](#3-compatibility-date-flags-and-pins)). Output: `build/index.js`,
`build/index_bg.wasm`, `build/worker/shim.mjs`, consumed by `crates/fullboard/worker/entry.mjs:2`.

### 14.5 Dev server

```sh
cd crates/fullboard/worker
npx wrangler dev --test-scheduled
```

`wrangler dev` runs the `[build]` command first (`crates/fullboard/worker/wrangler.toml:8-9`). Cron is
only fired manually:

```sh
curl -s 'http://127.0.0.1:8787/__scheduled?cron=*+*+*+*+*'
curl -s  http://127.0.0.1:8787/v1/health/version
curl -s  http://127.0.0.1:8787/v1/health
curl -si http://127.0.0.1:8787/v1/health | grep -i '^x-request-id:'
```

The last line verifies the correlation header added by
`http::with_request_id` (`crates/fullboard/worker/src/http.rs`); the same id
appears in the `http_error` line a 5xx produces.

Local D1/R2/queue/DO state lives in `crates/fullboard/worker/.wrangler/state`
(git-ignored). The queue is simulated locally; no `wrangler queues create` is
needed for dev.

### 14.6 Config-only preflight

`wrangler deploy --dry-run` still runs the `[build]` command (`--no-bundle`
skips bundling, not the custom build). To validate the configuration without
building, run against a copy of the config with the `[build]` block removed:

```sh
cd crates/fullboard/worker
W=/tmp/fullboard-config-check; rm -rf "$W"; mkdir -p "$W"
sed '/^\[build\]/,/^$/d' wrangler.toml > "$W/wrangler.toml"
ln -s "$PWD/entry.mjs" "$PWD/build" "$PWD/migrations" "$PWD/node_modules" "$W/"
(cd "$W" && ./node_modules/.bin/wrangler deploy --dry-run --no-bundle --outdir "$W/out")
```

This validates the TOML schema and prints the binding table
([§2.1](#21-declared-bindings)), but it does **not** contact Cloudflare,
so it cannot validate `database_id` or resource existence. This refresh used
exactly this method and obtained the 14-binding table quoted above.

### 14.7 Local operator surface (no credentials)

Three repository scripts and one Rust binary replace the reference `bin/*` tasks
that still make sense against local state. All are local-only; none has a remote
mode.

| Task | Command (from the repository root) |
|---|---|
| Provisioning readiness / plan | `crates/fullboard/migration/provision-cloudflare.sh --check` and `--dry-run` ([`docs/provisioning.md`](provisioning.md) §6) |
| Local D1/R2 backup, verify, restore | `crates/fullboard/migration/backup-local.sh backup <state-dir> <output-dir>` ([`docs/backup-drill.md`](backup-drill.md) §5.6) |
| Local proof campaign | `crates/fullboard/migration/run-local-campaign.sh --list` ([`docs/local-campaign.md`](local-campaign.md)) |
| SBOM | `crates/fullboard/migration/sbom.sh` |
| Queue counts, retry, maintenance, stats, vars, doctor | `cargo +1.99.1 run --locked --offline -p fullboard-migration -- <command> <wrangler-binary> <wrangler-config> <local-state-dir>` ([`docs/operations.md`](operations.md) Appendix A) |

`provision-cloudflare.sh --check` fails closed on a missing credential, so it is
safe to run on any machine. The `fullboard-migration` operational commands always
pass `--local` to `wrangler d1 execute` and hardcode the local database name
`fullboard-platform-local`; they cannot touch a production database.

---

## 15. Production workflow (exact commands and ordering)

Ordering matters: resources → config → secrets → schema → code → verify. The
Worker has no route until B1 is fixed, so nothing is publicly reachable before
the final step.

### 15.1 Authenticate

```sh
cd crates/fullboard/worker
npx wrangler login
# or, non-interactively:
export CLOUDFLARE_API_TOKEN=...        # token with Workers, D1, R2, Queues, DO, Email permissions
export CLOUDFLARE_ACCOUNT_ID=...
npx wrangler whoami
```

### 15.2 Provision resources

`crates/fullboard/migration/provision-cloudflare.sh --apply` performs steps
15.2–15.6 in this order, stops when the tracked config still has a `-local` name
or the placeholder id, and never edits the tracked file
([`docs/provisioning.md`](provisioning.md) §4–§5). It has **never been run** —
no resource below exists. The manual commands are:

```sh
npx wrangler d1 create fullboard-platform          # record the returned database_id
npx wrangler r2 bucket create fullboard-files
npx wrangler r2 bucket create fullboard-functions
npx wrangler r2 bucket create fullboard-sites
npx wrangler r2 bucket create fullboard-builds
npx wrangler r2 bucket create fullboard-avatars
npx wrangler queues create fullboard-events
npx wrangler queues create fullboard-events-dlq
```

Also, outside Wrangler:

- enable **Email Routing / Email Sending** on the zone and verify the sender
  address used by `AUTH_EMAIL_FROM`;
- request **Dynamic Workers** (`worker_loaders`) access for the account;
- optionally enable **Cloudflare for SaaS** and create the Custom Hostnames zone
  if `APP_PROXY_ZONE_ID` is used.

### 15.3 Update the configuration (not done by this audit)

Because the file currently contains local names and a placeholder id, the
deploy is blocked until these are replaced — preferably by adding an
`[env.production]` section and deploying with `--env production`, so local dev
keeps working (`[build]` and the Durable Object `[[migrations]]` stay top-level;
`[observability]` inherits, but `[vars]` and the queue blocks do **not** and must
be repeated in the environment section):

- `[[d1_databases]].database_id` → real UUID; `database_name` → `fullboard-platform`
- R2 `bucket_name` values → the five production buckets (`files`, `functions`,
  `sites`, `builds`, `avatars`)
- `[[queues.producers]].queue` and `[[queues.consumers]].queue` → `fullboard-events`;
  `dead_letter_queue` → `fullboard-events-dlq`
- `routes`/`custom_domains` for the API host, e.g.
  `routes = [{ pattern = "api.example.com", custom_domain = true }]`
- `[vars]`: `APP_LOCALE`, `APP_STORAGE_*`, `_APP_DOMAIN`, `_APP_CONSOLE_URL`,
  `_APP_OPENSSL_KEY_CURRENT`, `AUTH_EMAIL_FROM`, `APP_ENV=production`
  (see [§11](#11-environment-variables); never put secrets in `[vars]`)

### 15.4 Load secrets

```sh
# generate and store in a password manager first; do not echo it into shell history
openssl rand -base64 48 | npx wrangler secret put _APP_OPENSSL_KEY_V1

# optional feature secrets, one per line
npx wrangler secret put APP_PROXY_API_TOKEN
npx wrangler secret put _APP_REVIEWS_SECRET
npx wrangler secret put _APP_NOTIFICATIONS_TRACKING_SECRET
npx wrangler secret put _APP_VCS_GITHUB_PRIVATE_KEY
npx wrangler secret put _APP_VCS_GITHUB_CLIENT_SECRET
npx wrangler secret put _APP_VCS_GITHUB_WEBHOOK_SECRET
# ... remaining VCS secrets from §12

npx wrangler secret list
```

Bulk alternative (max 100 entries, JSON object `{"NAME":"value"}`), then delete
the file:

```sh
npx wrangler secret bulk ./secrets.production.json
shred -u ./secrets.production.json
```

### 15.5 Apply D1 migrations (before the Worker serves traffic)

```sh
npx wrangler d1 migrations list  PLATFORM --remote
npx wrangler d1 migrations apply PLATFORM --remote --force
npx wrangler d1 migrations list  PLATFORM --remote      # must report no pending migration
```

For later releases: additive migrations first, then `wrangler deploy`; run
destructive migrations only after the new code is fully live (expand/contract).

### 15.6 Build and deploy

```sh
npx wrangler deploy
```

`deploy` runs the `[build]` command (`crates/fullboard/worker/wrangler.toml:8-9`), bundles `crates/fullboard/worker/entry.mjs`
with `build/worker/shim.mjs`, uploads the Worker, applies the two Durable Object
migration tags and starts the cron. Expect roughly 5.5 MiB gzipped of Wasm.

```sh
npx wrangler deployments list
npx wrangler tail                     # watch the first cron tick
```

### 15.7 Post-deploy checks

```sh
BASE=https://api.example.com
curl -s $BASE/v1/health/version
curl -s $BASE/v1/health            # 200 JSON
curl -s $BASE/v1/health/db         # reads platform_projects row 'console'
curl -s $BASE/v1/health/storage    # writes/deletes a probe in FILES, FUNCTIONS, SITES, BUILDS
curl -s $BASE/v1/health/cache      # D1 list-cache round trip
curl -s $BASE/v1/health/pubsub     # REALTIME Durable Object
curl -s $BASE/v1/locale            # APP_LOCALE

# correlation header on a normal response
curl -si $BASE/v1/health | grep -i '^x-request-id:'

npx wrangler d1 execute PLATFORM --remote --command \
  "SELECT name,last_success_ms,last_error FROM platform_worker_jobs ORDER BY name"
npx wrangler d1 execute PLATFORM --remote --command \
  "SELECT count(*) AS applied FROM d1_migrations"
```

After the first tick, `platform_worker_jobs` must contain the `cron.matrix` row
plus the 14 gated task names listed in [§10](#10-cron). A missing table means
`0119_worker_jobs.sql` was not applied; a missing `cron.matrix` row means the
matrix never acquired its lease (check `wrangler tail` for
`Could not read the scheduled-task ledger`).

To verify the structured 5xx line, request a route that fails closed on an
unconfigured feature (for example `/v1/health/anti-virus` with
`APP_STORAGE_ANTIVIRUS` set to anything but `disabled`) and read
`wrangler tail`: the line is a single JSON object with `event`, `route`,
`method`, `status`, `request_id`, `duration_ms` and `error_category`.

Bootstrap the console: create the first user in the `console` project with
`_APP_CONSOLE_WHITELIST_ROOT=enabled` (`crates/fullboard/worker/src/account/authenticate.rs:157`) and
`_APP_CONSOLE_URL` pointing at the hosted console. Without the UI deployment
([§16](#16-external-blockers)) only the API and redirects work.

### 15.8 Rollback

```sh
npx wrangler deployments list
npx wrangler rollback <version-id>
```

D1 migrations are not rolled back by Wrangler; a rollback only restores code.
Plan destructive schema changes accordingly.

---

## 16. External blockers

Nothing in this refresh created a Cloudflare resource: `provision-cloudflare.sh
--check` exits 2 before any Wrangler call, and `--dry-run` only prints commands.
The table is therefore the complete set of prerequisites for a first real
deployment.

| Blocker | Evidence | Unblocks with |
|---|---|---|
| No Cloudflare authentication | `provision-cloudflare.sh --check` reports `CLOUDFLARE_ACCOUNT_ID` and `CLOUDFLARE_API_TOKEN` unset (exit 2); no `CLOUDFLARE_*` variable in the environment | `wrangler login` or an API token |
| No remote resources for this Worker | no account access; every resource name in `crates/fullboard/worker/wrangler.toml` ends in `-local` | provisioning in [§15.2](#152-provision-resources) |
| Workers Paid plan | the bundle is ~5.76 MiB gzip (over the 3 MiB free limit) and persisted Workers Logs/traces are Paid features | a paid Workers subscription |
| Dynamic Workers (Worker Loaders) is beta | `crates/fullboard/worker/wrangler.toml:60-61`, `crates/fullboard/worker/src/compute_runtime.rs:365` | account allowlist from Cloudflare |
| Email Sending is beta and needs a verified sender | `crates/fullboard/worker/wrangler.toml:66-67`, `crates/fullboard/worker/src/email.rs:9-12` | Email Routing/Sending enabled on the zone |
| MQTT over TLS 8883 needs TCP ingress | `crates/fullboard/worker/src/lib.rs` (`event(connect)`) | Spectrum or an equivalent TCP route |
| Console UI is a separate Bun/TanStack app, not built here | `apps/console`; `docs/migration-status.md` "Blocages externes" | Bun + network access, then host the console and set `_APP_CONSOLE_URL` |
| Third-party providers (OAuth, VCS, SMS, push, screenshots) | [§11.8](#118-vcs-and-integrations-all-optional-feature-off-when-unset), `_APP_BROWSER_HOST` | provider accounts and secrets |
| A/B parity with the PHP reference cannot run here | no PHP/Composer/Docker on this machine; `docs/migration-status.md` | a machine with the reference stack |
| The Worker bundle predates the current sources | 224 `src/**/*.rs` newer than `build/index_bg.wasm` | a rebuild on a machine with the Rust toolchain and the PHP config tree |

Nothing in this list can be resolved by editing the repository; they are account
and environment prerequisites.

---

## Appendix A — migration inventory

129 files counted at 2026-11-25 00:28 UTC, `0001`–`0142`, **14** gaps at `0102`,
`0115`–`0117` and `0120`–`0129`, and one duplicate number (`0141`, twice).

Applied locally (99): `0001`–`0099`.
Pending locally (30): `0100_messaging_delivery_metrics.sql`,
`0101_target_sequences.sql`, `0103_record_query_operators.sql`,
`0104_identity_email_ownership.sql`, `0105_avatar_photos.sql`,
`0106_webhooks.sql`, `0107_videos.sql`, `0108_migrations.sql`,
`0109_reviews.sql`, `0110_notifications_usage.sql`, `0111_project_platform.sql`,
`0112_vcs.sql`, `0113_s3.sql`, `0114_console_admin.sql`, `0118_alerts.sql`,
`0119_worker_jobs.sql`, `0130_outbox_autoincrement.sql`,
`0131_relation_integrity.sql`, `0132_record_search_index.sql`,
`0133_record_batch_previous.sql`, `0134_relation_validation.sql`,
`0135_cleanup_indexes.sql`, `0136_storage_upload_envelope.sql`,
`0137_worker_cron.sql`, `0138_worker_schedules.sql`, `0139_project_scoped_ids.sql`,
`0140_compute_deployment_lookup.sql`, `0141_jobs_events.sql`,
`0142_sql_hot_path_indexes.sql`, `0143_account_keys.sql`,
`0144_project_metadata_secrets.sql`, `0145_retention.sql` and `0200_jobs_events.sql`.

The list is a snapshot of a tree that was adding migrations during the refresh;
derive it instead of trusting the prose:

```sh
cd crates/fullboard/worker
ls migrations/*.sql | wc -l
ls migrations/*.sql | sort | tail -1
npx wrangler d1 migrations list PLATFORM --local   # prints the unapplied files
```

`npx wrangler d1 migrations list PLATFORM --local` reports the 30 pending
files above; `wrangler d1 migrations list PLATFORM --remote` must report none
after [§15.5](#155-apply-d1-migrations-before-the-worker-serves-traffic).

## Appendix B — command reference

| Task | Command (cwd `crates/fullboard/worker`) |
|---|---|
| Install tooling | `npm ci` |
| Build | `RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true worker-build --profile worker --out-dir build -- --locked` |
| Dev | `npx wrangler dev --test-scheduled` |
| Trigger cron locally | `curl 'http://127.0.0.1:8787/__scheduled?cron=*+*+*+*+*'` |
| Local migrations | `npx wrangler d1 migrations apply PLATFORM --local --force` |
| Remote migrations | `npx wrangler d1 migrations apply PLATFORM --remote --force` |
| Migration status | `npx wrangler d1 migrations list PLATFORM --remote` |
| Config preflight (runs the build) | `npx wrangler deploy --dry-run --outdir /tmp/fullboard-dry` |
| Config schema only (no build) | see [§14.6](#146-config-only-preflight) |
| Deploy | `npx wrangler deploy` |
| Logs | `npx wrangler tail` |
| Rollback | `npx wrangler rollback <version-id>` |
| Create D1 | `npx wrangler d1 create fullboard-platform` |
| Create R2 | `npx wrangler r2 bucket create fullboard-files` (etc.) |
| Create queue | `npx wrangler queues create fullboard-events` (and `fullboard-events-dlq`) |
| Set secret | `npx wrangler secret put _APP_OPENSSL_KEY_V1` |
| List secrets | `npx wrangler secret list` |
| Provisioning readiness (no credentials) | `crates/fullboard/migration/provision-cloudflare.sh --check` (from the repo root) |
| Provisioning plan (no credentials) | `crates/fullboard/migration/provision-cloudflare.sh --dry-run` |
| Provisioning apply (never run here) | `crates/fullboard/migration/provision-cloudflare.sh --apply --secrets-file <file>` |
| Local D1/R2 backup | `crates/fullboard/migration/backup-local.sh backup <state-dir> <output-dir>` |
| Local operator CLI | `cargo +1.99.1 run --locked --offline -p fullboard-migration -- doctor …` ([`docs/operations.md`](operations.md) Appendix A) |
