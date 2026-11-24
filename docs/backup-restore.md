# Local D1/R2 backup and restore — Rust Worker

| | |
|---|---|
| Scope | The local Miniflare state written by `wrangler dev` for the Rust Worker, not the PHP/self-hosted stack |
| Tool | `crates/fullboard/migration/backup-local.sh` |
| Test | `crates/fullboard/migration/fixtures/backup-local-roundtrip.sh` |
| State layout | Miniflare `v3` under `crates/fullboard/worker/.wrangler/state` |
| Tooling assumed | Bash, `python3` with `sqlite3`, `sha256sum` (or `shasum`); optional Wrangler 4.166.0 |
| Network | None. The harness reads and writes local paths only; it never passes `--remote` to Wrangler |
| Status | Local development harness. It is **not** a production backup mechanism; see [§11](#11-relationship-to-production-backups) |

This harness snapshots the two local stores the Worker depends on — the D1
`PLATFORM` database and the R2 buckets — with checksums, row counts and the
applied migration list, and restores them into a fresh state directory with
verification. It is designed for the local state described in
[`docs/deployment.md`](deployment.md) §14.5 and complements, but does not
replace, the remote procedures in [`docs/operations.md`](operations.md) §3 and
§4.

## 1. What is covered

A backup directory has this shape:

```text
<backup>/
  manifest.json                 Metadata, row counts, migrations, SHA-256 of every file
  manifest.sha256               sha256sum-format checksums of every file except itself
  warnings.txt                  Non-fatal findings (for example: DO state not included)
  d1/
    database.sqlite             Consistent SQLite snapshot of the miniflare D1 database
    info.json                   integrity_check, per-table row counts, d1_migrations
    tables.tsv                  Per-table row counts, shown by `tables`
    migrations.txt              Applied migration names, in order
    summary.tsv                 Integrity, table count, total rows, migration count
    snapshot.status             Snapshot method (`mode=ro` or `query_only`)
    wrangler-export.sql         Optional logical dump (only when Wrangler can export)
    wrangler-export.status      ok / skipped / failed, plus the reason
    wrangler-export.log         Wrangler output, when it ran
  r2/
    state/v3/r2/...             Raw miniflare R2 tree: per-bucket metadata SQLite
                                snapshots and content-addressed blob files
    info.json                   Bucket/object inventory, missing-blob report
    objects.jsonl               One JSON object per R2 object: bucket, key, size,
                                etag, SHA-256 of the body, custom/http metadata
```

Covered:

- **D1 `PLATFORM`**: every table, index, trigger and the `d1_migrations` rows.
  The snapshot is a single self-contained SQLite file produced with the
  `sqlite3` online-backup API, so it is consistent even while `wrangler dev`
  writes to the database. It is not a logical dump: FTS5 virtual tables and
  their shadow tables are preserved exactly.
- **R2**: the whole `v3/r2` tree. This includes `v3/r2/<bucket>/blobs/<blob-id>`
  and the per-bucket `v3/r2/miniflare-R2BucketObject/<hash>.sqlite` metadata
  database. The metadata database is what carries object keys, ETags, HTTP
  metadata and custom metadata (including `open-ssl-cipher`, `open-ssl-key` and
  `open-ssl-version` for encrypted objects), so the raw tree is required for a
  faithful restore.
- **Manifest**: SHA-256 and size of every payload file, per-table row counts,
  the migration list, drift against `crates/fullboard/worker/migrations`, and
  the R2 object inventory with a SHA-256 per object body.

Not covered:

- Durable Object state (`v3/do`), queue state, cache, KV, Flagship and
  observability state.
- Secrets and `.dev.vars` — in particular `_APP_OPENSSL_KEY_V1` and any
  `_APP_OPENSSL_KEY_V<n>`.
- Remote D1, remote R2 or any Cloudflare account state.

## 2. Prerequisites

- Run from a checkout of this repository. The script resolves the Worker
  directory from its own location, so it works from any current directory.
- `python3` with the standard `sqlite3` module. Python 3.8 or later is enough;
  this machine used Python 3.12.3 with SQLite 3.45.1.
- `sha256sum` (GNU coreutils) or `shasum` (macOS).
- Optional: the pinned Wrangler at
  `crates/fullboard/worker/node_modules/.bin/wrangler` for the supplementary
  `d1 export` and for post-restore validation. The harness itself does not
  require Node, Wrangler or the Worker bundle. If the config or database name
  is not the tracked one, set `FULLBOARD_BACKUP_WRANGLER_CONFIG` and
  `FULLBOARD_BACKUP_D1_NAME` (and, for a non-default state path,
  `FULLBOARD_BACKUP_D1_FILE`).
- Free disk space at least the size of the local state (the harness makes a
  full copy; there is no incremental or deduplicated mode). Check before a
  large backup:

  ```sh
  du -sh crates/fullboard/worker/.wrangler/state
  df -h .
  ```

The backup contains password hashes and sealed secrets from D1. The script sets
`umask 077` and creates private files, but it does not encrypt the backup.
Encrypt it (for example with `age` or `gpg`) before moving it off the host, and
store it with the same care as a production dump.

## 3. Local state layout

With Wrangler 4.166.0 and `wrangler dev`, the relevant paths are:

```text
crates/fullboard/worker/.wrangler/state/
  v3/
    d1/miniflare-D1DatabaseObject/
      metadata.sqlite                    Miniflare's D1 namespace metadata
      <hash>.sqlite                      The D1 database file used by PLATFORM
    r2/
      miniflare-R2BucketObject/
        metadata.sqlite                  Miniflare's R2 namespace metadata
        <hash>.sqlite                    Per-bucket object metadata (_mf_objects)
      fullboard-files-local/blobs/<id>   Object bodies (content-addressed)
      fullboard-functions-local/blobs/<id>
      fullboard-sites-local/blobs/<id>
      fullboard-builds-local/blobs/<id>
      fullboard-avatars-local/blobs/<id>
    do/...                               Durable Object SQLite (not backed up)
    cache/, kv/, flagship/, observability/, ...
```

`<hash>` is derived by Miniflare from the D1 `database_id` / bucket name in
`wrangler.toml`. A restore therefore only works with the **same** Wrangler
configuration: the same `database_id` and the same bucket names. If those
change, Miniflare looks for differently named files and ignores the restored
ones.

The D1 database is selected by table content, not by file name: the harness
accepts a `*.sqlite` that contains `d1_migrations` or `platform_projects`. If a
state holds more than one D1 database, it stops and asks for
`FULLBOARD_BACKUP_D1_FILE`.

## 4. Exact commands

All commands below are local. Replace `$STATE` if the Worker was started with
`--persist-to`:

```sh
cd /path/to/fullboard
export STATE=crates/fullboard/worker/.wrangler/state
export STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
export OUT="$HOME/fullboard-backups/$STAMP"
```

### 4.1 Back up

```sh
crates/fullboard/migration/backup-local.sh backup "$STATE" "$OUT"
```

The output directory must be absent or empty. The command writes the D1
snapshot, the R2 tree, the manifest and `manifest.sha256`, then verifies the
result automatically. `--no-verify` skips that final pass; `--no-wrangler`
skips the optional Wrangler export.

Expected result on the tracked local state (numbers move with the state):

```text
backup-local: D1 snapshot (mode=ro) from v3/d1/miniflare-D1DatabaseObject/<hash>.sqlite
backup-local: wrote /home/.../fullboard-backups/20261124T223604Z
D1: 146 rows in 166 tables, 99 migrations, integrity ok
D1 migrations: 99 applied, 118 files in the repo, 19 pending, 0 unknown
R2: 0 objects in 0 bucket(s), 0 bytes
Warnings: 1 (see manifest.json)
backup-local: verified /home/.../fullboard-backups/20261124T223604Z
```

`d1/wrangler-export.status` explains the optional export. Wrangler 4.166.0's
`d1 export --local` refuses a database that contains FTS5 virtual tables
(`cannot export databases with Virtual Tables (fts5)`), and the current schema
has them. The harness detects this and skips the export; the SQLite snapshot is
the authoritative artifact. When the database has no virtual tables and the
state is the config's own `.wrangler/state`, the export runs and adds
`d1/wrangler-export.sql`.

### 4.2 Verify a backup

```sh
crates/fullboard/migration/backup-local.sh verify "$OUT"
```

`verify` performs all of the following and exits non-zero on the first failure:

1. Recomputes every hash in `manifest.sha256`.
2. Checks that every file in `manifest.json` exists with the recorded SHA-256
   and that no unlisted file was added.
3. Runs `PRAGMA integrity_check` on the D1 snapshot and compares the table row
   counts and migration list with the manifest.
4. Recomputes the R2 inventory and requires an exact match with `r2/info.json`
   and `r2/objects.jsonl`.
5. Fails if any object listed in the R2 metadata has a missing blob.

### 4.3 Row counts of a state

```sh
crates/fullboard/migration/backup-local.sh tables "$STATE"
```

It prints every table and its row count, then the summary:

```text
d1_migrations	99
platform_account_tokens	0
...
INTEGRITY	ok
TABLES	166
TOTAL	146
MIGRATIONS	99
```

To compare a backup with a restored copy, run `tables` on both and diff the
output:

```sh
crates/fullboard/migration/backup-local.sh tables "$STATE" > /tmp/tables-before.tsv
crates/fullboard/migration/backup-local.sh tables "$RESTORED" > /tmp/tables-after.tsv
diff -u /tmp/tables-before.tsv /tmp/tables-after.tsv
```

When the source state no longer exists, `verify` is the source of truth: the
manifest contains the same table/row/migration data that `tables` prints.

### 4.4 Restore into a fresh directory

```sh
crates/fullboard/migration/backup-local.sh restore "$OUT" /tmp/fullboard-restore-check
```

`restore` verifies the backup first, refuses a non-empty target unless
`--force` is given, copies the D1 file back to its original relative path and
copies the R2 tree, then re-checks the restored D1 row counts and the R2
inventory. It prints the restored row counts and summary. `--force` deletes and
recreates the target directory; it does not merge.

A restore does **not** apply migrations. The snapshot has the migration state
at backup time; `d1.migrationDrift.missingFromDatabase` lists files the
repository has that the snapshot does not. If the current Worker needs them,
apply them to the restored copy before starting it:

```sh
cd crates/fullboard/worker
./node_modules/.bin/wrangler d1 migrations apply PLATFORM --local \
  --persist-to /tmp/fullboard-restore-check -y
```

### 4.5 Validate the restored state with Wrangler

The restored directory is a complete `--persist-to` target: it contains `v3/`.
Use it without touching the live state:

```sh
cd crates/fullboard/worker

./node_modules/.bin/wrangler d1 execute PLATFORM --local \
  --persist-to /tmp/fullboard-restore-check \
  --command "SELECT count(*) AS migrations FROM d1_migrations; \
             SELECT count(*) AS projects FROM platform_projects;"

./node_modules/.bin/wrangler r2 object get \
  fullboard-files-local/<object-key> \
  --local --persist-to /tmp/fullboard-restore-check \
  --file /tmp/restored-object
```

The D1 command printed `migrations: 99` and `projects: 2` for the tracked local
state when this document was written. The R2 command returned the original
bytes and custom metadata for a local fixture state during validation.

To run the Worker against the restored state:

```sh
cd crates/fullboard/worker
./node_modules/.bin/wrangler dev \
  --persist-to /tmp/fullboard-restore-check \
  --test-scheduled
```

`wrangler dev` runs the build first. Then check:

```sh
curl -s http://127.0.0.1:8787/v1/health/db
curl -s http://127.0.0.1:8787/v1/health/storage
curl -s http://127.0.0.1:8787/v1/locale
```

### 4.6 Restore over the live local state

Stop `wrangler dev` first. To replace the state in place:

```sh
crates/fullboard/migration/backup-local.sh restore "$OUT" "$STATE" --force
```

Read the limits before doing this. `--force` removes the entire target,
including `v3/do`, `v3/cache`, `v3/kv` and queue state that the backup does not
contain. Prefer restoring to a fresh directory and using `--persist-to`; use
the in-place form only when losing that local ephemeral state is acceptable.

## 5. Consistency and RPO/RTO

There is no cross-store snapshot API in Miniflare. The harness orders the work
as follows:

1. Take a consistent D1 snapshot (SQLite online backup; a point-in-time
   transaction boundary).
2. Snapshot the R2 metadata databases.
3. Copy every R2 blob referenced by those metadata snapshots, plus any extra
   blob files present.
4. Write the manifest and verify.

Consequences:

- A writer may keep running. D1 is consistent as of the start of its snapshot.
- R2 is consistent as of the metadata snapshots, with all referenced blobs
  copied afterwards. A blob deleted between the metadata snapshot and the copy
  is reported in `r2/info.json` as a missing blob; `verify` fails rather than
  claiming a complete backup.
- D1 and R2 are **not** one atomic snapshot. The skew is the time between step 1
  and step 2 (normally seconds). Stop the dev server if an exact cross-store
  point is required.
- The D1 snapshot and the R2 metadata snapshots cannot be correlated by a
  bookmark; the manifest records the wall-clock creation time and both stores'
  content for later comparison.

Proposed local-development objectives — not a production commitment, and not
configured on a schedule:

| Data | RPO | RTO | Basis |
|---|---|---|---|
| D1 `PLATFORM` | Time since the last manual backup | Minutes | Restore the snapshot, verify row counts and migrations |
| R2 objects | Time since the last manual backup | Minutes | Copy the raw tree back; per-object restore is not supported |
| D1 + R2 together | The older of the two, plus the D1→R2 skew | Minutes | Both artifacts are in the same backup directory |
| Durable Objects, queues, cache, KV | Not covered | Reconnect / reconstruct | DO state is ephemeral; the D1 outbox and scheduler recover queued work |
| Secrets, `.dev.vars` | External secret store | Minutes | The backup deliberately excludes them |

## 6. Manifest fields

`manifest.json` is deterministic JSON with sorted keys. The fields that matter
for restore decisions:

| Field | Meaning |
|---|---|
| `format`, `formatVersion` | `fullboard-local-backup`, currently `1` |
| `createdUtc` | UTC timestamp written after the snapshots |
| `state` | Basename of the source state directory |
| `d1.relativePath` | Path the D1 snapshot must be restored to inside the state |
| `d1.sha256`, `d1.size` | Checksum and size of `d1/database.sqlite` |
| `d1.integrity` | `PRAGMA integrity_check` result, normally `ok` |
| `d1.tables`, `d1.rowCount` | Per-table counts and their sum |
| `d1.migrations`, `d1.migrationCount` | `d1_migrations` names and count |
| `d1.repoMigrationCount`, `d1.migrationDrift` | Migration files in the repository and the difference from the database |
| `d1.snapshotMethod` | `mode=ro` or `query_only` |
| `d1.wranglerExport` | `ok`, `skipped` or `failed`, with the reason |
| `r2.buckets` | Per-bucket object count, bytes and metadata file |
| `r2.objectCount`, `r2.totalBytes` | Totals |
| `r2.missingBlobs` | Objects whose blob file was absent; must be empty |
| `r2.metadataSnapshots` | Relative paths of the per-bucket metadata snapshots |
| `files` | Every payload file with size and SHA-256 |
| `warnings` | Non-fatal findings, including the DO-state exclusion |
| `limits` | A copy of the main limits below |

`manifest.sha256` covers every file except itself, including `manifest.json`.
`d1/tables.tsv` is the human-readable form of `d1.tables`; `d1/summary.tsv` has
the same totals printed by `tables`.

## 7. Restore validation checklist

After `restore`, before trusting the state:

1. `backup-local.sh verify "$OUT"` exits 0.
2. `tables` on the restored state matches the backup's `d1/tables.tsv` and
   summary (or the source state, if it still exists).
3. `wrangler d1 execute PLATFORM --local --persist-to <restored>` reports the
   expected `d1_migrations` count and a known row (for example the `console`
   project in `platform_projects`).
4. `wrangler r2 object get <bucket>/<key> --local --persist-to <restored>`
   returns the original bytes for at least one object, ideally one encrypted
   object created by the Worker.
5. With `wrangler dev --persist-to <restored>`, `/v1/health/db`,
   `/v1/health/storage`, `/v1/health/cache` and `/v1/health/pubsub` return 200,
   and a known tenant read succeeds.
6. An encrypted object still opens. If it does not, the matching
   `_APP_OPENSSL_KEY_V<n>` is missing from the environment; the bytes and the
   wrapped key metadata may still be intact.
7. The next cron tick has no schema error (`platform_worker_jobs` and the
   `wrangler tail` output).

## 8. Limits

These are inherent to the local state and the harness, not bugs:

1. **R2 custom metadata is only in the metadata SQLite.** The raw
   `r2/state/.../miniflare-R2BucketObject/*.sqlite` snapshots carry
   `http_metadata` and `custom_metadata`, including the `open-ssl-*` entries.
   `r2/objects.jsonl` is an inventory for inspection, not a restore source.
   Copying `r2/state/<bucket>/blobs/<id>` alone, or importing object bytes with
   a plain file copy or `wrangler r2 object put`, loses the metadata and makes
   encrypted objects undecryptable. Restore the whole raw tree.
2. **Durable Object state is not backed up.** `v3/do` is excluded. Realtime
   sockets/subscriptions and MQTT in-flight state are ephemeral: clients
   reconnect, and durable MQTT cursors and connection leases live in D1. An
   in-place `--force` restore deletes the current DO state.
3. **Encrypted objects remain ciphertext.** The backup contains the bytes and
   the wrapped key version in R2 custom metadata, but not the instance key.
   Without the matching `_APP_OPENSSL_KEY_V<n>`, the API cannot decrypt the
   object. Sealed values in D1 (MFA secrets, project keys, webhook secrets,
   OAuth tokens) have the same dependency. Store the key separately and
   restore it before serving traffic.
4. **Whole-database restore only.** There is no per-table, per-tenant or
   per-project selection. `restore` replaces the D1 file and the R2 tree, or
   refuses. `--force` deletes the target first; it never merges.
5. **Not a production backup.** This harness has no remote mode and no
   schedule. For production D1 use `wrangler d1 export --remote` and Time
   Travel; for production R2 use an S3-compatible copy that preserves
   metadata. See [`docs/operations.md`](operations.md) §3 and §4.
6. **Same Wrangler configuration required.** The D1 file name is derived from
   `database_id`; the per-bucket metadata file names are derived from the
   bucket names. Restoring under a different `wrangler.toml` leaves the files
   where Miniflare will not look for them. Restore with the same binding names
   and ids, and with a Miniflare/SQLite generation that can open the snapshot;
   otherwise treat the backup as an archive only.
7. **Queue, cache, KV, Flagship and observability state are not included.**
   The local queue is simulated; the D1 outbox and scheduled recovery are the
   durable paths. A lost local queue does not need a restore.
8. **No incremental copies and no deduplication.** Every backup copies every
   blob. Disk use is roughly the size of `v3/d1` plus `v3/r2`; check free space
   first.
9. **Wrangler's local export cannot handle this schema.** Wrangler 4.166.0
   refuses `d1 export --local` when the database contains FTS5 virtual tables
   (the current schema has them). The SQLite snapshot is used instead; the
   optional export is skipped with a reason in `d1/wrangler-export.status`.
10. **Verification needs SQLite FTS5 support.** If the host Python lacks FTS5,
    row counts for the virtual tables are recorded as `?` with a note instead
    of failing the backup. Restore verification still compares like with like;
    treat the `?` rows as a verification-tool limitation, not a data error.
11. **Orphan blobs can be present.** A blob may be copied after its object was
    deleted from the metadata snapshot. It is harmless on restore and is
    reported as a warning. A *missing* blob is a hard verification failure.
    If identical bytes exist in more than one bucket, the per-bucket metadata
    file cannot always be attributed to one bucket; those objects are listed
    under `unmapped` in the inventory. The raw tree still restores them
    correctly, because Miniflare looks them up through the metadata database.
12. **Backup confidentiality is the operator's job.** Files are mode 0600 by
    default, but a backup directory can be copied; encrypt it and delete
    plaintext copies when they are no longer needed. The manifest is an
    integrity check, not a signature: `verify` detects accidental corruption,
    not a deliberate rewrite of both the files and `manifest.sha256`.

## 9. Failure handling and exit codes

| Situation | Behaviour |
|---|---|
| No `v3` directory | Exit 1, explains the expected layout |
| No D1 SQLite file | Exit 1; the state is not usable for a D1 backup |
| More than one D1 database | Exit 1, lists candidates; set `FULLBOARD_BACKUP_D1_FILE` |
| Output directory not empty | Exit 1; choose a new directory |
| Output inside the state (or vice versa) | Exit 1; prevents recursive copies |
| `PRAGMA integrity_check` fails | Exit 1; the source or snapshot is corrupt |
| D1 snapshot cannot open (busy/locked) | Stop `wrangler dev` and retry; the online-backup API normally works with a running writer |
| Missing R2 blob | Backup records a warning; the default auto-verify (or any later `verify`/`restore`) fails |
| Backup checksum mismatch | `verify` exits 1 and names the file |
| Target state not empty | `restore` exits 1 unless `--force` |
| `--force` target is `/`, `$HOME`, a working directory or a symlink | Exit 1 |
| Wrangler export fails | Warns; the SQLite snapshot remains valid |
| Missing Python or `sqlite3` module | Exit 1 before touching any file |

Exit codes: `0` success, `1` operational failure, `2` usage error.

If a backup fails part-way, the output directory is left with the files written
so far and no `manifest.sha256` (or an incomplete one); do not treat it as a
backup. Delete it and run again into a new directory.

## 10. Round-trip test

The fixture test needs bash, `python3` with `sqlite3` and standard Unix
utilities, but no Worker bundle, Node, Wrangler or Cloudflare credential:

```sh
crates/fullboard/migration/fixtures/backup-local-roundtrip.sh
```

It creates a temporary state with a seeded D1 database (`d1_migrations`,
`platform_projects`, two application tables), an R2 tree with a single-part
object, an empty object and custom metadata, plus a fake Durable Object state.
It then:

1. backs the state up and verifies the backup;
2. compares `tables` output with the expected counts;
3. checks the manifest's row count, migration drift and R2 inventory;
4. restores into a fresh directory and compares table counts, the D1 bytes,
   blob bytes and R2 custom metadata;
5. confirms the DO state was **not** restored;
6. confirms a second restore without `--force` is refused and `--force` works;
7. corrupts a copied blob and confirms `verify` rejects the backup.

Expected final line: `PASS: backup/verify/restore round trip`. Set `KEEP=1` to
keep the temporary directory for inspection. The fixture runs in a path that
contains a space, so it also exercises quoting.

Contributor checks:

```sh
bash -n crates/fullboard/migration/backup-local.sh
shellcheck -S warning crates/fullboard/migration/backup-local.sh
bash -n crates/fullboard/migration/fixtures/backup-local-roundtrip.sh
shellcheck -S warning crates/fullboard/migration/fixtures/backup-local-roundtrip.sh
```

## 11. Relationship to production backups

This harness is intentionally local-only. The production positions in
[`docs/operations.md`](operations.md) are different:

| Need | Local harness | Production |
|---|---|---|
| D1 backup artifact | `d1/database.sqlite` + optional Wrangler export | `wrangler d1 export <name> --remote --compatibility=d1` (§3.2) |
| D1 point-in-time | Not available | `wrangler d1 time-travel` within 30 days (§3.5) |
| R2 objects + metadata | Raw miniflare tree | S3-compatible copy with `--metadata`, or `copy-object --metadata-directive COPY` (§4) |
| Restore scope | Whole local state | Scratch database or whole-database Time Travel |
| Secrets | Excluded | Password manager / `wrangler secret put` (§8) |

Do not present a local restore as a production recovery, and do not upload a
local backup to a production bucket without encrypting it and reviewing its
contents: it contains the same class of secrets as a production D1 dump.
