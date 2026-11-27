# Disaster recovery — Rust Worker on Cloudflare

| | |
|---|---|
| Scope | The Rust/Cloudflare target in `crates/fullboard/worker` (D1 `PLATFORM`, five R2 buckets, `EVENTS` queue, `REALTIME`/`MQTT` Durable Objects, cron) and the local recovery harness in `crates/fullboard/migration` |
| Branch | `work/migration-rust-cloudflare` |
| Snapshot | 2026-11-25; tree under active edit, commits landed concurrently during the work. Counts are point-in-time; re-count the migration directory and re-run the campaign inventory before quoting a number |
| Status | **Target-state runbook.** The tracked configuration is local-only: placeholder D1 id, `-local` resource names, no route, no remote state. Every `[remote]` command is a template to run after provisioning. No production RTO has been measured. |
| Related | [`docs/operations.md`](operations.md), [`docs/backup-restore.md`](backup-restore.md), [`docs/backup-drill.md`](backup-drill.md), [`docs/retention.md`](retention.md), [`docs/deployment.md`](deployment.md), [`docs/provisioning.md`](provisioning.md) |

This runbook covers the recovery objectives, the D1 and R2 backup/restore
procedures, migration rollback limits, queue and DLQ recovery, secret rotation,
a regional or account-level outage, and the limits of rolling back to the PHP
reference. It distinguishes **measured** numbers from **targets**.

## 0. Command conventions

- `[repo]` — runnable from the repository with no Cloudflare credential.
- `[remote]` — needs a Cloudflare token, account id and provisioned resources.
  Treat as external; the commands were not executed for this document.
- `[external]` — needs a third-party system (S3 client, password manager,
  pager, DNS/edge control).

The tracked names are local; the promoted names remove one trailing `-local`:

| Tracked | Promoted |
|---|---|
| `fullboard-platform-local` | `fullboard-platform` |
| `fullboard-events-local` | `fullboard-events` |
| `fullboard-events-dlq-local` | `fullboard-events-dlq` |
| `fullboard-files-local` | `fullboard-files` |
| `fullboard-functions-local` | `fullboard-functions` |
| `fullboard-sites-local` | `fullboard-sites` |
| `fullboard-builds-local` | `fullboard-builds` |
| `fullboard-avatars-local` | `fullboard-avatars` |

Bindings are stable: `PLATFORM`, `FILES`, `FUNCTIONS`, `SITES`, `BUILDS`,
`AVATARS`, `COMPUTE_LOADER`, `AUTH_EMAIL`, `EVENTS`, `REALTIME`, `MQTT`. Use the
binding where Wrangler accepts it and the resource name where it does not.

Run Wrangler from the Worker directory so it finds `wrangler.toml`,
`migrations/` and the local state:

```sh
cd crates/fullboard/worker
```

## 1. Failure domains

| Plane | What it holds | Durable? | Recovery position |
|---|---|---|---|
| D1 `PLATFORM` | Every tenant row, users, teams, records, sessions, outbox, ledgers, list cache, usage, worker-job ledger | Yes | D1 export + Time Travel. Single database for all projects. |
| R2 `FILES` | Storage and S3 objects, migration exports, compute source, video artifacts, avatar fallback | Yes | External S3-compatible copy that preserves custom metadata |
| R2 `FUNCTIONS` | Function execution inputs | Yes | External copy |
| R2 `SITES` | Static site assets and outputs | Yes | External copy |
| R2 `BUILDS` | Build artifacts and immutable Worker bundles | Yes | External copy |
| R2 `AVATARS` | Avatar photos; falls back to `FILES` | Yes | External copy |
| `EVENTS` queue | Wake-up messages only | No | D1 outbox and cron recovery |
| `REALTIME` DO | Socket, subscription and alarm state | Ephemeral | Clients reconnect; no export |
| `MQTT` DO | Socket/filter state; 16 code-derived shards | Ephemeral | Clients reconnect; cursors and leases are in D1 |
| Cron | One tick per minute drives maintenance and recovery | Reconstructed | `platform_worker_jobs` shows gated tasks; `wrangler tail` shows the rest |
| `_APP_OPENSSL_KEY_V1` | JWT signing, sealed auth secrets, project keys, webhook secrets, storage encryption | **Irreplaceable** | Password manager; losing it is data loss |

Single points of failure:

1. **D1 `PLATFORM`** — every API path touches it. There is no local fallback,
   no read replica and no per-tenant database.
2. **`_APP_OPENSSL_KEY_V1`** — sealed values and encrypted objects cannot be
   recovered without it.
3. **The single `EVENTS` queue** — a stalled consumer delays events, builds,
   function wakes, messaging plans and realtime pulses; the cron outbox is the
   recovery path.
4. **The cron trigger** — every task error is swallowed and recorded; a silent
   cron failure is not visible to Cloudflare.

## 2. Recovery objectives

### 2.1 Targets — proposed, not measured

The repository contains no backup schedule and no RPO/RTO commitment. The
numbers below are the targets proposed in
[`docs/operations.md`](operations.md) §12.4 and
[`docs/backup-restore.md`](backup-restore.md) §5. **They are not measured
production recovery times.**

| Data / path | Target RPO | Target RTO | Basis |
|---|---|---|---|
| D1, Time Travel path | 5 minutes | 1–2 hours | Continuous bookmarks within the 30-day window; whole-database restore |
| D1, logical export path | 24 hours | 4 hours | Latest verified export; scratch restore and cutover |
| R2 objects | 24 hours | 4 hours | Daily external copy; a single-object restore is faster |
| D1 + R2 together | Older store plus the D1→R2 skew (normally seconds) | Same restore window | One backup set, but not an atomic cross-store snapshot |
| Durable Objects | 0 (ephemeral) | Minutes | Clients reconnect; no restore |
| Secrets | 0 (password manager) | Minutes | Re-put from the vault; Wrangler has no history |
| Full platform into a new account | Last export (≤ 24 hours under the target schedule) | Hours to days | Unexercised; provisioning + import + DNS |

For a schedule that runs every *N* minutes, the local harness measures
`D1 RPO ≈ N + backup duration` and `R2 RPO ≈ N + backup duration`; the
cross-store RPO is the older store plus the D1→R2 skew. Stop writers if an exact
cross-store point is required.

### 2.2 Measured — local drill only

The only measured recovery numbers are from the local seeded drill in
[`docs/backup-drill.md`](backup-drill.md). They describe a **2.87 MB backup, 323
rows, 229 tables, 124 migrations and 2 R2 objects** on a shared development
machine. Do not extrapolate them linearly to production D1/R2.

