# Local backup/restore drill — seeded D1 + R2 state

| | |
|---|---|
| Date (UTC) | 2026-11-24 |
| Repository | `work/migration-rust-cloudflare`, HEAD `7b5f462865edf5a6ac50788cb2462e74202214be` plus working-tree changes |
| Tool under test | [`crates/fullboard/migration/backup-local.sh`](../crates/fullboard/migration/backup-local.sh) |
| Round-trip fixture | [`crates/fullboard/migration/fixtures/backup-local-roundtrip.sh`](../crates/fullboard/migration/fixtures/backup-local-roundtrip.sh) |
| Wrangler | 4.166.0 (the version pinned in `crates/fullboard/worker/package-lock.json`) |
| Runtime | Python 3.12.3 with SQLite 3.45.1, Node 24.22.2, GNU coreutils, Linux |
| State | Fresh Miniflare v3 state under `/tmp/opencode/fullboard-backup-drill` |
| Migration set | 124 SQL files, pinned tree digest `448179dfc8de27459e47852eb6657da024db63f3badeeb258952d2b49d0a0559`, last file `0139_compute_deployment_lookup.sql` |
| Result | **Pass.** Backup, verify and restore are exact; `--force` works; the non-empty guard and corrupted-manifest negatives are rejected |

The drill uses the real schema, the real fixture importers and the real R2
metadata format. It does **not** use the PHP reference stack, any remote
Cloudflare resource, or a production backup product.

> The working tree's migration directory was being edited while this drill ran.
> The drill therefore pinned one snapshot of the migration tree by content
> digest and applied exactly that snapshot. The repository may contain newer
> migration files by the time you read this; re-run the steps below against the
> current tree and expect the counts to move. The backup manifest's drift check
> was pointed at the same pinned snapshot, so its `0 pending / 0 unknown` result
> describes the drilled state, not a promise about today's tree.

## 1. What was seeded

A fresh state was created, all 124 pinned migrations were applied with the
pinned Wrangler, then the following existing fixtures/importers were used:

| Fixture | Importer | Result in the state |
|---|---|---|
| `catalog-projects-projects.jsonl` | `projects-sql` | 3 catalog projects (plus the `console` project created by migration `0001`) |
| `catalog-projects-teams.jsonl` | `teams-sql` | 2 teams |
| `catalog-projects-users.jsonl` | `users-sql` | 5 users, 5 memberships, 5 sessions |
| `record-relations` project document (as in `record-relations-proof.mjs`) | `projects-sql` | 1 project |
| `record-relations-databases.jsonl` | `databases-sql` | 1 database |
| `record-relations-collections.jsonl` | `collections-sql` | 2 collections / 5 schema attributes |
| `record-relations-records.jsonl` | `records-sql` | 4 records and 3 relationship rows |
| `storage-acl-projects.jsonl` | `projects-sql` | 2 storage projects |
| `storage-acl-buckets.jsonl` | `storage-sql` | 6 buckets |
| local `drill-file.jsonl` (same schema; no file fixture exists in the repo) | `storage-sql` | 1 ready file row for `parity-storage-a` / `storage-acl-any` |

Two R2 objects were then written through Miniflare into the configured
`fullboard-files-local` bucket:

| Object key | Bytes | ETag (MD5) | SHA-256 | Custom metadata |
|---|---:|---|---|---|
| `fullboard/imports/6f1b9405e5503c3bc6d5c7d0ec29ea7817559e73ce57c1ea37034d0facc81bf1` | 55 | `9625d896ba867ae140807f1182cbe84b` | `da8bbfac308d997b7dd017f9d87a623b100a91a4faef30050aa6bd48c6595c9f` | `drill=backup-local`, `source=storage-sql-import`, `sha256=da8bbfac…` |
| `backup-drill/custom-metadata.txt` | 29 | `c2475b4740655b7309f23e55d603b926` | `d2c14b219386152acd96cde98d2b70fbaacbd7b8f25338101f699d4dfecad77f` | `drill=backup-local`, `purpose=custom-metadata-preservation`, `k=v` |

