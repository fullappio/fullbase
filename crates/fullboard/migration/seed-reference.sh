#!/usr/bin/env bash
#
# Reference-side seed adapter for the A/B parity campaign.
#
# The candidate side applies the shared `importer:fixture` plan to D1 with
# `fullboard-migration`. The reference is Appwrite's own API and database, so
# the same plan is loaded through the platform database factory inside the
# running `appwrite` container. This script only copies the plan and fixtures
# into that container and runs `seed-reference.php`; it never writes SQL and
# never prints the parity key.
#
# Contract (see docs/ab-parity.md §6):
#   PARITY_SEED_PLAN        absolute path to the resolved plan (required)
#   PARITY_FIXTURES_DIR     absolute fixtures directory (required)
#   PARITY_REFERENCE_DIR    reference checkout (checked against the commit)
#   PARITY_REFERENCE_COMMIT frozen commit (optional but checked when set)
#   PARITY_COMPOSE_PROJECT  compose project holding the `appwrite` service
#   PARITY_OPENSSL_KEY_V1   shared key; only its digest leaves the container
#   PARITY_SEED_OVERLAY     1 for an overlay plan without project records
#                           (run-ab-parity.sh's per-partition overlays)
#
# A storage-sql `file` record names its bytes with `blob`, a path relative to
# this directory (crates/fullboard/migration), the same directory the
# candidate runner executes the storage importers from. Each blob must resolve
# to a regular file inside the repository; it is staged as
# `blobs/<sha256 of the blob string>` and only those files enter the container.
#
# Exit status: 0 every plan entry loaded; 1 any missing input, unsupported
# importer, container failure or loader failure.
#
# Usage:
#   crates/fullboard/migration/seed-reference.sh
#
# End of usage

set -uo pipefail
umask 077
export LC_ALL=C

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"

PROGRAM="$SCRIPT_DIR/seed-reference.php"
PLAN="${PARITY_SEED_PLAN:-}"
FIXTURES="${PARITY_FIXTURES_DIR:-}"
REFERENCE_DIR="${PARITY_REFERENCE_DIR:-}"
REFERENCE_COMMIT="${PARITY_REFERENCE_COMMIT:-}"
COMPOSE_PROJECT="${PARITY_COMPOSE_PROJECT:-fullboard-parity}"
CONTAINER_SERVICE="${PARITY_REFERENCE_SERVICE:-appwrite}"
# Keep in step with the `$entries` keys in seed-reference.php.
SUPPORTED_IMPORTERS="projects-sql teams-sql users-sql databases-sql collections-sql records-sql storage-sql compute-sql rules-sql transactions-sql devices-sql messaging-sql alerts-sql migrations-sql videos-sql notifications-sql reviews-sql usage-sql presences-sql passkey-challenges-sql vcs-sql site-logs-sql function-executions-sql"

fail() {
  printf 'seed-reference: %s\n' "$*" >&2
  exit 1
}

[ -n "$PLAN" ] || fail "PARITY_SEED_PLAN is not set"
[ -f "$PLAN" ] || fail "seed plan not found: $PLAN"
[ -n "$FIXTURES" ] || fail "PARITY_FIXTURES_DIR is not set"
[ -d "$FIXTURES" ] || fail "fixtures directory not found: $FIXTURES"
[ -f "$PROGRAM" ] || fail "loader not found: $PROGRAM"
command -v docker >/dev/null 2>&1 || fail "docker is not available in this shell"
command -v python3 >/dev/null 2>&1 || fail "python3 is required to read the plan"

if [ -n "$REFERENCE_COMMIT" ]; then
  [ -n "$REFERENCE_DIR" ] || fail "PARITY_REFERENCE_COMMIT is set but PARITY_REFERENCE_DIR is not"
  head_commit="$(git -C "$REFERENCE_DIR" rev-parse HEAD 2>/dev/null || true)"
  [ "$head_commit" = "$REFERENCE_COMMIT" ] \
    || fail "reference checkout is at ${head_commit:-unknown}, expected $REFERENCE_COMMIT"
fi

# The container is the one compose owns, not a user container with the same name.
container="$(
  docker ps \
    --filter "label=com.docker.compose.project=$COMPOSE_PROJECT" \
    --filter "label=com.docker.compose.service=$CONTAINER_SERVICE" \
    --format '{{.ID}}' 2>/dev/null | head -1
)"
[ -n "$container" ] || fail "no running $CONTAINER_SERVICE container in compose project $COMPOSE_PROJECT"

# Compare the key the campaign handed us with the one the container decrypts
# with. Only digests are printed, and a mismatch blocks the seed.
if [ -n "${PARITY_OPENSSL_KEY_V1:-}" ]; then
  host_digest="$(printf '%s' "$PARITY_OPENSSL_KEY_V1" | sha256sum | cut -d' ' -f1)"
  container_digest="$(
    docker exec "$container" sh -c 'printf "%s" "$_APP_OPENSSL_KEY_V1" | sha256sum' 2>/dev/null | cut -d' ' -f1
  )"
  if [ "$container_digest" != "$host_digest" ]; then
    fail "reference container uses a different encryption key than the campaign"
  fi