| Step | Measured |
|---|---:|
| `backup-local.sh backup` | 4,995 ms (repeat: 4,209 ms) |
| `backup-local.sh verify` | 813 ms |
| `backup-local.sh restore` into a fresh target | 1,747 ms |
| `backup-local.sh restore --force` in place | 3,203 ms |
| Synthetic round-trip fixture | 6,901 ms |
| Applying 124 migrations (context, not recovery) | 118,686 ms |

The drill's restore of 1.7 s is the **tool path only**. Add operator time to
provision the target, restore secrets and start Wrangler; add transfer and
decryption time if the backup leaves the host. No production restore has been
timed.

## 3. Backup inventory and schedule

A production backup set needs all of the following:

| Item | Artifact | Target schedule | Retention |
|---|---|---|---|
| D1 | Logical `d1 export --remote --compatibility=d1` dump, plus the D1 bookmark | Daily; Time Travel is the short horizon | 7 daily / 4 weekly / 12 monthly |
| R2 `FILES` | S3-compatible copy with `--metadata` | Daily, append-only | At least the D1 window |
| R2 `FUNCTIONS` | Same | Daily | Same |
| R2 `SITES` | Same | Daily | Same |
| R2 `BUILDS` | Same | Daily | Same |
| R2 `AVATARS` | Same | Daily | Same |
| Configuration | Promoted `wrangler.toml`, compatibility date, binding names, migration count | Every release | With the release record |
| Secrets | Password manager entries for `_APP_OPENSSL_KEY_V<n>` and provider secrets | On rotation | Until every value naming the version is rewritten |
| Candidate | `freeze-candidate` manifest, bundle SHA-256, lockfiles, SBOM | Every release | With the release record |

The D1 dump contains password hashes, sealed project keys, sealed OAuth/VCS
tokens, webhook secrets and session digests. Encrypt it before it leaves the
machine and restrict the backup bucket. The local harness sets `umask 077` but
does **not** encrypt; its `manifest.sha256` detects accidental corruption, not a
deliberate rewrite.

The backup is not a single atomic snapshot. Record the D1 bookmark, the export
time and the R2 copy window together. D1 is the manifest: objects not referenced
by the D1 backup are allowed to be garbage; objects referenced but missing from
the R2 copy are a restore gap.

## 4. D1 backup

### 4.1 Record the bookmark and export

`[remote]` — from `crates/fullboard/worker`, with production credentials:

```sh
STAMP=$(date -u +%Y%m%dT%H%M%SZ)
mkdir -p /tmp/fullboard-backup
DB=fullboard-platform          # tracked local name: fullboard-platform-local

npx wrangler d1 time-travel info PLATFORM --json \
  > "/tmp/fullboard-backup/time-travel-${STAMP}.json"

npx wrangler d1 export "$DB" \
  --remote \
  --output "/tmp/fullboard-backup/fullboard-platform-${STAMP}.sql" \
  --compatibility=d1
```

`--compatibility=d1` is mandatory: the `sqlite3_cli_only` format cannot be
imported into D1. A schema-only companion is useful for drift review:

```sh
npx wrangler d1 export "$DB" \
  --remote --no-data \
  --output "/tmp/fullboard-backup/schema-${STAMP}.sql" \
  --compatibility=d1
```

The export is logical, not a physical snapshot; writes during the export can
race it. The bookmark is the point to compare against.

### 4.2 Encrypt and store

`[external]`:

```sh
age -r "$BACKUP_AGE_RECIPIENT" \
  -o "/tmp/fullboard-backup/fullboard-platform-${STAMP}.sql.age" \
  "/tmp/fullboard-backup/fullboard-platform-${STAMP}.sql"
shred -u "/tmp/fullboard-backup/fullboard-platform-${STAMP}.sql"

aws s3 cp "/tmp/fullboard-backup/fullboard-platform-${STAMP}.sql.age" \
  "s3://<backup-bucket>/d1/${STAMP}/fullboard-platform.sql.age" \
  --endpoint-url "https://<ACCOUNT_ID>.r2.cloudflarestorage.com" --region auto
```

Store the bookmark JSON beside the encrypted dump and record both in the change
ticket.

### 4.3 Verify before trusting it

`[repo]`/`[external]` — verify into a scratch SQLite file, never into `PLATFORM`:

```sh
DUMP=/tmp/fullboard-backup/fullboard-platform-<stamp>.sql
python3 - "$DUMP" <<'PY'
import pathlib, sqlite3, sys
dump = pathlib.Path(sys.argv[1])
db = sqlite3.connect("/tmp/fullboard-backup/verify.sqlite")
db.executescript(dump.read_text())
print("integrity:", db.execute("PRAGMA integrity_check").fetchone()[0])
print("tables:", db.execute(
    "SELECT count(*) FROM sqlite_master WHERE type='table'").fetchone()[0])
print("projects:", db.execute(
    "SELECT count(*) FROM platform_projects").fetchone()[0])
print("migrations:", db.execute(
    "SELECT count(*) FROM d1_migrations").fetchone()[0])
PY
```

Acceptance:

- `integrity_check` returns `ok`.
- The table count is non-zero.
- The `console` project exists.
- `d1_migrations` matches the migration count of the release; at the latest
  re-count the directory has 131 files, but re-count before comparing.
- If the local SQLite build lacks FTS5, `platform_record_search` fails to
  create. Treat that as a verification-tool limitation, not a backup failure,
  and verify by importing into a scratch D1 database instead.

## 5. D1 restore

### 5.1 Restore into a scratch D1 database

`[remote]` — create a new database; never import a full dump over a live
database that already has tables.

```sh
DUMP=/tmp/fullboard-backup/fullboard-platform-<stamp>.sql

npx wrangler d1 create fullboard-platform-restore
npx wrangler d1 execute fullboard-platform-restore \
  --remote --file "$DUMP" --yes
npx wrangler d1 execute fullboard-platform-restore \
  --remote --command \
  "SELECT count(*) AS projects FROM platform_projects;
   SELECT count(*) AS migrations FROM d1_migrations;" --yes
```

Then point a **staging** Worker's `PLATFORM` binding at the new `database_id`
and verify `/v1/health/db`, `/v1/health/storage`, login and one tenant read.
Cut over only after those pass. Delete the scratch database when done:

```sh
npx wrangler d1 delete fullboard-platform-restore
```

There is no per-tenant restore. A whole-dump import restores every tenant.

### 5.2 In-place point-in-time restore (Time Travel)