The first object is the stored body for the imported file row; its D1
`object_key` points at it. The second tests preservation of an object that has
no D1 row.

## 2. Measured results

### 2.1 Command durations

| Step | Measured | Notes |
|---|---:|---|
| Apply 124 migrations | 118,686 ms (118.7 s) | `wrangler d1 migrations apply --local`, one fresh state |
| Seed importers + `d1 execute` | 32,997 ms (33.0 s) | 10 importer/SQL calls (file includes D1 statement execution) |
| `backup-local.sh backup` | 4,995 ms (5.0 s) | A repeat backup of the same state took 4,209 ms |
| `backup-local.sh verify` | 813 ms | Recomputes every checksum and the R2 inventory |
| `backup-local.sh restore` (fresh target) | 1,747 ms (1.7 s) | Includes the tool's own pre-restore verify |
| `backup-local.sh restore` (non-empty, no `--force`) | 1,278 ms | Exit 1; no target files changed |
| `backup-local.sh restore --force` | 3,203 ms (3.2 s) | Includes verify, delete and copy |
| Synthetic `backup-local-roundtrip.sh` | 6,901 ms (6.9 s) | `PASS: backup/verify/restore round trip` |

Durations are wall-clock on a shared development machine while another process
was editing the repository. Treat them as order-of-magnitude local numbers, not
a performance SLA.

The synthetic fixture was run first, to validate the harness before building the
seeded state:

```sh
crates/fullboard/migration/fixtures/backup-local-roundtrip.sh
```

It exited 0 in 6.9 s. Its output, with the random temporary path abbreviated,
was:

```text
warning: Durable Object state (<tmp>/state/v3/do) is not backed up; see docs/backup-restore.md
ok: backup completed
ok: verify accepted the fresh backup
ok: tables reports the seeded row counts
ok: manifest records row counts, migrations and R2 objects
warning: Durable Object state, queues, cache and KV were not restored; see docs/backup-restore.md
ok: restore completed
ok: restored R2 metadata preserves custom metadata
ok: restore refuses a non-empty target without --force
warning: Durable Object state, queues, cache and KV were not restored; see docs/backup-restore.md
ok: restore --force replaces the target
ok: verify rejects a corrupted backup
PASS: backup/verify/restore round trip
```

### 2.2 Artifact sizes

| Artifact | Bytes | Human |
|---|---:|---|
| Source state (including WAL) | 9,837,804 | ~9.4 MiB |
| Backup directory (apparent bytes) | 2,872,940 | ~2.7 MiB |
| D1 snapshot (`d1/database.sqlite`) | 2,772,992 | ~2.6 MiB |
| R2 blobs | 84 | 84 B |
| Restored state | 2,809,940 | ~2.7 MiB |

The backup contains 16 files. The state is larger than the backup because the
source still has an uncheckpointed WAL; the backup's online snapshot is
self-contained and checkpoints into a compact database.

### 2.3 D1 facts

```text
D1: 323 rows in 229 tables, 124 migrations, integrity ok
D1 migrations: 124 applied, 124 files in the repo, 0 pending, 0 unknown
R2: 2 objects in 1 bucket(s), 84 bytes
```

`PRAGMA integrity_check` returned `ok`; `PRAGMA foreign_key_check` returned no
rows. The D1 snapshot SHA-256 is:

```text
b7a0be960760786c473b04cae2cdcc53626e790b9c887c40d615e0d48d25c61d
```

Key table counts from `backup-local.sh tables "$STATE"`:

| Table | Rows |
|---|---:|
| `d1_migrations` | 124 |
| `platform_projects` | 7 |
| `platform_project_keys` | 2 |
| `platform_users` | 5 |
| `platform_teams` | 2 |
| `platform_memberships` | 5 |
| `platform_sessions` | 5 |
| `platform_jwt_session_owners` | 5 |
| `platform_mfa` | 5 |
| `platform_database_catalog` | 1 |
| `platform_collection_catalog` | 2 |
| `platform_collection_schema` | 5 |
| `platform_data_records` | 4 |
| `platform_record_relations` | 3 |
| `platform_storage_buckets` | 6 |
| `platform_storage_files` | 1 |
| `platform_projects_search` | 6 |
| `platform_users_search` | 5 |
| `platform_teams_search` | 2 |
| `platform_memberships_search` | 5 |

