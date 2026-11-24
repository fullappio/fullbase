#!/usr/bin/env bash
#
# Round-trip test for crates/fullboard/migration/backup-local.sh.
#
# It synthesizes a miniflare v3 state (D1 SQLite + R2 blobs/metadata), then:
#   backup -> verify -> tables -> restore -> tables -> compare
#   restore again without --force (must fail), then with --force
#   corrupt a blob in a copy (verify must fail)
#
# It needs bash, python3 with sqlite3, and standard Unix utilities. It does not
# require Wrangler, Node, the Worker bundle or any Cloudflare credential.
#
# Usage: crates/fullboard/migration/fixtures/backup-local-roundtrip.sh
# Set KEEP=1 to keep the temporary directory on failure.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
BACKUP_TOOL="$SCRIPT_DIR/../backup-local.sh"
[[ -x "$BACKUP_TOOL" ]] || { printf 'missing executable: %s\n' "$BACKUP_TOOL" >&2; exit 1; }

TMP="$(mktemp -d "${TMPDIR:-/tmp}/fullboard backup roundtrip.XXXXXX")"
STATE="$TMP/state"
BACKUP="$TMP/backup"
RESTORED="$TMP/restored"
MIGRATIONS="$TMP/migrations"

cleanup() {
    if [[ "${KEEP:-0}" == "1" ]]; then
        printf 'kept: %s\n' "$TMP" >&2
    else
        rm -rf -- "$TMP"
    fi
}
trap cleanup EXIT

fail() {
    printf 'FAIL: %s\n' "$*" >&2
    exit 1
}

pass() {
    printf 'ok: %s\n' "$*"
}

mkdir -p -- "$MIGRATIONS" "$STATE/v3/do/fullboard-Realtime"
printf 'SELECT 1;\n' > "$MIGRATIONS/0001_platform.sql"
printf 'SELECT 2;\n' > "$MIGRATIONS/0002_storage.sql"

python3 - "$STATE" <<'PY'
import json
import os
import sqlite3
import sys

state = sys.argv[1]

d1_dir = os.path.join(state, "v3", "d1", "miniflare-D1DatabaseObject")
os.makedirs(d1_dir, exist_ok=True)
d1_path = os.path.join(d1_dir, "a" * 64 + ".sqlite")
connection = sqlite3.connect(d1_path)
connection.executescript(
    """
    CREATE TABLE d1_migrations (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        name TEXT UNIQUE,
        applied_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP
    );
    INSERT INTO d1_migrations (name) VALUES ('0001_platform.sql');
    INSERT INTO d1_migrations (name) VALUES ('0002_storage.sql');
    CREATE TABLE platform_projects (id TEXT PRIMARY KEY, name TEXT NOT NULL);
    INSERT INTO platform_projects (id, name) VALUES ('console', 'Console');
    CREATE TABLE widgets (id INTEGER PRIMARY KEY, name TEXT NOT NULL);
    INSERT INTO widgets (name) VALUES ('alpha'), ('beta'), ('gamma');
    CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT NOT NULL);
    INSERT INTO notes (body) VALUES ('first'), ('second');
    """
)
connection.commit()
connection.close()

r2_root = os.path.join(state, "v3", "r2")
metadata_dir = os.path.join(r2_root, "miniflare-R2BucketObject")
bucket = "fullboard-files-local"
blob_dir = os.path.join(r2_root, bucket, "blobs")
os.makedirs(metadata_dir, exist_ok=True)
os.makedirs(blob_dir, exist_ok=True)

blobs = {"blob-one": b"hello", "blob-two": b"<html>hi</html>"}
for name, body in blobs.items():
    with open(os.path.join(blob_dir, name), "wb") as handle:
        handle.write(body)