`[remote]`, destructive. Wrangler 4.166.0 supports a **30-day** window
(`wrangler d1 time-travel restore --help`).

```sh
npx wrangler d1 time-travel info PLATFORM \
  --timestamp=2026-11-24T21:00:00Z --json

npx wrangler d1 time-travel restore PLATFORM \
  --timestamp=2026-11-24T21:00:00Z --json
```

What it does and does not do:

- Restores the **whole database**, every tenant and every table, to the chosen
  point. Writes after that point are lost.
- Restores `d1_migrations` too, so the schema may be older than the deployed
  Worker. Re-apply pending migrations before serving traffic:

  ```sh
  npx wrangler d1 migrations list PLATFORM --remote
  npx wrangler d1 migrations apply PLATFORM --remote --force
  ```

- Does not restore R2 objects or Durable Object storage. Restore R2 separately
  (§6); DO state is rebuilt by clients (§11).
- Has no per-tenant variant.

Acceptance after an in-place restore: `/v1/health/db` 200, `d1_migrations`
matches the expected release, `platform_projects` contains `console`, a known
tenant read matches the restore point, and the new bookmark is recorded.

### 5.3 Restore the local harness copy

`[repo]` — the local harness restores a complete `--persist-to` target:

```sh
crates/fullboard/migration/backup-local.sh restore "$OUT" /tmp/fullboard-restore-check
```

A restore does **not** apply migrations. If the snapshot predates the current
Worker, apply them to the restored copy before starting it:

```sh
cd crates/fullboard/worker
./node_modules/.bin/wrangler d1 migrations apply PLATFORM --local \
  --persist-to /tmp/fullboard-restore-check -y
./node_modules/.bin/wrangler dev \
  --persist-to /tmp/fullboard-restore-check --test-scheduled
```

Check `GET /v1/health/db`, `/v1/health/storage`, `/v1/health/cache`,
`/v1/health/pubsub` and `/v1/locale`. Do not use the in-place form over live
local state unless losing `v3/do`, `v3/cache`, `v3/kv` and the local queue is
acceptable:

```sh
crates/fullboard/migration/backup-local.sh restore "$OUT" "$STATE" --force
```

`--force` deletes and recreates the target; it never merges.

## 6. R2 backup and restore

### 6.1 What R2 holds

R2 stores bytes only. D1 owns the file identity, bucket, permissions, size,
signature and object key:

- `platform_storage_files(project_id, bucket_id, id, object_key, state, response)`
  with `object_key` unique.
- `platform_storage_buckets` owns the bucket generation and policy.
- `platform_storage_gc` is the deletion queue; cron deletes at most 100 keys and
  25 aborted uploads per tick, after checking that no file, upload part or
  archive part still references the key.
- Object keys are random and **not** project-prefixed:
  `fullboard/files/<token>` for Storage, `compute-source/<unique>` for compute
  uploads. Tenant ownership is only the D1 row.

There is no object-versioning path in this deployment. The Worker mints a new
key for each upload; it never overwrites a key for a new upload. A lost or
overwritten object is recovered from an external backup, not from an R2 version
history. There is no undelete after `platform_storage_gc` runs.

### 6.2 Audit lifecycle and lock rules first

`[remote]` — a lifecycle rule that expires a live prefix bypasses
`platform_storage_gc` and leaves D1 rows pointing at missing objects. A bucket
lock prevents GC and makes cron log failures every tick. Examples below use the
tracked `-local` names; substitute the promoted names from §0 for a production
restore.

```sh
for bucket in fullboard-files-local fullboard-functions-local fullboard-sites-local \
              fullboard-builds-local fullboard-avatars-local; do
  npx wrangler r2 bucket lifecycle list "$bucket"
done
npx wrangler r2 bucket lock list fullboard-files-local
```

Pass criteria: no rule expires or transitions `fullboard/files/`,
`compute-source/`, the site/build prefixes or the avatar prefixes unless the D1
retention is intentionally the same.

### 6.3 Copy the buckets

`[external]` — use an S3-compatible client that preserves user metadata. **Use
`copy`, not `sync`**: `sync` deletes backup objects. `--metadata` is required;
without it, encrypted objects lose `open-ssl-cipher`, `open-ssl-key` and
`open-ssl-version` and become undecryptable.

```sh
rclone copy r2:fullboard-files-local \
  "backup:fullboard-backups/files/$(date -u +%Y/%m/%d)/" \
  --metadata --fast-list

rclone copy r2:fullboard-functions-local \
  "backup:fullboard-backups/functions/$(date -u +%Y/%m/%d)/" \
  --metadata --fast-list

rclone copy r2:fullboard-sites-local \
  "backup:fullboard-backups/sites/$(date -u +%Y/%m/%d)/" \
  --metadata --fast-list

rclone copy r2:fullboard-builds-local \
  "backup:fullboard-backups/builds/$(date -u +%Y/%m/%d)/" \
  --metadata --fast-list

rclone copy r2:fullboard-avatars-local \
  "backup:fullboard-backups/avatars/$(date -u +%Y/%m/%d)/" \
  --metadata --fast-list
```

Coordinated order:

1. Record the D1 bookmark (`time-travel info`).
2. Export D1.
3. Copy R2.
4. Record the time window.

There is no maintenance/quiesce mode. The two stores are not atomic.

### 6.4 Restore an object

**Case A — the D1 row is intact, the R2 bytes are missing.** Restore to the
exact `platform_storage_files.object_key`, preserving custom metadata:

```sh
# [external] rclone remote-to-remote copy preserves metadata
rclone copyto \
  "backup:fullboard-backups/files/<date>/fullboard/files/<key>" \
  "r2:fullboard-files-local/fullboard/files/<key>" \
  --metadata
```

AWS CLI alternative:

```sh
aws s3api copy-object \
  --bucket fullboard-files-local \
  --key "fullboard/files/<key>" \
  --copy-source "fullboard-backups/files/<date>/fullboard/files/<key>" \
  --metadata-directive COPY \
  --endpoint-url "https://<ACCOUNT_ID>.r2.cloudflarestorage.com" --region auto
```

**Do not use `wrangler r2 object put` for an encrypted object.** Its options
cover content type, disposition, encoding, language, cache control, expiry and
storage class, but **no custom metadata** (verified against Wrangler 4.166.0
`r2 object put --help`). A `put` restore drops `open-ssl-*` and the file becomes
undecryptable.

