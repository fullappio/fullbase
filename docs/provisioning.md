# Provisioning runbook — Rust Worker on Cloudflare

| | |
|---|---|
| Scope | Local provisioning entry point for the Rust Worker in `crates/fullboard/worker` |
| Script | `crates/fullboard/migration/provision-cloudflare.sh` |
| Added by | This document and the script; no Rust, Wrangler config, migration, RFC or existing doc was changed |
| Snapshot | Working tree at 2026-11-25 00:40 UTC, branch `work/migration-rust-cloudflare`, HEAD moved during the session |
| Tooling | Wrangler 4.166.0 (pinned, `crates/fullboard/worker/package.json`), worker-build 0.8.7, Rust 1.99.1 |
| Status | **Never applied. No remote object was created by this work.** This machine has no `CLOUDFLARE_ACCOUNT_ID` and no `CLOUDFLARE_API_TOKEN`; every remote step in [`docs/deployment.md`](deployment.md) §16 still blocks. Only `--check` and `--dry-run` were run (see [§10](#10-verification-performed-for-this-document)). |

The script is the executable form of [`docs/deployment.md`](deployment.md) §15.2–15.6
in a fixed order, with three differences: it validates before it mutates, it
never edits the tracked configuration, and it stops with the exact remaining
edit instead of deploying an unpromoted config.

## 1. What the script does and does not do

| | |
|---|---|
| Creates | D1 database, five R2 buckets, the events queue and its DLQ |
| Applies | all pending D1 migrations, then verifies the `d1_migrations` count |
| Sets | `_APP_OPENSSL_KEY_V1`, `AUTH_EMAIL_FROM`, `_APP_DOMAIN`, `_APP_CONSOLE_URL` as Worker secrets, from a file or an interactive prompt |
| Builds | through the config's `[build]` hook with `wrangler deploy --dry-run` (no upload) |
| Deploys | `wrangler deploy` (re-runs the cached build) |
| Verifies | `d1_migrations` count, `secret list`, `deployments list`, optional HTTP health checks |
| Never does | edit `wrangler.toml`, print a secret value, pass a secret on argv, delete a resource, create DNS records or routes, enable account features, back up D1/R2 |

Resources are created only when the list call says they are absent; a create
that reports "already exists" is treated as success, so re-running `--apply`
is safe at every stage.

## 2. Command matrix

| Command | Credentials | Cloudflare API calls | What it does | Exit |
|---|---|---|---|---|
| `--check` | not required | **none** | Validates the two credentials' presence and shape, the pinned Wrangler, the config (TOML structure + Wrangler schema on a build-free copy), the secret inputs and the promotion state; prints the resources that would be created | `0` ready, `2` blocker |
| `--dry-run` | not required | **none** | Prints the exact ordered commands for every stage, with the promoted resource names and the manual config edits | `0` (plan printed), `2` config/prerequisite error |
| `--apply` | **required** | yes | Runs the stages in [§4](#4-ordering), stopping at the first failure | `0` success, `1` a stage failed or stopped, `2` preflight blocker |

`--secrets-file PATH` is accepted by all three modes: `--check` validates the
file without reading values into output, `--dry-run` prints the upload plan
(`secret bulk` for an existing Worker, `deploy --secrets-file` for a first run),
`--apply` uploads it.

Run Wrangler through the script only; it always uses
`crates/fullboard/worker/node_modules/.bin/wrangler`, compares its version to
`package.json`, and exports `WRANGLER_SEND_METRICS=false` and
`WRANGLER_HIDE_BANNER=true` (the second also suppresses Wrangler's npm update
check, so `--check` stays network-free).

## 3. Prerequisites

`[repo]` — required on the machine that runs the script:

- `bash` 4 or newer (associative arrays, `read -s`).
- `python3` 3.11+ with the standard `tomllib` module (config parse, JSON
  reports). Verified here: 3.12.3.
- Node and the pinned Wrangler: `npm --prefix crates/fullboard/worker ci`.
  `--check` fails if `wrangler --version` differs from the `package.json` pin
  (4.166.0).
- Rust 1.99.1 with `wasm32-unknown-unknown` and `worker-build` 0.8.7 on `PATH`
  — `--apply` runs the config's `[build]` hook, which needs the full repository
  (`crates/fullboard/worker/build.rs` reads PHP config and sources).
- A filesystem with room for the Wasm bundle (about 17.7 MB raw, 5.7 MB gzip).

`[external]` — account-level, cannot be created by the script:

- A Cloudflare API token with edit access to Workers Scripts, D1, R2 and
  Queues (Durable Objects are part of Workers Scripts; Email Sending is
  separate). Confirm the exact permission labels in the dashboard; the script
  checks the account id shape, not the token's scopes.
- A **Workers Paid** plan: the bundle is over the free 3 MiB limit and persisted
  Workers Logs/traces need Paid.
- Email Sending enabled on the zone and a verified `AUTH_EMAIL_FROM` sender, or
  every mail route answers `503 general_smtp_disabled`.
- The `worker_loaders` beta allowlist, or Functions/Sites return 501.
- Optionally Cloudflare for SaaS for `APP_PROXY_ZONE_ID` custom hostnames, and a
  TCP ingress (Spectrum or equivalent) for MQTT over TLS 8883.

Nothing above is required for `--check` or `--dry-run`; both run with no
account access at all.

## 4. Ordering

```text
0. preflight          wrangler whoami (apply only)
1. D1                 d1 list -> create only when absent -> read the id
2. R2                 r2 bucket list -> create FILES/FUNCTIONS/SITES/BUILDS/AVATARS
3. queues             queues list -> create the DLQ, then the events queue
4. config promotion   manual edit of wrangler.toml (the script stops here if needed)
5. D1 migrations      migrations list -> apply --force -> verify the row count
6. secrets            secret list (probe) -> secret bulk (existing Worker) or attach the file to the deploy (first run) -> per-name puts
7. build              deploy --dry-run (runs [build], bundles, no upload)
8. deploy             deploy (cached rebuild, upload, DO migrations; --secrets-file on a first run)
9. verify             deployments list, secret list, HTTP health checks when FULLBOARD_BASE_URL is set
```

Why this order:

- **The DLQ is created first.** `[[queues.consumers]].dead_letter_queue` must
  exist when the consumer is created at deploy time; creating it before the
  main queue keeps an interrupted run safe ([`docs/deployment.md`](deployment.md) §5).
- **Migrations run before the deploy.** The first request (and the first cron
  tick) must never see a missing table; a new database runs all files.
- **Secrets are in place before, or with, the deploy.** The Worker must never
  serve without `_APP_OPENSSL_KEY_V1`: prompted and environment values are set
  before the deploy, and a first-run secrets file rides with the version
  (`deploy --secrets-file`) ([`docs/operations.md`](operations.md) §8).
- **The build runs as a dry-run before the deploy.** It executes the real
  `[build]` hook and esbuild bundling, then stops before upload, so a broken
  build or binding never reaches the account. `wrangler deploy` repeats the
  build; with a warm Cargo cache the second run is a few seconds.

## 5. Two-phase bootstrap (required by the tracked config)

The tracked `wrangler.toml` is a local-development configuration:
`wrangler.toml:36-37` has the placeholder database id
`00000000-0000-0000-0000-000000000000`, and every D1/R2/queue name ends in
`-local` ([`docs/deployment.md`](deployment.md) §1, §13). The script never edits
tracked files, so it:

1. derives the promoted name from each declared name by removing one trailing
   `-local` (`fullboard-files-local` → `fullboard-files`),
2. creates the promoted resources,
3. reads the created D1 id,
4. **stops** and prints the exact edits, because migrations and the deploy must
   resolve the same database and names through the config,
5. resumes on the next `--apply`, which is idempotent.

Name mapping the script applies (also the mapping documented in
[`docs/operations.md`](operations.md) §0):

| Declared | Provisioned |
|---|---|
| `fullboard-platform-local` | `fullboard-platform` |
| `fullboard-files-local` | `fullboard-files` |
| `fullboard-functions-local` | `fullboard-functions` |
| `fullboard-sites-local` | `fullboard-sites` |
| `fullboard-builds-local` | `fullboard-builds` |
| `fullboard-avatars-local` | `fullboard-avatars` |
| `fullboard-events-local` | `fullboard-events` |
| `fullboard-events-dlq-local` | `fullboard-events-dlq` |

The printed edit set is:

```toml
[[d1_databases]]
database_name = "fullboard-platform"
database_id = "<uuid from: wrangler d1 info fullboard-platform --json>"

[[r2_buckets]]
# bucket_name = "fullboard-files" (and functions, sites, builds, avatars)

[[queues.producers]]
queue = "fullboard-events"

[[queues.consumers]]
queue = "fullboard-events"
dead_letter_queue = "fullboard-events-dlq"

routes = [{ pattern = "api.example.com", custom_domain = true }]
```

The route is mandatory: `workers_dev` and `preview_urls` are `false`
(`wrangler.toml:5-6`), so without a route or custom domain the deploy succeeds
and nothing can reach the Worker ([`docs/deployment.md`](deployment.md) B1).

`--apply` refuses to continue after step 3 while the config still has the
placeholder id, a `-local` name, a name that differs from the provisioned one,
or no ingress. This is a stop, not a failure: resources created so far are kept,
and the command prints the remaining edits.

## 6. Usage

`[repo]` — no credentials:

```sh
crates/fullboard/migration/provision-cloudflare.sh --check
crates/fullboard/migration/provision-cloudflare.sh --dry-run
```

`[repo]` — with a secret file (preferred; JSON avoids `$` expansion):

```sh
cat > /secure/fullboard-secrets.json <<'JSON'
{
  "_APP_OPENSSL_KEY_V1": "<48 random bytes, base64>",
  "AUTH_EMAIL_FROM": "noreply@example.com",
  "_APP_DOMAIN": "api.example.com",
  "_APP_CONSOLE_URL": "https://console.example.com"
}
JSON
chmod 600 /secure/fullboard-secrets.json

crates/fullboard/migration/provision-cloudflare.sh --check \
  --secrets-file /secure/fullboard-secrets.json
```

`[remote]` — the first apply (creates resources, then stops for the config edit):

```sh
export CLOUDFLARE_ACCOUNT_ID=...
export CLOUDFLARE_API_TOKEN=...
crates/fullboard/migration/provision-cloudflare.sh --apply \
  --secrets-file /secure/fullboard-secrets.json
```

Edit `wrangler.toml` as printed, then resume:

```sh
crates/fullboard/migration/provision-cloudflare.sh --apply \
  --secrets-file /secure/fullboard-secrets.json
```

For a non-interactive runner, add `FULLBOARD_PROVISION_YES=1` (the confirmation
prompt is skipped; without it, a non-TTY `--apply` refuses to start).

Environment variables:

| Variable | Used for |
|---|---|
| `CLOUDFLARE_ACCOUNT_ID` | Required by `--apply`; 32 hex characters |
| `CLOUDFLARE_API_TOKEN` | Required by `--apply`; never printed |
| `FULLBOARD_AUTH_EMAIL_FROM` | `AUTH_EMAIL_FROM` when it is not in the secrets file |
| `FULLBOARD_DOMAIN` | `_APP_DOMAIN` (host only, no scheme) |
| `FULLBOARD_CONSOLE_URL` | `_APP_CONSOLE_URL` (http/https URL) |
| `FULLBOARD_BASE_URL` | Enables the post-deploy HTTP health checks |
| `FULLBOARD_PROVISION_YES` | `1` skips the interactive `--apply` confirmation |
| `FULLBOARD_WORKER_DIR`, `FULLBOARD_PROVISION_CONFIG`, `FULLBOARD_PROVISION_WRANGLER` | Path overrides; the Wrangler version check still applies |

## 7. Secrets

The script resolves each required value in this order:

1. `--secrets-file` (JSON object or dotenv),
2. the environment for `AUTH_EMAIL_FROM`, `_APP_DOMAIN` and `_APP_CONSOLE_URL`
   (`FULLBOARD_*` above); `_APP_OPENSSL_KEY_V1` has no environment source,
3. an interactive hidden prompt on a TTY.

Values are piped to `wrangler secret put` on **stdin**; the only argument is the
secret name. `wrangler secret bulk` receives the file path, never values. The
script never prints a value and never runs with `xtrace`; do not run it under
`bash -x` while it holds values. `CLOUDFLARE_ACCOUNT_ID` is printed by `--check`
and in the `--apply` header because it is an account identifier, not a
credential. `CLOUDFLARE_API_TOKEN` is never printed, only its length.

On a first run the Worker does not exist yet. `wrangler secret put` creates a
minimal draft Worker (Wrangler 4.166.0), so prompted and environment values work
directly. `wrangler secret bulk` does **not** create a Worker, so when a file is
given and the Worker is missing, the script passes the file to
`wrangler deploy --secrets-file` instead: the first version carries the whole
bundle. The secret names are verified with `secret list` after the deploy in
both cases.

| Name | Stored as | Notes |
|---|---|---|
| `_APP_OPENSSL_KEY_V1` | secret | Mandatory. At least 32 characters; the tracked placeholder is rejected. Never put it in `[vars]`; `--check` fails if `_APP_OPENSSL_KEY_V*` is a plaintext var. Rotation: [`docs/operations.md`](operations.md) §8.2 |
| `AUTH_EMAIL_FROM` | secret | Sender for the Email Sending binding. A non-secret value, stored encrypted because the script does not edit `[vars]`; workers-rs reads vars and secrets identically ([`docs/deployment.md`](deployment.md) §12) |
| `_APP_DOMAIN` | secret | API host only (`api.example.com`); a scheme or path is rejected |
| `_APP_CONSOLE_URL` | secret | `https://...`; drives console redirects and magic links |

If any of the last three is already declared in `[vars]` with a non-empty
value, the script skips it and lets the config own it. `_APP_OPENSSL_KEY_V1` is
never skipped.

File rules:

- **JSON is preferred.** Wrangler's dotenv mode expands `$VAR` and `${VAR}` in
  values, which can corrupt a key; the script warns when it sees a dotenv file.
- `chmod 600`; the script warns when group or other can read the file and does
  not modify its permissions.
- A JSON `null` deletes that secret on upload; the script warns and names the
  keys.
- `_APP_MOCK_OIDC_PRIVATE_JWK` and the three fixture origins are rejected: they
  must never reach a production Worker ([`docs/deployment.md`](deployment.md) §11.10, §12).
- `_APP_ENV=development` is rejected: it enables the mock mutation routes.
- Wrangler accepts at most 100 entries per bulk call.

## 8. Rollback

The script never deletes anything. Roll back by layer:

| Layer | Action | Limits |
|---|---|---|
| Code | `wrangler deployments list`, then `wrangler rollback <version-id> --yes` | Code only; see [`docs/operations.md`](operations.md) §3.6 |
| D1 migrations | Apply a forward fix with a new migration | Wrangler has no down migration; renaming an applied file re-runs it |
| D1 data | `wrangler d1 time-travel restore` (30-day window), then re-apply pending migrations | Whole database, every tenant; not per tenant |
| Secrets | Put the previous value again | No version history in Wrangler; keep the old value in the password manager |
| Resources | Manual, deliberate deletion | Never during an incident; deleting a queue breaks its consumer, and recreating it is manual. The D1 outbox stays the authoritative recovery path |
| DLQ | Inspect, then purge manually | The DLQ is a parking lot, not a replay log; the outbox is authoritative |

If `--apply` stops mid-run: read the failing stage, fix it, and rerun the same
command. Resource creation, migration apply, secret puts and deploy are all
idempotent. Resources and migrations applied before the stop are **not**
rolled back by the script.

## 9. External blockers on this machine

| Blocker | Effect |
|---|---|
| No `CLOUDFLARE_ACCOUNT_ID` / `CLOUDFLARE_API_TOKEN` | `--apply` cannot run; `--check` reports two blockers. `wrangler whoami` was not called |
| No remote resources, and none created | The first `--apply` would create them; nothing exists today and this work created nothing |
| Workers Paid not confirmed | The ~5.76 MiB gzip bundle and persisted logs need it |
| Email Sending / verified sender | Mail routes stay 503 until configured outside the script |
| `worker_loaders` beta allowlist | Functions and Sites return 501 until granted |
| No console build or host | `_APP_CONSOLE_URL` can be set, but no console UI is served |
| No MQTT TCP ingress | Only WebSocket MQTT (`/v1/mqtt`) works through the fetch route |
| Worker bundle older than the sources | The script's build step would rebuild it; the tracked `build/index_bg.wasm` is from 2026-11-24 20:49 |

None of these can be fixed by editing the repository; they are account and
environment prerequisites ([`docs/deployment.md`](deployment.md) §16).

## 10. Verification performed for this document

The commands below were re-run at 2026-11-25 00:40 UTC against the current tree.
`--apply` was **not** run: it has never been run, and no Cloudflare object was
created by this work.

| Check | Command | Result |
|---|---|---|
| Syntax | `bash -n crates/fullboard/migration/provision-cloudflare.sh` | exit 0 (recorded when the script was added; not re-run here) |
| Lint | `shellcheck -S warning crates/fullboard/migration/provision-cloudflare.sh` | exit 0, no findings (recorded when the script was added) |
| Readiness, tracked config | `provision-cloudflare.sh --check` | **exit 2**; 2 credential blockers (`CLOUDFLARE_ACCOUNT_ID`, `CLOUDFLARE_API_TOKEN`) + 3 post-resource blockers (placeholder D1 id, no ingress, 8/8 names `-local`); 14 bindings from the Wrangler schema check |
| Migration count seen by `--check` | `--check` | **130 files** at 00:40 UTC (126 at 23:58 UTC in the same session; the tree is adding migrations) |
| Credentials without an API call | `--check` with a shape-valid but fake account id and token | only the 3 post-resource blockers remained: no auth error, so no API call was made (recorded in the previous revision) |
| Ready state | `--check` against a promoted copy of the config in `/tmp` with a fake token and a test secrets file | exit 0, `result: ready for --apply` (recorded in the previous revision) |
| Plan | `provision-cloudflare.sh --dry-run` | **exit 0**; **25** ordered commands printed on the tracked config (23 with `--secrets-file`; the count varies with the secret sources) |
| Secret handling | `--check --secrets-file` with unique marker values, then `grep` for each marker | no marker appears in the output (recorded in the previous revision) |

`--apply` was **not** run, per the task's instruction and because no credentials
exist. The fail-closed path is the first branch of `apply_preflight`: the
credential blockers are collected before `whoami` and before any `wr` call, and
the script exits 2. That is the behaviour observed today.

Rows marked "recorded in the previous revision" were not re-executed for this
refresh; treat them as claims from the earlier run, not fresh evidence.

## 11. Limits

- **Top-level configuration only.** If `wrangler.toml` contains an `[env.*]`
  section, `--check` fails closed instead of guessing Wrangler's inheritance
  rules for names, bindings and secret targets. Promote the top-level values
  ([`docs/deployment.md`](deployment.md) §15.3) or run the equivalent commands
  from §15 manually.
- **Name promotion is a suffix rule.** It removes one trailing `-local`. A
  different convention needs a script change; the full promoted name is always
  printed for review.
- **Existence detection is best-effort.** R2 and queue listings are parsed as
  text. If a listing format changes, the create call is still attempted and an
  "already exists" answer is accepted; a pre-existing resource with a different
  configuration is not detected.
- **No backup.** The script does not export D1 or copy R2 before migrating; take
  the backup in [`docs/operations.md`](operations.md) §3.2 first on a live
  database.
- **No scope validation.** `wrangler whoami` proves the token works, not that it
  has every permission; a missing scope fails at the specific command.
- **Ingress is never created.** Routes, custom domains and DNS stay manual.
- **Build runs twice** (dry-run, then deploy). The second run is a cached
  rebuild; it is intentional so a build failure happens before upload.
- **First-run secret handling.** `secret put` creates a minimal draft Worker
  version when the Worker does not exist; the deploy replaces it. A secrets file
  on a first run is attached to the deploy (`--secrets-file`), because
  `secret bulk` requires an existing Worker.
- **Health checks are opt-in** through `FULLBOARD_BASE_URL`; without it only the
  deployment list, migration count and secret list are verified.
- **Migration count is computed at run time.** The script compares the remote
  `d1_migrations` count to the directory, never to a hardcoded number. The
  directory moved from 126 to 130 files during this session; `--check` prints the
  current count. If the directory contains two files with the same number (it had
  two `0141` files at 00:28 UTC), the count and the highest number disagree:
  resolve the duplicate before applying anything to a real database.

## 12. References

- [`docs/deployment.md`](deployment.md) — configuration audit, bindings, blockers, §15 production workflow
- [`docs/operations.md`](operations.md) — health signals, D1/R2 backup and restore, queue replay, secret rotation, local operator CLI
- [`docs/observability.md`](observability.md) — logs, traces and queue retry/DLQ settings
- [`docs/backup-drill.md`](backup-drill.md) — executed local D1/R2 backup/restore drill and what it does not cover
- `crates/fullboard/worker/wrangler.toml` — the single source of truth for names and bindings
- `crates/fullboard/migration/backup-local.sh` — local D1/R2 backup harness used by the proof suite