#!/usr/bin/env bash
#
# Local D1/R2 backup and restore harness for the Rust Worker.
#
# Scope: the Miniflare state Wrangler keeps under
# crates/fullboard/worker/.wrangler/state (layout v3). It reads and writes only
# local paths; it never invokes a remote Wrangler command and never contacts
# Cloudflare.
#
# What a backup contains:
#   d1/database.sqlite   Consistent SQLite snapshot of the miniflare D1 database
#                        (sqlite3 online-backup API, safe with a running writer).
#   d1/info.json         integrity_check, per-table row counts, d1_migrations.
#   d1/tables.tsv        Human-readable row counts.
#   d1/migrations.txt    Applied migration names.
#   d1/wrangler-export.sql  Optional logical dump from the pinned Wrangler
#                        (`wrangler d1 export --local`), when the state dir is
#                        the Wrangler config's own .wrangler/state.
#   r2/state/...         Copy of the miniflare R2 tree: per-bucket metadata
#                        SQLite snapshots (_mf_objects, including custom
#                        metadata) and the content-addressed blob files.
#   r2/info.json         Bucket/object inventory and warnings.
#   r2/objects.jsonl     One JSON line per object: bucket, key, size, etag,
#                        SHA-256 of the object body, custom/http metadata.
#   manifest.json        Everything above plus SHA-256 of every payload file.
#   manifest.sha256      sha256sum-format checksums of every file except itself.
#
# Commands:
#   backup  <state-dir> <output-dir> [--no-wrangler] [--no-verify]
#   restore <backup-dir> <state-dir> [--force]
#   verify  <backup-dir>
#   tables  <state-dir>
#
# Environment:
#   FULLBOARD_BACKUP_D1_FILE          Explicit D1 SQLite file (absolute, or
#                                     relative to <state-dir>). Use when a state
#                                     holds more than one D1 database.
#   FULLBOARD_BACKUP_WRANGLER         Wrangler binary for the optional export.
#   FULLBOARD_BACKUP_WRANGLER_CONFIG  Wrangler config owning the state dir.
#   FULLBOARD_BACKUP_D1_NAME          D1 database name for the optional export.
#   FULLBOARD_BACKUP_MIGRATIONS_DIR   Migration directory used to compute drift.
#   FULLBOARD_WORKER_DIR              Worker directory (defaults to the repo's).
#
# Exit status: 0 on success, 1 on an operational failure, 2 on usage errors.
#
# The backup contains password hashes and sealed secrets from D1. Files are
# created with umask 077; encrypt the directory before moving it off the host.

set -euo pipefail

umask 077

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
REPO_ROOT="$(cd -- "$SCRIPT_DIR/../../.." && pwd -P)"
WORKER_DIR="${FULLBOARD_WORKER_DIR:-$REPO_ROOT/crates/fullboard/worker}"
WRANGLER_BIN="${FULLBOARD_BACKUP_WRANGLER:-$WORKER_DIR/node_modules/.bin/wrangler}"
WRANGLER_CONFIG="${FULLBOARD_BACKUP_WRANGLER_CONFIG:-$WORKER_DIR/wrangler.toml}"
D1_NAME="${FULLBOARD_BACKUP_D1_NAME:-fullboard-platform-local}"
MIGRATIONS_DIR="${FULLBOARD_BACKUP_MIGRATIONS_DIR:-$WORKER_DIR/migrations}"

usage() {
    cat <<'EOF'
Usage: backup-local.sh <command> [arguments]

Commands:
  backup  <state-dir> <output-dir> [--no-wrangler] [--no-verify]
          Snapshot D1 and R2 from a miniflare v3 state directory.
          <output-dir> must be absent or empty.
          --no-wrangler  skip the optional `wrangler d1 export --local`
          --no-verify    skip the automatic verification after the backup

  restore <backup-dir> <state-dir> [--force]
          Restore into a fresh state directory, verify checksums, row counts
          and the migration list, then print the restored row counts.
          Refuses a non-empty <state-dir> unless --force is given; --force
          deletes and recreates <state-dir>.

  verify  <backup-dir>
          Validate manifest.sha256, every payload checksum, the D1 integrity
          and row counts, the migration list, and the R2 object inventory.

  tables  <state-dir>
          Print per-table row counts and the migration count for a state
          directory (does not modify the state).

State layout: <state-dir>/v3/d1 and <state-dir>/v3/r2, as written by
Wrangler 4.166.0 / Miniflare. Only local paths are used.

Exit status: 0 success, 1 operational failure, 2 usage error.
EOF
}

log() { printf '%s\n' "$*"; }
warn() { printf 'warning: %s\n' "$*" >&2; }
die() { printf 'backup-local: %s\n' "$*" >&2; exit 1; }
usage_error() { printf 'backup-local: %s\n\n' "$*" >&2; usage >&2; exit 2; }

have() { command -v "$1" >/dev/null 2>&1; }