**Case B — the D1 row is gone too.** Restoring bytes alone is not enough: the API
looks up the row by `(project_id, bucket_id, id)` and returns 404. Restore the
D1 row and the object together, or re-upload through the Storage API (which
creates a new id and object key). For an exact-id recovery, restore the row from
the D1 backup, restore the object to its old key, and ensure no
`platform_storage_gc` row deletes it. Prefer a full D1+R2 restore over ad-hoc row
surgery.

### 6.5 Verify

`[remote]`/`[external]`:

```sh
npx wrangler r2 bucket info fullboard-files-local --json

npx wrangler r2 object get \
  fullboard-files-local/fullboard/files/<key> \
  --remote --file /tmp/restored-object

aws s3api head-object \
  --bucket fullboard-files-local \
  --key "fullboard/files/<key>" \
  --endpoint-url "https://<ACCOUNT_ID>.r2.cloudflarestorage.com" --region auto

npx wrangler d1 execute PLATFORM --remote --command \
  "SELECT count(*) AS ready_files
   FROM platform_storage_files WHERE state='ready';" --yes
```

Acceptance:

- `GET /v1/health/storage` returns 200 (the four probed buckets).
- A download returns the original bytes; for a single-part upload, the MD5 of
  the plaintext equals `response.signature` in `platform_storage_files`.
- An encrypted object's `head-object` shows `open-ssl-cipher:
  aes-256-gcm-segmented`, `open-ssl-key` and `open-ssl-version`; the API can
  decrypt it with `_APP_OPENSSL_KEY_V<version>`.
- The object count is at least the ready-file count. Extra objects are orphans
  awaiting GC; missing objects are a restore gap.
- `SELECT count(*) FROM platform_storage_gc WHERE remove_after_ms <=
  unixepoch('subsec')*1000;` trends to 0 after a cron tick.

## 7. Local backup/restore harness (measured drill)

`crates/fullboard/migration/backup-local.sh` snapshots a local Miniflare v3
state: D1 `PLATFORM` as a consistent SQLite online-backup file, the whole R2
tree (per-bucket metadata SQLite plus content-addressed blobs), a manifest with
per-table row counts, the migration list and SHA-256 of every file.

It does **not** cover Durable Objects, queues, cache, KV, Flagship,
observability state, secrets, `.dev.vars`, or any remote resource. It is not a
production backup mechanism.

### 7.1 Commands

```sh
cd /path/to/fullboard
export STATE=crates/fullboard/worker/.wrangler/state
export STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
export OUT="$HOME/fullboard-backups/$STAMP"

crates/fullboard/migration/backup-local.sh backup "$STATE" "$OUT"
crates/fullboard/migration/backup-local.sh verify "$OUT"
crates/fullboard/migration/backup-local.sh tables "$STATE"
crates/fullboard/migration/backup-local.sh restore "$OUT" /tmp/fullboard-restore-check
```

`backup` verifies automatically; `--no-verify` skips that pass and
`--no-wrangler` skips the optional `wrangler d1 export --local`. The output
directory must be absent or empty. `verify` recomputes every checksum, checks
the D1 integrity, row counts and migration list, and recomputes the R2
inventory. `restore` refuses a non-empty target unless `--force`; it never
merges.

Useful environment overrides:

- `FULLBOARD_BACKUP_MIGRATIONS_DIR` — migration directory used for drift.
- `FULLBOARD_BACKUP_D1_FILE` — explicit D1 SQLite file when a state holds more
  than one database.
- `FULLBOARD_BACKUP_WRANGLER_CONFIG`, `FULLBOARD_BACKUP_D1_NAME`,
  `FULLBOARD_BACKUP_WRANGLER` — optional Wrangler export and post-restore
  validation.

### 7.2 Measured drill result

The seeded drill in [`docs/backup-drill.md`](backup-drill.md) applied 124 pinned
migrations, imported fixtures, wrote two R2 objects and compared source, backup
and restored state. Result: **Pass**.

| Check | Result |
|---|---|
| Backup / verify / restore | Exact; `sourceEqualsBackup`, `sourceEqualsRestored`, `backupEqualsRestored`, `r2SourceEqualsRestored` all true |
| D1 | 323 rows, 229 tables, 124 migrations, `integrity_check` ok, no FK violations |
| R2 | 2 objects, 84 bytes, custom metadata preserved |
| D1 snapshot SHA-256 | `b7a0be960760786c473b04cae2cdcc53626e790b9c887c40d615e0d48d25c61d` |
| Negative checks | Non-empty target refused; corrupted outer manifest rejected; corrupted inner D1 digest rejected; corrupted blob rejected |
| Optional Wrangler export | Skipped: Wrangler 4.166.0 refuses `d1 export --local` on FTS5 virtual tables |

The synthetic fixture was re-run for this document on 2026-11-25 and exited 0
with `PASS: backup/verify/restore round trip`.

### 7.3 Limits

- Whole-database and whole-R2-tree restore only; no per-table, per-tenant or
  per-object selection.
- Same Wrangler configuration required: the D1 file name derives from
  `database_id`, the R2 metadata file names from bucket names.
- The local D1 snapshot includes FTS5 shadow tables, so search indexes survive a
  restore without rebuilding.
- Encrypted objects remain ciphertext; restore the matching
  `_APP_OPENSSL_KEY_V<n>` before serving traffic.
- A backup taken while a writer runs is consistent for D1 but not atomic across
  D1 and R2. Stop `wrangler dev` for an exact cross-store point.
- A backup that fails part-way has no valid `manifest.sha256`; delete it and run
  again into a new directory.

## 8. Migration rollback limits

Wrangler exposes `d1 migrations create`, `list` and `apply`; there is **no
down/rollback command** (verified against Wrangler 4.166.0). D1 migrations are
forward-only. `apply` captures a D1 backup before applying, but that is a safety
net, not a substitute for the independent export in §4.

| Constraint | Consequence | Rule |
|---|---|---|
| Files are tracked by filename in `d1_migrations` | Renaming or renumbering an applied file makes Wrangler run it again | Never rename an applied migration |
| Numbering gaps are harmless | The tree has gaps at `0102`, `0115`–`0117`, `0120`–`0129`; at the latest re-count it also has three files numbered `0141` (`0141_jobs_events.sql`, `0141_project_metadata_secrets.sql`, `0141_retention.sql`) | Do not fill gaps or renumber; add the next number. Wrangler tracks filenames, so all three run; re-count and inspect `d1_migrations` if ordering matters |
| No down migrations | A bad schema change cannot be reverted by Wrangler | Expand/contract: additive migration → deploy compatible code → destructive cleanup later |
| Historical files already `DROP TABLE` | `0027_account_tokens.sql` drops `platform_email_tokens`; `0049_project_variables.sql` drops `platform_compute_variables`; `0026_email_login_tokens.sql` drops a previous table | A code rollback across these migrations can query a table that no longer exists |
| Time Travel is whole-database | Restoring schema also restores every tenant's data | Use only with an accepted platform-wide RPO |
| A failed apply rolls back that file | The previous successful migration stays applied | Inspect `d1_migrations` and the error before retrying; do not delete rows to “clean up” |

### 8.1 Decision tree

1. **Bad code, schema compatible** → `wrangler rollback` (code only).
2. **Bad additive migration, old code still compatible** → roll back code, keep
   the additive schema.
3. **Destructive migration already applied** → forward fix with a new migration.
   Do not roll back code to a version that needs the dropped object.
4. **Bad data write or bad migration within 30 days, platform-wide rollback
   acceptable** → Time Travel to before the change, then re-apply the correct
   migrations.
5. **Bad data, only one tenant affected** → no built-in per-tenant restore.
   Extract the tenant's rows from a scratch restore and repair with a reviewed
   script.

### 8.2 Commands

```sh
# [remote] code rollback
npx wrangler deployments list --name fullboard --json
npx wrangler rollback <version-id> --name fullboard \
  --message "incident <id>" --yes