### 2.4 Restored equality

The drill compared the source, the backup and the restored target with an
independent script that:

1. opens each D1 database read-only and checks `integrity_check` and
   `foreign_key_check`;
2. hashes every table's sorted rows (including FTS5 shadow tables) into one
   content digest;
3. compares the migration list and every table row count;
4. reads `_mf_objects` from the R2 metadata SQLite and compares keys, sizes,
   ETags, HTTP metadata and custom metadata;
5. hashes every R2 blob body.

Result:

| Check | Source | Backup | Restored |
|---|---|---|---|
| `integrity_check` | `ok` | `ok` | `ok` |
| `foreign_key_check` violations | none | none | none |
| Tables | 229 | 229 | 229 |
| Rows | 323 | 323 | 323 |
| Migrations | 124 | 124 | 124 |
| D1 content digest | `a5e3e1ceb21205a84eb7a7e94a6a3afc651a2673092a629fd437247fe0581124` | same | same |
| D1 file SHA-256 | — | `b7a0be96…25c61d` | `b7a0be96…25c61d` |

`sourceEqualsBackup`, `sourceEqualsRestored`, `backupEqualsRestored` and
`r2SourceEqualsRestored` all returned `true`.

A second, runtime-level read against the restored directory with the pinned
Wrangler and the real `wrangler.toml` returned:

```text
migrations: 124, projects: 7, users: 5, records: 4, files: 1
```

`wrangler r2 object get fullboard-files-local/<key> --local
--persist-to "$RESTORED"` returned the 55-byte object, and its SHA-256 matched
the seeded file (`da8bbfac308d997b7dd017f9d87a623b100a91a4faef30050aa6bd48c6595c9f`).

### 2.5 Negative checks

| Negative | Exit | Observed |
|---|---:|---|
| Restore into a non-empty target without `--force` | 1 | `backup-local: target directory is not empty: … (use --force to replace it)` |
| Corrupt `manifest.json` without updating `manifest.sha256` | 1 | `sha256sum: WARNING: 1 computed checksum did NOT match`; `backup-local: checksum verification failed` |
| Corrupt `d1.sha256` in `manifest.json`, then regenerate `manifest.sha256` | 1 | `backup-local: D1 snapshot checksum does not match the manifest` |
| Synthetic fixture: append a byte to an R2 blob | 1 | `verify rejects a corrupted backup` |
| `restore --force` after the refusal | 0 | Target deleted and recreated; equality checks passed again |

No checksum or integrity check failed on the positive path. All failures above
were deliberate negatives and were rejected without modifying the source state.

### 2.6 Optional Wrangler export

The backup records:

```text
skipped: 13 virtual table(s); wrangler 4.166.0 d1 export --local refuses fts5 virtual tables
```

This is expected for the current schema: Wrangler 4.166.0 refuses to export a
database containing FTS5 virtual tables. The SQLite online snapshot is the
authoritative artifact and was verified independently. This is a skipped
supplementary export, not a backup failure.

## 3. RPO/RTO assumptions

This is a local, on-demand harness. The drill installs no schedule, so it does
not by itself establish an RPO. The assumptions below describe what the measured
run can and cannot support.

### 3.1 RPO

- **D1** is snapshotted with the SQLite online-backup API. The snapshot is a
  transaction boundary at the start of the backup; a concurrent local writer
  does not make the snapshot internally inconsistent.
- **R2** metadata is snapshotted after D1, and blobs are copied afterwards. A
  write or delete between the D1 snapshot and the R2 metadata snapshot is not
  represented atomically across the two stores.
- Therefore, for a schedule that runs every *N* minutes:
  - D1 RPO ≈ *N* + backup duration;
  - R2 RPO ≈ *N* + backup duration;
  - cross-store RPO = the older store plus the D1→R2 skew. The skew was not
    separately instrumented; for this small state it is within the 5.0 s backup
    window. Stop writers if an exact cross-store point is required.
