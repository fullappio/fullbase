# Worker deployment configuration audit

Read-only validation of the Cloudflare Worker deployment configuration in
`crates/fullboard/worker`. This audit adds one document; it does not compile the
Worker, does not contact Cloudflare, and does not edit Rust sources, Cargo files,
migrations, RFCs or existing documentation.

| | |
|---|---|
| Audited on | 2026-11-25 |
| Branch | `work/migration-rust-cloudflare` |
| HEAD at audit | `b836f9f5c6` (other agents were editing the tree during the audit; line numbers are a snapshot) |
| Worker config | `crates/fullboard/worker/wrangler.toml` (96 lines) |
| Worker entry | `crates/fullboard/worker/entry.mjs` (24 lines) |
| Runtime catalog | `crates/fullboard/runtime_catalog.jsonl` (102 lines) — **not** `crates/fullboard/worker/runtime_catalog.jsonl`, which does not exist |
| Tools | Wrangler 4.166.0 (`package.json` pin), worker-build 0.8.7, Rust 1.99.1 with `wasm32-unknown-unknown`, Python 3.12.3 |
| Verification | `tomllib` parse, `node --check`, `bash -n`, Wrangler schema check on a build-free copy, full bundling dry-run against the existing `build/` artifacts, runtime-contract comparison, migration inventory |
| Not run | `cargo`, `worker-build`, any `wrangler deploy --dry-run` that executes `[build]`, and any remote command |

## 1. Verdict

The tracked configuration is **schema-valid and consistent with the code**. The
build-free dry-run reports 14 bindings and the full (non-compiling) bundle
dry-run reports the same 14, with `AppwriteApi`, `RuntimeGateway`, `Realtime`,
`MqttBroker` and the default export all present in the uploaded bundle.

No binding, name, type, queue, Durable Object migration-tag or compatibility-flag
defect was found. **No change to `wrangler.toml`, `entry.mjs` or
`runtime_catalog.jsonl` was required**, so none was made: the task allows only
real defects to be fixed, and every remaining gap is either an account resource,
a secret, a Rust-side constant or a migration filename.

The file remains a **local-development configuration**: eight declared resource
names end in `-local`, the D1 id is the all-zero placeholder, there is no
ingress, and no secret is declared. Those are provisioning steps, not schema errors.

## 2. Binding matrix