npx wrangler deployments status --name fullboard
```

`wrangler rollback` restores code, not D1, R2 or Durable Object storage. A
rollback across a destructive migration is unsafe; use the decision tree above.

Before a deploy, for additive migrations:

```sh
npx wrangler d1 migrations list PLATFORM --remote
npx wrangler d1 migrations apply PLATFORM --remote --force
npx wrangler deploy
```

For a destructive cleanup, deploy the compatible code first and apply that
migration afterwards.

### 8.3 Vars and secrets after a rollback

- `[vars]` travel with the deployed version; a rollback can change them. A
  deploy with `keep_vars = false` deletes vars missing from the config. Compare
  the var set before and after.
- Secrets are account-level and are **not** rolled back. Re-check
  `wrangler secret list` and the affected flows.
- Do not assume `wrangler rollback` reverts a Durable Object migration tag. The
  `realtime-v1` and `mqtt-v1` tags are append-only; never rename `Realtime` or
  `MqttBroker`.

## 9. Queue and DLQ recovery

### 9.1 Topology and retry semantics

`EVENTS` is both producer and consumer of `fullboard-events-local`, with
`max_batch_size = 20`, `max_batch_timeout = 1`, `max_retries = 5` and
`dead_letter_queue = "fullboard-events-dlq-local"`. The message body is a
delivery envelope (`id`, `schema`, `function_project`, `function_schedule`,
`build`, `message_plan`).

- Every consumer branch calls `message.retry()` on a handler error and
  `message.ack()` on success.
- After five failed attempts Cloudflare moves the body to the DLQ.
- A malformed message logs `Invalid platform event delivery` and is neither
  acked nor retried; treat it as dropped when the batch returns.
- A wake that exhausts its retries is recovered by the next cron tick, not by
  the queue:

| Wake | Recovery path |
|---|---|
| Outbox event | `publish_pending` selects up to 100 `dispatched_at IS NULL` rows each minute |
| Schema job | `publish_schema_pending` republishes `platform_schema_jobs` |
| Messaging plan | `dispatch::announce` each cron |
| Build | `compute_builds::scheduled` each cron |
| Function schedule | `recurring::scheduled` each cron |
| Function execution | `function_executions::jobs::scheduled` each cron |

The DLQ is **declared, not provisioned**. `wrangler.toml` names it, but no
account has it, nothing consumes it and no alarm watches it. The provisioning
script creates the DLQ before the main queue, because the consumer's
`dead_letter_queue` must exist at deploy time. Do not bind the DLQ to the same
`#[event(queue)]` handler: the handler never inspects the queue name, so a
replayed DLQ body would re-execute the original work.

### 9.2 Inspect and contain

`[remote]`:

```sh
npx wrangler queues info fullboard-events
npx wrangler queues info fullboard-events-dlq
npx wrangler queues consumer list fullboard-events

npx wrangler d1 execute PLATFORM --remote --command \
  "SELECT count(*) AS pending, min(id) AS oldest
   FROM platform_outbox WHERE dispatched_at IS NULL;" --yes
```

Pause delivery for a poison-message loop, capture the error, then resume:

```sh
npx wrangler queues pause-delivery fullboard-events
npx wrangler queues resume-delivery fullboard-events
```

`wrangler queues purge` is **not** a replay and not a backup. Use it only when
the D1 outbox and scheduled recovery can reconstruct every message, and record
the action. `wrangler queues delete` is destructive to the binding; never use it
as an incident action.

### 9.3 Automatic and operator replay

**Automatic replay.** Do nothing: leave `dispatched_at IS NULL`; the next cron
tick re-enqueues up to 100 rows. This is the correct response to a transient
queue or D1 failure.

**Operator replay of a lost outbox event.** Only for a row with **no**
`platform_event_log` record. Replaying a row that already has an event-log entry
can re-run function dispatch and realtime pulses before the log conflict is
ignored.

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

Watch `wrangler tail` and the outbox row.

**Bulk replay of failed webhooks/VCS jobs.** The repository's operator tool is
local-only and deliberately excludes events and messaging:

```sh
# [repo] local D1 only; the engine always passes --local.
cargo +1.99.1 run --locked --offline -p fullboard-migration -- \
  queue-retry ./crates/fullboard/worker/node_modules/.bin/wrangler \
  crates/fullboard/worker/wrangler.toml \
  crates/fullboard/worker/.wrangler/state \
  all --limit 100
```

`queue-retry` resets `platform_webhook_deliveries` and `platform_vcs_jobs` to
`pending`; it refuses `events` and `messaging` with an explicit error (event rows
retry from the outbox scheduler; messaging retries would send duplicate mail).
There is no remote mode. For remote webhook/VCS retry, run the equivalent
`UPDATE` through `wrangler d1 execute`.

**Messaging.** Do not replay a `message_plan` by resetting rows blindly. Re-drive
through the normal API or wait for `dispatch::announce`.

### 9.4 Backlog and retention limits

The cron publishes at most 100 outbox rows per minute. `maintenance.outbox`
deletes dispatched rows after 7 days in batches of 500, a ceiling of 72,000
events/day; above that the “7-day” journal grows. Pending rows are not deleted by
that sweep, but a long backlog can still exceed the write window. Watch
`platform_worker_jobs.observed` staying at the batch cap.