- With no schedule, the effective RPO is "time since the last manual run", as
  in this drill.

### 3.2 RTO

- Measured local restore: **1.7 s** for 2.87 MB, 323 rows and 2 R2 objects,
  including the tool's pre-restore verification.
- Measured `--force` in-place replacement: **3.2 s** (includes verify, delete
  and copy).
- Add operator time to provision the target, restore secrets and start
  Wrangler. Add transfer and decryption time if the backup is moved off-host.
- These numbers are for a tiny state. Do not extrapolate them linearly to a
  production D1/R2 size; the copy and verification cost grows with bytes and
  object count.

| Data | RPO assumption | RTO assumption | Basis |
|---|---|---|---|
| D1 `PLATFORM` | Since the last scheduled/manual backup | Seconds locally; minutes including operator | Measured above |
| R2 objects + metadata | Since the last scheduled/manual backup | Seconds locally | Raw tree restore; whole bucket set only |
| D1 + R2 together | Older store + D1→R2 skew | Same restore window | One backup directory, but not an atomic cross-store snapshot |
| Durable Objects, queues, cache, KV | Not covered | Reconnect / reconstruct | Excluded by design; see §4 |
| Secrets and `.dev.vars` | Not covered | Must be restored separately | The backup deliberately excludes them |
| Remote D1/R2 | Not covered | Not measured | This harness never passes `--remote` |

## 4. What is not covered

1. **Durable Objects.** `v3/do` is not in the backup and is not restored. The
   tool prints a warning. Realtime/MQTT in-flight state is lost; durable MQTT
   cursors and leases that live in D1 are restored.
2. **Queues.** Local simulated queue state and remote queue state are not
   backed up. The D1 outbox and scheduler are the intended recovery path; a
   queue that was mid-delivery is not replayed by this drill.
3. **Cache, KV, Flagship and observability state.** These live under `v3/` but
   outside `v3/d1` and `v3/r2`; they are excluded.
4. **Secrets.** `.dev.vars` and `_APP_OPENSSL_KEY_V<n>` are not in the backup.
   Encrypted R2 objects remain ciphertext and sealed D1 values remain sealed;
   restore the matching key before serving traffic.
5. **Remote Cloudflare state.** No remote D1, remote R2, Time Travel, account,
   Access, or queue configuration is touched. This is not a production backup
   procedure; see [`docs/backup-restore.md`](backup-restore.md) §11 and
   [`docs/operations.md`](operations.md).
6. **Whole-database restore only.** There is no per-table, per-project,
   per-bucket or per-object restore. `--force` replaces the target; it never
   merges.
7. **Same Wrangler configuration.** The D1 file name derives from `database_id`
   and the R2 metadata file names derive from bucket names. Restore under the
   same bindings, names and ids. In this drill the R2 bucket was
   `fullboard-files-local`, matching `wrangler.toml`.
8. **Backup confidentiality and authenticity.** The backup contains password
   hashes and sealed secrets. It is not encrypted. `manifest.sha256` detects
   accidental corruption; it is not a signature and cannot detect a deliberate
   rewrite of both the payload and the manifest. Encrypt the directory before
   moving it and delete plaintext copies afterwards.
9. **Wrangler logical export.** The optional `wrangler d1 export --local` is
   skipped because the schema contains FTS5 virtual tables. The SQLite snapshot
   remains valid and is the restore source.
10. **A running writer is safe for D1 but not for cross-store atomicity.** See
    §3.1. For an exact point-in-time pair, stop `wrangler dev` before backing up.

## 5. Exact reproduction

The commands below reproduce the measured drill. Paths are examples; keep the
same state, backup and restore directories separate. Everything is local.

### 5.1 Variables and prerequisites

```sh
export REPO=/home/mabza/.t3/projects/fullboard
export WORK=/tmp/opencode/fullboard-backup-drill
export STATE="$WORK/state"
export BACKUP="$WORK/backup"
export RESTORED="$WORK/restored"

mkdir -p "$WORK/logs" "$STATE"
cd "$REPO"
df -h .
du -sh crates/fullboard/worker/.wrangler/state 2>/dev/null || true
```