| Binding | Type | Config line | Source reference (Rust/JS) | Status |
|---|---|---|---|---|
| `PLATFORM` | D1 database | `wrangler.toml:34-38` | 187 literal `env.d1("PLATFORM")` call sites; first at `src/health.rs:132`, `src/events.rs`, `src/lib.rs` | **OK** — name and type match; `migrations_dir = "migrations"` resolves to the tracked directory |
| `FILES` | R2 bucket | `wrangler.toml:40-42` | `src/storage/files/delivery.rs:48`, `src/s3.rs:463,684,1084,1440`, `src/project/compute/uploads.rs:162`, `src/migrations/transfer.rs:882,1551`, `src/compute_builds/output.rs` | **OK** — primary object store and avatar fallback |
| `FUNCTIONS` | R2 bucket | `wrangler.toml:44-46` | `src/project/function_executions/jobs.rs:82,345`, `src/workers/schedules.rs:321` | **OK** |
| `SITES` | R2 bucket | `wrangler.toml:48-50` | `src/static_sites/delivery.rs:57`, `src/compute_builds/artifacts.rs:202` | **OK** |
| `BUILDS` | R2 bucket | `wrangler.toml:52-54` | `src/compute_builds/artifacts.rs:252`, `src/compute_runtime.rs:277` | **OK** |
| `AVATARS` | R2 bucket | `wrangler.toml:56-58` | `src/avatars/photo.rs:539` (`AVATARS`, falls back to `FILES`) | **OK** — not probed by `/v1/health/storage` (`src/health.rs:44` lists four buckets only) |
| `COMPUTE_LOADER` | Worker Loader (Dynamic Workers, beta) | `wrangler.toml:60-61` | `src/compute_runtime.rs:414` (`Reflect::get`), `src/compute_runtime.rs:303` (gateway) | **OK (beta)** — account allowlist required; missing binding now returns 503, not a deploy error |
| `AUTH_EMAIL` | Send Email | `wrangler.toml:66-67` | `src/email.rs:31`, `src/project/smtp.rs:481` (both `Reflect::get`) | **OK (unrestricted)** — `AUTH_EMAIL_FROM` must be set or mail paths stay closed |
| `EVENTS` | Queue producer | `wrangler.toml:69-71` | `src/events.rs:296,308,312,336,346,375` | **OK** — producer queue and consumer queue are the same name |
| `EVENTS` | Queue consumer | `wrangler.toml:73-80` | `src/events.rs:466-467` (`#[event(queue)]`) | **OK** — `max_batch_size=20`, `max_batch_timeout=5`, `max_retries=5`, DLQ `fullboard-events-dlq-local` |
| `REALTIME` | Durable Object | `wrangler.toml:82-84`; migration `:86-88` | `src/realtime.rs:36,237,247`; re-exported at `src/lib.rs:72` | **OK** — class `Realtime`, tag `realtime-v1`, `new_sqlite_classes` |
| `MQTT` | Durable Object | `wrangler.toml:90-92`; migration `:94-96` | `src/mqtt.rs:32,91`; re-exported at `src/lib.rs:71` | **OK** — class `MqttBroker`, tag `mqtt-v1`, `new_sqlite_classes` |
| `cron` | Trigger | `wrangler.toml:63-64` | `src/events.rs:62` (`#[event(scheduled)]`) | **OK** — `* * * * *` |
| `APP_LOCALE`, `APP_STORAGE_ANTIVIRUS`, `APP_STORAGE_SIGNATURE` | Variables | `wrangler.toml:11-14` | `src/locale.rs`, `src/storage/files/upload.rs:74`, `src/storage/files/multipart.rs:409` | **OK** — values `"en"`, `"disabled"`, `"local"` match the read sites |
| `APPWRITE_RUNTIME_GATEWAY` | Derived JS env property (not a Wrangler binding) | none; `entry.mjs:9-12` | `src/compute_runtime.rs:303-305` | **OK** — injected by the `entry.mjs` wrapper; must not be removed |

### 2.1 Accessors never used

The code reads only `env.var`, `env.secret`, `env.d1`, `env.bucket`,
`env.queue` and `env.durable_object` (plus `Reflect::get` for `AUTH_EMAIL`,
`COMPUTE_LOADER` and `APPWRITE_RUNTIME_GATEWAY`). There is **no** `env.kv`,
`env.service`, `env.ai`, `env.analytics_engine`, `env.hyperdrive`,
`env.rate_limiter`, `env.secret_store` or `env.fetcher` call, so no KV, service
binding, AI or Hyperdrive entry is missing.

Two bucket reads are dynamic and resolve to declared bindings:

- `src/health.rs:185` receives `"FILES"`, `"FUNCTIONS"`, `"SITES"`, `"BUILDS"` from `BUCKETS`.
- `src/compute_builds/objects.rs:73` receives the binding already selected by the caller (`FILES`, `FUNCTIONS`, `SITES` or `BUILDS`).

### 2.2 Queue and DLQ consistency

| Check | Value | Result |
|---|---|---|
| Producer binding | `EVENTS` → `fullboard-events-local` | OK |
| Consumer queue | `fullboard-events-local` | Same queue as the producer; OK |
| Dead-letter queue | `fullboard-events-dlq-local` | Distinct from the source queue; OK |
| DLQ declared as producer/consumer | No | Expected: a DLQ is a destination only |
| Retry policy | `max_retries = 5`, `max_batch_size = 20`, `max_batch_timeout = 5` | Within Cloudflare limits (`max_retries` ≤ 100, batch ≤ 100, timeout ≤ 60 s) |
| Handler | `#[event(queue)] consume` at `src/events.rs:466` | OK |