### 9.5 Acceptance

- `wrangler queues info` shows an empty/near-empty backlog and an active
  consumer.
- `SELECT count(*) FROM platform_outbox WHERE dispatched_at IS NULL` is 0 (or
  below 100 during a burst) and decreasing.
- `platform_event_log` receives new rows; `dispatched_at` is set.
- `/v1/health/queue/failed/v1-messaging` returns 200 with `size` below
  `HEALTH_QUEUE_THRESHOLD` (default 5000).
- No repeated `Failed to ...` lines in `wrangler tail`.

## 10. Secrets and key rotation

### 10.1 Inventory

| Secret / var | Read at | Why it matters |
|---|---|---|
| `_APP_OPENSSL_KEY_V1` | Auth secrets, JWT, storage encryption | JWT HS256, sealed auth secrets, project API keys, webhook secrets, storage object encryption |
| `_APP_OPENSSL_KEY_CURRENT` | Auth secrets, JWT | Version used for new seals/signatures; defaults to 1 |
| `_APP_OPENSSL_KEY_OLDEST` | JWT | Lower bound of accepted keys; defaults to 1 |
| `AUTH_EMAIL_FROM` | Email | Without it, mail routes answer 503 |
| `APP_PROXY_API_TOKEN` | Proxy/certificates | Custom hostname reconciliation |
| `_APP_REVIEWS_SECRET` | Reviews | Review-service calls |
| `_APP_NOTIFICATIONS_TRACKING_SECRET` | Notifications | Tracking links/pixels |
| `_APP_PWNED_PASSWORDS_DSN` | Password policy | Breached-password check |
| `_APP_VCS_*` | VCS | GitHub/Gitea/GitLab/Bitbucket apps, OAuth and webhook secrets |

Never in production: `_APP_MOCK_OIDC_PRIVATE_JWK` and the fixture origins
(`APP_OAUTH2_FIXTURE_ORIGIN`, `APP_SMTP_DNS_FIXTURE_ORIGIN`,
`APP_PROXY_FIXTURE_ORIGIN`). Secrets survive deploys; `[vars]` do not.
Wrangler's default `keep_vars = false` removes vars missing from the config on
deploy.

### 10.2 Rotate the instance key

The code supports multiple versions, but **no re-seal or re-encrypt job exists**.
Adding a new key is safe; removing an old key is safe only after every value that
names it has been rewritten.

```sh
# [external] generate and store in the password manager first.
# Read without echo; paste the value from the vault.
read -r -s NEW_KEY
printf '%s' "$NEW_KEY" | npx wrangler secret put _APP_OPENSSL_KEY_V2
unset NEW_KEY
npx wrangler secret list
```

Set `_APP_OPENSSL_KEY_CURRENT=2` in the deployment's `[vars]` (or as a secret if
that is how the deployment stores it) and deploy. Do **not** set it before V2
exists: `Keys::current` fails and new JWTs cannot be issued. Never set
`_APP_OPENSSL_KEY_OLDEST` above the highest existing `_APP_OPENSSL_KEY_V<n>`:
`Keys::accepted` starts at `OLDEST` and stops at the first missing version, so
that state rejects every JWT.

Keep V1 and `OLDEST=1` while old JWTs, sealed values and storage objects still
name version 1. Before dropping V1:

- Enumerate the tables that hold sealed values and force a rewrite through
  their API, or accept keeping V1 indefinitely.
- Storage objects carry `open-ssl-version`; a new upload uses the current
  version. Existing objects are not rewritten. There is no re-encryption job.
- Drop V1 only after a full audit shows no sealed value or object names version
  1, and set `OLDEST=2` to stop accepting V1-signed JWTs.

**Emergency split.** If V1 is suspected compromised, set
`_APP_OPENSSL_KEY_OLDEST=2` immediately to stop accepting V1-signed JWTs while
keeping V1 present for sealed values and storage objects. Old sessions/tokens
fail; users re-authenticate. Sealed data is still exposed if the attacker has
V1; rotate every sealed value and plan a storage rewrite.

### 10.3 Provider secrets

These are single-value secrets with no dual-acceptance window in the Worker.
Rotate during a maintenance window, update both sides, and verify with a real
flow.

| Secret | Rotation order | Acceptance |
|---|---|---|
| `APP_PROXY_API_TOKEN` | Create the new token → put the secret → wait one `certificates.hostnames` tick → revoke the old token | The `certificates.hostnames` job has a recent `last_success_ms`; custom-hostname rules reconcile |
| `_APP_REVIEWS_SECRET` | Update the review service and the Worker in the same window | Review-service smoke call returns 200, not 401 |
| `_APP_NOTIFICATIONS_TRACKING_SECRET` | Put the new secret; old tracking links become invalid | A fresh tracking pixel resolves; accept old-link loss |
| `_APP_PWNED_PASSWORDS_DSN` | Rotate at the provider → put the secret | Password policy check succeeds; no `pwned` errors |
| `_APP_VCS_GITHUB_PRIVATE_KEY` | Add the new key to the GitHub App → put the secret → verify token issuance → remove the old key | A GitHub App flow issues an installation token; no signature errors |
| `_APP_VCS_*_CLIENT_SECRET` | Rotate at the provider → put the secret | OAuth authorize/callback succeeds in staging |
| `_APP_VCS_*_WEBHOOK_SECRET` | Update provider and Worker in the same window | Provider delivery log shows 2xx; no `Invalid webhook payload signature` |

There is no secret version history in Wrangler. Keep the previous value in the
password manager until the new one is verified; “rollback” is re-putting the old
value.

### 10.4 Compromise procedure

1. **Contain.** Disable the affected project's REST surface:

   ```sh
   npx wrangler d1 execute PLATFORM --remote --command \
     "UPDATE platform_projects SET rest_enabled=0 WHERE id='<project>';" --yes
   ```

2. **Rotate signing.** Add V2, set `CURRENT=2`, set `OLDEST=2` (§10.2). Keep V1
   only for data that needs it.
3. **Revoke sessions.** Set `sessions_invalidated_at_ms` to now; every existing
   session is older than the marker and fails. The next session-prune tick
   deletes them.

   ```sh
   npx wrangler d1 execute PLATFORM --remote --command \
     "UPDATE platform_projects
      SET sessions_invalidated_at_ms=CAST(unixepoch('subsec')*1000 AS INTEGER);" --yes
   ```