Prerequisites: `bash`, `python3` with `sqlite3` and FTS5, `sha256sum`,
`md5sum`, Node 24, and the pinned dependencies in
`crates/fullboard/worker/node_modules` (`wrangler` 4.166.0 and `miniflare`).
The backup tool itself does not need Node or Wrangler, but this seeded drill
uses both to apply migrations and write R2 objects.

### 5.2 Pin the migration tree

The drill pins the migration set so a concurrent edit cannot change the schema
half-way through the run:

```sh
rm -rf "$WORK/migrations-snapshot"
mkdir -p "$WORK/migrations-snapshot"
cp -a "$REPO/crates/fullboard/worker/migrations/." "$WORK/migrations-snapshot/"

cd "$WORK/migrations-snapshot"
find . -maxdepth 1 -name '*.sql' -printf '%f\n' | LC_ALL=C sort |
  while IFS= read -r f; do
    printf '%s  %s\n' "$(sha256sum -- "$f" | awk '{print $1}')" "$f"
  done | sha256sum
find . -maxdepth 1 -name '*.sql' | wc -l
```

For this report the digest was
`448179dfc8de27459e47852eb6657da024db63f3badeeb258952d2b49d0a0559` over 124
files. A different current tree produces a different digest and count; record
whatever you get.

Create a temporary Wrangler config that points at the pinned copy but keeps the
tracked D1 identity:

```sh
cat > "$WORK/wrangler.drill.toml" <<EOF
name = "fullboard"
compatibility_date = "2026-11-19"

[[d1_databases]]
binding = "PLATFORM"
database_name = "fullboard-platform-local"
database_id = "00000000-0000-0000-0000-000000000000"
migrations_dir = "$WORK/migrations-snapshot"
EOF
```

### 5.3 Create the state and apply migrations

```sh
cd "$REPO/crates/fullboard/worker"
time CI=1 ./node_modules/.bin/wrangler d1 migrations apply \
  fullboard-platform-local --local --persist-to "$STATE" \
  --config "$WORK/wrangler.drill.toml"
```

Expected tail for this pinned set: `0139_compute_deployment_lookup.sql ✅`.
Re-check that the snapshot did not change:

```sh
cd "$WORK/migrations-snapshot"
find . -maxdepth 1 -name '*.sql' -print0 | LC_ALL=C sort -z |
  xargs -0 sha256sum | sha256sum
```

### 5.4 Seed projects, teams, users, records and a file

Create the blob and the local file fixture. The exact bytes matter for the
sizes below; reproduce them exactly to match the report:

```sh
mkdir -p "$WORK/fixtures"
printf 'fullboard backup drill attachment\n2026-11-24T23:21:55Z\n' \
  > "$WORK/fixtures/drill-attachment.txt"

BLOB="$WORK/fixtures/drill-attachment.txt"
SIZE=$(stat -c %s "$BLOB")
MD5=$(md5sum "$BLOB" | awk '{print $1}')
test "$SIZE" = 55
test "$MD5" = 9625d896ba867ae140807f1182cbe84b
```

The file fixture uses the same schema as the `storage-sql` importer. There is
no ready-made file fixture in the repository, so this one is local:

```sh
cat > "$WORK/fixtures/drill-file.jsonl" <<EOF
{"kind":"file","projectId":"parity-storage-a","file":{"\$id":"drill-file-1","\$sequence":"7050","\$createdAt":"2026-03-02T00:00:00.000+00:00","\$updatedAt":"2026-03-02T00:00:00.000+00:00","\$permissions":["read(\"any\")"],"bucketId":"storage-acl-any","name":"drill-attachment.txt","folder":"","key":"drill-attachment.txt","signature":"$MD5","mimeType":"text/plain","sizeOriginal":$SIZE,"sizeActual":$SIZE,"chunksTotal":1,"chunksUploaded":1,"encryption":false,"compression":"none"},"blob":"$BLOB"}
EOF
```

The record-relations proof uses a bare project document; reuse that shape:

```sh
printf '{"$id":"record-relations","name":"Record relations"}\n' \
  > "$WORK/fixtures/record-relations-project.jsonl"
```