CLEANUP_DIRS=()
cleanup() {
    local directory
    if ((${#CLEANUP_DIRS[@]})); then
        for directory in "${CLEANUP_DIRS[@]}"; do
            rm -rf -- "$directory"
        done
    fi
}
trap cleanup EXIT

make_tmp_dir() {
    local directory
    directory="$(mktemp -d)"
    CLEANUP_DIRS+=("$directory")
    printf '%s\n' "$directory"
}

require_python() {
    have python3 || die "python3 is required (the script uses the sqlite3 module)"
    python3 -c 'import sqlite3' >/dev/null 2>&1 ||
        die "python3 has no sqlite3 module; install the standard library sqlite3 module"
}

require_hash() {
    have sha256sum || have shasum ||
        die "sha256sum or shasum is required to build and verify the manifest"
}

sha256_of() {
    if have sha256sum; then
        sha256sum -- "$1" | awk '{print $1}'
    else
        shasum -a 256 -- "$1" | awk '{print $1}'
    fi
}

verify_manifest_hashes() {
    local backup="$1"
    if have sha256sum; then
        (cd -- "$backup" && sha256sum -c --quiet manifest.sha256 >/dev/null)
    else
        (cd -- "$backup" && shasum -a 256 -c manifest.sha256 >/dev/null)
    fi
}

with_timeout() {
    if have timeout; then
        timeout 600 "$@"
    else
        "$@"
    fi
}

manifest_get() {
    python3 - "$1" "$2" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as handle:
    value = json.load(handle)
for key in sys.argv[2].split("."):
    value = value[key]
print(value)
PY
}

d1_has_app_tables() {
    python3 - "$1" <<'PY'
import os
import sqlite3
import sys
import urllib.parse

uri = "file:" + urllib.parse.quote(os.path.abspath(sys.argv[1])) + "?mode=ro"
try:
    connection = sqlite3.connect(uri, uri=True)
    names = {
        row[0]
        for row in connection.execute(
            "SELECT name FROM sqlite_master WHERE type='table'"
        )
    }
    connection.close()
except sqlite3.Error:
    sys.exit(1)
sys.exit(0 if {"d1_migrations", "platform_projects"} & names else 1)
PY
}

d1_virtual_table_count() {
    python3 - "$1" <<'PY'
import os
import sqlite3
import sys
import urllib.parse

uri = "file:" + urllib.parse.quote(os.path.abspath(sys.argv[1])) + "?mode=ro"
connection = sqlite3.connect(uri, uri=True)
count = connection.execute(
    "SELECT count(*) FROM sqlite_master WHERE type='table' "
    "AND sql LIKE 'CREATE VIRTUAL TABLE%'"
).fetchone()[0]
connection.close()
print(count)
PY
}

d1_candidates() {
    local state="$1"
    find "$state/v3/d1" -type f -name '*.sqlite' ! -name 'metadata.sqlite' \
        2>/dev/null | LC_ALL=C sort
}

find_d1() {
    local state="$1"
    local explicit="${FULLBOARD_BACKUP_D1_FILE:-}"
    local candidate
    local -a all=()
    local -a app=()

    if [[ -n "$explicit" ]]; then
        case "$explicit" in
            /*) candidate="$explicit" ;;
            *) candidate="$state/$explicit" ;;
        esac
        [[ -f "$candidate" ]] || die "FULLBOARD_BACKUP_D1_FILE does not exist: $candidate"
        printf '%s\n' "$candidate"
        return 0
    fi

    while IFS= read -r candidate; do
        [[ -n "$candidate" ]] && all+=("$candidate")
    done < <(d1_candidates "$state")

    if ((${#all[@]} == 0)); then
        die "no D1 SQLite database under $state/v3/d1; is this a miniflare v3 state directory?"
    fi

    for candidate in "${all[@]}"; do
        if d1_has_app_tables "$candidate"; then
            app+=("$candidate")
        fi
    done

    if ((${#app[@]} == 1)); then
        printf '%s\n' "${app[0]}"
        return 0
    fi
    if ((${#app[@]} > 1)); then
        printf 'backup-local: multiple D1 databases found:\n' >&2
        printf '  %s\n' "${app[@]}" >&2
        die "set FULLBOARD_BACKUP_D1_FILE to choose one"
    fi
    if ((${#all[@]} == 1)); then
        warn "D1 file has no d1_migrations/platform_projects table; using the only candidate"
        printf '%s\n' "${all[0]}"
        return 0
    fi

    printf 'backup-local: cannot identify the D1 database among:\n' >&2
    printf '  %s\n' "${all[@]}" >&2
    die "set FULLBOARD_BACKUP_D1_FILE to choose one"
}

# Consistent copy of a SQLite database. Uses the sqlite3 online-backup API, so
# a concurrently running `wrangler dev` writer is safe: the copy reflects a
# transaction boundary at the moment the backup starts.
d1_snapshot() {
    python3 - "$1" "$2" <<'PY'
import os
import sqlite3
import sys
import urllib.parse

source, destination = sys.argv[1], sys.argv[2]
if os.path.exists(destination):
    os.unlink(destination)

def connect(source_path):
    uri = "file:" + urllib.parse.quote(os.path.abspath(source_path)) + "?mode=ro"
    try:
        connection = sqlite3.connect(uri, uri=True, timeout=30)
        connection.execute("SELECT count(*) FROM sqlite_master").fetchone()
        return connection, "mode=ro"
    except sqlite3.Error:
        connection = sqlite3.connect(source_path, timeout=30)
        connection.execute("PRAGMA query_only=ON")
        return connection, "query_only"

source_connection, method = connect(source)
try:
    target = sqlite3.connect(destination)
    try:
        source_connection.backup(target)
        target.execute("PRAGMA journal_mode=DELETE")
        target.commit()
        check = target.execute("PRAGMA quick_check").fetchone()[0]
    finally:
        target.close()
finally:
    source_connection.close()

if check != "ok":
    sys.exit(f"snapshot quick_check failed: {check}")
print(method)
PY
}

# Writes d1/info.json, d1/tables.tsv, d1/migrations.txt and d1/summary.tsv.
d1_info() {
    python3 - "$1" "$2" "$3" "$4" "$5" <<'PY'
import json
import os
import sqlite3
import sys
import urllib.parse

database, info_path, tables_path, migrations_path, summary_path = sys.argv[1:6]
uri = "file:" + urllib.parse.quote(os.path.abspath(database)) + "?mode=ro"
connection = sqlite3.connect(uri, uri=True)

integrity = connection.execute("PRAGMA integrity_check").fetchone()[0]
notes = []
tables = []
namespace = [
    row[0]
    for row in connection.execute(
        "SELECT name FROM sqlite_master "
        "WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name"
    )
]
for name in namespace:
    quoted = '"' + name.replace('"', '""') + '"'
    try:
        rows = connection.execute(f"SELECT count(*) FROM {quoted}").fetchone()[0]
    except sqlite3.Error as error:
        rows = None
        notes.append(f"row count failed for {name}: {error}")
    tables.append({"name": name, "rows": rows})

migrations = []
if "d1_migrations" in namespace:
    migrations = [
        row[0]
        for row in connection.execute("SELECT name FROM d1_migrations ORDER BY id")
    ]
else:
    notes.append("d1_migrations table is absent")

row_count = sum(row["rows"] for row in tables if row["rows"] is not None)
info = {
    "integrity": integrity,
    "tables": tables,
    "rowCount": row_count,
    "migrations": migrations,
    "migrationCount": len(migrations),
    "notes": notes,
}
connection.close()

with open(info_path, "w", encoding="utf-8") as handle:
    json.dump(info, handle, indent=2, sort_keys=True)
    handle.write("\n")
with open(tables_path, "w", encoding="utf-8") as handle:
    for table in tables:
        rows = "?" if table["rows"] is None else table["rows"]
        handle.write(f"{table['name']}\t{rows}\n")
with open(migrations_path, "w", encoding="utf-8") as handle:
    for name in migrations:
        handle.write(f"{name}\n")
with open(summary_path, "w", encoding="utf-8") as handle:
    handle.write(f"INTEGRITY\t{integrity}\n")
    handle.write(f"TABLES\t{len(tables)}\n")
    handle.write(f"TOTAL\t{row_count}\n")
    handle.write(f"MIGRATIONS\t{len(migrations)}\n")

if integrity != "ok":
    sys.exit(f"integrity_check failed: {integrity}")
PY
}

# Inventory of the miniflare R2 tree. Writes r2/info.json and
# r2/objects.jsonl; object bodies are hashed from the content-addressed blobs.
r2_info() {
    python3 - "$1" "$2" "$3" <<'PY'
import glob
import hashlib
import json
import os
import sqlite3
import sys
import urllib.parse

state_root, info_path, objects_path = sys.argv[1:4]
r2_root = os.path.join(state_root, "v3", "r2")
metadata_dir = os.path.join(r2_root, "miniflare-R2BucketObject")

warnings = []
blob_paths = {}
bucket_dirs = {}
if os.path.isdir(r2_root):
    for bucket_dir in sorted(glob.glob(os.path.join(r2_root, "*"))):
        if not os.path.isdir(bucket_dir):
            continue
        bucket = os.path.basename(bucket_dir)
        if bucket == "miniflare-R2BucketObject":
            continue
        blob_dir = os.path.join(bucket_dir, "blobs")
        if not os.path.isdir(blob_dir):
            continue
        bucket_dirs[bucket] = blob_dir
        for blob_name in os.listdir(blob_dir):
            blob_path = os.path.join(blob_dir, blob_name)
            if os.path.isfile(blob_path):
                blob_paths.setdefault(blob_name, []).append(blob_path)

def blob_for(blob_id, bucket):
    if bucket and bucket in bucket_dirs:
        candidate = os.path.join(bucket_dirs[bucket], blob_id)
        if os.path.isfile(candidate):
            return candidate
    paths = blob_paths.get(blob_id, [])
    if len(paths) == 1:
        return paths[0]
    return None

def hash_chunks(paths):
    digest = hashlib.sha256()
    size = 0
    for path in paths:
        with open(path, "rb") as handle:
            while True:
                chunk = handle.read(1 << 20)
                if not chunk:
                    break
                digest.update(chunk)
                size += len(chunk)
    return digest.hexdigest(), size

objects = []
buckets = {}
metadata_snapshots = []
missing = []
orphan_blobs = set(blob_paths)

metadata_files = []
if os.path.isdir(metadata_dir):
    metadata_files = sorted(
        path
        for path in glob.glob(os.path.join(metadata_dir, "*.sqlite"))
        if os.path.basename(path) != "metadata.sqlite"
    )

for database in metadata_files:
    relative = os.path.relpath(database, state_root).replace(os.sep, "/")
    metadata_snapshots.append(relative)
    database_uri = "file:" + urllib.parse.quote(os.path.abspath(database)) + "?mode=ro"
    connection = sqlite3.connect(database_uri, uri=True)
    names = {
        row[0]
        for row in connection.execute(
            "SELECT name FROM sqlite_master WHERE type='table'"
        )
    }
    if "_mf_objects" not in names:
        connection.close()
        continue

    parts = {}
    if "_mf_multipart_parts" in names:
        for object_key, blob_id in connection.execute(
            "SELECT object_key, blob_id FROM _mf_multipart_parts "
            "WHERE object_key IS NOT NULL ORDER BY object_key, part_number"
        ):
            parts.setdefault(object_key, []).append(blob_id)

    rows = list(
        connection.execute(
            "SELECT key, blob_id, size, etag, uploaded, checksums, "
            "http_metadata, custom_metadata FROM _mf_objects ORDER BY key"
        )
    )
    connection.close()

    owners = set()
    for row in rows:
        blob_id = row[1]
        if blob_id and blob_id in blob_paths:
            for name in blob_paths[blob_id]:
                owners.add(os.path.basename(os.path.dirname(os.path.dirname(name))))
    for blob_ids in parts.values():
        for blob_id in blob_ids:
            for name in blob_paths.get(blob_id, []):
                owners.add(os.path.basename(os.path.dirname(os.path.dirname(name))))
    bucket = next(iter(owners)) if len(owners) == 1 else None
    if bucket is None:
        bucket = "unmapped"
        warnings.append(
            f"cannot map R2 metadata {relative} to one bucket; objects listed under 'unmapped'"
        )

    for key, blob_id, size, etag, uploaded, checksums, http_metadata, custom_metadata \
            in rows:
        blob_ids = []
        if blob_id:
            blob_ids = [blob_id]
        elif key in parts:
            blob_ids = parts[key]
        complete = True
        if not blob_ids:
            digest, actual_size = hashlib.sha256(b"").hexdigest(), 0
        else:
            paths = []
            for identifier in blob_ids:
                path = blob_for(identifier, bucket)
                if path is None:
                    complete = False
                    missing.append(
                        {"bucket": bucket, "key": key, "blobId": identifier}
                    )
                else:
                    paths.append(path)
                    orphan_blobs.discard(identifier)
            if complete:
                digest, actual_size = hash_chunks(paths)
            else:
                digest, actual_size = None, None
        if complete and actual_size != size:
            warnings.append(
                f"size mismatch for {bucket}/{key}: metadata={size} blobs={actual_size}"
            )
        try:
            custom = json.loads(custom_metadata) if custom_metadata else {}
        except ValueError:
            custom = {"raw": custom_metadata}
        try:
            http = json.loads(http_metadata) if http_metadata else {}
        except ValueError:
            http = {"raw": http_metadata}
        objects.append(
            {
                "bucket": bucket,
                "key": key,
                "size": size,
                "etag": etag,
                "uploaded": uploaded,
                "sha256": digest,
                "complete": complete,
                "parts": len(blob_ids),
                "customMetadata": custom,
                "httpMetadata": http,
                "metadata": relative,
            }
        )
        summary = buckets.setdefault(bucket, {"objects": 0, "bytes": 0})
        summary["objects"] += 1
        summary["bytes"] += size

for bucket, blob_dir in bucket_dirs.items():
    buckets.setdefault(bucket, {"objects": 0, "bytes": 0})
for bucket in buckets:
    buckets[bucket]["metadataRelativePath"] = next(
        (
            snapshot
            for snapshot in metadata_snapshots
            if any(
                object_["metadata"] == snapshot and object_["bucket"] == bucket
                for object_ in objects
            )
        ),
        None,
    )

if orphan_blobs:
    warnings.append(f"{len(orphan_blobs)} blob file(s) are not referenced by object metadata")

objects.sort(key=lambda item: (item["bucket"], item["key"]))
buckets_out = [
    {
        "name": name,
        "objects": buckets[name]["objects"],
        "bytes": buckets[name]["bytes"],
        "metadataRelativePath": buckets[name]["metadataRelativePath"],
    }
    for name in sorted(buckets)
]
info = {
    "buckets": buckets_out,
    "objectCount": len(objects),
    "totalBytes": sum(object_["size"] for object_ in objects),
    "missingBlobs": missing,
    "metadataSnapshots": metadata_snapshots,
    "warnings": warnings,
}
with open(info_path, "w", encoding="utf-8") as handle:
    json.dump(info, handle, indent=2, sort_keys=True)
    handle.write("\n")
with open(objects_path, "w", encoding="utf-8") as handle:
    for object_ in objects:
        handle.write(json.dumps(object_, sort_keys=True) + "\n")
PY
}

# Compares a recomputed d1/info.json with manifest d1 fields.
compare_d1() {
    python3 - "$1" "$2" <<'PY'
import json
import sys

manifest_path, info_path = sys.argv[1:3]
with open(manifest_path, encoding="utf-8") as handle:
    expected = json.load(handle)["d1"]
with open(info_path, encoding="utf-8") as handle:
    actual = json.load(handle)

problems = []
for key in ("integrity", "rowCount", "migrationCount"):
    if expected.get(key) != actual.get(key):
        problems.append(f"{key}: manifest={expected.get(key)!r} actual={actual.get(key)!r}")
expected_tables = {item["name"]: item["rows"] for item in expected.get("tables", [])}
actual_tables = {item["name"]: item["rows"] for item in actual.get("tables", [])}
if expected_tables != actual_tables:
    missing = sorted(set(expected_tables) - set(actual_tables))
    extra = sorted(set(actual_tables) - set(expected_tables))
    changed = sorted(
        name
        for name in set(expected_tables) & set(actual_tables)
        if expected_tables[name] != actual_tables[name]
    )
    problems.append(
        f"tables differ: missing={missing} extra={extra} changed={changed}"
    )
if expected.get("migrations") != actual.get("migrations"):
    problems.append("migration list differs")

if problems:
    for problem in problems:
        print(f"backup-local: D1 mismatch: {problem}", file=sys.stderr)
    sys.exit(1)
PY
}

# Builds manifest.json from the payload and the two info files.
write_manifest() {
    python3 - "$1" "$2" "$3" "$4" "$5" "$6" <<'PY'
import hashlib
import json
import os
import sys

backup, d1_relative, state_name, created, warnings_path, migrations_dir = sys.argv[1:7]

def digest(path):
    sha = hashlib.sha256()
    with open(path, "rb") as handle:
        while True:
            chunk = handle.read(1 << 20)
            if not chunk:
                break
            sha.update(chunk)
    return sha.hexdigest()

with open(os.path.join(backup, "d1", "info.json"), encoding="utf-8") as handle:
    d1 = json.load(handle)
with open(os.path.join(backup, "r2", "info.json"), encoding="utf-8") as handle:
    r2 = json.load(handle)

d1_path = os.path.join(backup, "d1", "database.sqlite")
d1["relativePath"] = d1_relative
d1["sha256"] = digest(d1_path)
d1["size"] = os.path.getsize(d1_path)
snapshot_status = os.path.join(backup, "d1", "snapshot.status")
if os.path.isfile(snapshot_status):
    with open(snapshot_status, encoding="utf-8") as handle:
        d1["snapshotMethod"] = handle.read().strip()
export_status = os.path.join(backup, "d1", "wrangler-export.status")
if os.path.isfile(export_status):
    with open(export_status, encoding="utf-8") as handle:
        d1["wranglerExport"] = handle.read().strip()

repo_migrations = []
if os.path.isdir(migrations_dir):
    repo_migrations = sorted(
        name for name in os.listdir(migrations_dir) if name.endswith(".sql")
    )
applied = set(d1.get("migrations", []))
if repo_migrations:
    d1["repoMigrationCount"] = len(repo_migrations)
    d1["migrationDrift"] = {
        "missingFromDatabase": sorted(set(repo_migrations) - applied),
        "unknownInDatabase": sorted(applied - set(repo_migrations)),
    }

warnings = []
if os.path.isfile(warnings_path):
    with open(warnings_path, encoding="utf-8") as handle:
        warnings = [line.rstrip("\n") for line in handle if line.strip()]

files = []
for root, _, names in os.walk(backup):
    for name in names:
        path = os.path.join(root, name)
        relative = os.path.relpath(path, backup).replace(os.sep, "/")
        if relative in ("manifest.json", "manifest.sha256"):
            continue
        files.append(
            {
                "path": relative,
                "size": os.path.getsize(path),
                "sha256": digest(path),
            }
        )
files.sort(key=lambda item: item["path"])

manifest = {
    "format": "fullboard-local-backup",
    "formatVersion": 1,
    "createdUtc": created,
    "state": state_name,
    "layout": "miniflare-v3",
    "d1": d1,
    "r2": r2,
    "files": files,
    "warnings": warnings,
    "limits": [
        "Durable Object state (v3/do), queues, cache, KV and observability state are not included.",
        "R2 custom metadata is preserved only in r2/state/.../miniflare-R2BucketObject/*.sqlite.",
        "Encrypted objects remain ciphertext; restore the matching _APP_OPENSSL_KEY_V<n> separately.",
        "Whole-database restore only: there is no per-table or per-tenant selection.",
        "The backup is not encrypted; restrict access and encrypt it before moving it.",
    ],
}
with open(os.path.join(backup, "manifest.json"), "w", encoding="utf-8") as handle:
    json.dump(manifest, handle, indent=2, sort_keys=True)
    handle.write("\n")
PY
}

# Checks the manifest file list against the files on disk.
verify_file_list() {
    python3 - "$1" <<'PY'
import hashlib
import json
import os
import sys

backup = sys.argv[1]
with open(os.path.join(backup, "manifest.json"), encoding="utf-8") as handle:
    manifest = json.load(handle)

if manifest.get("format") != "fullboard-local-backup":
    print("backup-local: not a fullboard-local-backup manifest", file=sys.stderr)
    sys.exit(1)

def digest(path):
    sha = hashlib.sha256()
    with open(path, "rb") as handle:
        while True:
            chunk = handle.read(1 << 20)
            if not chunk:
                break
            sha.update(chunk)
    return sha.hexdigest()

listed = {item["path"] for item in manifest["files"]}
problems = []
for item in manifest["files"]:
    path = os.path.join(backup, item["path"])
    if not os.path.isfile(path):
        problems.append(f"missing file: {item['path']}")
        continue
    if digest(path) != item["sha256"]:
        problems.append(f"checksum mismatch: {item['path']}")
on_disk = set()
for root, _, names in os.walk(backup):
    for name in names:
        relative = os.path.relpath(os.path.join(root, name), backup).replace(os.sep, "/")
        if relative not in ("manifest.json", "manifest.sha256"):
            on_disk.add(relative)
unlisted = sorted(on_disk - listed)
if unlisted:
    problems.append(f"files not listed in manifest: {unlisted}")

if problems:
    for problem in problems:
        print(f"backup-local: {problem}", file=sys.stderr)
    sys.exit(1)
PY
}

# Fails if the R2 inventory reports an incomplete backup.
check_r2_complete() {
    python3 - "$1" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as handle:
    info = json.load(handle)
missing = info.get("missingBlobs", [])
if missing:
    for item in missing:
        print(
            "backup-local: missing R2 blob for "
            f"{item.get('bucket')}/{item.get('key')} ({item.get('blobId')})",
            file=sys.stderr,
        )
    sys.exit(1)
PY
}

print_backup_summary() {
    python3 - "$1" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as handle:
    manifest = json.load(handle)
d1 = manifest["d1"]
r2 = manifest["r2"]
print(
    f"D1: {d1['rowCount']} rows in {len(d1['tables'])} tables, "
    f"{d1['migrationCount']} migrations, integrity {d1['integrity']}"
)
if "repoMigrationCount" in d1:
    drift = d1["migrationDrift"]
    print(
        f"D1 migrations: {d1['migrationCount']} applied, "
        f"{d1['repoMigrationCount']} files in the repo, "
        f"{len(drift['missingFromDatabase'])} pending, "
        f"{len(drift['unknownInDatabase'])} unknown"
    )
print(
    f"R2: {r2['objectCount']} objects in {len(r2['buckets'])} bucket(s), "
    f"{r2['totalBytes']} bytes"
)
if manifest.get("warnings"):
    print(f"Warnings: {len(manifest['warnings'])} (see manifest.json)")
PY
}

cmd_backup() {
    local state=""
    local output=""
    local use_wrangler=1
    local run_verify=1
    local d1
    local d1_relative
    local snapshot_method
    local created
    local warnings_file
    local virtual_tables
    local file
    local relative
    local config_dir

    while (($#)); do
        case "$1" in
            --no-wrangler) use_wrangler=0 ;;
            --no-verify) run_verify=0 ;;
            -h|--help) usage; exit 0 ;;
            --) shift; break ;;
            -*) usage_error "unknown option: $1" ;;
            *)
                if [[ -z "$state" ]]; then
                    state="$1"
                elif [[ -z "$output" ]]; then
                    output="$1"
                else
                    usage_error "unexpected argument: $1"
                fi
                ;;
        esac
        shift
    done

    [[ -n "$state" && -n "$output" ]] || usage_error "backup needs <state-dir> <output-dir>"
    [[ -d "$state" ]] || die "state directory does not exist: $state"
    state="$(cd -- "$state" && pwd -P)"
    [[ -d "$state/v3" ]] ||
        die "state directory has no v3 layout: $state (expected v3/d1 and v3/r2)"

    if [[ -e "$output" ]]; then
        [[ -d "$output" ]] || die "output path exists and is not a directory: $output"
        [[ -z "$(ls -A -- "$output")" ]] ||
            die "output directory is not empty: $output"
    else
        mkdir -p -- "$output"
    fi
    output="$(cd -- "$output" && pwd -P)"
    case "$output/" in
        "$state/"*) die "output directory must not be inside the state directory" ;;
    esac
    case "$state/" in
        "$output/"*) die "state directory must not be inside the output directory" ;;
    esac

    require_python
    require_hash
    mkdir -p -- "$output/d1" "$output/r2"
    warnings_file="$output/warnings.txt"
    : > "$warnings_file"

    log "backup-local: snapshotting D1 from $state"
    d1="$(find_d1 "$state")"
    d1_relative="${d1#"$state"/}"
    snapshot_method="$(d1_snapshot "$d1" "$output/d1/database.sqlite")"
    printf '%s\n' "$snapshot_method" > "$output/d1/snapshot.status"
    log "backup-local: D1 snapshot ($snapshot_method) from $d1_relative"

    d1_info "$output/d1/database.sqlite" "$output/d1/info.json" \
        "$output/d1/tables.tsv" "$output/d1/migrations.txt" \
        "$output/d1/summary.tsv"

    : > "$output/d1/wrangler-export.status"
    if [[ "$use_wrangler" == 0 ]]; then
        printf 'skipped: --no-wrangler\n' > "$output/d1/wrangler-export.status"
    elif [[ ! -x "$WRANGLER_BIN" ]]; then
        printf 'skipped: wrangler binary not found at %s\n' "$WRANGLER_BIN" \
            > "$output/d1/wrangler-export.status"
    elif [[ ! -f "$WRANGLER_CONFIG" ]]; then
        printf 'skipped: wrangler config not found at %s\n' "$WRANGLER_CONFIG" \
            > "$output/d1/wrangler-export.status"
    else
        config_dir="$(cd -- "$(dirname -- "$WRANGLER_CONFIG")" && pwd -P)"
        virtual_tables="$(d1_virtual_table_count "$output/d1/database.sqlite")"
        if [[ "$virtual_tables" != 0 ]]; then
            printf 'skipped: %s virtual table(s); wrangler 4.166.0 d1 export --local refuses fts5 virtual tables\n' \
                "$virtual_tables" > "$output/d1/wrangler-export.status"
        elif [[ "$state" != "$config_dir/.wrangler/state" ]]; then
            printf 'skipped: state is not %s/.wrangler/state\n' "$config_dir" \
                > "$output/d1/wrangler-export.status"
        else
            log "backup-local: running wrangler d1 export --local (supplementary SQL dump)"
            if (cd -- "$config_dir" &&
                with_timeout "$WRANGLER_BIN" d1 export "$D1_NAME" --local \
                    --output "$output/d1/wrangler-export.sql" \
                    --compatibility=d1 -y > "$output/d1/wrangler-export.log" 2>&1); then
                printf 'ok: wrangler d1 export --local --compatibility=d1\n' \
                    > "$output/d1/wrangler-export.status"
            else
                rm -f -- "$output/d1/wrangler-export.sql"
                printf 'failed: see d1/wrangler-export.log\n' \
                    > "$output/d1/wrangler-export.status"
                warn "wrangler d1 export failed; the SQLite snapshot is still valid"
            fi
        fi
    fi

    log "backup-local: snapshotting R2 metadata"
    mkdir -p -- "$output/r2/state"
    if [[ -d "$state/v3/r2" ]]; then
        while IFS= read -r file; do
            relative="${file#"$state"/}"
            mkdir -p -- "$output/r2/state/$(dirname -- "$relative")"
            d1_snapshot "$file" "$output/r2/state/$relative" >/dev/null
        done < <(find "$state/v3/r2" -type f -name '*.sqlite' | LC_ALL=C sort)

        log "backup-local: copying R2 blobs"
        while IFS= read -r file; do
            relative="${file#"$state"/}"
            case "$relative" in
                *.sqlite|*.sqlite-wal|*.sqlite-shm) continue ;;
            esac
            mkdir -p -- "$output/r2/state/$(dirname -- "$relative")"
            cp -p -- "$file" "$output/r2/state/$relative"
        done < <(find "$state/v3/r2" -type f | LC_ALL=C sort)
    else
        warn "no v3/r2 directory in $state; backing up D1 only"
        printf 'no v3/r2 directory in the state\n' >> "$warnings_file"
    fi

    r2_info "$output/r2/state" "$output/r2/info.json" "$output/r2/objects.jsonl"
    check_r2_complete "$output/r2/info.json" ||
        printf 'R2 blobs are missing from the backup; see r2/info.json\n' >> "$warnings_file"

    if [[ -d "$state/v3/do" ]]; then
        warn "Durable Object state ($state/v3/do) is not backed up; see docs/backup-restore.md"
        printf 'Durable Object state (v3/do) is not included in the backup\n' \
            >> "$warnings_file"
    fi

    created="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
    write_manifest "$output" "$d1_relative" "$(basename -- "$state")" "$created" \
        "$warnings_file" "$MIGRATIONS_DIR"

    (
        cd -- "$output"
        find . -type f ! -name 'manifest.sha256' -print |
            LC_ALL=C sort |
            while IFS= read -r relative; do
                relative="${relative#./}"
                printf '%s  %s\n' "$(sha256_of "$relative")" "$relative"
            done
    ) > "$output/manifest.sha256"

    log "backup-local: wrote $output"
    print_backup_summary "$output/manifest.json"

    if [[ "$run_verify" == 1 ]]; then
        cmd_verify --quiet "$output"
    fi
}

cmd_verify() {
    local backup=""
    local quiet=0
    local tmp
    local stored_objects
    local recomputed_objects

    while (($#)); do
        case "$1" in
            --quiet) quiet=1 ;;
            -h|--help) usage; exit 0 ;;
            -*) usage_error "unknown option: $1" ;;
            *)
                [[ -z "$backup" ]] || usage_error "verify takes one <backup-dir>"
                backup="$1"
                ;;
        esac
        shift
    done

    [[ -n "$backup" ]] || usage_error "verify needs <backup-dir>"
    [[ -d "$backup" ]] || die "backup directory does not exist: $backup"
    backup="$(cd -- "$backup" && pwd -P)"
    [[ -f "$backup/manifest.json" ]] || die "missing manifest.json in $backup"
    [[ -f "$backup/manifest.sha256" ]] || die "missing manifest.sha256 in $backup"
    [[ -f "$backup/d1/database.sqlite" ]] || die "missing d1/database.sqlite in $backup"
    [[ -f "$backup/r2/info.json" ]] || die "missing r2/info.json in $backup"

    require_python
    require_hash

    verify_manifest_hashes "$backup" || die "checksum verification failed for $backup"
    verify_file_list "$backup" || die "manifest file list verification failed for $backup"

    tmp="$(make_tmp_dir)"

    d1_info "$backup/d1/database.sqlite" "$tmp/info.json" "$tmp/tables.tsv" \
        "$tmp/migrations.txt" "$tmp/summary.tsv"
    compare_d1 "$backup/manifest.json" "$tmp/info.json" ||
        die "D1 verification failed for $backup"
    [[ "$(sha256_of "$backup/d1/database.sqlite")" == "$(manifest_get "$backup/manifest.json" d1.sha256)" ]] ||
        die "D1 snapshot checksum does not match the manifest"

    r2_info "$backup/r2/state" "$tmp/r2-info.json" "$tmp/r2-objects.jsonl"
    cmp -s -- "$backup/r2/info.json" "$tmp/r2-info.json" ||
        die "R2 inventory changed since the backup was written"
    if [[ -f "$backup/r2/objects.jsonl" ]]; then
        stored_objects="$backup/r2/objects.jsonl"
        recomputed_objects="$tmp/r2-objects.jsonl"
        cmp -s -- "$stored_objects" "$recomputed_objects" ||
            die "R2 object list changed since the backup was written"
    fi
    check_r2_complete "$tmp/r2-info.json" || die "R2 backup is incomplete"

    log "backup-local: verified $backup"
    if [[ "$quiet" == 0 ]]; then
        print_backup_summary "$backup/manifest.json"
    fi
}

cmd_restore() {
    local backup=""
    local target=""
    local force=0
    local d1_relative
    local tmp

    while (($#)); do
        case "$1" in
            --force) force=1 ;;
            -h|--help) usage; exit 0 ;;
            -*) usage_error "unknown option: $1" ;;
            *)
                if [[ -z "$backup" ]]; then
                    backup="$1"
                elif [[ -z "$target" ]]; then
                    target="$1"
                else
                    usage_error "unexpected argument: $1"
                fi
                ;;
        esac
        shift
    done

    [[ -n "$backup" && -n "$target" ]] ||
        usage_error "restore needs <backup-dir> <state-dir>"
    if [[ /"$target"/ == *"/../"* ]]; then
        die "refusing a target path containing '..': $target"
    fi
    require_python
    target="$(python3 - "$target" <<'PY'
import os
import sys

print(os.path.abspath(sys.argv[1]))
PY
)"
    case "$target" in
        /|"$HOME") die "refusing to restore into $target" ;;
    esac
    [[ -d "$backup" ]] || die "backup directory does not exist: $backup"
    backup="$(cd -- "$backup" && pwd -P)"
    case "$target/" in
        "$backup/"*) die "refusing to restore into the backup directory: $target" ;;
    esac
    case "$backup/" in
        "$target/"*) die "refusing to replace a directory that contains the backup: $target" ;;
    esac
    case "$target" in
        "$REPO_ROOT"|"$WORKER_DIR"|"$SCRIPT_DIR"|"$PWD")
            die "refusing to replace a working directory: $target"
            ;;
    esac
    if [[ -d "$target/.git" ]]; then
        die "refusing to replace a git worktree: $target"
    fi
    if [[ -L "$target" ]]; then
        die "refusing to restore into a symlink: $target"
    fi

    cmd_verify --quiet "$backup"
    if [[ -e "$target" && ! -d "$target" ]]; then
        die "target exists and is not a directory: $target"
    fi
    if [[ -d "$target" && -n "$(ls -A -- "$target")" ]]; then
        if [[ "$force" != 1 ]]; then
            die "target directory is not empty: $target (use --force to replace it)"
        fi
        log "backup-local: --force: deleting $target"
        rm -rf -- "$target"
    fi
    mkdir -p -- "$target"
    target="$(cd -- "$target" && pwd -P)"

    d1_relative="$(manifest_get "$backup/manifest.json" d1.relativePath)"
    case "$d1_relative" in
        v3/d1/*) ;;
        *) die "manifest has an unexpected d1.relativePath: $d1_relative" ;;
    esac
    if [[ "$d1_relative" == *".."* ]]; then
        die "manifest d1.relativePath contains '..': $d1_relative"
    fi
    mkdir -p -- "$target/$(dirname -- "$d1_relative")"
    cp -p -- "$backup/d1/database.sqlite" "$target/$d1_relative"

    if [[ -d "$backup/r2/state/v3/r2" ]]; then
        mkdir -p -- "$target/v3"
        cp -a -- "$backup/r2/state/v3/r2" "$target/v3/"
    fi

    tmp="$(make_tmp_dir)"
    d1_info "$target/$d1_relative" "$tmp/info.json" "$tmp/tables.tsv" \
        "$tmp/migrations.txt" "$tmp/summary.tsv"
    compare_d1 "$backup/manifest.json" "$tmp/info.json" ||
        die "restored D1 does not match the manifest"

    r2_info "$target" "$tmp/r2-info.json" "$tmp/r2-objects.jsonl"
    cmp -s -- "$backup/r2/info.json" "$tmp/r2-info.json" ||
        die "restored R2 inventory does not match the backup"
    check_r2_complete "$tmp/r2-info.json" || die "restored R2 state is incomplete"

    log "backup-local: restored $backup -> $target"
    cat -- "$tmp/tables.tsv"
    cat -- "$tmp/summary.tsv"
    log "D1 file: $target/$d1_relative"
    log "Start Wrangler with the config that owns this state (default: $WORKER_DIR)."
    warn "Durable Object state, queues, cache and KV were not restored; see docs/backup-restore.md"
}

cmd_tables() {
    local state=""
    local d1
    local tmp

    while (($#)); do
        case "$1" in
            -h|--help) usage; exit 0 ;;
            -*) usage_error "unknown option: $1" ;;
            *)
                [[ -z "$state" ]] || usage_error "tables takes one <state-dir>"
                state="$1"
                ;;
        esac
        shift
    done

    [[ -n "$state" ]] || usage_error "tables needs <state-dir>"
    [[ -d "$state" ]] || die "state directory does not exist: $state"
    state="$(cd -- "$state" && pwd -P)"
    require_python

    d1="$(find_d1 "$state")"
    tmp="$(make_tmp_dir)"
    d1_info "$d1" "$tmp/info.json" "$tmp/tables.tsv" "$tmp/migrations.txt" \
        "$tmp/summary.tsv"
    cat -- "$tmp/tables.tsv"
    cat -- "$tmp/summary.tsv"
}

main() {
    (($#)) || { usage >&2; exit 2; }
    local command="$1"
    shift
    case "$command" in
        backup) cmd_backup "$@" ;;
        restore) cmd_restore "$@" ;;
        verify) cmd_verify "$@" ;;
        tables) cmd_tables "$@" ;;
        -h|--help|help) usage ;;
        *) usage_error "unknown command: $command" ;;
    esac
}

main "$@"