4. **Rotate project API keys.** They are sealed with the instance key; a V1
   compromise exposes them. Revoke/recreate through the project keys API; there
   is no bulk CLI.
5. **Rotate provider secrets** from §10.3 that were reachable.
6. **Storage.** If V1 is compromised, every encrypted object wrapped with V1 is
   exposed. There is no re-encryption tool; download and re-upload through the
   API (new keys/rows) or restore and rewrite. Treat ciphertext confidentiality
   as lost until rewritten.
7. **Verify.** Old JWTs return 401, old sessions return 401, a new login works, a
   new project key works, and `health/db`/`health/storage` are 200.

```sh
npx wrangler secret list
npx wrangler d1 execute PLATFORM --remote --command \
  "SELECT count(*) AS old_sealed
   FROM platform_webhooks WHERE secret LIKE '%\"version\":1%';" --yes
```

The version-1 sealed count is non-zero until every value is rewritten; that is
expected during a rotation.

## 11. Regional or account-level outage

There is **no second region, account, read replica or standby deployment** in
this tree. D1 is one database in one account; Durable Objects and queues are
managed by Cloudflare; the Worker has no local fallback. A regional or
control-plane outage is therefore a wait-and-recover event, not a failover.

### 11.1 If the platform is degraded

1. Freeze deploys and schema changes.
2. Capture evidence before changing anything:

   ```sh
   npx wrangler deployments list --name fullboard --json > /tmp/incident-deployments.json
   npx wrangler versions list --name fullboard --json > /tmp/incident-versions.json
   npx wrangler secret list > /tmp/incident-secrets.txt
   npx wrangler tail fullboard --format=json > /tmp/incident-tail.ndjson
   ```

3. Probe `/v1/health/version`, `/v1/health`, `/v1/health/db`,
   `/v1/health/storage`, `/v1/health/cache`, `/v1/health/pubsub`.
4. Check `platform_worker_jobs` and the outbox.
5. If D1 is unavailable, wait for Cloudflare. There is no local fallback.

### 11.2 If D1 is lost or corrupted beyond Time Travel

- Restore the latest verified logical export into a scratch D1 (§5.1).
- Validate on a staging Worker, then cut over.
- R2 must be restored separately; D1 does not contain object bytes.
- Expect data loss back to the export age; the target RPO is 24 hours.

### 11.3 If the account or region is unavailable for an extended period

This is an unexercised plan, not a tested procedure:

1. Provision a new account/Worker with `provision-cloudflare.sh` (it creates D1,
   R2, the queue and the DLQ in order) and stop at the config-promotion step.
2. Edit the promoted `wrangler.toml` with the new D1 id, bucket names, queue
   names and route.
3. Import the latest D1 dump into the new `fullboard-platform`:

   ```sh
   npx wrangler d1 execute fullboard-platform \
     --remote --file /tmp/fullboard-backup/fullboard-platform-<stamp>.sql --yes
   npx wrangler d1 migrations list PLATFORM --remote
   npx wrangler d1 migrations apply PLATFORM --remote --force
   ```

4. Copy the five R2 buckets from the external backup, preserving metadata
   (§6.3).
5. Put the secrets from the password manager, then deploy:

   ```sh
   npx wrangler secret list
   npx wrangler deploy
   ```

6. Repoint DNS/route externally; the repository does not create ingress.
7. Run the full §13 checklist.

Target RTO for this path: hours to days, **not measured**. The older the export,
the larger the data-loss window. A full-account loss also loses Durable Object
state, queue state and any local `.wrangler` state; clients must reconnect and
the outbox must rebuild.

### 11.4 If R2 is lost but D1 is intact

Restore objects per `platform_storage_files.object_key` with metadata (§6.4).
For a whole-bucket loss, copy the bucket back first, then reconcile:
ready-file rows without an object are the restore gap; objects without a row are
orphans for GC. Verify one encrypted object and one plain object before opening
traffic.

### 11.5 If a Durable Object is lost

There is no DO export. Realtime clients reconnect and resubscribe; presence is
re-established. MQTT clients reconnect, re-authenticate and resume from D1
cursors. A deploy does not erase DO storage; a class rename/delete migration
would. Do not perform one during an incident.

```sh
curl -s "$BASE/v1/health/pubsub"
npx wrangler d1 execute PLATFORM --remote --command \
  "SELECT count(*) AS connections FROM platform_mqtt_connections;" --yes
```

## 12. Rollback to the PHP reference

The supported rollback in this repository is **to a previous Workers version**,
not to PHP. There is no reverse migration tool:

- `fullboard-migration` importers read a JSONL dump of the reference
  collections and write D1 (`projects-sql`, `users-sql`, `databases-sql`,
  `collections-sql`, `records-sql`, `storage-sql`, …). They are one-way.
- The public `/v1/migrations/json/exports` route exports a project's data into a
  storage file; it is not a platform backup and does not capture users,
  sessions, project settings, keys or platform ledgers.
- The PHP schema and the D1 schema are different; a D1 dump cannot be imported
  into the reference stack without a translation layer that does not exist in
  this tree.
- The RFC requires a reverse rehearsal — simulate the cutover, accept a write on
  B, stop after its effect, restore the return version and reconcile, with zero
  acknowledged writes lost. That rehearsal has **not** run.

### 12.1 When a PHP rollback is still possible

Only **before any acknowledged write on the Worker** (and preferably before the
cutover opens traffic):

1. Keep the reference stack running and its data current through the freeze
   window.
2. Freeze writes on both sides.
3. Revert the edge/DNS route to the reference. This is an external routing
   change; there is no command in this repository.
4. Verify the reference:

   ```sh
   curl -s "$REFERENCE_BASE/v1/health/version"
   curl -s "$REFERENCE_BASE/v1/health"
   ```

5. Leave the Worker deployed but unreachable; do not delete its D1/R2 until the
   rollback is accepted.

If no Worker write was acknowledged, there is nothing to reconcile and no data
is lost. If a Worker write was acknowledged, the PHP data is stale and a
rollback loses it unless it is replayed.

### 12.2 After Worker writes

There is no automated path back. A rollback to PHP requires:

- an export of the Worker's D1 state and a written mapping to the PHP schema;
- a reconciliation journal keyed by the cutover markers;
- a reviewed script that replays or drops each acknowledged write;
- a freeze on both sides while it runs.

None of these exists in the repository. Do not present `wrangler rollback` as a
PHP rollback: it restores a Workers version, not the reference stack.

### 12.3 If PHP has been decommissioned