metadata_path = os.path.join(metadata_dir, "b" * 64 + ".sqlite")
connection = sqlite3.connect(metadata_path)
connection.executescript(
    """
    CREATE TABLE _mf_objects (
        key TEXT PRIMARY KEY,
        blob_id TEXT,
        version TEXT NOT NULL,
        size INTEGER NOT NULL,
        etag TEXT NOT NULL,
        uploaded INTEGER NOT NULL,
        checksums TEXT NOT NULL,
        http_metadata TEXT NOT NULL,
        custom_metadata TEXT NOT NULL
    );
    """
)
rows = [
    (
        "fullboard/files/abc",
        "blob-one",
        len(blobs["blob-one"]),
        "etag-one",
        1,
        "{}",
        "{}",
        json.dumps(
            {
                "open-ssl-cipher": "aes-256-gcm-segmented",
                "open-ssl-key": "wrapped-key",
                "open-ssl-version": "1",
            }
        ),
    ),
    (
        "site/index.html",
        "blob-two",
        len(blobs["blob-two"]),
        "etag-two",
        2,
        "{}",
        json.dumps({"contentType": "text/html"}),
        json.dumps({"k": "v"}),
    ),
    (
        "fullboard/files/empty",
        None,
        0,
        "etag-empty",
        3,
        "{}",
        "{}",
        "{}",
    ),
]
connection.executemany(
    "INSERT INTO _mf_objects "
    "(key, blob_id, version, size, etag, uploaded, checksums, http_metadata, custom_metadata) "
    "VALUES (?, ?, 'v1', ?, ?, ?, ?, ?, ?)",
    rows,
)
connection.commit()
connection.close()

root_metadata = os.path.join(metadata_dir, "metadata.sqlite")
connection = sqlite3.connect(root_metadata)
connection.execute(
    "CREATE TABLE _cf_ALARM (actor_id TEXT PRIMARY KEY, scheduled_time INTEGER, actor_name TEXT)"
)
connection.commit()
connection.close()

do_metadata = os.path.join(state, "v3", "do", "fullboard-Realtime", "metadata.sqlite")
connection = sqlite3.connect(do_metadata)
connection.execute("CREATE TABLE sentinel (id INTEGER PRIMARY KEY)")
connection.execute("INSERT INTO sentinel DEFAULT VALUES")
connection.commit()
connection.close()
PY

export FULLBOARD_BACKUP_MIGRATIONS_DIR="$MIGRATIONS"

"$BACKUP_TOOL" backup "$STATE" "$BACKUP" --no-wrangler >/dev/null
pass "backup completed"

"$BACKUP_TOOL" verify "$BACKUP" >/dev/null
pass "verify accepted the fresh backup"

[[ -f "$BACKUP/manifest.json" ]] || fail "manifest.json is missing"
[[ -f "$BACKUP/manifest.sha256" ]] || fail "manifest.sha256 is missing"
[[ -f "$BACKUP/r2/objects.jsonl" ]] || fail "r2/objects.jsonl is missing"

EXPECTED_TABLES="$TMP/expected.tsv"
cat > "$EXPECTED_TABLES" <<'EOF'
d1_migrations	2
notes	2
platform_projects	1
widgets	3
INTEGRITY	ok
TABLES	4
TOTAL	8
MIGRATIONS	2
EOF
"$BACKUP_TOOL" tables "$STATE" > "$TMP/tables-source.tsv"
diff -u -- "$EXPECTED_TABLES" "$TMP/tables-source.tsv" ||
    fail "tables output for the source state is unexpected"
pass "tables reports the seeded row counts"

python3 - "$BACKUP/manifest.json" <<'PY' || fail "manifest does not record the seeded D1/R2 facts"
import json
import sys

with open(sys.argv[1], encoding="utf-8") as handle:
    manifest = json.load(handle)