No queue consumer/DLQ name mismatch. The D1 outbox and the cron recovery remain
the authoritative recovery path; the DLQ is a parking lot by design.

### 2.3 Durable Object migrations

| Class | Binding | Migration tag | Storage | Exported in bundle |
|---|---|---|---|---|
| `Realtime` | `REALTIME` | `realtime-v1` | `new_sqlite_classes` | Yes (`export { Realtime }`) |
| `MqttBroker` | `MQTT` | `mqtt-v1` | `new_sqlite_classes` | Yes (`export { MqttBroker }`) |

Both tags are new classes, so the first deploy sends both migration steps with
`new_tag = "mqtt-v1"`; Wrangler builds that payload from the whole `migrations`
array when the remote script has no `migration_tag`, so neither class is
orphaned. The class names match the generated bundle exports and the
`entry.mjs` re-exports. Tags are append-only: do not rename them in place.

### 2.4 Compatibility date and flags

| Item | Value | Result |
|---|---|---|
| `compatibility_date` | `2026-11-19` | Accepted by Wrangler 4.166.0 and by the runtime |
| `compatibility_flags` | `["enable_ctx_exports"]` | Required for `ctx.exports` on older dates; on `2026-11-19` the API is on by default, so the flag is redundant but harmless |
| `nodejs_compat` | absent | Correct: the built bundle contains no `node:` import; the Rust/whatwg code uses Web APIs only |
| Child-worker date | hard-coded `"2026-11-19"` in `src/compute_runtime.rs` | Matches the host date today, but it is a duplicated constant: moving `wrangler.toml` alone makes Dynamic Workers load with a different date |
| Child-worker flags | `nodejs_compat` only when the bundle asks for it, `python_workers` for Python | Per-bundle; the host does not set them |

## 3. Variables and secrets

Only three variables are declared. The code reads many more, but almost every
read has a default or a feature-off path, which is why a missing production
variable downgrades a feature instead of failing the deploy.

### 3.1 Required production secrets (external to this config)

Set with `wrangler secret put` / `wrangler secret bulk`, never in `[vars]`:

| Secret | Required by | Effect when missing |
|---|---|---|
| `_APP_OPENSSL_KEY_V1` | `src/auth_secrets.rs`, `src/jwt.rs`, `src/storage/files/encryption.rs` | Auth, API keys, sealed values and object encryption fail |
| `AUTH_EMAIL_FROM` | `src/email.rs:11`, `src/project/smtp.rs:416` | Every mail path answers 503 / skips delivery |
| `_APP_DOMAIN` | `src/origin.rs`, `src/compute_runtime/metadata.rs` | Browser origins fall back to loopback; runtime API origin becomes `https://localhost` |
| `_APP_CONSOLE_URL` | `src/console/redirects.rs`, `src/origin.rs` | Console redirects and magic links fall back to `http://localhost` |

The 4.166.0 `[secrets] required` property was evaluated and **not** added: when
the property is present, Wrangler loads **only** the listed names from
`.dev.vars`/`.env` and excludes every other key. Listing only the four mandatory
names would silently hide the optional integration secrets used by local proofs
(VCS, OAuth2 mock, proxy fixture, notifications), while listing everything would
make a production deploy require optional credentials. The provisioning script
already enforces the four mandatory values.

Optional secrets are read through `env.secret` and are feature-off when absent:
`APP_PROXY_API_TOKEN` (`src/project/proxy/edge.rs:77`), the `_APP_VCS_*`
credentials (`src/vcs.rs:225-228`), `_APP_REVIEWS_SECRET`,
`_APP_NOTIFICATIONS_TRACKING_SECRET` and `_APP_PWNED_PASSWORDS_DSN`. Keep
`_APP_MOCK_OIDC_PRIVATE_JWK` and the three `*_FIXTURE_ORIGIN` variables unset in
a deployed Worker; they exist only for local proof runs.