There is no rollback to PHP. The only options are a forward fix on Workers or a
restore of the last Workers version plus a data restore. This is why the RFC
requires the reverse rehearsal before the single publication.

## 13. Verification checklist

Run after any restore, rollback or regional recovery, before opening traffic:

1. **Health**

   ```sh
   BASE=https://<api-host>
   curl -s "$BASE/v1/health/version"
   curl -s "$BASE/v1/health"
   curl -s "$BASE/v1/health/db"
   curl -s "$BASE/v1/health/storage"
   curl -s "$BASE/v1/health/cache"
   curl -s "$BASE/v1/health/pubsub"
   curl -s "$BASE/v1/locale"
   ```

2. **Schema and cron**

   ```sh
   npx wrangler d1 migrations list PLATFORM --remote
   npx wrangler d1 execute PLATFORM --remote --command \
     "SELECT count(*) AS applied FROM d1_migrations;
      SELECT name,last_success_ms,last_error
      FROM platform_worker_jobs ORDER BY name;" --yes
   ```

   No pending migration; `platform_worker_jobs` has a successful tick and no
   unexpected `last_error`.

3. **Tenant read and isolation**

   A known tenant read returns the expected value. A crossed project key or JWT
   is rejected with 401/403, never 200.

4. **Storage**

   A download returns the original bytes; for a single-part upload the MD5
   matches `response.signature`. An encrypted object still opens with the
   matching `_APP_OPENSSL_KEY_V<n>`. `/v1/health/storage` is 200.

5. **Queue and outbox**

   ```sh
   npx wrangler queues info fullboard-events
   npx wrangler queues info fullboard-events-dlq
   npx wrangler d1 execute PLATFORM --remote --command \
     "SELECT count(*) AS pending FROM platform_outbox WHERE dispatched_at IS NULL;" --yes
   ```

   The backlog is 0 or decreasing; the DLQ has been inspected; no duplicate
   user-visible event is observed after a replay.

6. **Durable Objects**

   `/v1/health/pubsub` is 200; realtime clients reconnect; MQTT connection rows
   appear and expire normally; no DO exception loop in `wrangler tail`.

7. **Secrets**

   `wrangler secret list` shows the expected names and
   `_APP_OPENSSL_KEY_CURRENT` matches an existing `_APP_OPENSSL_KEY_V<n>`. Old
   JWTs and sessions are rejected after a rotation; a new login works.

8. **Backup**

   `backup-local.sh verify` exits 0; `tables` on the restored state matches the
   backup's `d1/tables.tsv`; one R2 object downloads with its metadata.

## 14. Command index

All paths assume the repository root unless stated.

| Task | Command |
|---|---|
| D1 bookmark | `npx wrangler d1 time-travel info PLATFORM --timestamp=<t> --json` |
| D1 export | `npx wrangler d1 export fullboard-platform --remote --output=<file> --compatibility=d1` |
| D1 schema export | `npx wrangler d1 export fullboard-platform --remote --no-data --output=<file> --compatibility=d1` |
| D1 scratch create | `npx wrangler d1 create fullboard-platform-restore` |
| D1 scratch import | `npx wrangler d1 execute fullboard-platform-restore --remote --file=<file> --yes` |
| D1 scratch delete | `npx wrangler d1 delete fullboard-platform-restore` |
| Time Travel restore | `npx wrangler d1 time-travel restore PLATFORM --timestamp=<t> --json` |
| Migration list | `npx wrangler d1 migrations list PLATFORM --remote` |
| Migration apply | `npx wrangler d1 migrations apply PLATFORM --remote --force` |
| D1 info | `npx wrangler d1 info fullboard-platform --json` |
| R2 bucket info | `npx wrangler r2 bucket info <bucket> --json` |
| R2 lifecycle audit | `npx wrangler r2 bucket lifecycle list <bucket>` |
| R2 lock audit | `npx wrangler r2 bucket lock list <bucket>` |
| R2 object read | `npx wrangler r2 object get <bucket>/<key> --remote --file=<file>` |
| R2 backup | `rclone copy r2:<bucket> backup:fullboard-backups/<plane>/$(date -u +%Y/%m/%d)/ --metadata --fast-list` |
| R2 object restore | `rclone copyto backup:<path>/<key> r2:<bucket>/<key> --metadata` |
| R2 metadata check | `aws s3api head-object --bucket <bucket> --key <key> --endpoint-url <r2-endpoint> --region auto` |
| Queue info | `npx wrangler queues info fullboard-events` |
| DLQ info | `npx wrangler queues info fullboard-events-dlq` |
| Queue consumers | `npx wrangler queues consumer list fullboard-events` |
| Queue pause/resume | `npx wrangler queues pause-delivery fullboard-events` / `resume-delivery` |
| Deployments | `npx wrangler deployments list --name fullboard --json` |
| Deployment status | `npx wrangler deployments status --name fullboard` |
| Workers rollback | `npx wrangler rollback <version-id> --name fullboard --message "incident <id>" --yes` |
| Secrets list | `npx wrangler secret list` |
| Secret put | `npx wrangler secret put <NAME>` |
| Secret bulk | `npx wrangler secret bulk <file.json>` |
| Local backup | `crates/fullboard/migration/backup-local.sh backup <state> <out>` |
| Local verify | `crates/fullboard/migration/backup-local.sh verify <out>` |
| Local tables | `crates/fullboard/migration/backup-local.sh tables <state>` |
| Local restore | `crates/fullboard/migration/backup-local.sh restore <out> <state> [--force]` |
| Local round trip | `crates/fullboard/migration/fixtures/backup-local-roundtrip.sh` |
| Local queue retry | `cargo +1.99.1 run --locked --offline -p fullboard-migration -- queue-retry <wrangler> <config> <state> all --limit 100` |
| Local maintenance | `cargo +1.99.1 run --locked --offline -p fullboard-migration -- maintenance <wrangler> <config> <state> --batch 500 --retention-days 7` |
| Local doctor | `cargo +1.99.1 run --locked --offline -p fullboard-migration -- doctor <wrangler> <config> <state>` |
| Provisioning readiness | `crates/fullboard/migration/provision-cloudflare.sh --check` |
| Provisioning plan | `crates/fullboard/migration/provision-cloudflare.sh --dry-run` |
| Provisioning apply | `crates/fullboard/migration/provision-cloudflare.sh --apply --secrets-file <file>` |

The `fullboard-migration` commands always pass `--local` and hardcode
`fullboard-platform-local`; they cannot touch a production database. For remote
remediation, use the equivalent `wrangler d1 execute PLATFORM --remote
--command "..."`.