fi

# Refuse an importer this adapter cannot load before touching the container.
unsupported="$(
  python3 - "$PLAN" "$SUPPORTED_IMPORTERS" <<'PY'
import sys
supported = set(sys.argv[2].split())
seen = []
with open(sys.argv[1], encoding="utf-8") as handle:
    for raw in handle:
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        importer = line.split(":", 1)[0]
        if importer not in supported and importer not in seen:
            seen.append(importer)
print(" ".join(seen))
PY
)"
if [ -n "$unsupported" ]; then
  fail "unsupported reference importer(s): $unsupported (this adapter loads $SUPPORTED_IMPORTERS)"
fi

tmp_dir="$(mktemp -d "${TMPDIR:-/tmp}/seed-reference.XXXXXX")" || fail "cannot create a temporary directory"
cleanup() {
  rm -rf -- "$tmp_dir"
}
trap cleanup EXIT INT TERM HUP

# Copy only the fixtures named by the plan, so a large fixture directory does
# not cross the container boundary and a stray file cannot be loaded.
python3 - "$PLAN" "$FIXTURES" "$tmp_dir" "$SCRIPT_DIR" "$SUPPORTED_IMPORTERS" <<'PY' || fail "cannot stage the plan fixtures"
import hashlib
import json
import os
import shutil
import sys

plan, fixtures, stage, base = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4]
supported = set(sys.argv[5].split())
repository = os.path.realpath(os.path.join(base, "..", "..", ".."))
target = os.path.join(stage, "fixtures")
blobs = os.path.join(stage, "blobs")
os.makedirs(target, exist_ok=True)
os.makedirs(blobs, exist_ok=True)
seen = set()
staged_blobs = 0


def stage_blobs(fixture, source):
    global staged_blobs
    with open(source, encoding="utf-8") as records:
        for number, raw in enumerate(records, 1):
            if not raw.strip():
                continue
            try:
                record = json.loads(raw)
            except ValueError as error:
                sys.exit(f"{fixture} record {number}: invalid JSON: {error}")
            if not isinstance(record, dict) or record.get("kind") != "file":
                continue
            blob = record.get("blob")
            if not isinstance(blob, str) or not blob or os.path.isabs(blob):
                sys.exit(f"{fixture} record {number}: blob must be a relative path")
            resolved = os.path.realpath(os.path.join(base, blob))
            if os.path.commonpath([resolved, repository]) != repository or not os.path.isfile(resolved):
                sys.exit(f"{fixture} record {number}: blob {blob} is not a regular file inside the repository")
            name = hashlib.sha256(blob.encode("utf-8")).hexdigest()
            destination = os.path.join(blobs, name)
            if not os.path.exists(destination):
                shutil.copyfile(resolved, destination)
                staged_blobs += 1

with open(plan, encoding="utf-8") as handle:
    for raw in handle:
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        importer, _, fixture = line.partition(":")
        if importer not in supported or not fixture:
            sys.exit(f"invalid plan line: {line}")
        if "/" in fixture or "\\" in fixture or ".." in fixture:
            sys.exit(f"fixture must be a plain file name: {fixture}")
        if fixture in seen:
            continue
        seen.add(fixture)
        source = os.path.join(fixtures, fixture)
        if not os.path.isfile(source):
            sys.exit(f"fixture not found: {source}")
        shutil.copyfile(source, os.path.join(target, fixture))
        if importer == "storage-sql":
            stage_blobs(fixture, source)
with open(os.path.join(stage, "plan.txt"), "w", encoding="utf-8") as out:
    with open(plan, encoding="utf-8") as handle:
        out.write(handle.read())
print(f"staged {len(seen)} fixture(s) and {staged_blobs} blob(s)")
PY

docker cp "$tmp_dir/plan.txt" "$container:/tmp/parity-seed-plan.txt" >/dev/null \
  || fail "cannot copy the plan into the container"
docker cp "$tmp_dir/fixtures/." "$container:/tmp/parity-seed-fixtures/" >/dev/null \
  || fail "cannot copy the fixtures into the container"
docker cp "$PROGRAM" "$container:/tmp/parity-seed-reference.php" >/dev/null \
  || fail "cannot copy the loader into the container"
docker exec "$container" sh -c 'rm -rf /tmp/parity-seed-blobs && mkdir -p /tmp/parity-seed-blobs' \
  || fail "cannot prepare the blob directory in the container"
docker cp "$tmp_dir/blobs/." "$container:/tmp/parity-seed-blobs/" >/dev/null \
  || fail "cannot copy the file blobs into the container"

docker exec \
  -e PARITY_SEED_PLAN=/tmp/parity-seed-plan.txt \
  -e PARITY_SEED_FIXTURES=/tmp/parity-seed-fixtures \
  -e PARITY_SEED_BLOBS=/tmp/parity-seed-blobs \
  -e PARITY_SEED_OVERLAY="${PARITY_SEED_OVERLAY:-0}" \
  "$container" php /tmp/parity-seed-reference.php
status=$?
if [ "$status" -ne 0 ]; then
  fail "loader exited $status"
fi