### 3.2 Variables that matter at deploy time

| Name | Where | Present in config | Note |
|---|---|---|---|
| `APP_LOCALE` | `src/locale.rs` | Yes (`"en"`) | `/v1/locale` fails without it |
| `APP_STORAGE_ANTIVIRUS` | `src/storage/files/upload.rs:74` | Yes (`"disabled"`) | Keep until a scanner exists |
| `APP_STORAGE_SIGNATURE` | `src/storage/files/multipart.rs:409` | Yes (`"local"`) | Keep: multipart needs the locally computed whole-object signature |
| `APP_ENV` | `src/webhooks/url.rs:16` | **No** | Defaults to production-like webhook URL rules; set `production` explicitly on a real deployment |
| `_APP_ENV` | `src/mock.rs` | **No** | Must not be `development` in production; it enables mock mutation routes |
| `_APP_OPENSSL_KEY_CURRENT` / `_APP_OPENSSL_KEY_OLDEST` | `src/account/tokens.rs`, `src/jwt.rs` | **No** | Default `1`; bump only during key rotation |
| `_APP_DOMAIN`, `_APP_CONSOLE_URL` | origin/CORS/console | **No** | Uploaded as secrets by the provisioning script |

`APP_ENV` was not added to the tracked top-level `[vars]` because the top-level
section is the local-development configuration; setting it to `production`
locally would change webhook URL rules for every local proof. A future
`[env.production]` section is the correct place for it.

## 4. Runtime catalog validation

The task names `crates/fullboard/worker/runtime_catalog.jsonl`; that path does
not exist. The catalog actually read by the Worker is
`crates/fullboard/runtime_catalog.jsonl`:

- `src/runtimes.rs:27` includes `../../runtime_catalog.jsonl` from `src/` →
  `crates/fullboard/runtime_catalog.jsonl`.
- `src/compute_runtime/catalog.rs:22` includes `../../../runtime_catalog.jsonl`
  from `src/compute_runtime/` → the same file.
- `build/compute.rs:73` reads the same file to build the framework catalog.
- `src/compute_catalog.rs` is the deployment-selection layer (resource →
  deployment resolution) and does not read the runtime catalog; the two runtime
  consumers are `src/runtimes.rs` and `src/compute_runtime/catalog.rs`.

Checks:

| Check | Result |
|---|---|
| JSONL parses, no blank lines | 102 records, 0 errors |
| Required fields `$id`, `key`, `name`, `version`, `base`, `image`, `logo`, `supports` | Present and non-empty in all 102 |
| `$id == key + "-" + version` | 102/102 |
| Duplicate ids / duplicate `key`+`version` | None |
| Every runtime supports `x86` (the default `APP_RUNTIME_ARCH`) | 102/102 |
| Image names use `openruntimes/...` | 102/102 |
| Compares with the generated v5 contract export | 102 v5 records, 0 missing, 0 extra, 0 name/version/base/image/supports mismatches (`target/migration/runtime-contracts.jsonl`, generated and git-ignored) |
| Families present | 17: node 11, php 5, ruby 6, python 8, python-ml 3, deno 9, dart 15, dotnet 4, java 7, swift 5, kotlin 5, cpp 2, bun 5, go 5, rust 2, static 1, flutter 9 |
| Families used by `app/config/frameworks.php` (`BUN`, `DENO`, `FLUTTER`, `NODE`) | All present |
| Framework `buildRuntime` values (`flutter-3.35`, `flutter-3.44`, `node-22`) | All present |
| Runtime ids referenced by `migration/scenarios/*.json` and fixtures | All present (e.g. `node-24`, `rust-1.99`) |