Apply the fixtures with the real importer binary. The `projects-sql` mode reads
one bare project per line; the other modes read their own wrapped fixtures:

```sh
cd "$REPO/crates/fullboard/worker"
BIN="$REPO/target/debug/fullboard-migration"
FIX="$REPO/crates/fullboard/migration/fixtures"

seed() {
  name="$1"; mode="$2"; input="$3"
  "$BIN" "$mode" < "$input" > "$WORK/logs/seed-$name.sql"
  CI=1 ./node_modules/.bin/wrangler d1 execute \
    fullboard-platform-local --local --persist-to "$STATE" \
    --config "$WORK/wrangler.drill.toml" \
    --file "$WORK/logs/seed-$name.sql"
}

seed catalog-projects projects-sql "$FIX/catalog-projects-projects.jsonl"
seed catalog-teams teams-sql "$FIX/catalog-projects-teams.jsonl"
seed catalog-users users-sql "$FIX/catalog-projects-users.jsonl"
seed record-relations-project projects-sql "$WORK/fixtures/record-relations-project.jsonl"
seed record-relations-databases databases-sql "$FIX/record-relations-databases.jsonl"
seed record-relations-collections collections-sql "$FIX/record-relations-collections.jsonl"
seed record-relations-records records-sql "$FIX/record-relations-records.jsonl"
seed storage-projects projects-sql "$FIX/storage-acl-projects.jsonl"
seed storage-buckets storage-sql "$FIX/storage-acl-buckets.jsonl"
seed drill-file storage-sql "$WORK/fixtures/drill-file.jsonl"
```

Confirm the key rows before adding R2:

```sh
"$REPO/crates/fullboard/migration/backup-local.sh" tables "$STATE" |
  grep -E '^(d1_migrations|platform_projects|platform_users|platform_data_records|platform_record_relations|platform_storage_buckets|platform_storage_files)\b'
```

Expected: `124`, `7`, `5`, `4`, `3`, `6`, `1`.

### 5.5 Add the R2 objects with custom metadata

This script talks to Miniflare directly because `wrangler r2 object put` has no
custom-metadata flag. It uses the configured bucket name, not a binding label:

```sh
cat > "$WORK/put-objects.mjs" <<'JS'
import { readFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [stateDir, objectKey, blobPath] = process.argv.slice(2);
if (!stateDir || !objectKey || !blobPath) {
  throw new Error("usage: put-objects.mjs <state-dir> <object-key> <blob>");
}
const require = createRequire(resolve(process.cwd(), "package.json"));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");

const runtime = new Miniflare(
  convertV4MiniflareOptions({
    script: 'addEventListener("fetch", (event) => event.respondWith(new Response("ok")));',
    compatibilityDate: "2026-11-19",
    resourcePersistencePath: resolve(stateDir, "v3"),
    r2Buckets: ["fullboard-files-local"],
  }),
);
try {
  const bucket = await runtime.getR2Bucket("fullboard-files-local");
  const body = readFileSync(blobPath);
  await bucket.put(objectKey, body, {
    httpMetadata: { contentType: "text/plain" },
    customMetadata: {
      drill: "backup-local",
      source: "storage-sql-import",
      sha256: createHash("sha256").update(body).digest("hex"),
    },
  });
  await bucket.put("backup-drill/custom-metadata.txt", Buffer.from("backup drill sentinel object\n"), {
    httpMetadata: { contentType: "text/plain" },
    customMetadata: {
      drill: "backup-local",
      purpose: "custom-metadata-preservation",
      k: "v",
    },
  });
} finally {
  await runtime.dispose();
}
JS

cd "$REPO/crates/fullboard/worker"
node "$WORK/put-objects.mjs" "$STATE" \
  "fullboard/imports/6f1b9405e5503c3bc6d5c7d0ec29ea7817559e73ce57c1ea37034d0facc81bf1" \
  "$WORK/fixtures/drill-attachment.txt"
```

The resulting source state has two objects, 29 + 55 = 84 bytes, under
`fullboard-files-local/blobs/`.

### 5.6 Back up, verify, restore