d1 = manifest["d1"]
assert d1["rowCount"] == 8, d1["rowCount"]
assert d1["migrationCount"] == 2, d1["migrationCount"]
assert d1["migrationDrift"]["missingFromDatabase"] == [], d1["migrationDrift"]
assert d1["migrationDrift"]["unknownInDatabase"] == [], d1["migrationDrift"]
r2 = manifest["r2"]
assert r2["objectCount"] == 3, r2["objectCount"]
assert r2["totalBytes"] == 5 + len(b"<html>hi</html>"), r2["totalBytes"]
assert [bucket["name"] for bucket in r2["buckets"]] == ["fullboard-files-local"]
assert any("Durable Object" in warning for warning in manifest["warnings"])
PY
pass "manifest records row counts, migrations and R2 objects"

"$BACKUP_TOOL" restore "$BACKUP" "$RESTORED" >/dev/null
pass "restore completed"

"$BACKUP_TOOL" tables "$RESTORED" > "$TMP/tables-restored.tsv"
diff -u -- "$TMP/tables-source.tsv" "$TMP/tables-restored.tsv" ||
    fail "restored row counts differ from the source"

D1_RELATIVE="$(python3 - "$BACKUP/manifest.json" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as handle:
    print(json.load(handle)["d1"]["relativePath"])
PY
)"
[[ -f "$RESTORED/$D1_RELATIVE" ]] || fail "restored D1 file is missing"
cmp -s -- "$RESTORED/$D1_RELATIVE" "$BACKUP/d1/database.sqlite" ||
    fail "restored D1 bytes differ from the backup"

cmp -s -- "$STATE/v3/r2/fullboard-files-local/blobs/blob-one" \
    "$RESTORED/v3/r2/fullboard-files-local/blobs/blob-one" ||
    fail "restored R2 blob differs"
[[ ! -e "$RESTORED/v3/do" ]] || fail "restore copied Durable Object state"
[[ -e "$STATE/v3/do/fullboard-Realtime/metadata.sqlite" ]] ||
    fail "fixture lost its Durable Object state"

python3 - "$RESTORED" <<'PY' || fail "restored R2 custom metadata is missing"
import glob
import json
import os
import sqlite3
import sys

root = os.path.join(sys.argv[1], "v3", "r2", "miniflare-R2BucketObject")
databases = [path for path in glob.glob(os.path.join(root, "*.sqlite")) if os.path.basename(path) != "metadata.sqlite"]
assert len(databases) == 1, databases
connection = sqlite3.connect(databases[0])
rows = dict(connection.execute("SELECT key, custom_metadata FROM _mf_objects"))
connection.close()
assert json.loads(rows["fullboard/files/abc"])["open-ssl-version"] == "1"
assert json.loads(rows["site/index.html"]) == {"k": "v"}
assert json.loads(rows["fullboard/files/empty"]) == {}
PY
pass "restored R2 metadata preserves custom metadata"

if "$BACKUP_TOOL" restore "$BACKUP" "$RESTORED" >"$TMP/refuse.log" 2>&1; then
    fail "restore accepted a non-empty target without --force"
fi
grep -q "not empty" "$TMP/refuse.log" ||
    fail "non-empty refusal did not explain itself"
pass "restore refuses a non-empty target without --force"

"$BACKUP_TOOL" restore "$BACKUP" "$RESTORED" --force >/dev/null
pass "restore --force replaces the target"

cp -a -- "$BACKUP" "$TMP/corrupt"
CORRUPT_BLOB="$(find "$TMP/corrupt/r2/state/v3/r2" -type f -path '*/blobs/*' | LC_ALL=C sort | head -n 1)"
[[ -n "$CORRUPT_BLOB" ]] || fail "fixture has no blob to corrupt"
printf 'x' >> "$CORRUPT_BLOB"
if "$BACKUP_TOOL" verify "$TMP/corrupt" >"$TMP/corrupt.log" 2>&1; then
    fail "verify accepted a corrupted backup"
fi
pass "verify rejects a corrupted backup"

printf 'PASS: backup/verify/restore round trip\n'