**Entrypoints.** The catalog intentionally has no entrypoint field. The
reference `Runtimes` model exposes a historical `startCommand`, but the Worker's
`/v1/functions/runtimes` model drops it (`src/runtimes.rs:9-25`), and execution
does not use it: a Function/Site deployment carries its own `entrypoint` in D1
(`src/project/compute/uploads.rs`), and `compute_runtime` loads the bundle's
`mainModule` (`src/compute_runtime.rs:405-407`). Node runtimes are bundled from
the deployment entrypoint (`src/compute_builds/artifacts.rs:223-228`); site
runtimes always load `worker.json`. There is therefore no runtime-name/version/
entrypoint mismatch to fix.

## 5. Migrations

| Item | Value |
|---|---|
| Directory | `crates/fullboard/worker/migrations`, declared by `migrations_dir = "migrations"` |
| Files at audit | **129** `.sql` files, `0001_platform.sql` … `0142_sql_hot_path_indexes.sql` |
| Numbering gaps | `0102`, `0115`–`0117`, `0120`–`0129` (authoring gaps; Wrangler tracks full filename, so harmless) |
| Duplicate prefix | **`0141_project_metadata_secrets.sql` and `0141_retention.sql` both use `0141`** |
| Local D1 state | **0 applied** in `crates/fullboard/worker/.wrangler/state/v3/d1/…`; `wrangler d1 migrations list PLATFORM --local` lists all 129 as pending |
| Wrangler handling of the duplicate | Both files are listed in lexicographic order (`0141_project_metadata_secrets.sql` then `0141_retention.sql`) without error |

The two `0141` files are independent (the first creates a backfill table, view
and triggers; the second adds indexes), so alphabetical order is safe today. It
still violates the one-number-per-change convention and makes docs/inventories
ambiguous. **Not renamed here** because migrations are outside this task's edit
scope. Recommended owner action: renumber `0141_retention.sql` to `0143` (after
`0142`), then re-check any remote `d1_migrations` rows before applying.

The empty local D1 state is an environment fact, not a config defect: a fresh
`wrangler dev` or proof run will fail until
`wrangler d1 migrations apply PLATFORM --local` is run.

## 6. Defects found and fixes applied

### 6.1 Fixed

**None.** No real defect was found in `wrangler.toml`, `entry.mjs` or
`runtime_catalog.jsonl`. Speculative edits (adding a production section,
`[secrets] required`, queue retry tuning, `nodejs_compat`, placement) were
rejected because each changes behaviour without a proven failure and several
would break the documented provisioning workflow.

### 6.2 Deliberately not changed

| Item | Why |
|---|---|
| No `[env.production]` section | `crates/fullboard/migration/provision-cloudflare.sh:460-461` fails closed when any `[env.*]` exists and resolves only top-level resources; `rfc/migration-rust-cloudflare.md:11` states the config remains local. Adding one now would break `--check` before the first provisioned resource exists. Section 7 gives the template to add once the resources and the real D1 id exist. |
| `-local` resource names and the all-zero D1 id | The provisioning script derives the production names by stripping one `-local` and prints the exact edits (`docs/provisioning.md` §5). Inventing ids or renaming now would desynchronise the script, the docs and the local emulator state. |
| No ingress (`routes`/`custom_domains`) | The API hostname is unknown; the provisioning runbook requires a reviewed route. |
| No secret values | Secrets are uploaded by `wrangler secret put` / `--secrets-file`; none may live in the tracked file. |
| `[[send_email]]` left unrestricted | Auth mail must reach arbitrary recipients; restricting it would break recovery and verification. It is an abuse/deliverability review item, not a config error. |
| `nodejs_compat` not added | The built bundle has no `node:` import; the flag would only widen the surface. |
| Worker Loader / AVATARS not added to health probes | Code scope, not config. |

### 6.3 Out-of-scope findings (reported, not fixed)