```sh
cd "$REPO"

# Pin drift checking to the same snapshot that was applied.
FULLBOARD_BACKUP_MIGRATIONS_DIR="$WORK/migrations-snapshot" \
  crates/fullboard/migration/backup-local.sh backup "$STATE" "$BACKUP"

crates/fullboard/migration/backup-local.sh verify "$BACKUP"

crates/fullboard/migration/backup-local.sh restore "$BACKUP" "$RESTORED"
```

Expected summary:

```text
D1: 323 rows in 229 tables, 124 migrations, integrity ok
D1 migrations: 124 applied, 124 files in the repo, 0 pending, 0 unknown
R2: 2 objects in 1 bucket(s), 84 bytes
backup-local: verified …/backup
backup-local: restored …/backup -> …/restored
```

### 5.7 Refusal, second restore with `--force`, corrupted manifest

```sh
cd "$REPO"

# Must exit 1 and leave the target untouched.
if crates/fullboard/migration/backup-local.sh restore "$BACKUP" "$RESTORED"; then
  echo "unexpected success"; exit 1
else
  echo "refused as expected"
fi

# Second restore replaces the same target.
crates/fullboard/migration/backup-local.sh restore "$BACKUP" "$RESTORED" --force
```

Corrupt the outer manifest checksum (change a value, do not re-sign):

```sh
cp -a "$BACKUP" "$WORK/backup-corrupt-outer"
python3 - "$WORK/backup-corrupt-outer/manifest.json" <<'PY'
import json, sys
path = sys.argv[1]
manifest = json.load(open(path))
manifest["d1"]["rowCount"] += 1
open(path, "w").write(json.dumps(manifest, indent=2, sort_keys=True) + "\n")
PY
crates/fullboard/migration/backup-local.sh verify "$WORK/backup-corrupt-outer"
# exit 1: sha256sum mismatch; checksum verification failed
```

Corrupt the manifest's D1 digest and re-sign the outer checksum, to prove the
inner consistency check also runs:

```sh
cp -a "$BACKUP" "$WORK/backup-corrupt-inner"
python3 - "$WORK/backup-corrupt-inner/manifest.json" <<'PY'
import json, sys
path = sys.argv[1]
manifest = json.load(open(path))
manifest["d1"]["sha256"] = "0" * 64
open(path, "w").write(json.dumps(manifest, indent=2, sort_keys=True) + "\n")
PY
(cd "$WORK/backup-corrupt-inner" &&
  find . -type f ! -name manifest.sha256 -print | LC_ALL=C sort |
  while IFS= read -r f; do
    f="${f#./}"
    printf '%s  %s\n' "$(sha256sum -- "$f" | awk '{print $1}')" "$f"
  done > manifest.sha256)
crates/fullboard/migration/backup-local.sh verify "$WORK/backup-corrupt-inner"
# exit 1: D1 snapshot checksum does not match the manifest
```

### 5.8 Independent equality check