| # | Finding | Severity | Owner |
|---|---|---|---|
| 1 | Duplicate migration number `0141` (two files) | Hygiene / inventory | Migration owner |
| 2 | Local D1 has 0 of 129 migrations applied | Local readiness | Local environment owner |
| 3 | Child-worker compatibility date duplicated in `src/compute_runtime.rs` | Correctness maintenance | Rust owner |
| 4 | No production ingress | Deploy blocker | Infrastructure |
| 5 | Local resource names + placeholder D1 id | Deploy blocker | Provisioning operator |
| 6 | `APP_ENV` not set in a production context | Correctness | Production config owner |
| 7 | `docs/deployment.md` still says 126 migrations / last `0140` | Documentation | Docs owner (another agent was editing it during this audit) |
| 8 | `entry.mjs` is not exercised by the local proofs (they load `build/index.js` directly) | Test coverage | Harness owner |

## 7. Future production section (template, not tracked)

If the team later chooses environments over top-level promotion, the section
must repeat every **non-inheritable** key. `[build]` and `[[migrations]]` stay
top-level; `[observability]` is inherited. The queue blocks, D1, R2, DO
bindings, `worker_loaders`, `send_email`, `[vars]` and `[secrets]` are not
inherited and must be duplicated with production names. The D1 id remains a
placeholder until `wrangler d1 info fullboard-platform --json` returns it.

```toml
# Example only — deliberately absent from the tracked config.
[env.production]
name = "fullboard"
# routes = [{ pattern = "api.example.com", custom_domain = true }]

[env.production.vars]
APP_LOCALE = "en"
APP_ENV = "production"
APP_STORAGE_ANTIVIRUS = "disabled"
APP_STORAGE_SIGNATURE = "local"

[[env.production.d1_databases]]
binding = "PLATFORM"
database_name = "fullboard-platform"
database_id = "<uuid from: wrangler d1 info fullboard-platform --json>"
migrations_dir = "migrations"

# ... five [[env.production.r2_buckets]] entries (files, functions, sites,
#     builds, avatars), duplicated for the same reason ...

[[env.production.worker_loaders]]
binding = "COMPUTE_LOADER"

[[env.production.send_email]]
name = "AUTH_EMAIL"

[[env.production.queues.producers]]
binding = "EVENTS"
queue = "fullboard-events"

[[env.production.queues.consumers]]
queue = "fullboard-events"
max_batch_size = 20
max_batch_timeout = 5
max_retries = 5
dead_letter_queue = "fullboard-events-dlq"

[[env.production.durable_objects.bindings]]
name = "REALTIME"
class_name = "Realtime"

[[env.production.durable_objects.bindings]]
name = "MQTT"
class_name = "MqttBroker"

[env.production.secrets]
# Optional. Add only when `.dev.vars.production` is the only local source:
# the property filters every unlisted key out of local dev for this environment.
required = ["_APP_OPENSSL_KEY_V1", "AUTH_EMAIL_FROM", "_APP_DOMAIN", "_APP_CONSOLE_URL"]
```

Before adopting this template, confirm that
`provision-cloudflare.sh --check` is updated to resolve the selected environment
(today it refuses any `[env.*]`). Otherwise keep the top-level promotion path
printed by the script. The `[env.production.secrets]` block is shown because it
is scoped to the production environment; it is not equivalent to adding
top-level `[secrets]`, which would filter the local `.dev.vars` used by the
proof suite (section 3.1).

## 8. Exact validation commands

```sh
# TOML syntax and shape
python3 -c 'import tomllib; d=tomllib.load(open("crates/fullboard/worker/wrangler.toml","rb")); print(d["name"], d["main"], len(d["r2_buckets"]), len(d["durable_objects"]["bindings"]))'

# Entry module syntax
node --check crates/fullboard/worker/entry.mjs

# Provisioning script syntax (not modified; read for the top-level contract)
bash -n crates/fullboard/migration/provision-cloudflare.sh
```

Build-free Wrangler schema check (this is what was run; no build, no upload, no
account call):

```sh
cd crates/fullboard/worker
W=/tmp/fullboard-config-check; rm -rf "$W"; mkdir -p "$W"
sed '/^\[build\]/,/^$/d' wrangler.toml > "$W/wrangler.toml"
ln -s "$PWD/entry.mjs" "$PWD/build" "$PWD/migrations" "$PWD/node_modules" "$W/"
(cd "$W" && ./node_modules/.bin/wrangler deploy --dry-run --no-bundle --outdir "$W/out")
# → 14 bindings, "--dry-run: exiting now."
```