```sh
python3 - "$STATE" "$BACKUP" "$RESTORED" <<'PY'
import glob, hashlib, json, os, sqlite3, sys, urllib.parse

def d1(root):
    return [p for p in glob.glob(os.path.join(root, "v3/d1/miniflare-D1DatabaseObject/*.sqlite"))
            if not p.endswith("metadata.sqlite")][0]

def db(path):
    uri = "file:" + urllib.parse.quote(os.path.abspath(path)) + "?mode=ro"
    return sqlite3.connect(uri, uri=True)

def facts(path):
    c = db(path)
    names = [r[0] for r in c.execute(
        "select name from sqlite_master where type='table' and name not like 'sqlite_%' order by name")]
    h = hashlib.sha256()
    rows = 0
    for name in names:
        data = c.execute(f'select * from "{name}"').fetchall()
        rows += len(data)
        encoded = sorted(repr(tuple(b.hex() if isinstance(b, bytes) else b for b in row)) for row in data)
        h.update(name.encode() + b"\0")
        for row in encoded:
            h.update(row.encode() + b"\n")
    result = (c.execute("pragma integrity_check").fetchone()[0],
              len(c.execute("pragma foreign_key_check").fetchall()),
              len(names), rows,
              c.execute("select count(*) from d1_migrations").fetchone()[0],
              h.hexdigest())
    c.close()
    return result

def r2(root):
    result = []
    for path in glob.glob(os.path.join(root, "v3/r2/miniflare-R2BucketObject/*.sqlite")):
        if path.endswith("metadata.sqlite"):
            continue
        c = db(path)
        for key, size, etag, http, custom in c.execute(
            "select key, size, etag, http_metadata, custom_metadata from _mf_objects order by key"):
            result.append((key, size, etag, json.loads(http), json.loads(custom)))
        c.close()
    return result

source = facts(d1(sys.argv[1]))
backup = facts(os.path.join(sys.argv[2], "d1/database.sqlite"))
restored = facts(d1(sys.argv[3]))
assert source == backup == restored, (source, backup, restored)
assert r2(sys.argv[1]) == r2(sys.argv[3])
assert hashlib.sha256(open(os.path.join(sys.argv[2], "d1/database.sqlite"), "rb").read()).hexdigest() == \
       hashlib.sha256(open(d1(sys.argv[3]), "rb").read()).hexdigest()
print("source == backup == restored:", source)
print("R2 metadata equal:", True)
PY
```

Finally, confirm the restored state through Wrangler and the real config:

```sh
cd "$REPO/crates/fullboard/worker"
./node_modules/.bin/wrangler d1 execute fullboard-platform-local \
  --local --persist-to "$RESTORED" --config wrangler.toml \
  --command "SELECT (SELECT count(*) FROM d1_migrations) AS migrations,
                    (SELECT count(*) FROM platform_projects) AS projects,
                    (SELECT count(*) FROM platform_users) AS users,
                    (SELECT count(*) FROM platform_data_records) AS records,
                    (SELECT count(*) FROM platform_storage_files) AS files"

./node_modules/.bin/wrangler r2 object get \
  fullboard-files-local/fullboard/imports/6f1b9405e5503c3bc6d5c7d0ec29ea7817559e73ce57c1ea37034d0facc81bf1 \
  --local --persist-to "$RESTORED" --config wrangler.toml \
  --file "$WORK/logs/restored-object.bin"
sha256sum "$WORK/logs/restored-object.bin"
```

### 5.9 Cleanup

```sh
rm -rf "$WORK"
```

The backup contains password hashes and sealed secrets. Encrypt it before
moving it off the host; do not paste the backup contents into a public issue.

## 6. Observations and follow-ups

- The positive run had **no checksum or integrity failures**. The only skipped
  artifact was the optional FTS5-incompatible `wrangler d1 export`.
- Restoring a whole state takes well under a second at this size; the dominant
  cost in the full drill is applying 124 migrations (118.7 s), not backup or
  restore.
- The backup tool's D1 snapshot includes FTS5 shadow tables and the full R2
  metadata SQLite, so search indexes and custom metadata survive a restore
  without rebuilding.
- This drill did not exercise an encrypted R2 object or a running writer. Those
  are covered by planning assumptions only; add them to a future drill if the
  state must prove ciphertext/key separation or cross-store consistency under
  load.
- The repository migration tree changed during the run. Any future drill should
  pin the tree first, as §5.2 does, and record the digest with the result.

## 7. References

- [`docs/backup-restore.md`](backup-restore.md) — tool layout, manifest fields,
  failure handling, limits, synthetic round-trip test.
- [`crates/fullboard/migration/backup-local.sh`](../crates/fullboard/migration/backup-local.sh)
  — backup, verify, restore and `tables` commands.
- [`crates/fullboard/migration/fixtures/backup-local-roundtrip.sh`](../crates/fullboard/migration/fixtures/backup-local-roundtrip.sh)
  — automated synthetic round-trip, `--force`, and corrupted-blob checks.
- [`crates/fullboard/migration/fixtures/record-relations-proof.mjs`](../crates/fullboard/migration/fixtures/record-relations-proof.mjs)
  — the importer sequence and bare project document reused in §5.4.
- [`docs/operations.md`](operations.md) — production D1/R2 backup positions that
  this local harness does not replace.