The exact production command, **not run here** because it executes `[build]`:

```sh
cd crates/fullboard/worker
RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
  ./node_modules/.bin/wrangler deploy --dry-run \
  --outdir /tmp/fullboard-deploy-dry-run
```

A full-bundle dry-run was also run on a `[build]`-free copy using the existing
`build/index.js` and `build/index_bg.wasm` (no compilation):

```sh
(cd "$W" && ./node_modules/.bin/wrangler deploy --dry-run --outdir "$W/out")
# → Total Upload: 17335.25 KiB / gzip: 5635.20 KiB
# → same 14 bindings; bundle exports AppwriteApi, RuntimeGateway, MqttBroker,
#   Realtime and the default entrypoint.
```

This run proves the configuration and the current `build/` artifacts bundle
together; it does **not** prove that the current Rust sources compile, because
`build/` predates the latest source edits (see `docs/deployment.md` §13, F15).

Local migration inventory:

```sh
cd crates/fullboard/worker
CI=1 ./node_modules/.bin/wrangler d1 migrations list PLATFORM --local
```

### 8.1 Results

| Check | Result |
|---|---|
| `tomllib` | Pass — `fullboard`, `entry.mjs`, 1 D1, 5 R2, 1 loader, 1 send-email, 1 producer, 1 consumer, 2 DO, tags `realtime-v1`/`mqtt-v1` |
| `node --check entry.mjs` | Pass |
| `bash -n provision-cloudflare.sh` | Pass |
| Build-free schema dry-run | Pass — 14 bindings, no config error |
| Full-bundle dry-run (existing artifacts) | Pass — 17,335.25 KiB / 5,635.20 KiB gzip, 14 bindings, expected exports |
| `wrangler d1 migrations list --local` | Both `0141` files listed; no error; 129 pending |
| Runtime catalog | Pass — 102/102 consistent; no missing/extra/mismatched record |

## 9. Remaining external blockers

| # | Blocker | Unblocks with |
|---|---|---|
| 1 | No Cloudflare credentials (`CLOUDFLARE_ACCOUNT_ID`, `CLOUDFLARE_API_TOKEN` unset) | `wrangler login` or an API token |
| 2 | No remote resources: D1 `fullboard-platform`, R2 `fullboard-{files,functions,sites,builds,avatars}`, queue `fullboard-events` and DLQ `fullboard-events-dlq` do not exist | `provision-cloudflare.sh --apply` (never run) |
| 3 | D1 `database_id` is the all-zero placeholder | `wrangler d1 info fullboard-platform --json`, then the config edit printed by the script |
| 4 | No ingress (`workers_dev`, `preview_urls` false; no route) | A reviewed `routes`/`custom_domains` entry |
| 5 | Four mandatory secrets are not set | `wrangler secret put` or `--secrets-file` |
| 6 | Workers Paid plan | The bundle is ~5.6 MiB gzip (over the 3 MiB free limit); persisted logs/traces are Paid |
| 7 | Dynamic Workers / `worker_loaders` beta allowlist | Account allowlist from Cloudflare |
| 8 | Email Sending enabled on the zone + verified `AUTH_EMAIL_FROM` | Cloudflare Email Service setup |
| 9 | MQTT over TLS 8883 has no TCP ingress | Spectrum or equivalent |
| 10 | Console UI not hosted by this Worker | Build and host `apps/console`, set `_APP_CONSOLE_URL` |
| 11 | Local D1 has 0/129 migrations applied | `wrangler d1 migrations apply PLATFORM --local` |
| 12 | Duplicate migration `0141` | Renumber one file on a branch that does not collide with the concurrent migration work |

No remote command was run for this audit. The configuration cannot be proven to
deploy until blockers 1–5 are resolved.