#!/usr/bin/env bash
#
# A/B parity campaign runner for the Rust/Cloudflare migration.
#
# One job: put the frozen PHP reference and the Rust Worker candidate in the
# same local state, run `fullboard-migration parity-http` against every
# registered HTTP manifest, write a JSON and Markdown diff report, then remove
# everything it started.
#
# Nothing is executed until preflight passes. The script never prints a secret,
# never contacts Cloudflare, and only accepts numeric loopback endpoints.
#
# Modes (exactly one):
#   --check      Validate every prerequisite for the selected mode. Print each
#                satisfied item and every missing item. Boot nothing.
#   --dry-run    Print the ordered commands with the configured values. Boot
#                nothing, create nothing, validate nothing.
#   --list       Print the registered HTTP manifest inventory and exit.
#   (default)    Run the campaign. Requires --out.
#
# Endpoints:
#   managed      (default) Boot the reference from the Appwrite checkout and
#                boot a local Worker with Wrangler. Seed both sides from the
#                same fixtures/importers. Tear both down at the end.
#   compare-only Pass --reference-url and --candidate-url to compare two
#                already-running, already-seeded systems. Nothing is booted,
#                seeded or torn down.
#
# Usage:
#   crates/fullboard/migration/run-ab-parity.sh --check [options]
#   crates/fullboard/migration/run-ab-parity.sh --dry-run [options]
#   crates/fullboard/migration/run-ab-parity.sh --list [options]
#   crates/fullboard/migration/run-ab-parity.sh --out <dir> [options]
#
# Options:
#   --out DIR                     Evidence directory (required to run). It must
#                                 be absent or empty unless --force is passed.
#   --reference-dir DIR           Appwrite checkout at the frozen commit.
#   --compose-file FILE           Compose file, relative to the checkout.
#   --compose-profile NAME        `separate` (default) or `default`.
#   --compose-project NAME        Isolated Compose project (fullboard-parity).
#   --reference-port PORT         Host port for the reference API (8080).
#   --candidate-port PORT         Host port for the local Worker (8787).
#   --reference-url URL           Existing reference origin (compare-only).
#   --candidate-url URL           Existing candidate origin (compare-only).
#   --seed-plan FILE              importer:fixture plan shared by both sides.
#   --reference-seed-command FILE Executable that loads the same plan into the
#                                 reference. Defaults to the shipped
#                                 `seed-reference.sh`; required in managed mode
#                                 unless --skip-seed is passed.
#   --reference-env NAME          Reference `_APP_ENV` (`development` default,
#                                 or `production`). Development keeps the mock
#                                 providers and the mock breach validator; its
#                                 error diagnostics are stripped before body
#                                 comparison.
#   --skip-seed                   Do not seed either side. Both sides must start
#                                 from the same empty state.
#   --candidate-state DIR         Candidate D1 state. Defaults to
#                                 <out>/candidate-state.
#   --only NAME[,NAME...]         Run only these manifests (filename or unique
#                                 stem; repeatable).
#   --candidate-stores            Move every seeded candidate project into its
#                                 own ProjectStore (docs/per-project-storage.md)
#                                 before the manifests run, and create new
#                                 projects in stores, so the comparison runs
#                                 against per-project storage instead of D1.
#   --partitions FILE             Run the manifests in the groups of FILE
#                                 (`ab-partitions.json`), each group against a
#                                 freshly seeded reference and candidate, and
#                                 merge every group into one report. Managed
#                                 mode only.
#   --reference-reset MODE        How a partition gets a fresh reference:
#                                 `reseed` (default: down -v, up, run the
#                                 reference seed again) or `snapshot` (seed
#                                 once, snapshot every compose volume, restore
#                                 and fingerprint-verify them per partition).
#   --programs FILE               Per-manifest deployment artifacts
#                                 (`ab-programs.json`, the default) applied to
#                                 both sides of every partition before its
#                                 manifests run: compute overlays, Worker
#                                 bundles, site assets and archives on the
#                                 candidate; the same overlays, real builds and
#                                 archives on the reference. Partitioned runs
#                                 only.
#   --no-programs                 Do not install any deployment artifact.
#   --skip-candidate-build        Serve the existing crates/fullboard/worker/build
#                                 bundle without running the wrangler.toml
#                                 [build] command. Partitioned runs build at
#                                 most once and reuse the bundle afterwards.
#   --fail-fast                   Stop after the first failing manifest.
#   --manifest-timeout SECONDS    Per-manifest timeout (1800).
#   --health-timeout SECONDS      Boot health-wait budget per side (300).
#   --force                       Allow a non-empty output directory.
#   --keep-reference              Leave the reference containers running.
#   --keep-candidate              Leave the local Worker running.
#   -h, --help                    Print this help.
#
# Environment:
#   FULLBOARD_REFERENCE_DIR         Default for --reference-dir.
#   FULLBOARD_PARITY_OPENSSL_KEY    Base64 key shared by both sides. Required in
#                                   managed mode; never printed.
#   FULLBOARD_PARITY_COMPOSE_PROFILE  Default compose profile.
#   FULLBOARD_PARITY_COMPOSE_PROJECT  Compose project name (`fullboard-parity`).
#   FULLBOARD_PARITY_REFERENCE_ENV    Default `_APP_ENV` (`development`).
#   FULLBOARD_PARITY_REFERENCE_PORT   Default reference port.
#   FULLBOARD_PARITY_CANDIDATE_PORT   Default candidate port.
#   FULLBOARD_PARITY_MQTT_PORT / _WSS_PORT  Reference MQTT host ports.
#   FULLBOARD_REFERENCE_SEED_COMMAND  Default reference seed executable.
#   FULLBOARD_PARITY_REFERENCE_EMAIL / _PASSWORD  Passed to the seed command.
#   FULLBOARD_MIGRATION_BIN         Migration binary override.
#   FULLBOARD_ALLOW_WRANGLER_MISMATCH=1  Accept an unpinned Wrangler.
#
# Client address (managed mode): every request comes from the comparator on
# 127.0.0.1, and both sides must observe that same peer.
#   Reference  Docker port publishing rewrites a loopback source to the bridge
#              gateway (172.x.0.1) before Traefik sees it, so the reference
#              would record the gateway as `ip`. The runner therefore adds a
#              generated compose overlay, <out>/compose.client-address.yml,
#              that runs only the `traefik` service on the host network with
#              each entrypoint bound to 127.0.0.1 on the port Compose would
#              have published. Traefik then forwards the true peer in
#              X-Forwarded-For and the unmodified `Request::getIP()` resolves
#              it with the default `_APP_TRUSTED_PROXIES`. Nothing else in the
#              reference, and no reference variable, changes.
#   Candidate  Miniflare sets CF-Connecting-IP from the same loopback socket,
#              but by default fills `request.cf` from a cached copy of the
#              host's real Cloudflare geolocation. The runner points
#              CLOUDFLARE_CF_FETCH_PATH at <out>/candidate-cf.json, an edge
#              object without client geolocation, so a loopback client is
#              unknown on both sides (`countryCode` "--").
# Scenarios, headers and normalization are unchanged; see docs/ab-parity.md
# "Client address and geolocation".
#
# Exit status: 0 passed or check clean; 1 a campaign step or a scenario failed;
# 2 usage, preflight or an incomplete inventory.
#
# End of usage

set -uo pipefail
umask 077
export LC_ALL=C

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
REPO_ROOT="$(cd -- "$SCRIPT_DIR/../../.." && pwd -P)"
MIGRATION_DIR="$SCRIPT_DIR"
FIXTURES_DIR="$MIGRATION_DIR/fixtures"
SCENARIOS_DIR="$MIGRATION_DIR/scenarios"
PARITY_HTTP_SOURCE="$MIGRATION_DIR/src/parity_http.rs"
MAIN_SOURCE="$MIGRATION_DIR/src/main.rs"
WORKER_DIR="$REPO_ROOT/crates/fullboard/worker"
WRANGLER="$WORKER_DIR/node_modules/.bin/wrangler"
WRANGLER_CONFIG="$WORKER_DIR/wrangler.toml"
MIGRATIONS_DIR="$WORKER_DIR/migrations"
DEV_VARS="$WORKER_DIR/.dev.vars"
BINARY="${FULLBOARD_MIGRATION_BIN:-$REPO_ROOT/target/debug/fullboard-migration}"

MODE="run"
OUT_DIR=""
REFERENCE_DIR="${FULLBOARD_REFERENCE_DIR:-$REPO_ROOT/../appwrite-reference}"
COMPOSE_FILE=""
COMPOSE_PROFILE="${FULLBOARD_PARITY_COMPOSE_PROFILE:-separate}"
REFERENCE_ENV="${FULLBOARD_PARITY_REFERENCE_ENV:-development}"
# The sites base domain both sides own. The proxy, site and worker manifests
# (proxy-rules, proxy-compute-mutations, site-*, worker-runtime) and their rule
# fixtures address `*.proxy-sites.example.com`: the reference
# (Proxy/Action.php isAppwriteOwned, validateDomainRestrictions) and the
# candidate (project/proxy.rs disposition) only treat a domain as Appwrite-owned
# when it sits under `_APP_DOMAIN_SITES`, so both sides get the same value
# instead of the checkout's `.env` default and the Worker's empty one.
SITES_DOMAIN="proxy-sites.example.com"
# The site-log and execution manifests read historical records dated
# 2026-01-01 (fixtures/site-logs.jsonl, function-executions.jsonl); both sides
# hide executions older than this retention, so both get the same 100 years.
EXECUTION_RETENTION=3155760000
# The platform API host both sides run with (`_APP_DOMAIN`). The comparator
# reaches both from the host at 127.0.0.1 and names any other host in a Host
# header, so 127.0.0.1 is the default. A manifest whose runtime calls the API
# itself (`APPWRITE_FUNCTION_API_ENDPOINT` is `http://<_APP_DOMAIN>/v1`,
# general.php and Workers/Functions.php) names, in ab-programs.json
# `environment`, a host the reference runtimes resolve: inside an executor
# runtime container 127.0.0.1 is the container itself. Its partition runs
# with that value on both sides (see partition_app_domain and
# write_runtime_api_overlay); ab-partitions.mjs never groups manifests that
# need different values.
DEFAULT_APP_DOMAIN="127.0.0.1"
PARTITION_APP_DOMAIN="$DEFAULT_APP_DOMAIN"
RUNTIME_API_OVERLAY_ABS=""
REFERENCE_PORT="${FULLBOARD_PARITY_REFERENCE_PORT:-8080}"
CANDIDATE_PORT="${FULLBOARD_PARITY_CANDIDATE_PORT:-8787}"
REFERENCE_MQTT_PORT="${FULLBOARD_PARITY_MQTT_PORT:-9883}"
REFERENCE_MQTT_WSS_PORT="${FULLBOARD_PARITY_MQTT_WSS_PORT:-9084}"
REFERENCE_URL=""
CANDIDATE_URL=""
SEED_PLAN=""
REFERENCE_SEED_COMMAND="${FULLBOARD_REFERENCE_SEED_COMMAND:-$SCRIPT_DIR/seed-reference.sh}"
SKIP_SEED=0
CANDIDATE_STATE=""
ONLY_RAW=()
FAIL_FAST=0
MANIFEST_TIMEOUT=1800
HEALTH_TIMEOUT=300
FORCE=0
KEEP_REFERENCE=0
KEEP_CANDIDATE=0
COMPOSE_PROJECT="${FULLBOARD_PARITY_COMPOSE_PROJECT:-fullboard-parity}"
PARTITIONS_FILE=""
# Per-manifest deployment artifacts applied after each partition's fresh state
# (see install_programs and docs/ab-parity.md §18).
PROGRAMS_FILE="${FULLBOARD_PARITY_PROGRAMS:-$SCRIPT_DIR/ab-programs.json}"
INSTALL_REFERENCE_PROGRAM="$SCRIPT_DIR/install-reference.php"
REFERENCE_RESET="reseed"
SKIP_CANDIDATE_BUILD=0
CANDIDATE_STORES=0
PARTITIONS_SCRIPT="$MIGRATION_DIR/ab-partitions.mjs"
PARITY_KEY="${FULLBOARD_PARITY_OPENSSL_KEY:-}"
REFERENCE_HTTPS_PORT=8443

COMPARE_ONLY=0
REFERENCE_DIR_ABS=""
COMPOSE_FILE_ABS=""
COMPOSE_OVERLAY_ABS=""
CLIENT_ADDRESS_OVERLAY_ABS=""
CANDIDATE_CF_ABS=""
OUT_DIR_ABS=""
CANDIDATE_STATE_ABS=""
REPORT_WRITTEN=0
REFERENCE_BOOTED=0
CANDIDATE_PID=""
CAMPAIGN_STATUS=""
ABORT_STAGE=""
ABORT_REASON=""
STARTED_AT=""
FINISHED_AT=""
REFERENCE_COMMIT=""
CANDIDATE_DATABASE=""
WRANGLER_VERSION=""
COMPOSE_DISPLAY="docker compose"
# Partitioned runs write each group's boot, seed and health logs under
# <out>/partitions/<id>/; a single-state run keeps them at the top level.
LOG_DIR=""
PARTITION_ID=""
CANDIDATE_BUILT=0
CANDIDATE_DERIVED_CONFIG=""
REFERENCE_HELPER_IMAGE=""
SNAPSHOT_TAKEN=0
PARTITIONS_SHA=""
CANDIDATE_EVER_BOOTED=0

declare -a COMPOSE=()
declare -a COMPOSE_FILES=()
declare -a COMPOSE_PROFILE_ARGS=()
declare -a MANIFESTS=()
declare -a SELECTED=()
declare -a FINDINGS=()
declare -a MISSING=()
declare -a WARNS=()
declare -a SEED_ENTRIES=()
declare -a PARITY_COMMANDS=()
declare -a REPORT_ARGS=()
declare -a PARTITION_IDS=()
declare -a PARTITION_MEMBERS=()
declare -a SNAPSHOT_VOLUMES=()
declare -A SNAPSHOT_DIGESTS=()

TMP_DIR="$(mktemp -d)" || {
  printf 'error: cannot create a temporary directory\n' >&2
  exit 2
}

# Stop the local Worker: SIGTERM, then SIGKILL after 15 seconds.
stop_candidate() {
  local waited=0
  if [ -n "$CANDIDATE_PID" ] && kill -0 "$CANDIDATE_PID" 2>/dev/null; then
    kill -TERM "$CANDIDATE_PID" 2>/dev/null || true
    while kill -0 "$CANDIDATE_PID" 2>/dev/null && [ "$waited" -lt 15 ]; do
      sleep 1
      waited=$((waited + 1))
    done
    if kill -0 "$CANDIDATE_PID" 2>/dev/null; then
      kill -KILL "$CANDIDATE_PID" 2>/dev/null || true
    fi
  fi
  if [ -n "$CANDIDATE_PID" ]; then
    wait "$CANDIDATE_PID" 2>/dev/null || true
  fi
}

# Snapshot volumes are named after the compose project and carry a label, so
# teardown can find every one of them even after an interrupted run.
remove_snapshot_volumes() {
  local volume
  have docker || return 0
  while IFS= read -r volume; do
    [ -n "$volume" ] && docker volume rm -f "$volume" >/dev/null 2>&1 || true
  done < <(docker volume ls -q --filter "label=fullboard.ab-parity.snapshot=$COMPOSE_PROJECT" 2>/dev/null)
}

cleanup() {
  local status=$?
  trap - EXIT INT TERM HUP
  if [ -n "${CANDIDATE_TICKER_PID:-}" ]; then
    kill "$CANDIDATE_TICKER_PID" 2>/dev/null || true
  fi
  if [ -n "$CANDIDATE_PID" ] && kill -0 "$CANDIDATE_PID" 2>/dev/null; then
    if [ "$KEEP_CANDIDATE" -eq 1 ]; then
      printf 'candidate left running (pid %s); stop it with: kill %s\n' "$CANDIDATE_PID" "$CANDIDATE_PID" >&2
    else
      stop_candidate
    fi
  fi
  if [ "$REFERENCE_BOOTED" -eq 1 ]; then
    if [ "$KEEP_REFERENCE" -eq 1 ]; then
      printf 'reference left running (compose project %s); stop it with:\n' "$COMPOSE_PROJECT" >&2
      printf '  docker compose --project-name %s down -v --remove-orphans\n' "$COMPOSE_PROJECT" >&2
    elif [ "${#COMPOSE[@]}" -gt 0 ] && [ -n "$REFERENCE_DIR_ABS" ]; then
      compose_cmd down -v --remove-orphans >>"${OUT_DIR_ABS:-$TMP_DIR}/teardown.log" 2>&1 || true
    fi
  fi
  if [ "$SNAPSHOT_TAKEN" -eq 1 ] && [ "$KEEP_REFERENCE" -eq 0 ]; then
    remove_snapshot_volumes
  fi
  if [ "$REPORT_WRITTEN" -eq 0 ] && [ -n "$OUT_DIR_ABS" ] && [ -d "$OUT_DIR_ABS" ] && [ "$MODE" = "run" ]; then
    write_blocked_report "${ABORT_STAGE:-cleanup}" "${ABORT_REASON:-campaign ended before a report was written}" || true
  fi
  rm -rf -- "$TMP_DIR"
  exit "$status"
}

on_signal() {
  ABORT_STAGE="${ABORT_STAGE:-interrupted}"
  ABORT_REASON="interrupted by a signal"
  exit 130
}

trap cleanup EXIT
trap on_signal INT TERM HUP

usage() {
  awk 'NR > 1 && /^# End of usage$/ { exit } NR > 1 && /^#/ { sub(/^# ?/, ""); print }' "$0"
}

die() {
  printf 'error: %s\n' "$*" >&2
  exit 2
}

warn() {
  printf 'warning: %s\n' "$*" >&2
}

note() {
  printf '%s\n' "$*"
}

have() {
  command -v "$1" >/dev/null 2>&1
}

find_existing_path() {
  local value="$1"
  case "$value" in
    /*)
      [ -e "$value" ] && printf '%s' "$value"
      ;;
    *)
      if [ -e "$PWD/$value" ]; then
        printf '%s/%s' "$PWD" "$value"
      elif [ -e "$REPO_ROOT/$value" ]; then
        printf '%s/%s' "$REPO_ROOT" "$value"
      fi
      ;;
  esac
}

sha256_file() {
  local file="$1"
  if have sha256sum; then
    sha256sum "$file" | awk '{print $1}'
  elif have shasum; then
    shasum -a 256 "$file" | awk '{print $1}'
  else
    printf 'unavailable'
  fi
}

now_iso() {
  date -u '+%Y-%m-%dT%H:%M:%SZ'
}

now_ms() {
  local value
  value=$(date '+%s%3N' 2>/dev/null || true)
  case "$value" in
    *N*|'')
      printf '%s000' "$(date +%s)"
      ;;
    *)
      printf '%s' "$value"
      ;;
  esac
}

parse_reference_commit() {
  local value
  value=$(awk -F'"' '/^const REFERENCE: &str = "/ { print $2; exit }' "$MAIN_SOURCE" 2>/dev/null)
  printf '%s' "$value"
}

parse_candidate_database() {
  local value
  value=$(awk '
    /^\[\[d1_databases\]\]/ { d1 = 1; next }
    /^\[/ { d1 = 0 }
    d1 && /^database_name[[:space:]]*=/ {
      gsub(/["[:space:]]/, "", $3)
      print $3
      exit
    }
  ' "$WRANGLER_CONFIG" 2>/dev/null)
  if [ -n "$value" ]; then
    printf '%s' "$value"
  else
    printf 'fullboard-platform-local'
  fi
}

finding() {
  FINDINGS+=("$1|$2")
}

add_missing() {
  MISSING+=("$1")
  finding missing "$1"
}

add_warn() {
  WARNS+=("$1")
  finding warn "$1"
}

print_findings() {
  local item status detail
  for item in "${FINDINGS[@]}"; do
    status="${item%%|*}"
    detail="${item#*|}"
    printf '%-8s %s\n' "$status" "$detail"
  done
}

print_missing_blockers() {
  local item
  if [ "${#MISSING[@]}" -eq 0 ]; then
    printf 'preflight: all prerequisites satisfied\n'
    return 0
  fi
  printf '\npreflight: %d missing prerequisite(s)\n' "${#MISSING[@]}"
  for item in "${MISSING[@]}"; do
    printf '  - %s\n' "$item"
  done
  printf 'Nothing was booted.\n'
  return 1
}

# ---------------------------------------------------------------------------
# Inventory
# ---------------------------------------------------------------------------

inventory_manifests() {
  local raw="$TMP_DIR/manifests.raw"
  local name
  MANIFESTS=()
  if ! grep -q 'pub fn append_scenario_ids' "$PARITY_HTTP_SOURCE" 2>/dev/null; then
    return 1
  fi
  awk '
    $0 ~ "^pub fn append_scenario_ids\\(" { inside = 1 }
    inside && /^}/ { exit }
    inside { print }
  ' "$PARITY_HTTP_SOURCE" | grep -o 'scenarios/[a-z0-9-]*\.json' | sed 's|^scenarios/||' | sort -u >"$raw"
  while IFS= read -r name; do
    [ -n "$name" ] && MANIFESTS+=("$name")
  done <"$raw"
  [ "${#MANIFESTS[@]}" -gt 0 ]
}

manifest_stem() {
  local name="$1"
  printf '%s' "${name%.json}"
}

resolve_only() {
  local raw item match stem
  local -a parts=()
  for raw in "${ONLY_RAW[@]}"; do
    IFS=',' read -r -a _parts <<<"$raw"
    for item in "${_parts[@]}"; do
      parts+=("$item")
    done
  done
  if [ "${#parts[@]}" -eq 0 ]; then
    SELECTED=("${MANIFESTS[@]}")
    return 0
  fi
  for item in "${parts[@]}"; do
    match=""
    for stem in "${MANIFESTS[@]}"; do
      if [ "$stem" = "$item" ] || [ "$(manifest_stem "$stem")" = "$item" ]; then
        if [ -n "$match" ] && [ "$match" != "$stem" ]; then
          die "ambiguous manifest: $item"
        fi
        match="$stem"
      fi
    done
    if [ -z "$match" ]; then
      die "unknown manifest: $item (use --list)"
    fi
    SELECTED+=("$match")
  done
  return 0
}

validate_manifest_files() {
  local name path reference scenarios
  local valid=0
  local scenarios_total=0
  for name in "${SELECTED[@]}"; do
    path="$SCENARIOS_DIR/$name"
    if [ ! -f "$path" ]; then
      add_missing "manifest missing: crates/fullboard/migration/scenarios/$name"
      continue
    fi
    if ! jq -e '(.reference | type == "string") and (.scenarios | type == "array" and length > 0)' "$path" >/dev/null 2>&1; then
      add_missing "manifest is not a valid HTTP manifest: scenarios/$name"
      continue
    fi
    reference=$(jq -r '.reference' "$path")
    if [ -n "$REFERENCE_COMMIT" ] && [ "$reference" != "$REFERENCE_COMMIT" ]; then
      add_missing "manifest scenarios/$name pins reference $reference, expected $REFERENCE_COMMIT"
      continue
    fi
    scenarios=$(jq -r '.scenarios | length' "$path")
    scenarios_total=$((scenarios_total + scenarios))
    valid=$((valid + 1))
  done
  if [ "$valid" -gt 0 ]; then
    finding ok "manifest files: $valid valid, $scenarios_total scenarios"
  fi
  return 0
}

print_manifests() {
  local name count
  count=0
  printf 'Registered HTTP manifests: %d\n' "${#MANIFESTS[@]}"
  for name in "${MANIFESTS[@]}"; do
    printf '  %s\n' "$name"
    count=$((count + 1))
  done
  printf 'Total: %d\n' "$count"
}

# ---------------------------------------------------------------------------
# Seed plan
# ---------------------------------------------------------------------------

generate_default_seed_plan() {
  local target="$1"
  local file base count=0
  {
    printf '# Generated by run-ab-parity.sh: every importable project fixture.\n'
    printf '# Both sides receive this exact plan. Add users, teams, databases,\n'
    printf '# collections, records or other profiles with --seed-plan.\n'
    for file in "$FIXTURES_DIR"/*-projects.jsonl; do
      [ -f "$file" ] || continue
      base="$(basename "$file")"
      # This profile needs historical OAuth provider keys that the campaign
      # does not configure; see docs/ab-parity.md.
      if [ "$base" = "project-oauth2-projects.jsonl" ]; then
        continue
      fi
      printf 'projects-sql:%s\n' "$base"
      count=$((count + 1))
    done
    printf '# entries: %d\n' "$count"
  } >"$target"
}

validate_seed_plan() {
  local file="$1"
  local line importer fixture line_no=0 entries=0
  if [ ! -f "$file" ]; then
    add_missing "seed plan not found: $file"
    return 1
  fi
  if [ ! -s "$file" ]; then
    add_warn "seed plan is empty: $file"
    return 0
  fi
  while IFS= read -r line; do
    line_no=$((line_no + 1))
    line="${line%$'\r'}"
    case "$line" in
      ''|'#'*)
        continue
        ;;
    esac
    if [[ "$line" != *:* ]]; then
      add_missing "seed plan line $line_no is not importer:fixture: $line"
      continue
    fi
    importer="${line%%:*}"
    fixture="${line#*:}"
    if [ -z "$importer" ] || [ -z "$fixture" ]; then
      add_missing "seed plan line $line_no has an empty importer or fixture: $line"
      continue
    fi
    if [[ "$fixture" == *..* ]] || [[ "$fixture" == /* ]]; then
      add_missing "seed plan line $line_no escapes the fixtures directory: $line"
      continue
    fi
    if [ ! -f "$FIXTURES_DIR/$fixture" ]; then
      add_missing "seed plan line $line_no fixture not found: $fixture"
      continue
    fi
    case "$importer" in
      *-sql)
        ;;
      *)
        add_missing "seed plan line $line_no importer is not a JSONL stdin importer: $importer"
        continue
        ;;
    esac
    if ! grep -q "\"$importer\"" "$MAIN_SOURCE" 2>/dev/null; then
      add_missing "seed plan line $line_no uses an unknown importer: $importer"
      continue
    fi
    entries=$((entries + 1))
  done <"$file"
  if [ "$entries" -eq 0 ]; then
    add_warn "seed plan has no importable entries: $file"
  else
    finding ok "seed plan: $entries entries"
  fi
  return 0
}

load_seed_entries() {
  local file="$1"
  local line
  SEED_ENTRIES=()
  while IFS= read -r line; do
    line="${line%$'\r'}"
    case "$line" in
      ''|'#'*)
        continue
        ;;
    esac
    SEED_ENTRIES+=("$line")
  done <"$file"
}

# Run one seed importer with the parity key, fixture on stdin. Importers run
# from the migration crate directory: a storage-sql `file` record names its
# bytes with a `blob` path relative to it, and the reference adapter
# (seed-reference.sh) resolves the same path from the same directory.
run_seed_importer() {
  local importer="$1"
  local fixture="$2"
  local binary="$BINARY"
  case "$binary" in
    /*) ;;
    */*) binary="$PWD/$binary" ;;
  esac
  (
    cd "$MIGRATION_DIR" || exit 1
    _APP_OPENSSL_KEY_V1="$PARITY_KEY" _APP_OPENSSL_KEY_CURRENT=1 "$binary" "$importer" <"$FIXTURES_DIR/$fixture"
  )
}

# The R2 bucket name bound to a Worker binding in wrangler.toml.
parse_r2_bucket() {
  awk -v binding="$1" '
    /^\[\[r2_buckets\]\]/ { r2 = 1; name = ""; bucket = ""; next }
    /^\[/ { r2 = 0 }
    r2 && /^binding[[:space:]]*=/ { value = $3; gsub(/["[:space:]]/, "", value); name = value }
    r2 && /^bucket_name[[:space:]]*=/ { value = $3; gsub(/["[:space:]]/, "", value); bucket = value }
    r2 && name == binding && bucket != "" { print bucket; exit }
  ' "$WRANGLER_CONFIG" 2>/dev/null
}

validate_seed_importers() {
  local file="$1"
  local line importer fixture ok=0 failed=0
  local error_file="$TMP_DIR/seed-importer.err"
  if [ ! -x "$BINARY" ] || [ -z "$PARITY_KEY" ]; then
    return 0
  fi
  while IFS= read -r line; do
    line="${line%$'\r'}"
    case "$line" in
      ''|'#'*)
        continue
        ;;
    esac
    importer="${line%%:*}"
    fixture="${line#*:}"
    : >"$error_file"
    if run_seed_importer "$importer" "$fixture" >/dev/null 2>"$error_file"; then
      ok=$((ok + 1))
    else
      failed=$((failed + 1))
      add_missing "seed importer $importer rejects $fixture: $(head -1 "$error_file" | tr -d '\r')"
    fi
  done <"$file"
  if [ "$failed" -eq 0 ] && [ "$ok" -gt 0 ]; then
    finding ok "seed importers: $ok fixture(s) accepted"
  fi
  return 0
}

# ---------------------------------------------------------------------------
# Compose
# ---------------------------------------------------------------------------

compose_ready() {
  [ "${#COMPOSE[@]}" -gt 0 ] && [ -n "$REFERENCE_DIR_ABS" ] && [ "${#COMPOSE_FILES[@]}" -gt 0 ]
}

compose_cmd() {
  if ! compose_ready; then
    return 1
  fi
  (
    cd "$REFERENCE_DIR_ABS" || exit 1
    env \
      _APP_HTTP_PORT="$REFERENCE_PORT" \
      _APP_HTTPS_PORT="$REFERENCE_HTTPS_PORT" \
      _APP_MQTT_PORT="$REFERENCE_MQTT_PORT" \
      _APP_MQTT_WSS_PORT="$REFERENCE_MQTT_WSS_PORT" \
      _APP_DOMAIN="$PARTITION_APP_DOMAIN" \
      _APP_CONSOLE_DOMAIN="127.0.0.1" \
      _APP_CONSOLE_URL="http://127.0.0.1:$REFERENCE_PORT/console" \
      _APP_OPTIONS_FORCE_HTTPS="disabled" \
      _APP_OPTIONS_ROUTER_FORCE_HTTPS="disabled" \
      _APP_ENV="$REFERENCE_ENV" \
      _APP_MIGRATION_HOST="localhost" \
      _APP_DOMAIN_SITES="$SITES_DOMAIN" \
      _APP_DOCUMENTSDB="enabled" \
      _APP_VECTORSDB="enabled" \
      _APP_EDITION="self-hosted" \
      _APP_MAINTENANCE_RETENTION_EXECUTION="$EXECUTION_RETENTION" \
      _APP_OPENSSL_KEY_V1="$PARITY_KEY" \
      _APP_OPENSSL_KEY_CURRENT="1" \
      "${COMPOSE[@]}" \
      --project-name "$COMPOSE_PROJECT" \
      --env-file "$REFERENCE_DIR_ABS/.env" \
      "${COMPOSE_FILES[@]}" \
      "${COMPOSE_PROFILE_ARGS[@]}" \
      "$@"
  )
}

# Client-address equalisation, reference side (see the usage header).
#
# The comparator connects to both sides from 127.0.0.1. Docker's published
# ports reach Traefik through NAT (or docker-proxy), which replaces that source
# with the bridge gateway, so the reference recorded `ip` = 172.x.0.1 while the
# candidate recorded 127.0.0.1. This overlay removes only that NAT hop: Traefik
# joins the host network, keeps its own command line except that every
# `--entrypoints.<name>.address=:<port>` becomes `127.0.0.1:<published port>`,
# and drops its published ports and bridge networks. Traefik then appends the
# real peer (127.0.0.1) to X-Forwarded-For; the reference reaches Appwrite from
# its bridge address, which the default `_APP_TRUSTED_PROXIES` already trusts,
# so the unmodified `Request::getIP()` returns the header value. The command
# is derived from `compose config`, not copied, so the overlay follows the
# frozen compose file. The listeners are loopback-only, narrower than the
# default publish on every interface.
write_client_address_overlay() {
  local file=$1 config="$TMP_DIR/compose-config.json" err="$TMP_DIR/compose-config.err"
  CLIENT_ADDRESS_OVERLAY_ABS=""
  if ! compose_cmd config --format json >"$config" 2>"$err"; then
    printf 'compose config failed: %s\n' "$(head -3 "$err" | tr '\n' ' ')" >&2
    return 1
  fi
  if ! jq -r --arg bind 127.0.0.1 '
    .services.traefik as $t
    | if $t == null or ($t.command | type) != "array"
      then error("the compose project has no traefik service with a command list") else . end
    | ($t.ports // []) as $ports
    | [ $t.command[]
        | if test("^--entrypoints\\.[A-Za-z0-9_-]+\\.address=:[0-9]+$") then
            (capture(":(?<port>[0-9]+)$").port | tonumber) as $target
            | ([ $ports[] | select(.target == $target) | .published ] | first) as $published
            | if $published == null then error("traefik entrypoint has no published port: " + .) else . end
            | sub("=:[0-9]+$"; "=\($bind):\($published)")
          else . end ]
    | [ "# Generated by run-ab-parity.sh: client-address equalisation (see its usage header).",
        "services:",
        "  traefik:",
        "    network_mode: host",
        "    ports: !reset []",
        "    networks: !reset {}",
        "    command:" ]
      + map("      - " + (gsub("\\$"; "$$") | @json))
    | .[]' "$config" >"$file" 2>"$err"; then
    printf 'cannot derive the client-address overlay: %s\n' "$(head -3 "$err" | tr '\n' ' ')" >&2
    return 1
  fi
  CLIENT_ADDRESS_OVERLAY_ABS="$file"
  COMPOSE_FILES+=(-f "$CLIENT_ADDRESS_OVERLAY_ABS")
  return 0
}

# Runtime API reachability, reference side. A reference runtime calls the API
# at `http://<_APP_DOMAIN>/v1`; the executor starts runtimes on the `runtimes`
# network (`_APP_COMPUTE_RUNTIMES_NETWORK`) and offers no extra-hosts option.
# This overlay attaches the API service (`appwrite`, port 80, the address the
# jobs-service already uses as `_APP_JOBS_ENDPOINT`) to that network under every
# `_APP_DOMAIN` value ab-programs.json declares, as the frozen development
# overlay (docker-compose.override.yml) gives Traefik the `appwrite.test` alias
# there. Traefik itself is on the host network (client-address overlay). The
# network belongs to the executor, which creates it unlabelled when it is
# missing; Compose refuses to attach a service to a network it did not create,
# so the overlay declares it external and boot_reference creates it first when
# it does not exist yet. The candidate needs nothing: a Worker runtime reaches
# its API through the RuntimeGateway (entry.mjs), whatever the host.
RUNTIMES_NETWORK=""
write_runtime_api_overlay() {
  local file=$1 aliases
  RUNTIME_API_OVERLAY_ABS=""
  RUNTIMES_NETWORK=$(reference_dotenv _APP_COMPUTE_RUNTIMES_NETWORK)
  RUNTIMES_NETWORK="${RUNTIMES_NETWORK:-runtimes}"
  case "$RUNTIMES_NETWORK" in
    *[!A-Za-z0-9_.-]*) return 1 ;;
  esac
  [ -n "$PROGRAMS_FILE" ] || return 0
  aliases=$(jq -c '[.manifests[] | .environment._APP_DOMAIN // empty] | unique' "$PROGRAMS_FILE") || return 1
  [ "$aliases" != "[]" ] || return 0
  {
    printf '# Generated by run-ab-parity.sh: runtime API reachability (see write_runtime_api_overlay).\n'
    printf 'services:\n  appwrite:\n    networks:\n      runtimes:\n        aliases: %s\n' "$aliases"
    printf 'networks:\n  runtimes:\n    name: %s\n    external: true\n' "$RUNTIMES_NETWORK"
  } >"$file" || return 1
  RUNTIME_API_OVERLAY_ABS="$file"
  COMPOSE_FILES+=(-f "$RUNTIME_API_OVERLAY_ABS")
  return 0
}

# The `_APP_DOMAIN` a partition runs with: the value its manifests declare in
# ab-programs.json `environment`, else the default. Members that disagree are
# an error (ab-partitions.mjs keeps them apart).
partition_app_domain() {
  local domains
  if [ -z "$PROGRAMS_FILE" ]; then
    printf '%s' "$DEFAULT_APP_DOMAIN"
    return 0
  fi
  domains=$(jq -r --arg default "$DEFAULT_APP_DOMAIN" \
    '[ $ARGS.positional[] as $m | .manifests[$m].environment._APP_DOMAIN // $default ] | unique | join(" ")' \
    "$PROGRAMS_FILE" --args "$@") || return 1
  case "$domains" in
    ''|*' '*) return 1 ;;
  esac
  printf '%s' "$domains"
}

# Client-address equalisation, candidate side. Miniflare reads this file as the
# `request.cf` template instead of the host's cached real geolocation. It keeps
# edge connection fields and carries no client geolocation (country, continent,
# city, region, coordinates, timezone, ASN): a loopback client has none, which
# is also what the reference's geo lookup returns for it.
write_candidate_cf() {
  local file=$1
  CANDIDATE_CF_ABS=""
  printf '%s\n' '{"clientTcpRtt":0,"httpProtocol":"HTTP/1.1","requestPriority":"","tlsCipher":"","tlsVersion":"","edgeRequestKeepAliveStatus":0}' >"$file" || return 1
  CANDIDATE_CF_ABS="$file"
}

set_reference_urls() {
  REFERENCE_HTTPS_PORT=$((REFERENCE_PORT + 1))
  REFERENCE_URL="http://127.0.0.1:$REFERENCE_PORT"
  # Managed mode boots the candidate on this port; the health poll and the
  # comparator both read CANDIDATE_URL, which was previously only set by
  # `--candidate-url` in compare-only mode.
  CANDIDATE_URL="http://127.0.0.1:$CANDIDATE_PORT"
}

build_compose_arrays() {
  COMPOSE_FILES=()
  COMPOSE_PROFILE_ARGS=()
  if [ -z "$REFERENCE_DIR_ABS" ]; then
    return 1
  fi
  if [ -n "$COMPOSE_FILE" ]; then
    case "$COMPOSE_FILE" in
      /*) COMPOSE_FILE_ABS="$COMPOSE_FILE" ;;
      *) COMPOSE_FILE_ABS="$REFERENCE_DIR_ABS/$COMPOSE_FILE" ;;
    esac
  else
    COMPOSE_FILE_ABS="$REFERENCE_DIR_ABS/docker-compose.yml"
  fi
  COMPOSE_OVERLAY_ABS="$REFERENCE_DIR_ABS/docker-compose.separate.yml"
  COMPOSE_FILES=(-f "$COMPOSE_FILE_ABS")
  case "$COMPOSE_PROFILE" in
    default)
      COMPOSE_PROFILE_ARGS=()
      ;;
    separate)
      COMPOSE_FILES+=(-f "$COMPOSE_OVERLAY_ABS")
      COMPOSE_PROFILE_ARGS=(--profile separate)
      ;;
    *)
      return 1
      ;;
  esac
  return 0
}

# ---------------------------------------------------------------------------
# Preflight
# ---------------------------------------------------------------------------

check_base_tools() {
  if [ "${BASH_VERSINFO[0]}" -gt 4 ] || { [ "${BASH_VERSINFO[0]}" -eq 4 ] && [ "${BASH_VERSINFO[1]}" -ge 4 ]; }; then
    finding ok "bash: ${BASH_VERSION}"
  else
    add_missing "bash 4.4 or newer is required (found ${BASH_VERSION})"
  fi
  if have jq; then
    finding ok "jq: $(jq --version 2>/dev/null)"
  else
    add_missing "jq is required for the JSON report"
  fi
  if have curl; then
    finding ok "curl: $(curl --version 2>/dev/null | head -1)"
  else
    add_missing "curl is required for health waits"
  fi
  if have timeout; then
    finding ok "timeout: $(timeout --version 2>/dev/null | head -1)"
  else
    add_warn "timeout is not available; per-manifest timeouts are disabled"
  fi
  if [ -x "$BINARY" ]; then
    finding ok "migration binary: $BINARY"
  else
    add_missing "fullboard-migration is missing or not executable: $BINARY (cargo build -p fullboard-migration --offline, or set FULLBOARD_MIGRATION_BIN)"
  fi
  if [ -n "$REFERENCE_COMMIT" ]; then
    finding ok "frozen reference commit: $REFERENCE_COMMIT"
  else
    add_missing "cannot read the frozen reference commit from $MAIN_SOURCE"
  fi
  if inventory_manifests; then
    finding ok "registered HTTP manifests: ${#MANIFESTS[@]}"
    resolve_only
  else
    add_missing "cannot extract the HTTP registry from $PARITY_HTTP_SOURCE"
  fi
}

check_output_dir() {
  local parent
  if [ -z "$OUT_DIR" ]; then
    finding skip "output directory: not provided (required to run)"
    return 0
  fi
  if [ -d "$OUT_DIR" ] && [ -n "$(ls -A "$OUT_DIR" 2>/dev/null)" ] && [ "$FORCE" -eq 0 ]; then
    add_missing "output directory is not empty: $OUT_DIR (pass --force to add evidence to it)"
    return 0
  fi
  parent="$(dirname "$OUT_DIR")"
  if [ -d "$parent" ] && [ ! -w "$parent" ] && [ ! -w "$OUT_DIR" ]; then
    add_missing "output directory parent is not writable: $parent"
    return 0
  fi
  finding ok "output directory: $OUT_DIR"
}

check_url() {
  local label="$1"
  local url="$2"
  if [[ ! "$url" =~ ^http://127\.0\.0\.1:([0-9]+)$ ]]; then
    add_missing "$label URL must be http://127.0.0.1:<port> with an explicit numeric port (got: $url)"
    return 1
  fi
  if [ "${BASH_REMATCH[1]}" -lt 1 ] || [ "${BASH_REMATCH[1]}" -gt 65535 ]; then
    add_missing "$label URL has an out-of-range port: $url"
    return 1
  fi
  if curl -fsS --max-time 5 "$url/v1/health/version" >/dev/null 2>&1; then
    finding ok "$label health: $url/v1/health/version"
  else
    add_missing "$label is not healthy at $url/v1/health/version"
  fi
  return 0
}

check_compare_only() {
  finding ok "mode: compare-only (nothing is booted, seeded or torn down)"
  check_base_tools
  check_url "reference" "$REFERENCE_URL"
  check_url "candidate" "$CANDIDATE_URL"
  if [ "$REFERENCE_URL" = "$CANDIDATE_URL" ]; then
    add_missing "reference and candidate URLs must differ"
  fi
  check_output_dir
  validate_manifest_files
}

port_is_free() {
  local port="$1"
  if have ss; then
    if ss -H -ltn "sport = :$port" 2>/dev/null | grep -q .; then
      return 1
    fi
  fi
  return 0
}

check_managed() {
  local php_version docker_version node_major pinned actual dev_key running_ids
  finding ok "mode: managed (boots the reference and the local Worker)"

  if have docker; then
    docker_version=$(docker --version 2>/dev/null | head -1)
    finding ok "docker: $docker_version"
  else
    add_missing "docker is not installed (install Docker Engine with the Compose plugin)"
  fi
  if have docker && docker compose version >/dev/null 2>&1; then
    COMPOSE=(docker compose)
    COMPOSE_DISPLAY="docker compose"
    finding ok "compose: $(docker compose version --short 2>/dev/null | head -1)"
  elif have docker-compose; then
    COMPOSE=(docker-compose)
    COMPOSE_DISPLAY="docker-compose"
    finding ok "compose: $(docker-compose version --short 2>/dev/null | head -1)"
  else
    add_missing "docker compose (or docker-compose) is not available"
  fi
  if have docker; then
    if have timeout; then
      if timeout 15 docker info --format '{{.ServerVersion}}' >/dev/null 2>&1; then
        finding ok "docker daemon: reachable"
      else
        add_missing "docker daemon is not reachable (start Docker or check permissions)"
      fi
    elif docker info --format '{{.ServerVersion}}' >/dev/null 2>&1; then
      finding ok "docker daemon: reachable"
    else
      add_missing "docker daemon is not reachable (start Docker or check permissions)"
    fi
  fi
  if have php; then
    php_version=$(php -r 'echo PHP_VERSION;' 2>/dev/null)
    finding ok "php: ${php_version:-unknown version}"
  else
    add_missing "php is not installed (the RFC reference stack requires PHP 8.5+)"
  fi
  if have composer; then
    finding ok "composer: $(composer --version --no-ansi 2>/dev/null | head -1)"
  else
    add_missing "composer is not installed (the RFC reference stack requires Composer)"
  fi
  if have node; then
    node_major=$(node -p 'process.versions.node.split(".")[0]' 2>/dev/null)
    if [ -n "$node_major" ] && [ "$node_major" -ge 20 ]; then
      finding ok "node: $(node --version)"
    else
      add_missing "node 20 or newer is required by Wrangler (found $(node --version 2>/dev/null))"
    fi
  else
    add_missing "node is not installed (Wrangler requires Node 20+)"
  fi
  if have git; then
    finding ok "git: $(git --version 2>/dev/null)"
  else
    add_missing "git is required to verify the reference checkout"
  fi

  if [ ! -d "$REFERENCE_DIR" ]; then
    add_missing "Appwrite reference checkout not found: $REFERENCE_DIR (pass --reference-dir or set FULLBOARD_REFERENCE_DIR)"
  else
    REFERENCE_DIR_ABS="$(cd "$REFERENCE_DIR" && pwd -P)"
    finding ok "reference checkout: $REFERENCE_DIR_ABS"
    if [ -f "$REFERENCE_DIR_ABS/app/init.php" ] && [ -d "$REFERENCE_DIR_ABS/src/Appwrite" ] && [ -f "$REFERENCE_DIR_ABS/composer.json" ]; then
      finding ok "reference source tree: app/, src/Appwrite/, composer.json"
    else
      add_missing "reference checkout does not look like the Appwrite tree: $REFERENCE_DIR_ABS"
    fi
    if have git && [ -e "$REFERENCE_DIR_ABS/.git" ]; then
      actual=$(git -C "$REFERENCE_DIR_ABS" rev-parse HEAD 2>/dev/null)
      if [ -n "$REFERENCE_COMMIT" ] && [ "$actual" = "$REFERENCE_COMMIT" ]; then
        finding ok "reference HEAD: $actual"
      else
        add_missing "reference HEAD is ${actual:-unknown}, expected $REFERENCE_COMMIT (create a detached worktree at that commit)"
      fi
      if [ -n "$(git -C "$REFERENCE_DIR_ABS" status --porcelain 2>/dev/null | head -1)" ]; then
        add_warn "reference checkout has uncommitted changes; parity evidence may not match the frozen commit"
      fi
    else
      add_missing "reference checkout is not a Git checkout; cannot verify the frozen commit"
    fi
    if [ ! -f "$REFERENCE_DIR_ABS/.env" ]; then
      add_missing "reference .env not found: $REFERENCE_DIR_ABS/.env (the compose file reads it)"
    else
      finding ok "reference .env: $REFERENCE_DIR_ABS/.env"
    fi
  fi

  if build_compose_arrays; then
    if [ ! -f "$COMPOSE_FILE_ABS" ]; then
      add_missing "compose file not found: $COMPOSE_FILE_ABS"
    else
      finding ok "compose file: $COMPOSE_FILE_ABS"
    fi
    if [ "$COMPOSE_PROFILE" = "separate" ]; then
      if [ -f "$COMPOSE_OVERLAY_ABS" ]; then
        finding ok "compose profile: separate ($COMPOSE_OVERLAY_ABS)"
      else
        add_missing "compose overlay not found for profile separate: $COMPOSE_OVERLAY_ABS"
      fi
    else
      finding ok "compose profile: default"
    fi
    if [ "${#COMPOSE[@]}" -gt 0 ] && [ -f "$COMPOSE_FILE_ABS" ] && [ -f "$REFERENCE_DIR_ABS/.env" ]; then
      if compose_cmd config --quiet >/dev/null 2>"$TMP_DIR/compose.log"; then
        finding ok "compose config: valid"
        if ! have jq; then
          add_missing "client-address overlay: jq is required to derive it"
        elif ! write_client_address_overlay "$TMP_DIR/compose.client-address.yml" 2>"$TMP_DIR/overlay.log"; then
          add_missing "client-address overlay: $(head -1 "$TMP_DIR/overlay.log")"
        elif compose_cmd config --quiet >/dev/null 2>"$TMP_DIR/compose.log"; then
          finding ok "client-address overlay: traefik on the host network, entrypoints on 127.0.0.1"
        else
          add_missing "client-address overlay is rejected by compose: $(head -3 "$TMP_DIR/compose.log" | tr '\n' ' ')"
        fi
        build_compose_arrays || true
      else
        add_missing "compose config is invalid: $(head -3 "$TMP_DIR/compose.log" | tr '\n' ' ')"
      fi
    fi
  else
    add_missing "cannot build the compose command (check --compose-file and --compose-profile)"
  fi

  set_reference_urls
  if port_is_free "$REFERENCE_PORT"; then
    finding ok "reference port: $REFERENCE_PORT free"
  else
    add_missing "reference port $REFERENCE_PORT is already in use (choose --reference-port)"
  fi
  if port_is_free "$CANDIDATE_PORT"; then
    finding ok "candidate port: $CANDIDATE_PORT free"
  else
    add_missing "candidate port $CANDIDATE_PORT is already in use (choose --candidate-port)"
  fi
  if port_is_free "$REFERENCE_MQTT_PORT"; then
    finding ok "reference MQTT port: $REFERENCE_MQTT_PORT free"
  else
    add_missing "reference MQTT port $REFERENCE_MQTT_PORT is already in use (set FULLBOARD_PARITY_MQTT_PORT)"
  fi
  if port_is_free "$REFERENCE_MQTT_WSS_PORT"; then
    finding ok "reference MQTT WebSocket port: $REFERENCE_MQTT_WSS_PORT free"
  else
    add_missing "reference MQTT WebSocket port $REFERENCE_MQTT_WSS_PORT is already in use (set FULLBOARD_PARITY_MQTT_WSS_PORT)"
  fi
  if compose_ready; then
    running_ids=$(compose_cmd ps --status running -q 2>/dev/null | tr -d '[:space:]')
    if [ -n "$running_ids" ]; then
      add_missing "compose project $COMPOSE_PROJECT already has running containers (run down or choose --compose-project)"
    else
      finding ok "compose project: $COMPOSE_PROJECT idle"
    fi
  fi

  if [ -n "$PARITY_KEY" ]; then
    if printf '%s' "$PARITY_KEY" | base64 -d >/dev/null 2>&1; then
      local key_bytes
      key_bytes=$(printf '%s' "$PARITY_KEY" | base64 -d 2>/dev/null | wc -c | tr -d '[:space:]')
      if [ "${key_bytes:-0}" -ge 16 ]; then
        finding ok "parity encryption key: set (${key_bytes} bytes, value not printed)"
      else
        add_missing "FULLBOARD_PARITY_OPENSSL_KEY decodes to fewer than 16 bytes"
      fi
    else
      add_missing "FULLBOARD_PARITY_OPENSSL_KEY is not valid base64"
    fi
  else
    add_missing "FULLBOARD_PARITY_OPENSSL_KEY is not set (base64; shared by both sides)"
  fi

  if [ -x "$WRANGLER" ]; then
    WRANGLER_VERSION=$("$WRANGLER" --version 2>/dev/null | head -1 | tr -d '\r')
    finding ok "wrangler: $WRANGLER_VERSION"
    pinned=$(jq -r '.devDependencies.wrangler // empty' "$WORKER_DIR/package.json" 2>/dev/null)
    if [ -n "$pinned" ] && [ "$WRANGLER_VERSION" != "$pinned" ] && [ "${FULLBOARD_ALLOW_WRANGLER_MISMATCH:-0}" != "1" ]; then
      add_missing "wrangler $WRANGLER_VERSION does not match the pinned $pinned (set FULLBOARD_ALLOW_WRANGLER_MISMATCH=1 to override)"
    fi
  else
    add_missing "pinned Wrangler not found: $WRANGLER (run npm ci in $WORKER_DIR)"
  fi
  if [ ! -f "$WRANGLER_CONFIG" ]; then
    add_missing "Wrangler config not found: $WRANGLER_CONFIG"
  fi
  if [ ! -f "$WORKER_DIR/package.json" ]; then
    add_missing "Worker package.json not found: $WORKER_DIR/package.json"
  fi
  if [ ! -d "$MIGRATIONS_DIR" ]; then
    add_missing "Worker migrations directory not found: $MIGRATIONS_DIR"
  fi
  if [ -f "$DEV_VARS" ]; then
    finding ok "candidate .dev.vars: $DEV_VARS"
    if [ -n "$PARITY_KEY" ]; then
      dev_key=$(sed -n 's/^[[:space:]]*_APP_OPENSSL_KEY_V1[[:space:]]*=[[:space:]]*//p' "$DEV_VARS" | head -1 | sed 's/^"//; s/"$//')
      if [ -z "$dev_key" ]; then
        add_missing "candidate .dev.vars does not set _APP_OPENSSL_KEY_V1"
      elif [ "$dev_key" != "$PARITY_KEY" ]; then
        add_missing "candidate .dev.vars _APP_OPENSSL_KEY_V1 differs from FULLBOARD_PARITY_OPENSSL_KEY (values not printed)"
      else
        finding ok "candidate key: matches the parity key"
      fi
    fi
  else
    add_missing "candidate .dev.vars not found: $DEV_VARS (copy .dev.vars.example and set the parity key)"
  fi

  if [ "$SKIP_SEED" -eq 0 ]; then
    local hook
    local plan_for_check
    if [ -z "$REFERENCE_SEED_COMMAND" ]; then
      add_missing "reference seed command not set (--reference-seed-command or FULLBOARD_REFERENCE_SEED_COMMAND; see docs/ab-parity.md)"
    else
      hook=$(find_existing_path "$REFERENCE_SEED_COMMAND")
      if [ -z "$hook" ]; then
        add_missing "reference seed command not found: $REFERENCE_SEED_COMMAND"
      else
        REFERENCE_SEED_COMMAND="$hook"
        if [ -x "$hook" ]; then
          finding ok "reference seed command: $hook"
        else
          add_missing "reference seed command is not executable: $hook"
        fi
      fi
    fi
    if [ -n "$SEED_PLAN" ]; then
      plan_for_check="$SEED_PLAN"
    else
      plan_for_check="$TMP_DIR/default-seed-plan.txt"
      generate_default_seed_plan "$plan_for_check"
    fi
    validate_seed_plan "$plan_for_check"
    validate_seed_importers "$plan_for_check"
  else
    finding skip "seeding: disabled by --skip-seed"
  fi

  if [ "$SKIP_CANDIDATE_BUILD" -eq 1 ]; then
    if [ -f "$WORKER_DIR/build/index.js" ] && [ -f "$WORKER_DIR/build/index_bg.wasm" ]; then
      finding ok "candidate bundle: $WORKER_DIR/build (served as is, --skip-candidate-build)"
      if [ -n "$(find "$WORKER_DIR/src" -name '*.rs' -newer "$WORKER_DIR/build/index_bg.wasm" -print -quit 2>/dev/null)" ]; then
        add_warn "candidate bundle is older than crates/fullboard/worker/src; the run tests older code (rebuild or drop --skip-candidate-build)"
      fi
    else
      add_missing "--skip-candidate-build needs $WORKER_DIR/build/index.js and index_bg.wasm (run worker-build first)"
    fi
  fi

  validate_manifest_files
  validate_partitions
  check_output_dir
  if [ "${#SELECTED[@]}" -eq 0 ]; then
    add_missing "no manifest selected"
  fi
}

preflight() {
  FINDINGS=()
  MISSING=()
  WARNS=()
  if [ "$COMPARE_ONLY" -eq 1 ]; then
    check_compare_only
  else
    check_managed
  fi
  print_findings
  if [ "${#WARNS[@]}" -gt 0 ]; then
    printf '\n%d warning(s); see docs/ab-parity.md\n' "${#WARNS[@]}"
  fi
  print_missing_blockers
}

# ---------------------------------------------------------------------------
# Boot and health
# ---------------------------------------------------------------------------

wait_for_http() {
  local label="$1"
  local url="$2"
  local log="$3"
  local pid="${4:-}"
  local deadline
  local code
  deadline=$(( $(date +%s) + HEALTH_TIMEOUT ))
  : >"$log"
  while [ "$(date +%s)" -lt "$deadline" ]; do
    if [ -n "$pid" ] && ! kill -0 "$pid" 2>/dev/null; then
      printf '%s process %s exited before becoming healthy\n' "$(now_iso)" "$pid" >>"$log"
      return 1
    fi
    code=$(curl -sS -o "$TMP_DIR/health.body" -w '%{http_code}' --max-time 3 "$url/v1/health/version" 2>>"$log" || true)
    printf '%s %s /v1/health/version -> %s\n' "$(now_iso)" "$label" "${code:-000}" >>"$log"
    if [ "$code" = "200" ]; then
      code=$(curl -sS -o /dev/null -w '%{http_code}' --max-time 3 "$url/v1/health/db" 2>>"$log" || true)
      printf '%s %s /v1/health/db -> %s\n' "$(now_iso)" "$label" "${code:-000}" >>"$log"
      # `/v1/health/db` is gated by the `health.read` scope on both sides; a
      # guest call answers 401 once the project row and the auth gate are
      # served. A 401 therefore proves the reference answered with its database
      # loaded, while a 5xx or a connection error does not.
      if [ "$code" = "200" ] || [ "$code" = "401" ]; then
        return 0
      fi
    fi
    sleep 2
  done
  return 1
}

# Containers the reference starts outside Compose: jobs-service build jobs
# (`job-<runtime id>-build-*`, label managed-by=jobs-service) with their
# workspace volumes, and the executor's runtimes (label
# openruntimes-executor=exc1). They survive `compose down` and a volume
# restore. A job left from an earlier state makes the orchestrator refuse the
# next build of the same deployment (409), and a warm runtime would keep
# serving the previous artifact, so both go before every reference boot.
cleanup_reference_jobs() {
  local ids volume
  ids=$(docker ps -aq --filter label=managed-by=jobs-service 2>/dev/null)
  ids="$ids $(docker ps -aq --filter label=openruntimes-executor=exc1 2>/dev/null)"
  # shellcheck disable=SC2086
  if [ -n "${ids// /}" ]; then
    printf '%s cleanup: remove %s jobs-service/executor container(s)\n' "$(now_iso)" "$(wc -w <<<"$ids" | tr -d ' ')" >>"$LOG_DIR/reference.log"
    docker rm -f $ids >>"$LOG_DIR/reference.log" 2>&1 || true
  fi
  while IFS= read -r volume; do
    [ -n "$volume" ] || continue
    docker volume rm -f "$volume" >>"$LOG_DIR/reference.log" 2>&1 || true
  done < <(docker volume ls -q 2>/dev/null | grep -E '^job-.+-workspace$' || true)
}

boot_reference() {
  ABORT_STAGE="boot-reference"
  cleanup_reference_jobs
  note "boot: reference ($COMPOSE_DISPLAY, profile $COMPOSE_PROFILE, port $REFERENCE_PORT)"
  if [ -n "$RUNTIME_API_OVERLAY_ABS" ] && ! docker network inspect "$RUNTIMES_NETWORK" >/dev/null 2>&1; then
    docker network create "$RUNTIMES_NETWORK" >>"$LOG_DIR/reference.log" 2>&1 \
      || { ABORT_REASON="cannot create the $RUNTIMES_NETWORK network; see $(log_path reference.log)"; write_blocked_report "$ABORT_STAGE" "$ABORT_REASON"; exit 1; }
  fi
  compose_cmd up -d --remove-orphans >>"$LOG_DIR/reference.log" 2>&1 || {
    compose_cmd logs --no-color --tail=200 >>"$LOG_DIR/reference.log" 2>&1 || true
    ABORT_REASON="docker compose up failed; see $(log_path reference.log)"
    write_blocked_report "$ABORT_STAGE" "$ABORT_REASON"
    exit 1
  }
  REFERENCE_BOOTED=1
  wait_for_reference
}

wait_for_reference() {
  if ! wait_for_http "reference" "$REFERENCE_URL" "$LOG_DIR/reference-health.log"; then
    compose_cmd logs --no-color --tail=200 >>"$LOG_DIR/reference.log" 2>&1 || true
    ABORT_REASON="reference did not become healthy at $REFERENCE_URL/v1/health/version within ${HEALTH_TIMEOUT}s; see $(log_path reference.log) and $(log_path reference-health.log)"
    write_blocked_report "$ABORT_STAGE" "$ABORT_REASON"
    exit 1
  fi
  note "boot: reference healthy"
}

# A log file's path relative to the output directory, for report messages.
log_path() {
  local path="$LOG_DIR/$1"
  printf '%s' "${path#"$OUT_DIR_ABS"/}"
}

run_wrangler() {
  (
    cd "$WORKER_DIR" || exit 1
    env \
      CI=1 \
      NO_COLOR=1 \
      WRANGLER_SEND_METRICS=false \
      CLOUDFLARE_API_TOKEN= \
      CLOUDFLARE_API_KEY= \
      CLOUDFLARE_EMAIL= \
      CLOUDFLARE_ACCOUNT_ID= \
      "$WRANGLER" "$@"
  )
}

reset_candidate_state() {
  case "$CANDIDATE_STATE_ABS" in
    "$OUT_DIR_ABS"/*)
      ;;
    *)
      if [ -e "$CANDIDATE_STATE_ABS" ] && [ -n "$(ls -A "$CANDIDATE_STATE_ABS" 2>/dev/null)" ]; then
        die "candidate state outside the output directory is not empty: $CANDIDATE_STATE_ABS (remove it or choose an empty --candidate-state)"
      fi
      ;;
  esac
  rm -rf -- "$CANDIDATE_STATE_ABS"
  mkdir -p "$CANDIDATE_STATE_ABS" || die "cannot create candidate state: $CANDIDATE_STATE_ABS"
}

apply_candidate_migrations() {
  ABORT_STAGE="candidate-migrations"
  note "candidate: apply D1 migrations"
  if ! run_wrangler d1 migrations apply "$CANDIDATE_DATABASE" --local --persist-to "$CANDIDATE_STATE_ABS" --config "$WRANGLER_CONFIG" >>"$OUT_DIR_ABS/candidate.log" 2>&1; then
    ABORT_REASON="wrangler d1 migrations apply failed; see candidate.log"
    write_blocked_report "$ABORT_STAGE" "$ABORT_REASON"
    exit 1
  fi
}

seed_candidate() {
  local entry importer fixture index=0 sql log
  ABORT_STAGE="seed-candidate"
  if [ "$SKIP_SEED" -eq 1 ]; then
    note "seed: skipped (--skip-seed)"
    return 0
  fi
  log="$OUT_DIR_ABS/seed/candidate.log"
  : >"$log"
  note "seed: candidate (${#SEED_ENTRIES[@]} entries)"
  for entry in "${SEED_ENTRIES[@]}"; do
    importer="${entry%%:*}"
    fixture="${entry#*:}"
    sql="$OUT_DIR_ABS/seed/candidate-$index.sql"
    printf '# %s %s\n' "$importer" "$fixture" >>"$OUT_DIR_ABS/seed/candidate-commands.txt"
    if ! run_seed_importer "$importer" "$fixture" >"$sql" 2>>"$log"; then
      ABORT_REASON="seed importer $importer failed for $fixture; see seed/candidate.log"
      write_blocked_report "$ABORT_STAGE" "$ABORT_REASON"
      exit 1
    fi
    if [ ! -s "$sql" ]; then
      printf 'no rows from %s:%s\n' "$importer" "$fixture" >>"$log"
      index=$((index + 1))
      continue
    fi
    if ! run_wrangler d1 execute "$CANDIDATE_DATABASE" --local --persist-to "$CANDIDATE_STATE_ABS" --config "$WRANGLER_CONFIG" --file "$sql" >>"$log" 2>&1; then
      ABORT_REASON="wrangler d1 execute failed for $fixture; see seed/candidate.log"
      write_blocked_report "$ABORT_STAGE" "$ABORT_REASON"
      exit 1
    fi
    index=$((index + 1))
    printf 'applied %s:%s\n' "$importer" "$fixture" >>"$log"
    if [ "$importer" = "storage-sql" ]; then
      seed_candidate_objects "$fixture" "$log"
    fi
  done
  note "seed: candidate complete"
}

# storage-sql writes file rows that point at R2 keys; storage-objects lists the
# objects those rows need. Each object is written to the local R2 state with
# Wrangler and read back, and any object the local tooling cannot reproduce
# (custom metadata, which carries the encryption envelope) blocks the seed.
seed_candidate_objects() {
  local fixture="$1"
  local log="$2"
  local plan="$OUT_DIR_ABS/seed/candidate-objects-${fixture%.*}.jsonl"
  local object binding bucket key path size sha mime count=0 readback
  if ! run_seed_importer storage-objects "$fixture" >"$plan" 2>>"$log"; then
    ABORT_REASON="seed importer storage-objects failed for $fixture; see seed/candidate.log"
    write_blocked_report "$ABORT_STAGE" "$ABORT_REASON"
    exit 1
  fi
  readback="$TMP_DIR/r2-readback"
  while IFS= read -r object; do
    [ -n "$object" ] || continue
    binding=$(jq -r '.bucket // empty' <<<"$object")
    key=$(jq -r '.object_key // empty' <<<"$object")
    path=$(jq -r '.path // empty' <<<"$object")
    size=$(jq -r '.size // empty' <<<"$object")
    sha=$(jq -r '.sha256 // empty' <<<"$object")
    mime=$(jq -r '.mime_type // empty' <<<"$object")
    bucket=$(parse_r2_bucket "$binding")
    if [ -z "$binding" ] || [ -z "$key" ] || [ -z "$path" ] || [ -z "$sha" ] || [ -z "$bucket" ]; then
      ABORT_REASON="storage-objects for $fixture lists an object without a bound bucket, key, path or digest"
      write_blocked_report "$ABORT_STAGE" "$ABORT_REASON"
      exit 1
    fi
    if [ "$(jq -r '(.custom_metadata // {}) | length' <<<"$object")" != "0" ]; then
      ABORT_REASON="storage object $key from $fixture needs R2 custom metadata, which wrangler r2 object put cannot write"
      write_blocked_report "$ABORT_STAGE" "$ABORT_REASON"
      exit 1
    fi
    case "$path" in
      /*) ;;
      *) path="$MIGRATION_DIR/$path" ;;
    esac
    printf '# r2 put %s/%s <- %s\n' "$bucket" "$key" "$path" >>"$OUT_DIR_ABS/seed/candidate-commands.txt"
    if ! run_wrangler r2 object put "$bucket/$key" --file "$path" --content-type "$mime" \
      --local --persist-to "$CANDIDATE_STATE_ABS" --config "$WRANGLER_CONFIG" >>"$log" 2>&1; then
      ABORT_REASON="wrangler r2 object put failed for $key from $fixture; see seed/candidate.log"
      write_blocked_report "$ABORT_STAGE" "$ABORT_REASON"
      exit 1
    fi
    rm -f -- "$readback"
    if ! run_wrangler r2 object get "$bucket/$key" --file "$readback" \
      --local --persist-to "$CANDIDATE_STATE_ABS" --config "$WRANGLER_CONFIG" >>"$log" 2>&1 \
      || [ "$(wc -c <"$readback" | tr -d ' ')" != "$size" ] \
      || [ "$(sha256sum "$readback" | cut -d' ' -f1)" != "$sha" ]; then
      ABORT_REASON="local R2 object $key from $fixture does not read back with the expected size and SHA-256"
      write_blocked_report "$ABORT_STAGE" "$ABORT_REASON"
      exit 1
    fi
    count=$((count + 1))
  done <"$plan"
  rm -f -- "$readback"
  printf 'stored %d R2 object(s) for storage-sql:%s\n' "$count" "$fixture" >>"$log"
}

seed_reference() {
  local log="$LOG_DIR/seed/reference.log"
  ABORT_STAGE="seed-reference"
  if [ "$SKIP_SEED" -eq 1 ]; then
    note "seed: reference skipped (--skip-seed)"
    return 0
  fi
  note "seed: reference ($REFERENCE_SEED_COMMAND)"
  mkdir -p "$LOG_DIR/seed"
  : >"$log"
  (
    cd "$REPO_ROOT" || exit 1
    PARITY_SIDE=reference \
    PARITY_REFERENCE_URL="$REFERENCE_URL" \
    PARITY_REFERENCE_DIR="$REFERENCE_DIR_ABS" \
    PARITY_REFERENCE_COMMIT="$REFERENCE_COMMIT" \
    PARITY_COMPOSE_PROJECT="$COMPOSE_PROJECT" \
    PARITY_SEED_PLAN="$OUT_DIR_ABS/seed-plan.txt" \
    PARITY_FIXTURES_DIR="$FIXTURES_DIR" \
    PARITY_OPENSSL_KEY_V1="$PARITY_KEY" \
    PARITY_REFERENCE_EMAIL="${FULLBOARD_PARITY_REFERENCE_EMAIL:-}" \
    PARITY_REFERENCE_PASSWORD="${FULLBOARD_PARITY_REFERENCE_PASSWORD:-}" \
    "$REFERENCE_SEED_COMMAND"
  ) >>"$log" 2>&1 || {
    ABORT_REASON="reference seed command failed; see $(log_path seed/reference.log)"
    write_blocked_report "$ABORT_STAGE" "$ABORT_REASON"
    exit 1
  }
  note "seed: reference complete"
}

# ---------------------------------------------------------------------------
# Deployment artifacts (ab-programs.json)
# ---------------------------------------------------------------------------
#
# A seeded deployment is metadata only. A manifest that executes a function,
# serves a site or downloads an archive names, in ab-programs.json, what its
# deployments carry. install_programs applies that to the fresh state of the
# partition the manifest runs in, on both sides:
#
#   overlays   `compute-sql:<fixture>` lines: the candidate importer applied to
#              the partition's D1 state, and the same lines through the
#              reference seed command (PARITY_SEED_OVERLAY=1).
#   program    candidate: `worker-bundle` + `worker-bundle-local` with
#              fixtures/<program>.worker.json; reference: install-reference.php
#              builds fixtures/<program>.reference.cjs (as index.js) through
#              the jobs-service, like any uploaded deployment.
#   framework  with `program`, a site the reference builds with a framework:
#              candidate as for `program`; reference: the application
#              fixtures/site-framework/<framework>/ with
#              fixtures/<program>.<framework>.mjs staged as its handler.mjs,
#              built with the framework's adapter defaults (install-reference.php)
#              by the runtime image, dependencies installed from the npm
#              registry through the application's lockfile.
#   site       candidate: `site-assets` + `site-assets-local` with the build
#              directory; reference: a real site build of the same directory.
#   archive    candidate: `compute-archive` + `compute-archive-local`;
#              reference: the file written where Download/Get.php reads it.
#
# An entry with "reference": "skip" is installed on the candidate only and its
# reason is logged: the reference cannot build it offline (see the entry).

# Run the migration binary with the local-only Wrangler environment.
run_loader() {
  local binary="$BINARY"
  case "$binary" in
    /*) ;;
    */*) binary="$PWD/$binary" ;;
  esac
  (
    cd "$WORKER_DIR" || exit 1
    env \
      CI=1 \
      NO_COLOR=1 \
      WRANGLER_SEND_METRICS=false \
      CLOUDFLARE_API_TOKEN= \
      CLOUDFLARE_API_KEY= \
      CLOUDFLARE_EMAIL= \
      CLOUDFLARE_ACCOUNT_ID= \
      _APP_OPENSSL_KEY_V1="$PARITY_KEY" \
      _APP_OPENSSL_KEY_CURRENT=1 \
      "$binary" "$@"
  )
}

# The install entries and overlay lines of the given manifests, as JSON.
program_entries() {
  jq -c '
    . as $doc
    | {
        installs: [ $ARGS.positional[] as $m | ($doc.manifests[$m].installs // [])[] | . + {manifest: $m} ],
        overlays: ([ $ARGS.positional[] as $m | ($doc.manifests[$m].overlays // [])[] ] | unique)
      }
  ' "$PROGRAMS_FILE" --args "$@"
}

install_candidate_programs() {
  local entries="$1" log="$LOG_DIR/seed/install-candidate.log" work="$LOG_DIR/seed/install"
  local line importer fixture sql item index=0 kind program site archive_type archive_file
  local project resource rseq deployment dseq out
  : >"$log"
  rm -rf -- "$work"
  mkdir -p "$work" || partition_abort "cannot create $work"
  while IFS= read -r line; do
    [ -n "$line" ] || continue
    importer="${line%%:*}"
    fixture="${line#*:}"
    [ "$importer" = "compute-sql" ] || partition_abort "ab-programs.json overlay $line: only compute-sql overlays are supported"
    sql="$work/overlay-$index.sql"
    printf '# overlay %s\n' "$line" >>"$OUT_DIR_ABS/seed/candidate-commands.txt"
    run_seed_importer "$importer" "$fixture" >"$sql" 2>>"$log" || partition_abort "candidate overlay $line failed; see $(log_path seed/install-candidate.log)"
    run_wrangler d1 execute "$CANDIDATE_DATABASE" --local --persist-to "$CANDIDATE_STATE_ABS" --config "$WRANGLER_CONFIG" --file "$sql" >>"$log" 2>&1 \
      || partition_abort "candidate overlay $line did not apply; see $(log_path seed/install-candidate.log)"
    printf 'overlay %s\n' "$line" >>"$log"
    index=$((index + 1))
  done < <(jq -r '.overlays[]' <<<"$entries")
  while IFS= read -r item; do
    [ -n "$item" ] || continue
    kind=$(jq -r '.kind' <<<"$item")
    project=$(jq -r '.project' <<<"$item")
    resource=$(jq -r '.resource' <<<"$item")
    rseq=$(jq -r '.resourceSequence' <<<"$item")
    deployment=$(jq -r '.deployment' <<<"$item")
    dseq=$(jq -r '.deploymentSequence' <<<"$item")
    program=$(jq -r '.program // empty' <<<"$item")
    site=$(jq -r '.site // empty' <<<"$item")
    archive_type=$(jq -r '.archive.type // empty' <<<"$item")
    archive_file=$(jq -r '.archive.file // empty' <<<"$item")
    out="$work/item-$index"
    if [ -n "$program" ]; then
      run_loader worker-bundle "$project" "$kind" "$resource" "$rseq" "$deployment" "$dseq" "$FIXTURES_DIR/$program.worker.json" "$out" >>"$log" 2>&1 \
        && run_loader worker-bundle-local "$out" "$WRANGLER" "$WRANGLER_CONFIG" "$CANDIDATE_STATE_ABS" >>"$log" 2>&1 \
        || partition_abort "candidate Worker bundle $program for $project/$deployment failed; see $(log_path seed/install-candidate.log)"
      printf 'program %s -> %s/%s/%s\n' "$program" "$project" "$resource" "$deployment" >>"$log"
    elif [ -n "$site" ]; then
      run_loader site-assets "$project" "$resource" "$deployment" "$FIXTURES_DIR/$site" "$out" >>"$log" 2>&1 \
        && run_loader site-assets-local "$out" "$WRANGLER" "$WRANGLER_CONFIG" "$CANDIDATE_STATE_ABS" >>"$log" 2>&1 \
        || partition_abort "candidate site assets $site for $project/$deployment failed; see $(log_path seed/install-candidate.log)"
      printf 'site %s -> %s/%s/%s\n' "$site" "$project" "$resource" "$deployment" >>"$log"
    elif [ -n "$archive_type" ] && [ -n "$archive_file" ]; then
      run_loader compute-archive "$project" "$kind" "$resource" "$rseq" "$deployment" "$dseq" "$archive_type" "$FIXTURES_DIR/$archive_file" "$out" >>"$log" 2>&1 \
        && run_loader compute-archive-local "$out" "$WRANGLER" "$WRANGLER_CONFIG" "$CANDIDATE_STATE_ABS" >>"$log" 2>&1 \
        || partition_abort "candidate $archive_type archive $archive_file for $project/$deployment failed; see $(log_path seed/install-candidate.log)"
      printf 'archive %s %s -> %s/%s/%s\n' "$archive_type" "$archive_file" "$project" "$resource" "$deployment" >>"$log"
    else
      partition_abort "ab-programs.json entry for $project/$deployment names no program, site or archive"
    fi
    index=$((index + 1))
  done < <(jq -c '.installs[]' <<<"$entries")
}

install_reference_programs() {
  local entries="$1" log="$LOG_DIR/seed/install-reference.log"
  local stage="$TMP_DIR/install-reference" container item index=0 program framework site archive_type archive_file
  local status plan
  : >"$log"
  rm -rf -- "$stage"
  mkdir -p "$stage/items" || partition_abort "cannot create $stage"
  if [ "$(jq '.overlays | length' <<<"$entries")" -gt 0 ]; then
    plan="$stage/overlay-plan.txt"
    jq -r '.overlays[]' <<<"$entries" >"$plan"
    (
      cd "$REPO_ROOT" || exit 1
      PARITY_SIDE=reference \
      PARITY_REFERENCE_URL="$REFERENCE_URL" \
      PARITY_REFERENCE_DIR="$REFERENCE_DIR_ABS" \
      PARITY_REFERENCE_COMMIT="$REFERENCE_COMMIT" \
      PARITY_COMPOSE_PROJECT="$COMPOSE_PROJECT" \
      PARITY_SEED_PLAN="$plan" \
      PARITY_SEED_OVERLAY=1 \
      PARITY_FIXTURES_DIR="$FIXTURES_DIR" \
      PARITY_OPENSSL_KEY_V1="$PARITY_KEY" \
      "$REFERENCE_SEED_COMMAND"
    ) >>"$log" 2>&1 || partition_abort "reference overlay seed failed; see $(log_path seed/install-reference.log)"
  fi
  printf '[' >"$stage/spec.json"
  while IFS= read -r item; do
    [ -n "$item" ] || continue
    if [ "$(jq -r '.reference // empty' <<<"$item")" = "skip" ]; then
      printf 'skip %s: %s\n' "$(jq -r '"\(.project)/\(.resource)/\(.deployment)"' <<<"$item")" "$(jq -r '.reason // "no reason given"' <<<"$item")" >>"$log"
      continue
    fi
    program=$(jq -r '.program // empty' <<<"$item")
    framework=$(jq -r '.framework // empty' <<<"$item")
    site=$(jq -r '.site // empty' <<<"$item")
    archive_type=$(jq -r '.archive.type // empty' <<<"$item")
    archive_file=$(jq -r '.archive.file // empty' <<<"$item")
    mkdir -p "$stage/items/$index"
    if [ -n "$program" ] && [ -n "$framework" ]; then
      case "$framework" in
        *[!a-z0-9-]*) partition_abort "ab-programs.json framework must be a framework key: $framework" ;;
      esac
      cp -a "$FIXTURES_DIR/site-framework/$framework/." "$stage/items/$index/" || partition_abort "missing framework application site-framework/$framework"
      cp "$FIXTURES_DIR/$program.$framework.mjs" "$stage/items/$index/handler.mjs" || partition_abort "missing $framework handler $program.$framework.mjs"
      item=$(jq -c --arg input "items/$index" '{mode: "build", project, kind, resource, deployment, framework, input: $input}' <<<"$item")
    elif [ -n "$program" ]; then
      cp "$FIXTURES_DIR/$program.reference.cjs" "$stage/items/$index/index.js" || partition_abort "missing reference program $program"
      item=$(jq -c --arg input "items/$index" '{mode: "build", project, kind, resource, deployment, input: $input}' <<<"$item")
    elif [ -n "$site" ]; then
      cp -a "$FIXTURES_DIR/$site/." "$stage/items/$index/" || partition_abort "missing site build directory $site"
      item=$(jq -c --arg input "items/$index" '{mode: "build", project, kind, resource, deployment, input: $input}' <<<"$item")
    else
      cp "$FIXTURES_DIR/$archive_file" "$stage/items/$index/" || partition_abort "missing archive $archive_file"
      item=$(jq -c --arg input "items/$index/$(basename "$archive_file")" --arg name "$(basename "$archive_file")" \
        '{mode: "archive", project, kind, resource, deployment, type: .archive.type, input: $input, name: $name}' <<<"$item")
    fi
    [ "$index" -gt 0 ] && printf ',' >>"$stage/spec.json"
    printf '%s' "$item" >>"$stage/spec.json"
    index=$((index + 1))
  done < <(jq -c '.installs[]' <<<"$entries")
  printf ']\n' >>"$stage/spec.json"
  [ "$index" -gt 0 ] || return 0
  container=$(docker ps \
    --filter "label=com.docker.compose.project=$COMPOSE_PROJECT" \
    --filter "label=com.docker.compose.service=appwrite" \
    --format '{{.ID}}' 2>/dev/null | head -1)
  [ -n "$container" ] || partition_abort "no running appwrite container for the reference install"
  docker exec "$container" sh -c 'rm -rf /tmp/parity-install && mkdir -p /tmp/parity-install' >>"$log" 2>&1 \
    && docker cp "$stage/." "$container:/tmp/parity-install/" >>"$log" 2>&1 \
    && docker cp "$INSTALL_REFERENCE_PROGRAM" "$container:/tmp/parity-install-reference.php" >>"$log" 2>&1 \
    || partition_abort "cannot stage the reference install; see $(log_path seed/install-reference.log)"
  docker exec \
    -e PARITY_INSTALL_SPEC=/tmp/parity-install/spec.json \
    -e PARITY_INSTALL_STAGE=/tmp/parity-install \
    "$container" php /tmp/parity-install-reference.php >>"$log" 2>&1
  status=$?
  case "$status" in
    0) ;;
    2) warn "reference install: at least one build failed; see $(log_path seed/install-reference.log)" ;;
    *) partition_abort "reference install exited $status; see $(log_path seed/install-reference.log)" ;;
  esac
}

# Cloudflare fires the Worker's Cron Trigger every minute; `wrangler dev
# --test-scheduled` only fires it when asked, while the reference's scheduler
# containers run on their own clock. For a partition with an ab-programs.json
# manifest marked `"scheduled": true`, the runner asks once after boot and then
# at every minute boundary until the candidate stops.
CANDIDATE_TICKER_PID=""
start_candidate_ticker() {
  [ -n "$PROGRAMS_FILE" ] || return 0
  if [ "$(jq '[ $ARGS.positional[] as $m | .manifests[$m].scheduled // false ] | any' "$PROGRAMS_FILE" --args "$@")" != "true" ]; then
    return 0
  fi
  note "scheduled: firing the candidate Cron Trigger every minute"
  (
    while :; do
      curl -fsS -o /dev/null --max-time 50 "$CANDIDATE_URL/__scheduled?cron=*+*+*+*+*" >>"$LOG_DIR/candidate-scheduled.log" 2>&1 \
        && printf '%s scheduled\n' "$(now_iso)" >>"$LOG_DIR/candidate-scheduled.log"
      sleep $((60 - $(date +%s) % 60))
    done
  ) &
  CANDIDATE_TICKER_PID=$!
}

stop_candidate_ticker() {
  if [ -n "$CANDIDATE_TICKER_PID" ]; then
    kill "$CANDIDATE_TICKER_PID" 2>/dev/null || true
    wait "$CANDIDATE_TICKER_PID" 2>/dev/null || true
    CANDIDATE_TICKER_PID=""
  fi
}

install_programs() {
  local entries
  [ -n "$PROGRAMS_FILE" ] || return 0
  ABORT_STAGE="install-programs"
  entries=$(program_entries "$@") && [ -n "$entries" ] || partition_abort "cannot read $PROGRAMS_FILE"
  if [ "$(jq '(.installs | length) + (.overlays | length)' <<<"$entries")" -eq 0 ]; then
    return 0
  fi
  note "install: $(jq '.installs | length' <<<"$entries") artifact(s), $(jq '.overlays | length' <<<"$entries") overlay(s) from $(basename "$PROGRAMS_FILE")"
  install_candidate_programs "$entries"
  install_reference_programs "$entries"
  note "install: complete"
}

# The reference signs its development-only mock OIDC id-tokens with a key it
# generates on first use (Mock/.../OAuth2/IdToken/Get.php, SigningKey). The
# candidate reads the same role from `_APP_MOCK_OIDC_PRIVATE_JWK`; without it
# the id-token, JWKS and native-audience mock routes answer 404. Generate a
# throwaway RSA key per run, in the private temporary directory, so it never
# reaches argv, the evidence directory or `.dev.vars`.
write_candidate_mock_env() {
  local file="$1"
  (umask 077 && node -e '
const { generateKeyPairSync } = require("node:crypto");
const { privateKey } = generateKeyPairSync("rsa", { modulusLength: 2048 });
process.stdout.write(`_APP_MOCK_OIDC_PRIVATE_JWK=\x27${JSON.stringify(privateKey.export({ format: "jwk" }))}\x27\n`);
' >"$file")
}

# wrangler.toml without its [build] table, with absolute paths, so `wrangler
# dev` serves the bundle already in build/ instead of running worker-build.
# It lives in the output directory; `.dev.vars` is passed with --env-file
# because Wrangler only looks for it next to the configuration file.
write_derived_wrangler_config() {
  local target="$OUT_DIR_ABS/wrangler.prebuilt.toml"
  case "$WORKER_DIR" in
    *'"'*|*'\'*) die "Worker directory contains a quote or a backslash: $WORKER_DIR" ;;
  esac
  awk -v dir="$WORKER_DIR" '
    /^\[/ { skip = ($0 == "[build]") }
    skip { next }
    /^main[[:space:]]*=/ { match($0, /"[^"]*"/); print "main = \"" dir "/" substr($0, RSTART + 1, RLENGTH - 2) "\""; next }
    /^migrations_dir[[:space:]]*=/ { match($0, /"[^"]*"/); print "migrations_dir = \"" dir "/" substr($0, RSTART + 1, RLENGTH - 2) "\""; next }
    { print }
  ' "$WRANGLER_CONFIG" >"$target" || die "cannot write $target"
  if grep -q '^\[build\]' "$target" || ! grep -q "^main = \"$WORKER_DIR/" "$target"; then
    die "cannot derive a prebuilt Wrangler configuration from $WRANGLER_CONFIG"
  fi
  CANDIDATE_DERIVED_CONFIG="$target"
}

# The last value the reference checkout's `.env` assigns to a variable, as
# `docker compose --env-file` reads it (no quotes, no expansion).
reference_dotenv() {
  local file="$REFERENCE_DIR_ABS/.env"
  [ -n "$REFERENCE_DIR_ABS" ] && [ -f "$file" ] || return 0
  sed -n "s/^$1=//p" "$file" | tail -n 1
}

boot_candidate() {
  local -a config_args=()
  local build_note="runs the wrangler.toml [build] command"
  ABORT_STAGE="boot-candidate"
  if [ "$SKIP_CANDIDATE_BUILD" -eq 1 ] || [ "$CANDIDATE_BUILT" -eq 1 ]; then
    [ -n "$CANDIDATE_DERIVED_CONFIG" ] || write_derived_wrangler_config
    config_args=(--config "$CANDIDATE_DERIVED_CONFIG")
    build_note="prebuilt bundle, no [build] step"
  fi
  note "boot: candidate (wrangler dev, port $CANDIDATE_PORT, state $CANDIDATE_STATE_ABS, $build_note)"
  printf '%s boot: wrangler dev (%s)\n' "$(now_iso)" "$build_note" >>"$LOG_DIR/candidate.log"
  local mock_env="$TMP_DIR/candidate-mock.env"
  if ! write_candidate_mock_env "$mock_env"; then
    ABORT_REASON="could not generate the candidate mock OIDC signing key (node is required)"
    write_blocked_report "$ABORT_STAGE" "$ABORT_REASON"
    exit 1
  fi
  # _APP_LIMIT_DATABASE_BATCH mirrors the reference checkout's `.env` (1000): the reference
  # container reads that file, so both sides cap bulk answers and batches alike.
  # The compute allowlists and host limits are mirrored the same way, from the
  # `.env` the reference reads: the runtime and framework catalogues and the
  # specification lists depend on them (Runtimes/XList.php, Frameworks/XList.php,
  # Compute/Base.php getPlanSpecifications()).
  local -a compute_vars=()
  if [ "$CANDIDATE_STORES" -eq 1 ]; then
    compute_vars+=(--var _APP_PROJECT_STORAGE:store --var _APP_STORE_ROUTING_TTL_MS:0)
  fi
  local name value
  for name in _APP_FUNCTIONS_RUNTIMES _APP_SITES_RUNTIMES _APP_COMPUTE_CPUS _APP_COMPUTE_MEMORY; do
    value=$(reference_dotenv "$name")
    [ -n "$value" ] && compute_vars+=(--var "$name:$value")
  done
  (
    cd "$WORKER_DIR" || exit 1
    exec env \
      CI=1 \
      NO_COLOR=1 \
      WRANGLER_SEND_METRICS=false \
      CLOUDFLARE_API_TOKEN= \
      CLOUDFLARE_API_KEY= \
      CLOUDFLARE_EMAIL= \
      CLOUDFLARE_ACCOUNT_ID= \
      CLOUDFLARE_CF_FETCH_PATH="$CANDIDATE_CF_ABS" \
      "$WRANGLER" dev \
      "${config_args[@]}" \
      --local \
      --ip 127.0.0.1 \
      --port "$CANDIDATE_PORT" \
      --persist-to "$CANDIDATE_STATE_ABS" \
      --test-scheduled \
      --show-interactive-dev-session false \
      --env-file "$DEV_VARS" \
      --env-file "$mock_env" \
      --var _APP_ENV:development \
      --var _APP_DOMAIN:"$PARTITION_APP_DOMAIN" \
      --var _APP_CONSOLE_DOMAIN:127.0.0.1 \
      --var _APP_MIGRATION_HOST:localhost \
      --var _APP_DOMAIN_SITES:"$SITES_DOMAIN" \
      --var _APP_CONSOLE_URL:"http://127.0.0.1:$CANDIDATE_PORT" \
      --var _APP_OPTIONS_FORCE_HTTPS:disabled \
      --var _APP_OPTIONS_ABUSE:disabled \
      --var _APP_MAINTENANCE_RETENTION_EXECUTION:"$EXECUTION_RETENTION" \
      --var _APP_LIMIT_DATABASE_BATCH:1000 \
      "${compute_vars[@]}"
  ) >>"$LOG_DIR/candidate.log" 2>&1 &
  CANDIDATE_PID=$!
  if ! wait_for_http "candidate" "$CANDIDATE_URL" "$LOG_DIR/candidate-health.log" "$CANDIDATE_PID"; then
    if ! kill -0 "$CANDIDATE_PID" 2>/dev/null; then
      ABORT_REASON="wrangler dev exited before becoming healthy; see $(log_path candidate.log)"
    else
      ABORT_REASON="candidate did not become healthy at $CANDIDATE_URL/v1/health/version within ${HEALTH_TIMEOUT}s; see $(log_path candidate.log) and $(log_path candidate-health.log)"
    fi
    write_blocked_report "$ABORT_STAGE" "$ABORT_REASON"
    exit 1
  fi
  CANDIDATE_BUILT=1
  note "boot: candidate healthy"
}

# ---------------------------------------------------------------------------
# Campaign
# ---------------------------------------------------------------------------

parity_command_string() {
  local manifest="$1"
  if [ "${#COMPARATOR_FLAGS[@]}" -gt 0 ]; then
    printf '%q parity-http %q %q %q %q' "$BINARY" "$REFERENCE_URL" "$CANDIDATE_URL" "$SCENARIOS_DIR/$manifest" "${COMPARATOR_FLAGS[0]}"
  else
    printf '%q parity-http %q %q %q' "$BINARY" "$REFERENCE_URL" "$CANDIDATE_URL" "$SCENARIOS_DIR/$manifest"
  fi
}

record_manifest() {
  local name="$1"
  local exit_code="$2"
  local started="$3"
  local duration="$4"
  local note_text="$5"
  local stdout="$OUT_DIR_ABS/manifests/$name.jsonl"
  local command
  command=$(parity_command_string "$name")
  local fatal="false"
  local entry

  if [ ! -s "$stdout" ]; then
    fatal="true"
    if [ -z "$note_text" ]; then
      if [ "$exit_code" -eq 124 ]; then
        note_text="comparator timed out after ${MANIFEST_TIMEOUT}s"
      else
        note_text="comparator exited $exit_code without writing a record; see manifests/$name.stderr.log"
      fi
    fi
  fi

  if [ "$fatal" = "false" ]; then
    if ! jq -s -e 'length >= 0' "$stdout" >/dev/null 2>&1; then
      fatal="true"
      note_text="comparator output is not valid JSONL; see manifests/$name.jsonl"
    fi
  fi

  if [ "$fatal" = "true" ]; then
    entry=$(jq -cn \
      --arg name "$name" \
      --arg command "$command" \
      --argjson exit_status "$exit_code" \
      --argjson duration_ms "$duration" \
      --arg started_at "$started" \
      --arg stdout "manifests/$name.jsonl" \
      --arg stderr "manifests/$name.stderr.log" \
      --arg note "$note_text" \
      --arg partition "$PARTITION_ID" \
      '{
        name: $name,
        command: $command,
        exit_status: $exit_status,
        duration_ms: $duration_ms,
        started_at: $started_at,
        stdout: $stdout,
        stderr: $stderr,
        fatal: true,
        note: $note,
        scenarios: 0,
        states: {passed: 0, failed: 0, blocked: 0},
        classifications: {},
        diffs: []
      } + (if $partition == "" then {} else {partition: $partition} end)')
  else
    entry=$(jq -cs \
      --arg name "$name" \
      --arg command "$command" \
      --argjson exit_status "$exit_code" \
      --argjson duration_ms "$duration" \
      --arg started_at "$started" \
      --arg stdout "manifests/$name.jsonl" \
      --arg stderr "manifests/$name.stderr.log" \
      --arg note "$note_text" \
      --arg partition "$PARTITION_ID" \
      '
      def classify($d):
        if ($d | test("^expected HTTP|^concurrent request expected HTTP")) then "status"
        elif ($d | test("header|Location parameter")) then "header"
        elif ($d | test("^duration from")) then "timing"
        elif ($d | test("capture")) then "capture"
        elif ($d | test("body|JSON|normalization")) then "body"
        else "other" end;
      def classes($ds): [ $ds[] | classify(.) ] | unique;
      def primary($ds):
        if ($ds | length) == 0 then "none"
        else first(["status", "header", "timing", "body", "capture", "other"][] as $c
                   | select(classes($ds) | index($c)) | $c) // "other"
        end;
      . as $rows
      | {
          name: $name,
          command: $command,
          exit_status: $exit_status,
          duration_ms: $duration_ms,
          started_at: $started_at,
          stdout: $stdout,
          stderr: $stderr,
          fatal: ($exit_status != 0 and (($rows | length) == 0)),
          note: $note,
          scenarios: ($rows | length),
          states: {
            passed: ([$rows[] | select(.state == "passed")] | length),
            failed: ([$rows[] | select(.state == "failed")] | length),
            blocked: ([$rows[] | select(.state == "blocked")] | length)
          },
          classifications: (reduce ($rows[] | classes(.differences)[]) as $c
                              ({}; .[$c] = ((.[$c] // 0) + 1))),
          diffs: [
            $rows[]
            | select(.state != "passed")
            | {
                id,
                contract_id,
                state,
                reference_status,
                candidate_status,
                classification: (if .state == "blocked" then "blocked" else primary(.differences) end),
                differences
              }
          ]
        } + (if $partition == "" then {} else {partition: $partition} end)' "$stdout")
  fi
  printf '%s\n' "$entry" >>"$OUT_DIR_ABS/manifests.jsonl"
}

# Run the named manifests against the current pair of origins, appending one
# summary per manifest to manifests.jsonl. Sets FAIL_FAST_STOPPED when
# --fail-fast stopped the loop; returns the number of failing manifests.
FAIL_FAST_STOPPED=0
run_manifests() {
  local name command started start_ms end_ms duration exit_code
  local failed_manifests=0
  for name in "$@"; do
    command=$(parity_command_string "$name")
    PARITY_COMMANDS+=("$command")
    started=$(now_iso)
    start_ms=$(now_ms)
    printf 'run     %-48s ... ' "$name"
    if have timeout; then
      timeout "$MANIFEST_TIMEOUT" "$BINARY" parity-http "$REFERENCE_URL" "$CANDIDATE_URL" "$SCENARIOS_DIR/$name" "${COMPARATOR_FLAGS[@]}" \
        >"$OUT_DIR_ABS/manifests/$name.jsonl" 2>"$OUT_DIR_ABS/manifests/$name.stderr.log"
      exit_code=$?
    else
      "$BINARY" parity-http "$REFERENCE_URL" "$CANDIDATE_URL" "$SCENARIOS_DIR/$name" "${COMPARATOR_FLAGS[@]}" \
        >"$OUT_DIR_ABS/manifests/$name.jsonl" 2>"$OUT_DIR_ABS/manifests/$name.stderr.log"
      exit_code=$?
    fi
    end_ms=$(now_ms)
    duration=$((end_ms - start_ms))
    if [ "$exit_code" -eq 0 ]; then
      printf 'passed\n'
    else
      printf 'FAILED (exit %s)\n' "$exit_code"
      failed_manifests=$((failed_manifests + 1))
    fi
    record_manifest "$name" "$exit_code" "$started" "$duration" ""
    if [ "$FAIL_FAST" -eq 1 ] && [ "$exit_code" -ne 0 ]; then
      FAIL_FAST_STOPPED=1
      break
    fi
  done
  return "$failed_manifests"
}

# Record manifests that --fail-fast prevented from running.
record_not_run() {
  local name
  for name in "$@"; do
    record_manifest "$name" 0 "$(now_iso)" 0 "not run: --fail-fast after the previous manifest failed"
  done
}

run_campaign() {
  local name failed=0 ran=0
  local -a remaining=()
  ABORT_STAGE="run-campaign"
  : >"$OUT_DIR_ABS/manifests.jsonl"
  PARITY_COMMANDS=()
  note ""
  note "campaign: ${#SELECTED[@]} manifest(s)"
  run_manifests "${SELECTED[@]}" || failed=$?
  if [ "$FAIL_FAST_STOPPED" -eq 1 ]; then
    ran=$(jq -s 'length' "$OUT_DIR_ABS/manifests.jsonl")
    remaining=("${SELECTED[@]:$ran}")
    record_not_run "${remaining[@]}"
  fi
  return "$failed"
}

# ---------------------------------------------------------------------------
# Partitions
# ---------------------------------------------------------------------------
#
# Manifests assume a freshly seeded state and several write shared fixtures
# without cleaning up. `ab-partitions.json` groups the manifests so that no
# manifest in a group writes what another one in the same group reads or
# writes; each group then runs against its own fresh pair of states:
#
#   candidate  migrated and seeded once into a golden state, copied per group;
#   reference  `reseed`: down -v, up and the reference seed command again;
#              `snapshot`: seeded once, every compose volume copied into a
#              labelled snapshot volume, then restored and fingerprinted
#              before each later group.

selected_contains() {
  local wanted="$1" name
  for name in "${SELECTED[@]}"; do
    [ "$name" = "$wanted" ] && return 0
  done
  return 1
}

validate_partitions() {
  local error_file="$TMP_DIR/partitions.err" first name count listed
  if [ -z "$PARTITIONS_FILE" ]; then
    return 0
  fi
  if [ ! -f "$PARTITIONS_FILE" ]; then
    add_missing "partition file not found: $PARTITIONS_FILE"
    return 0
  fi
  if ! jq -e '
      .schema == "fullboard.ab-partitions/1"
      and (.partitions | type == "array" and length > 0)
      and all(.partitions[]; (.id | type == "string" and test("^[A-Za-z0-9_-]+$"))
                             and (.manifests | type == "array" and all(.[]; type == "string")))
      and ([.partitions[].id] | length == (unique | length))
    ' "$PARTITIONS_FILE" >/dev/null 2>&1; then
    add_missing "partition file is not a fullboard.ab-partitions/1 document with unique ids: $PARTITIONS_FILE"
    return 0
  fi
  for name in "${SELECTED[@]}"; do
    count=$(jq --arg n "$name" '[.partitions[].manifests[] | select(. == $n)] | length' "$PARTITIONS_FILE")
    if [ "$count" -eq 0 ]; then
      add_missing "partition file does not place selected manifest $name in any partition"
    elif [ "$count" -gt 1 ]; then
      add_missing "partition file places $name in $count partitions"
    fi
  done
  # A here-string, not `printf | grep -q`: under pipefail, grep leaving at the
  # first match can SIGPIPE printf and report a registered manifest as missing.
  local registered
  registered=$(printf '%s\n' "${MANIFESTS[@]}")
  while IFS= read -r listed; do
    if ! grep -Fxq -- "$listed" <<<"$registered"; then
      add_missing "partition file names an unregistered manifest: $listed"
    fi
  done < <(jq -r '.partitions[].manifests[]' "$PARTITIONS_FILE")
  if ! have node; then
    add_missing "node is required to verify the partition file ($PARTITIONS_SCRIPT --verify)"
    return 0
  fi
  if node "$PARTITIONS_SCRIPT" --verify "$PARTITIONS_FILE" >/dev/null 2>"$error_file"; then
    finding ok "partitions: $(jq '.partitions | length' "$PARTITIONS_FILE") group(s), no conflicting manifests share a group ($PARTITIONS_FILE)"
  else
    first=$(grep -m1 '^error:' "$error_file" | sed 's/^error: //')
    add_missing "partition file groups conflicting manifests or is invalid: ${first:-see $PARTITIONS_SCRIPT --verify $PARTITIONS_FILE}"
  fi
  if grep -q '^stale:' "$error_file" 2>/dev/null; then
    add_warn "partition file was generated from other manifests or fixtures; regenerate with node $PARTITIONS_SCRIPT"
  fi
  if [ "$REFERENCE_RESET" = "snapshot" ] && [ "${COMPOSE[0]:-}" != "docker" ]; then
    add_missing "--reference-reset snapshot needs the docker compose plugin (compose config --format json)"
  fi
}

# Groups of the partition file restricted to the selected manifests, in file
# order; a group left empty by --only is dropped.
load_partitions() {
  local id members name
  local -a kept=()
  PARTITION_IDS=()
  PARTITION_MEMBERS=()
  while IFS=$'\t' read -r id members; do
    kept=()
    for name in $members; do
      if selected_contains "$name"; then
        kept+=("$name")
      fi
    done
    if [ "${#kept[@]}" -gt 0 ]; then
      PARTITION_IDS+=("$id")
      PARTITION_MEMBERS+=("${kept[*]}")
    fi
  done < <(jq -r '.partitions[] | [.id, (.manifests | join(" "))] | @tsv' "$PARTITIONS_FILE")
}

# Volumes the reference stack mounts, as Compose resolves their names. This
# includes volumes with a pinned name (appwrite-builds) that carry no project
# prefix.
reference_volumes() {
  compose_cmd config --format json 2>/dev/null | jq -r '.volumes // {} | to_entries[] | .value.name // empty' | sort -u
}

snapshot_name() {
  printf '%s-abparity-snapshot--%s' "$COMPOSE_PROJECT" "$1"
}

helper() {
  # helper <script> <volume-spec>...
  local script="$1"
  shift
  local -a mounts=()
  local spec
  for spec in "$@"; do
    mounts+=(-v "$spec")
  done
  docker run --rm --network none --user 0:0 --entrypoint sh "${mounts[@]}" "$REFERENCE_HELPER_IMAGE" -c "$script"
}

# Content fingerprint of a volume: every path with its type, mode and owner
# (symlinks with their target), then every regular file's SHA-256.
volume_digest() {
  helper '
    cd /v || exit 1
    {
      find . -mindepth 1 -print0 | sort -z | xargs -0 -r stat -c "%N|%F|%a|%u|%g"
      find . -mindepth 1 -type f -print0 | sort -z | xargs -0 -r sha256sum
    } | sha256sum | cut -d" " -f1
  ' "$1:/v:ro"
}

stop_reference_keep_volumes() {
  # Remove containers and their anonymous volumes; named volumes stay. The
  # snapshot needs a clean shutdown (60 s); before a restore the volumes are
  # overwritten anyway, so a short grace period is enough.
  local grace="$1"
  printf '%s stop: compose stop --timeout %s, rm -v, down\n' "$(now_iso)" "$grace" >>"$LOG_DIR/reference.log"
  compose_cmd stop --timeout "$grace" >>"$LOG_DIR/reference.log" 2>&1 \
    && compose_cmd rm --force -v >>"$LOG_DIR/reference.log" 2>&1 \
    && compose_cmd down --remove-orphans >>"$LOG_DIR/reference.log" 2>&1
}

partition_abort() {
  ABORT_REASON="$1"
  write_blocked_report "$ABORT_STAGE" "$ABORT_REASON"
  exit 1
}

snapshot_reference() {
  local volume snapshot digest
  local -a volumes=()
  ABORT_STAGE="snapshot-reference"
  note "snapshot: stop the seeded reference and copy its volumes"
  REFERENCE_HELPER_IMAGE=$(compose_cmd config --format json 2>/dev/null | jq -r '.services.appwrite.image // empty')
  [ -n "$REFERENCE_HELPER_IMAGE" ] || partition_abort "cannot resolve the appwrite image for the volume helper"
  stop_reference_keep_volumes 60 || partition_abort "cannot stop the reference before the snapshot; see $(log_path reference.log)"
  mapfile -t volumes < <(reference_volumes)
  [ "${#volumes[@]}" -gt 0 ] || partition_abort "compose declares no volume to snapshot"
  remove_snapshot_volumes
  SNAPSHOT_TAKEN=1
  SNAPSHOT_VOLUMES=()
  : >"$OUT_DIR_ABS/reference-snapshot.txt"
  for volume in "${volumes[@]}"; do
    if ! docker volume inspect "$volume" >/dev/null 2>&1; then
      # Declared but never created by this stack (an unused profile).
      printf '%s absent\n' "$volume" >>"$OUT_DIR_ABS/reference-snapshot.txt"
      continue
    fi
    snapshot=$(snapshot_name "$volume")
    docker volume create --label "fullboard.ab-parity.snapshot=$COMPOSE_PROJECT" "$snapshot" >/dev/null \
      || partition_abort "cannot create snapshot volume $snapshot"
    helper 'cp -a /from/. /to/' "$volume:/from:ro" "$snapshot:/to" >>"$LOG_DIR/reference.log" 2>&1 \
      || partition_abort "cannot copy volume $volume into $snapshot"
    digest=$(volume_digest "$snapshot") && [ -n "$digest" ] \
      || partition_abort "cannot fingerprint snapshot volume $snapshot"
    SNAPSHOT_DIGESTS[$volume]="$digest"
    SNAPSHOT_VOLUMES+=("$volume")
    printf '%s %s\n' "$volume" "$digest" >>"$OUT_DIR_ABS/reference-snapshot.txt"
  done
  verify_reference_volumes
}

restore_reference() {
  local volume
  ABORT_STAGE="restore-reference"
  note "reset: restore the reference volumes from the snapshot"
  stop_reference_keep_volumes 10 || partition_abort "cannot stop the reference; see $(log_path reference.log)"
  printf '%s restore: copy %s volume(s) back from the snapshot\n' "$(now_iso)" "${#SNAPSHOT_VOLUMES[@]}" >>"$LOG_DIR/reference.log"
  if [ "$(reference_volumes)" != "$(awk '{ print $1 }' "$OUT_DIR_ABS/reference-snapshot.txt" | sort -u)" ]; then
    partition_abort "the reference declares other volumes than the snapshot holds"
  fi
  # A declared volume that was absent at snapshot time and exists now was
  # created by the previous partition: remove it so it starts empty again.
  while IFS= read -r volume; do
    docker volume rm -f "$volume" >>"$LOG_DIR/reference.log" 2>&1 || partition_abort "cannot remove volume $volume created after the snapshot"
  done < <(awk '$2 == "absent" { print $1 }' "$OUT_DIR_ABS/reference-snapshot.txt")
  for volume in "${SNAPSHOT_VOLUMES[@]}"; do
    docker volume inspect "$volume" >/dev/null 2>&1 || partition_abort "reference volume $volume disappeared"
    helper 'find /v -mindepth 1 -delete && cp -a /s/. /v/' "$volume:/v" "$(snapshot_name "$volume"):/s:ro" >>"$LOG_DIR/reference.log" 2>&1 \
      || partition_abort "cannot restore volume $volume"
  done
  verify_reference_volumes
}

# Every snapshotted volume must hold exactly the snapshot again: same tree,
# modes, owners and file contents. A mismatch stops the run fail-closed.
verify_reference_volumes() {
  local volume digest log="$LOG_DIR/reference-restore.log"
  printf '%s verify: fingerprint %s volume(s)\n' "$(now_iso)" "${#SNAPSHOT_VOLUMES[@]}" >>"$log"
  for volume in "${SNAPSHOT_VOLUMES[@]}"; do
    digest=$(volume_digest "$volume") || partition_abort "cannot fingerprint volume $volume"
    if [ "$digest" != "${SNAPSHOT_DIGESTS[$volume]}" ]; then
      printf '%s %s MISMATCH (snapshot %s)\n' "$volume" "$digest" "${SNAPSHOT_DIGESTS[$volume]}" >>"$log"
      partition_abort "volume $volume does not match its snapshot after restore; see $(log_path reference-restore.log)"
    fi
    printf '%s %s verified\n' "$volume" "$digest" >>"$log"
  done
  note "reset: ${#SNAPSHOT_VOLUMES[@]} reference volume(s) match the snapshot"
}

prepare_partition_candidate() {
  local golden="$1"
  local state="$LOG_DIR/candidate-state"
  ABORT_STAGE="candidate-state"
  rm -rf -- "$state"
  mkdir -p "$state" && cp -a "$golden/." "$state/" || partition_abort "cannot copy the seeded candidate state into $state"
  CANDIDATE_STATE_ABS="$state"
}

# --candidate-stores: queue every seeded project (not the console) for a move
# into its ProjectStore before the candidate boots, then fire the Worker's Cron
# until every move is done. A move that fails aborts the partition.
queue_candidate_stores() {
  run_wrangler d1 execute "$CANDIDATE_DATABASE" --local --persist-to "$CANDIDATE_STATE_ABS" --config "$WRANGLER_CONFIG" \
    --command "INSERT INTO platform_store_migrations (project_id) SELECT id FROM platform_projects WHERE id <> 'console' AND storage = 'd1'" \
    >>"$LOG_DIR/candidate-stores.log" 2>&1 \
    || partition_abort "queueing the store moves failed; see $(log_path candidate-stores.log)"
}

move_candidate_stores() {
  local attempt open failed
  for attempt in $(seq 1 600); do
    curl -fsS -o /dev/null --max-time 120 "$CANDIDATE_URL/__scheduled?cron=*+*+*+*+*" >>"$LOG_DIR/candidate-stores.log" 2>&1 || true
    open=$(run_wrangler d1 execute "$CANDIDATE_DATABASE" --local --persist-to "$CANDIDATE_STATE_ABS" --config "$WRANGLER_CONFIG" --json \
      --command "SELECT count(*) AS n FROM platform_store_migrations WHERE state NOT IN ('done', 'failed')" 2>>"$LOG_DIR/candidate-stores.log" | jq -r '.[0].results[0].n' 2>/dev/null)
    [ "$open" = "0" ] && break
  done
  failed=$(run_wrangler d1 execute "$CANDIDATE_DATABASE" --local --persist-to "$CANDIDATE_STATE_ABS" --config "$WRANGLER_CONFIG" --json \
    --command "SELECT count(*) AS n FROM platform_store_migrations WHERE state <> 'done'" 2>>"$LOG_DIR/candidate-stores.log" | jq -r '.[0].results[0].n' 2>/dev/null)
  [ "$failed" = "0" ] || partition_abort "$failed project move(s) into stores did not finish; see $(log_path candidate-stores.log)"
  note "stores: every seeded candidate project moved into its ProjectStore"
}

run_partitioned() {
  local index id golden failed=0 status count total domain
  local reference_start reference_end candidate_end manifests_end
  local -a group=() later=()
  ABORT_STAGE="partition-setup"
  : >"$OUT_DIR_ABS/manifests.jsonl"
  : >"$OUT_DIR_ABS/partitions.jsonl"
  PARITY_COMMANDS=()
  total="${#PARTITION_IDS[@]}"
  note "partitions: $total group(s) from $PARTITIONS_FILE (reference reset: $REFERENCE_RESET)"

  # The candidate is migrated and seeded once; every group gets a copy.
  LOG_DIR="$OUT_DIR_ABS"
  reset_candidate_state
  apply_candidate_migrations
  seed_candidate
  golden="$CANDIDATE_STATE_ABS"

  for index in "${!PARTITION_IDS[@]}"; do
    id="${PARTITION_IDS[$index]}"
    read -r -a group <<<"${PARTITION_MEMBERS[$index]}"
    PARTITION_ID="$id"
    LOG_DIR="$OUT_DIR_ABS/partitions/$id"
    mkdir -p "$LOG_DIR/seed" || die "cannot create $LOG_DIR"
    note ""
    note "partition $id ($((index + 1))/$total): ${#group[@]} manifest(s)"

    reference_start=$(now_ms)
    # The seed and the snapshot always run with the default host; only the
    # boot that serves the partition uses the partition's own.
    PARTITION_APP_DOMAIN="$DEFAULT_APP_DOMAIN"
    domain=$(partition_app_domain "${group[@]}") \
      || { ABORT_STAGE="partition-setup"; partition_abort "the manifests of partition $id declare different _APP_DOMAIN values in $(basename "$PROGRAMS_FILE")"; }
    [ "$domain" = "$DEFAULT_APP_DOMAIN" ] || note "environment: _APP_DOMAIN=$domain on both sides"
    if [ "$index" -eq 0 ]; then
      [ "$REFERENCE_RESET" = "snapshot" ] || PARTITION_APP_DOMAIN="$domain"
      boot_reference
      seed_reference
      if [ "$REFERENCE_RESET" = "snapshot" ]; then
        snapshot_reference
        ABORT_STAGE="boot-reference"
        PARTITION_APP_DOMAIN="$domain"
        boot_reference
      fi
    elif [ "$REFERENCE_RESET" = "snapshot" ]; then
      restore_reference
      ABORT_STAGE="boot-reference"
      PARTITION_APP_DOMAIN="$domain"
      boot_reference
    else
      ABORT_STAGE="reset-reference"
      note "reset: reference down -v, up, reseed"
      compose_cmd down -v --remove-orphans >>"$LOG_DIR/reference.log" 2>&1 \
        || partition_abort "docker compose down -v failed; see $(log_path reference.log)"
      PARTITION_APP_DOMAIN="$domain"
      boot_reference
      seed_reference
    fi
    reference_end=$(now_ms)

    prepare_partition_candidate "$golden"
    install_programs "${group[@]}"
    [ "$CANDIDATE_STORES" -eq 1 ] && queue_candidate_stores
    boot_candidate
    [ "$CANDIDATE_STORES" -eq 1 ] && move_candidate_stores
    candidate_end=$(now_ms)

    ABORT_STAGE="run-campaign"
    count=$(jq -s 'length' "$OUT_DIR_ABS/manifests.jsonl")
    status=0
    start_candidate_ticker "${group[@]}"
    run_manifests "${group[@]}" || status=$?
    stop_candidate_ticker
    failed=$((failed + status))
    manifests_end=$(now_ms)
    stop_candidate
    CANDIDATE_PID=""

    jq -cn \
      --arg id "$id" \
      --arg reset "$([ "$index" -eq 0 ] && printf 'initial' || printf '%s' "$REFERENCE_RESET")" \
      --argjson reference_ms "$((reference_end - reference_start))" \
      --argjson candidate_ms "$((candidate_end - reference_end))" \
      --argjson manifests_ms "$((manifests_end - candidate_end))" \
      --arg candidate_state "${CANDIDATE_STATE_ABS#"$OUT_DIR_ABS"/}" \
      --arg logs "partitions/$id" \
      --arg app_domain "$PARTITION_APP_DOMAIN" \
      '{id: $id, manifests: $ARGS.positional, reference: $reset, reference_ms: $reference_ms,
        candidate_ms: $candidate_ms, manifests_ms: $manifests_ms, candidate_state: $candidate_state, logs: $logs,
        app_domain: $app_domain}' \
      --args "${group[@]}" >>"$OUT_DIR_ABS/partitions.jsonl"

    if [ "$FAIL_FAST_STOPPED" -eq 1 ]; then
      count=$(( $(jq -s 'length' "$OUT_DIR_ABS/manifests.jsonl") - count ))
      later=("${group[@]:$count}")
      local rest
      for rest in "${PARTITION_MEMBERS[@]:$((index + 1))}"; do
        read -r -a group <<<"$rest"
        later+=("${group[@]}")
      done
      record_not_run "${later[@]}"
      break
    fi
  done
  PARTITION_ID=""
  LOG_DIR="$OUT_DIR_ABS"
  CANDIDATE_STATE_ABS="$golden"
  CANDIDATE_EVER_BOOTED=1
  return "$failed"
}

# ---------------------------------------------------------------------------
# Report
# ---------------------------------------------------------------------------

report_metadata_args() {
  local candidate_booted=0
  local seeded=1
  if [ -n "$CANDIDATE_PID" ] || [ "$CANDIDATE_EVER_BOOTED" -eq 1 ]; then
    candidate_booted=1
  fi
  if [ "$SKIP_SEED" -eq 1 ]; then
    seeded=0
  fi
  REPORT_ARGS=(
    --arg generated_at "${FINISHED_AT:-$(now_iso)}"
    --arg started_at "$STARTED_AT"
    --arg reference_url "$REFERENCE_URL"
    --arg reference_commit "$REFERENCE_COMMIT"
    --arg reference_dir "$REFERENCE_DIR_ABS"
    --arg compose_project "$COMPOSE_PROJECT"
    --arg compose_file "$COMPOSE_FILE_ABS"
    --arg compose_profile "$COMPOSE_PROFILE"
    --argjson reference_booted "$REFERENCE_BOOTED"
    --arg candidate_url "$CANDIDATE_URL"
    --arg candidate_state "$CANDIDATE_STATE_ABS"
    --argjson candidate_booted "$candidate_booted"
    --arg wrangler "$WRANGLER_VERSION"
    --arg seed_plan "seed-plan.txt"
    --arg seed_sha "${SEED_PLAN_SHA:-unavailable}"
    --argjson seed_entries "${#SEED_ENTRIES[@]}"
    --argjson seeded "$seeded"
    --arg seed_command "$REFERENCE_SEED_COMMAND"
    --arg migration_binary "$BINARY"
    --argjson health_timeout "$HEALTH_TIMEOUT"
    --argjson manifest_timeout "$MANIFEST_TIMEOUT"
    --argjson partitioned "$([ -n "$PARTITIONS_FILE" ] && printf 1 || printf 0)"
    --arg partitions_file "$PARTITIONS_FILE"
    --arg partitions_sha "${PARTITIONS_SHA:-unavailable}"
    --arg reference_reset "$REFERENCE_RESET"
    --slurpfile partition_groups "$(existing_or_empty "$OUT_DIR_ABS/partitions.jsonl")"
    --slurpfile completed "$(existing_or_empty "$OUT_DIR_ABS/manifests.jsonl")"
  )
}

existing_or_empty() {
  if [ -n "$OUT_DIR_ABS" ] && [ -f "$1" ]; then
    printf '%s' "$1"
  else
    : >"$TMP_DIR/empty.jsonl"
    printf '%s' "$TMP_DIR/empty.jsonl"
  fi
}

write_report() {
  local status="$1"
  local result="$OUT_DIR_ABS/report.json"
  local markdown="$OUT_DIR_ABS/report.md"
  local totals
  FINISHED_AT="$(now_iso)"
  report_metadata_args

  jq -s "${REPORT_ARGS[@]}" \
    --arg status "$status" \
    '
    {
      schema: "fullboard.ab-parity/1",
      generated_at: $generated_at,
      started_at: $started_at,
      status: $status,
      executed: true,
      reference: {
        url: $reference_url,
        commit: $reference_commit,
        checkout: $reference_dir,
        compose_project: $compose_project,
        compose_file: $compose_file,
        compose_profile: $compose_profile,
        booted: ($reference_booted == 1)
      },
      candidate: {
        url: $candidate_url,
        state: $candidate_state,
        booted: ($candidate_booted == 1),
        wrangler: $wrangler
      },
      seed: {
        executed: ($seeded == 1),
        plan: $seed_plan,
        plan_sha256: $seed_sha,
        entries: $seed_entries,
        reference_command: $seed_command
      },
      execution: {
        migration_binary: $migration_binary,
        health_timeout_seconds: $health_timeout,
        manifest_timeout_seconds: $manifest_timeout
      },
      partitions: (if $partitioned == 1 then {
        file: $partitions_file,
        sha256: $partitions_sha,
        reference_reset: $reference_reset,
        groups: $partition_groups
      } else null end),
      manifests: .,
      totals: {
        manifests: length,
        scenarios: (map(.scenarios) | add // 0),
        passed: (map(.states.passed) | add // 0),
        failed: (map(.states.failed) | add // 0),
        blocked: (map(.states.blocked) | add // 0),
        fatal_manifests: (map(select(.fatal)) | length),
        classifications: (reduce (.[] | .classifications | to_entries[]) as $e
                           ({}; .[$e.key] = ((.[$e.key] // 0) + $e.value)))
      }
    }' "$OUT_DIR_ABS/manifests.jsonl" >"$result" || {
    ABORT_REASON="jq could not assemble report.json"
    write_blocked_report "report" "$ABORT_REASON"
    exit 1
  }

  totals=$(jq -r '.totals | "\(.manifests) manifest(s), \(.scenarios) scenario(s), \(.passed) passed, \(.failed) failed, \(.blocked) blocked"' "$result")
  {
    printf '# A/B parity campaign report\n\n'
    printf '**Status: %s.** %s\n\n' "$(printf '%s' "$status" | tr '[:lower:]' '[:upper:]')" "$totals"
    printf -- '- Generated: %s\n' "$FINISHED_AT"
    printf -- '- Reference: `%s` at `%s` (%s, profile %s, compose project %s)\n' "$REFERENCE_URL" "$REFERENCE_COMMIT" "$COMPOSE_FILE_ABS" "$COMPOSE_PROFILE" "$COMPOSE_PROJECT"
    printf -- '- Candidate: `%s` (state `%s`)\n' "$CANDIDATE_URL" "$CANDIDATE_STATE_ABS"
    printf -- '- Seed plan: `seed-plan.txt` (%s entries, SHA-256 `%s`)\n' "${#SEED_ENTRIES[@]}" "${SEED_PLAN_SHA:-unavailable}"
    printf -- '- Comparator: `%s parity-http` from `%s`\n' "$BINARY" "$MIGRATION_DIR"
    if [ -n "$PARTITIONS_FILE" ]; then
      printf -- '- Partitions: `%s` (SHA-256 `%s`), %s group(s), reference reset `%s`\n' "$PARTITIONS_FILE" "${PARTITIONS_SHA:-unavailable}" "$(jq '.partitions.groups | length' "$result")" "$REFERENCE_RESET"
    fi
    printf '\n## Method\n\n'
    printf 'Each registered HTTP manifest was executed once with the frozen reference as the first origin and the candidate as the second. `parity-http` compares both responses to the manifest expectations, the selected headers, the JSON bodies after documented normalization, and the timing assertions. A non-zero comparator exit or a non-passing scenario makes the campaign fail; no manifest is skipped except under `--fail-fast`.\n\n'
    if [ -n "$PARTITIONS_FILE" ]; then
      printf 'The manifests ran in the groups of the partition file. Each group started from a fresh state on both sides: the candidate from a copy of one migrated and seeded D1 state, the reference from %s. No manifest in a group writes a resource another manifest of the same group reads or writes (`ab-partitions.mjs --verify`).\n\n' \
        "$([ "$REFERENCE_RESET" = "snapshot" ] && printf 'a restore of its seeded volumes, verified against the snapshot fingerprint' || printf 'down -v, up and the same seed plan')"
      printf '## Partitions\n\n'
      printf '| Partition | Manifests | Reference | Reference s | Candidate s | Manifests s |\n'
      printf '|---|---|---|---:|---:|---:|\n'
      jq -r '
        .partitions.groups[]
        | "| \(.id) | \(.manifests | join(", ")) | \(.reference) | \(.reference_ms / 1000 | floor) | \(.candidate_ms / 1000 | floor) | \(.manifests_ms / 1000 | floor) |"
      ' "$result"
      printf '\n'
    fi
    printf '## Results\n\n'
    printf '| Manifest | Scenarios | Passed | Failed | Blocked | Classes | Exit |\n'
    printf '|---|---:|---:|---:|---:|---|---:|\n'
    jq -r '
      def esc: tostring | gsub("\\|"; "\\|") | gsub("\n"; " ");
      .manifests[]
      | "| \(.name | esc) | \(.scenarios) | \(.states.passed) | \(.states.failed) | \(.states.blocked) | \(.classifications | to_entries | map("\(.key)=\(.value)") | join(", ")) | \(.exit_status) |"
    ' "$result" >>"$markdown"
    printf '\n## Differences\n\n'
    if [ "$(jq -r '[.manifests[].diffs[]] | length' "$result")" -eq 0 ]; then
      printf 'No scenario diverged.\n'
    else
      printf 'Class: `status` (HTTP status/expected status), `header` (named/required/pattern/Location header), `body` (JSON, bytes or SHA-256), `timing` (duration assertion), `capture` (response capture), `blocked` (request or capture unavailable), `other` (unclassified).\n\n'
      printf '| Manifest | Scenario | Contract | State | Ref | Cand | Class | Differences |\n'
      printf '|---|---|---|---|---:|---:|---|---|\n'
      jq -r '
        def esc: tostring | gsub("\\|"; "\\|") | gsub("\n"; " ");
        .manifests[] as $m
        | $m.diffs[]
        | "| \($m.name | esc) | \(.id | esc) | \(.contract_id | esc) | \(.state) | \(.reference_status) | \(.candidate_status) | \(.classification) | \(.differences | join("; ") | esc) |"
      ' "$result" >>"$markdown"
    fi
    printf '\n## Exact comparator commands\n\n'
    printf '```sh\n'
    jq -r '.manifests[].command' "$result" >>"$markdown"
    printf '```\n\n'
    printf '## Evidence layout\n\n'
    printf -- '- `report.json`: machine-readable report (this file).\n'
    printf -- '- `report.md`: this report.\n'
    printf -- '- `seed-plan.txt`: the exact plan given to both sides.\n'
    printf -- '- `manifests.jsonl`: one summary object per manifest.\n'
    printf -- '- `manifests/<name>.jsonl`: raw comparator records.\n'
    printf -- '- `manifests/<name>.stderr.log`: comparator diagnostics.\n'
    printf -- '- `reference.log`, `reference-health.log`, `candidate.log`, `candidate-health.log`.\n'
    printf -- '- `seed/candidate.log`, `seed/candidate-commands.txt`, `seed/reference.log`.\n'
    if [ -n "$PARTITIONS_FILE" ]; then
      printf -- '- `partitions.jsonl`: one object per group with its timings.\n'
      printf -- '- `partitions/<id>/`: that group'"'"'s reference, candidate, health and seed logs and its candidate state.\n'
      if [ "$REFERENCE_RESET" = "snapshot" ]; then
        printf -- '- `reference-snapshot.txt` and `partitions/<id>/reference-restore.log`: volume fingerprints at snapshot time and after every restore.\n'
      fi
    fi
    printf '\n## Limits\n\n'
    printf 'A passing report means the two local systems agreed on every registered scenario under this seed plan and these environment variables. It does not prove remote-provider delivery, Cloudflare network behaviour, untested profiles, or parity for manifests outside the HTTP registry. See `docs/ab-parity.md`.\n'
  } >"$markdown"
  REPORT_WRITTEN=1
  CAMPAIGN_STATUS="$status"
}

write_blocked_report() {
  local stage="$1"
  local reason="$2"
  local result="$OUT_DIR_ABS/report.json"
  local markdown="$OUT_DIR_ABS/report.md"
  if [ -z "$OUT_DIR_ABS" ] || [ ! -d "$OUT_DIR_ABS" ]; then
    return 0
  fi
  if ! have jq; then
    printf 'A/B parity campaign blocked before a report could be written.\n\nStage: %s\nReason: %s\n' "$stage" "$reason" >"$markdown"
    REPORT_WRITTEN=1
    return 0
  fi
  FINISHED_AT="$(now_iso)"
  report_metadata_args
  jq -n "${REPORT_ARGS[@]}" \
    --arg status "blocked" \
    --arg stage "$stage" \
    --arg reason "$reason" \
    '{
      schema: "fullboard.ab-parity/1",
      generated_at: $generated_at,
      started_at: $started_at,
      status: $status,
      executed: false,
      stage: $stage,
      reason: $reason,
      reference: {
        url: $reference_url,
        commit: $reference_commit,
        checkout: $reference_dir,
        compose_project: $compose_project,
        compose_file: $compose_file,
        compose_profile: $compose_profile,
        booted: ($reference_booted == 1)
      },
      candidate: {
        url: $candidate_url,
        state: $candidate_state,
        booted: ($candidate_booted == 1),
        wrangler: $wrangler
      },
      seed: {
        executed: ($seeded == 1),
        plan: $seed_plan,
        plan_sha256: $seed_sha,
        entries: $seed_entries,
        reference_command: $seed_command
      },
      partitions: (if $partitioned == 1 then {
        file: $partitions_file,
        sha256: $partitions_sha,
        reference_reset: $reference_reset,
        groups: $partition_groups
      } else null end),
      manifests: $completed,
      totals: {
        manifests: ($completed | length),
        scenarios: ($completed | map(.scenarios) | add // 0),
        passed: ($completed | map(.states.passed) | add // 0),
        failed: ($completed | map(.states.failed) | add // 0),
        blocked: ($completed | map(.states.blocked) | add // 0),
        fatal_manifests: ($completed | map(select(.fatal)) | length),
        classifications: (reduce ($completed[] | .classifications | to_entries[]) as $e
                           ({}; .[$e.key] = ((.[$e.key] // 0) + $e.value)))
      }
    }' >"$result" 2>/dev/null || {
    printf 'A/B parity campaign blocked.\n\nStage: %s\nReason: %s\n' "$stage" "$reason" >"$markdown"
    REPORT_WRITTEN=1
    return 0
  }
  {
    printf '# A/B parity campaign report\n\n'
    printf '**Status: BLOCKED.** The campaign did not produce a comparison.\n\n'
    printf -- '- Stage: `%s`\n' "$stage"
    printf -- '- Reason: %s\n' "$reason"
    printf -- '- Generated: %s\n' "$FINISHED_AT"
    printf -- '- Reference: `%s` at `%s`\n' "$REFERENCE_URL" "$REFERENCE_COMMIT"
    printf -- '- Candidate: `%s`\n' "$CANDIDATE_URL"
    printf '\nThe run stopped fail-closed. Nothing that this script started is left running unless `--keep-reference` or `--keep-candidate` was passed.\n'
  } >"$markdown"
  REPORT_WRITTEN=1
  CAMPAIGN_STATUS="blocked"
}

# ---------------------------------------------------------------------------
# Dry run
# ---------------------------------------------------------------------------

print_compose_boot_command() {
  local files=""
  local file
  for file in "${COMPOSE_FILES[@]}"; do
    [ "$file" = "-f" ] && continue
    files="$files -f $file"
  done
  files="$files -f ${OUT_DIR:-<output-dir>}/compose.client-address.yml"
  printf '# compose.client-address.yml is derived from `compose config`: traefik on the host\n'
  printf '# network, each entrypoint on 127.0.0.1:<published port> (see the usage header).\n'
  if [ -n "$PROGRAMS_FILE" ] && [ "$(jq '[.manifests[] | .environment._APP_DOMAIN // empty] | length' "$PROGRAMS_FILE" 2>/dev/null)" != "0" ]; then
    files="$files -f ${OUT_DIR:-<output-dir>}/compose.runtime-api.yml"
    printf '# compose.runtime-api.yml puts the appwrite service on the runtimes network under\n'
    printf '# each ab-programs.json _APP_DOMAIN; a partition that declares one boots with it.\n'
  fi
  printf 'cd %s && \\\n' "$REFERENCE_DIR_ABS"
  printf '  _APP_HTTP_PORT=%s _APP_HTTPS_PORT=%s _APP_DOMAIN=127.0.0.1 \\\n' "$REFERENCE_PORT" "$((REFERENCE_PORT + 1))"
  printf '  _APP_MQTT_PORT=%s _APP_MQTT_WSS_PORT=%s \\\n' "$REFERENCE_MQTT_PORT" "$REFERENCE_MQTT_WSS_PORT"
  printf '  _APP_CONSOLE_DOMAIN=127.0.0.1 _APP_CONSOLE_URL=%s/console \\\n' "$REFERENCE_URL"
  printf '  _APP_OPTIONS_FORCE_HTTPS=disabled _APP_OPTIONS_ROUTER_FORCE_HTTPS=disabled \\\n'
  printf '  _APP_ENV=%s _APP_DOMAIN_SITES=%s _APP_DOCUMENTSDB=enabled _APP_VECTORSDB=enabled _APP_EDITION=self-hosted \\\n' "$REFERENCE_ENV" "$SITES_DOMAIN"
  printf '  _APP_OPENSSL_KEY_V1="$FULLBOARD_PARITY_OPENSSL_KEY" _APP_OPENSSL_KEY_CURRENT=1 \\\n'
  printf '  %s --project-name %s --env-file %s/.env%s' "$COMPOSE_DISPLAY" "$COMPOSE_PROJECT" "$REFERENCE_DIR_ABS" "$files"
  if [ "$COMPOSE_PROFILE" = "separate" ]; then
    printf ' --profile separate'
  fi
  printf ' up -d --remove-orphans\n'
}

print_parity_command() {
  if [ "${#COMPARATOR_FLAGS[@]}" -gt 0 ]; then
    printf '%s parity-http %s %s %s %s\n' "$BINARY" "$1" "$2" "$SCENARIOS_DIR/$3" "${COMPARATOR_FLAGS[0]}"
  else
    printf '%s parity-http %s %s %s\n' "$BINARY" "$1" "$2" "$SCENARIOS_DIR/$3"
  fi
}

print_partition_plan() {
  local reference_display="$1" candidate_display="$2" out_display="$3"
  local index id name
  local -a group=()
  printf '\n# --- 7. partitions: %s (reference reset: %s) ---\n' "$PARTITIONS_FILE" "$REFERENCE_RESET"
  printf '# Steps 4 (candidate migrations and seed) run once into %s/candidate-state;\n' "$out_display"
  printf '# steps 3 and 5 run for the first group; step 6 and the comparisons run per group.\n'
  if [ ! -f "$PARTITIONS_FILE" ] || ! jq -e '.partitions | type == "array"' "$PARTITIONS_FILE" >/dev/null 2>&1; then
    printf '# partition file not readable: %s (run --check)\n' "$PARTITIONS_FILE"
    return 0
  fi
  load_partitions
  printf 'node %s --verify %s\n' "$PARTITIONS_SCRIPT" "$PARTITIONS_FILE"
  for index in "${!PARTITION_IDS[@]}"; do
    id="${PARTITION_IDS[$index]}"
    read -r -a group <<<"${PARTITION_MEMBERS[$index]}"
    printf '\n# partition %s: %d manifest(s)\n' "$id" "${#group[@]}"
    if [ "$index" -eq 0 ]; then
      printf '#   reference: boot (step 3) and seed (step 5)\n'
      if [ "$REFERENCE_RESET" = "snapshot" ]; then
        printf '%s --project-name %s stop --timeout 60 && ... rm --force -v && ... down --remove-orphans\n' "$COMPOSE_DISPLAY" "$COMPOSE_PROJECT"
        printf '# for every volume in `compose config --format json`.volumes: docker volume create %s, cp -a, fingerprint\n' "$(snapshot_name '<volume>')"
        printf '#   reference: boot again on the snapshotted volumes\n'
      fi
    elif [ "$REFERENCE_RESET" = "snapshot" ]; then
      printf '%s --project-name %s stop --timeout 10 && ... rm --force -v && ... down --remove-orphans\n' "$COMPOSE_DISPLAY" "$COMPOSE_PROJECT"
      printf '# for every snapshotted volume: find /v -mindepth 1 -delete && cp -a /snapshot/. /v/, then verify its fingerprint\n'
      printf '#   reference: boot (step 3)\n'
    else
      printf 'cd %s && %s --project-name %s down -v --remove-orphans\n' "$REFERENCE_DIR_ABS" "$COMPOSE_DISPLAY" "$COMPOSE_PROJECT"
      printf '#   reference: boot (step 3) and seed (step 5)\n'
    fi
    printf 'cp -a %s/candidate-state/. %s/partitions/%s/candidate-state/\n' "$out_display" "$out_display" "$id"
    printf '#   candidate: wrangler dev (step 6) with --persist-to %s/partitions/%s/candidate-state%s\n' "$out_display" "$id" \
      "$([ "$SKIP_CANDIDATE_BUILD" -eq 1 ] || [ "$index" -gt 0 ] && printf ' --config %s/wrangler.prebuilt.toml --env-file %s' "$out_display" "$DEV_VARS")"
    for name in "${group[@]}"; do
      print_parity_command "$reference_display" "$candidate_display" "$name"
    done
    printf 'kill %%CANDIDATE_PID\n'
  done
}

print_plan() {
  local name entry index=0
  local plan_display="${SEED_PLAN:-<generated: fixtures/*-projects.jsonl except project-oauth2-projects.jsonl>}"
  local out_display="${OUT_DIR:-<output-dir>}"
  local reference_display="$REFERENCE_URL"
  local candidate_display="$CANDIDATE_URL"
  if [ "$COMPARE_ONLY" -eq 0 ]; then
    set_reference_urls
    reference_display="$REFERENCE_URL"
    candidate_display="http://127.0.0.1:$CANDIDATE_PORT"
  fi
  printf '# A/B parity dry run — nothing is executed, created or checked\n'
  printf '# mode: %s\n' "$([ "$COMPARE_ONLY" -eq 1 ] && printf compare-only || printf managed)"
  printf '# reference: %s\n' "$reference_display"
  printf '# candidate: %s\n' "$candidate_display"
  printf '# output: %s\n' "$out_display"
  if [ "$COMPARE_ONLY" -eq 1 ]; then
    printf '# seed plan: <not used: compare-only compares pre-seeded systems>\n'
  else
    printf '# seed plan: %s\n' "$plan_display"
  fi
  printf '# registered HTTP manifests: %d\n' "${#MANIFESTS[@]}"
  printf '\n# --- 1. preflight (the real run refuses to continue on any missing item) ---\n'
  printf '%s --check' "$0"
  [ "$COMPARE_ONLY" -eq 1 ] && printf ' --reference-url %s --candidate-url %s' "$REFERENCE_URL" "$CANDIDATE_URL"
  printf '\n'
  printf '\n# --- 2. output directory and shared seed plan ---\n'
  printf 'mkdir -p %s/manifests %s/seed\n' "$out_display" "$out_display"
  if [ "$COMPARE_ONLY" -eq 1 ]; then
    printf '# compare-only: no seed plan is written or applied\n'
  elif [ -n "$SEED_PLAN" ]; then
    printf 'cp %s %s/seed-plan.txt\n' "$SEED_PLAN" "$out_display"
  else
    printf '%s --out %s   # generates the default project plan into seed-plan.txt\n' "$0" "$out_display"
  fi
  if [ "$COMPARE_ONLY" -eq 1 ]; then
    printf '\n# --- 3. health check both existing systems (no boot, no seed) ---\n'
    printf 'curl -fsS %s/v1/health/version\n' "$reference_display"
    printf 'curl -fsS %s/v1/health/db\n' "$reference_display"
    printf 'curl -fsS %s/v1/health/version\n' "$candidate_display"
    printf 'curl -fsS %s/v1/health/db\n' "$candidate_display"
  else
    printf '\n# --- 3. boot the PHP reference ---\n'
    print_compose_boot_command
    printf 'curl -fsS %s/v1/health/version   # poll until 200, then /v1/health/db\n' "$reference_display"
    printf '\n# --- 4. candidate D1 migrations and shared-fixture seed ---\n'
    printf 'cd %s && %s d1 migrations apply %s --local --persist-to %s/candidate-state --config %s\n' \
      "$WORKER_DIR" "$WRANGLER" "${CANDIDATE_DATABASE:-fullboard-platform-local}" "$out_display" "$WRANGLER_CONFIG"
    while IFS= read -r entry; do
      case "$entry" in
        ''|'#'*) continue ;;
      esac
      printf 'cd %s && _APP_OPENSSL_KEY_V1="$FULLBOARD_PARITY_OPENSSL_KEY" _APP_OPENSSL_KEY_CURRENT=1 %s %s < %s/%s > %s/seed/candidate-%d.sql\n' \
        "$MIGRATION_DIR" "$BINARY" "${entry%%:*}" "$FIXTURES_DIR" "${entry#*:}" "$out_display" "$index"
      printf 'cd %s && %s d1 execute %s --local --persist-to %s/candidate-state --config %s --file %s/seed/candidate-%d.sql\n' \
        "$WORKER_DIR" "$WRANGLER" "${CANDIDATE_DATABASE:-fullboard-platform-local}" "$out_display" "$WRANGLER_CONFIG" "$out_display" "$index"
      if [ "${entry%%:*}" = "storage-sql" ]; then
        printf 'cd %s && _APP_OPENSSL_KEY_V1="$FULLBOARD_PARITY_OPENSSL_KEY" _APP_OPENSSL_KEY_CURRENT=1 %s storage-objects < %s/%s   # then, per object: %s r2 object put <bucket>/<object_key> --file <path> --content-type <mime_type> --local --persist-to %s/candidate-state, read back and SHA-256 checked\n' \
          "$MIGRATION_DIR" "$BINARY" "$FIXTURES_DIR" "${entry#*:}" "$WRANGLER" "$out_display"
      fi
      index=$((index + 1))
    done < <(if [ -n "$SEED_PLAN" ] && [ -f "$SEED_PLAN" ]; then cat "$SEED_PLAN"; else generate_default_seed_plan /dev/stdout; fi)
    printf '\n# --- 5. seed the reference with the same plan ---\n'
    printf 'PARITY_SIDE=reference PARITY_REFERENCE_URL=%s PARITY_SEED_PLAN=%s/seed-plan.txt \\\n' "$reference_display" "$out_display"
    printf '  PARITY_FIXTURES_DIR=%s PARITY_OPENSSL_KEY_V1="$FULLBOARD_PARITY_OPENSSL_KEY" \\\n' "$FIXTURES_DIR"
    printf '  %s\n' "${REFERENCE_SEED_COMMAND:-<reference-seed-command>}"
    printf '\n# --- 6. boot the local Worker ---\n'
    printf '# candidate-cf.json: request.cf without client geolocation (see the usage header)\n'
    printf '# <tmp>/candidate-mock.env holds a fresh _APP_MOCK_OIDC_PRIVATE_JWK generated per run\n'
    printf 'cd %s && CLOUDFLARE_CF_FETCH_PATH=%s/candidate-cf.json %s dev --local --ip 127.0.0.1 --port %s --persist-to %s/candidate-state \\\n' \
      "$WORKER_DIR" "$out_display" "$WRANGLER" "$CANDIDATE_PORT" "$out_display"
    printf '  --test-scheduled --show-interactive-dev-session false \\\n'
    printf '  --env-file %s --env-file <tmp>/candidate-mock.env \\\n' "$DEV_VARS"
    printf '  --var _APP_ENV:development \\\n'
    printf '  --var _APP_DOMAIN:127.0.0.1 --var _APP_CONSOLE_DOMAIN:127.0.0.1 --var _APP_MIGRATION_HOST:localhost \\\n'
    printf '  --var _APP_DOMAIN_SITES:%s \\\n' "$SITES_DOMAIN"
    printf '  --var _APP_CONSOLE_URL:%s --var _APP_OPTIONS_FORCE_HTTPS:disabled --var _APP_OPTIONS_ABUSE:disabled \\\n' "$candidate_display"
    printf '  --var _APP_LIMIT_DATABASE_BATCH:1000'
    local dotenv_name dotenv_value
    for dotenv_name in _APP_FUNCTIONS_RUNTIMES _APP_SITES_RUNTIMES _APP_COMPUTE_CPUS _APP_COMPUTE_MEMORY; do
      dotenv_value=$(reference_dotenv "$dotenv_name")
      [ -n "$dotenv_value" ] && printf ' --var %s:%s' "$dotenv_name" "$dotenv_value"
    done
    printf '   # compute values mirrored from the reference .env\n'
    printf 'curl -fsS %s/v1/health/version   # poll until 200\n' "$candidate_display"
  fi
  if [ -n "$PARTITIONS_FILE" ]; then
    print_partition_plan "$reference_display" "$candidate_display" "$out_display"
  else
    printf '\n# --- 7. parity-http for every selected manifest ---\n'
    for name in "${SELECTED[@]}"; do
      print_parity_command "$reference_display" "$candidate_display" "$name"
    done
  fi
  printf '\n# --- 8. write %s/report.json and %s/report.md ---\n' "$out_display" "$out_display"
  printf '# --- 9. teardown ---\n'
  if [ "$COMPARE_ONLY" -eq 1 ]; then
    printf '# compare-only: no process started by this script is stopped\n'
  else
    printf 'kill %%CANDIDATE_PID   # SIGTERM, then SIGKILL after 15s\n'
    printf 'cd %s && %s --project-name %s down -v --remove-orphans\n' "$REFERENCE_DIR_ABS" "$COMPOSE_DISPLAY" "$COMPOSE_PROJECT"
  fi
}

# ---------------------------------------------------------------------------
# Argument parsing
# ---------------------------------------------------------------------------

while [ "$#" -gt 0 ]; do
  case "$1" in
    --check)
      MODE="check"
      shift
      ;;
    --dry-run)
      MODE="dry-run"
      shift
      ;;
    --list)
      MODE="list"
      shift
      ;;
    --out)
      [ "$#" -ge 2 ] || die "--out needs a value"
      OUT_DIR="$2"
      shift 2
      ;;
    --out=*)
      OUT_DIR="${1#--out=}"
      [ -n "$OUT_DIR" ] || die "--out needs a non-empty value"
      shift
      ;;
    --reference-dir)
      [ "$#" -ge 2 ] || die "--reference-dir needs a value"
      REFERENCE_DIR="$2"
      shift 2
      ;;
    --reference-dir=*)
      REFERENCE_DIR="${1#--reference-dir=}"
      shift
      ;;
    --compose-file)
      [ "$#" -ge 2 ] || die "--compose-file needs a value"
      COMPOSE_FILE="$2"
      shift 2
      ;;
    --compose-file=*)
      COMPOSE_FILE="${1#--compose-file=}"
      shift
      ;;
    --compose-profile)
      [ "$#" -ge 2 ] || die "--compose-profile needs a value"
      COMPOSE_PROFILE="$2"
      shift 2
      ;;
    --compose-profile=*)
      COMPOSE_PROFILE="${1#--compose-profile=}"
      shift
      ;;
    --reference-env)
      [ "$#" -ge 2 ] || die "--reference-env needs a value"
      REFERENCE_ENV="$2"
      shift 2
      ;;
    --reference-env=*)
      REFERENCE_ENV="${1#--reference-env=}"
      shift
      ;;
    --compose-project)
      [ "$#" -ge 2 ] || die "--compose-project needs a value"
      COMPOSE_PROJECT="$2"
      shift 2
      ;;
    --compose-project=*)
      COMPOSE_PROJECT="${1#--compose-project=}"
      shift
      ;;
    --reference-port)
      [ "$#" -ge 2 ] || die "--reference-port needs a value"
      REFERENCE_PORT="$2"
      shift 2
      ;;
    --reference-port=*)
      REFERENCE_PORT="${1#--reference-port=}"
      shift
      ;;
    --candidate-port)
      [ "$#" -ge 2 ] || die "--candidate-port needs a value"
      CANDIDATE_PORT="$2"
      shift 2
      ;;
    --candidate-port=*)
      CANDIDATE_PORT="${1#--candidate-port=}"
      shift
      ;;
    --reference-url)
      [ "$#" -ge 2 ] || die "--reference-url needs a value"
      REFERENCE_URL="$2"
      shift 2
      ;;
    --reference-url=*)
      REFERENCE_URL="${1#--reference-url=}"
      shift
      ;;
    --candidate-url)
      [ "$#" -ge 2 ] || die "--candidate-url needs a value"
      CANDIDATE_URL="$2"
      shift 2
      ;;
    --candidate-url=*)
      CANDIDATE_URL="${1#--candidate-url=}"
      shift
      ;;
    --seed-plan)
      [ "$#" -ge 2 ] || die "--seed-plan needs a value"
      SEED_PLAN="$2"
      shift 2
      ;;
    --seed-plan=*)
      SEED_PLAN="${1#--seed-plan=}"
      shift
      ;;
    --reference-seed-command)
      [ "$#" -ge 2 ] || die "--reference-seed-command needs a value"
      REFERENCE_SEED_COMMAND="$2"
      shift 2
      ;;
    --reference-seed-command=*)
      REFERENCE_SEED_COMMAND="${1#--reference-seed-command=}"
      shift
      ;;
    --skip-seed)
      SKIP_SEED=1
      shift
      ;;
    --candidate-state)
      [ "$#" -ge 2 ] || die "--candidate-state needs a value"
      CANDIDATE_STATE="$2"
      shift 2
      ;;
    --candidate-state=*)
      CANDIDATE_STATE="${1#--candidate-state=}"
      shift
      ;;
    --candidate-stores)
      CANDIDATE_STORES=1
      shift
      ;;
    --only)
      [ "$#" -ge 2 ] || die "--only needs a value"
      ONLY_RAW+=("$2")
      shift 2
      ;;
    --only=*)
      ONLY_RAW+=("${1#--only=}")
      shift
      ;;
    --programs)
      [ "$#" -ge 2 ] || die "--programs needs a value"
      PROGRAMS_FILE="$2"
      shift 2
      ;;
    --no-programs)
      PROGRAMS_FILE=""
      shift
      ;;
    --partitions)
      [ "$#" -ge 2 ] || die "--partitions needs a value"
      PARTITIONS_FILE="$2"
      shift 2
      ;;
    --partitions=*)
      PARTITIONS_FILE="${1#--partitions=}"
      [ -n "$PARTITIONS_FILE" ] || die "--partitions needs a non-empty value"
      shift
      ;;
    --reference-reset)
      [ "$#" -ge 2 ] || die "--reference-reset needs a value"
      REFERENCE_RESET="$2"
      REFERENCE_RESET_SET=1
      shift 2
      ;;
    --reference-reset=*)
      REFERENCE_RESET="${1#--reference-reset=}"
      REFERENCE_RESET_SET=1
      shift
      ;;
    --skip-candidate-build)
      SKIP_CANDIDATE_BUILD=1
      shift
      ;;
    --fail-fast)
      FAIL_FAST=1
      shift
      ;;
    --manifest-timeout)
      [ "$#" -ge 2 ] || die "--manifest-timeout needs a value"
      MANIFEST_TIMEOUT="$2"
      shift 2
      ;;
    --manifest-timeout=*)
      MANIFEST_TIMEOUT="${1#--manifest-timeout=}"
      shift
      ;;
    --health-timeout)
      [ "$#" -ge 2 ] || die "--health-timeout needs a value"
      HEALTH_TIMEOUT="$2"
      shift 2
      ;;
    --health-timeout=*)
      HEALTH_TIMEOUT="${1#--health-timeout=}"
      shift
      ;;
    --force)
      FORCE=1
      shift
      ;;
    --keep-reference)
      KEEP_REFERENCE=1
      shift
      ;;
    --keep-candidate)
      KEEP_CANDIDATE=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    --)
      shift
      break
      ;;
    --*)
      die "unknown option: $1"
      ;;
    *)
      die "unexpected argument: $1"
      ;;
  esac
done

[ "$#" -eq 0 ] || die "unexpected argument: $1"

case "$MODE" in
  check|dry-run|list|run) ;;
  *) die "internal error: unknown mode" ;;
esac

[[ "$REFERENCE_PORT" =~ ^[0-9]+$ ]] || die "--reference-port must be numeric"
[[ "$CANDIDATE_PORT" =~ ^[0-9]+$ ]] || die "--candidate-port must be numeric"
[[ "$REFERENCE_MQTT_PORT" =~ ^[0-9]+$ ]] || die "FULLBOARD_PARITY_MQTT_PORT must be numeric"
[[ "$REFERENCE_MQTT_WSS_PORT" =~ ^[0-9]+$ ]] || die "FULLBOARD_PARITY_MQTT_WSS_PORT must be numeric"
[[ "$HEALTH_TIMEOUT" =~ ^[0-9]+$ ]] || die "--health-timeout must be numeric"
[[ "$MANIFEST_TIMEOUT" =~ ^[0-9]+$ ]] || die "--manifest-timeout must be numeric"
[ "$REFERENCE_PORT" -ge 1 ] && [ "$REFERENCE_PORT" -le 65534 ] || die "--reference-port must be between 1 and 65534"
[ "$CANDIDATE_PORT" -ge 1 ] && [ "$CANDIDATE_PORT" -le 65535 ] || die "--candidate-port must be between 1 and 65535"
[ "$REFERENCE_MQTT_PORT" -ge 1 ] && [ "$REFERENCE_MQTT_PORT" -le 65535 ] || die "FULLBOARD_PARITY_MQTT_PORT must be between 1 and 65535"
[ "$REFERENCE_MQTT_WSS_PORT" -ge 1 ] && [ "$REFERENCE_MQTT_WSS_PORT" -le 65535 ] || die "FULLBOARD_PARITY_MQTT_WSS_PORT must be between 1 and 65535"
[ "$REFERENCE_PORT" -ne "$CANDIDATE_PORT" ] || die "reference and candidate ports must differ"
case "$COMPOSE_PROFILE" in
  separate|default) ;;
  *) die "--compose-profile must be separate or default" ;;
esac
case "$REFERENCE_ENV" in
  development|production) ;;
  *) die "--reference-env must be development or production" ;;
esac
case "$REFERENCE_RESET" in
  reseed|snapshot) ;;
  *) die "--reference-reset must be reseed or snapshot" ;;
esac
if [ "${REFERENCE_RESET_SET:-0}" -eq 1 ] && [ -z "$PARTITIONS_FILE" ]; then
  die "--reference-reset only applies to a partitioned run (--partitions FILE)"
fi

COMPARATOR_FLAGS=()
if [ "$REFERENCE_ENV" = "development" ]; then
  COMPARATOR_FLAGS=(--normalize-dev-errors)
fi

if [ -n "$REFERENCE_URL" ] || [ -n "$CANDIDATE_URL" ]; then
  if [ -z "$REFERENCE_URL" ] || [ -z "$CANDIDATE_URL" ]; then
    die "pass both --reference-url and --candidate-url for compare-only, or neither for managed mode"
  fi
  COMPARE_ONLY=1
fi
if [ "$COMPARE_ONLY" -eq 1 ] && [ "$SKIP_SEED" -eq 1 ]; then
  die "--skip-seed is only meaningful in managed mode (compare-only never seeds)"
fi
if [ "$COMPARE_ONLY" -eq 1 ] && [ -n "$PARTITIONS_FILE" ]; then
  die "--partitions needs managed mode: compare-only cannot give each group a fresh state"
fi
if [ "$COMPARE_ONLY" -eq 1 ] && [ "$SKIP_CANDIDATE_BUILD" -eq 1 ]; then
  die "--skip-candidate-build is only meaningful in managed mode"
fi
if [ -n "$PARTITIONS_FILE" ]; then
  resolved=$(find_existing_path "$PARTITIONS_FILE")
  [ -n "$resolved" ] || die "partition file not found: $PARTITIONS_FILE"
  PARTITIONS_FILE="$resolved"
fi
if [ -z "$OUT_DIR" ] && [ "$MODE" = "run" ]; then
  die "--out is required to run the campaign"
fi
if [ -n "$OUT_DIR" ]; then
  if [ -e "$OUT_DIR" ] && [ ! -d "$OUT_DIR" ]; then
    die "output path exists and is not a directory: $OUT_DIR"
  fi
  if [ -d "$OUT_DIR" ] && [ -n "$(ls -A "$OUT_DIR" 2>/dev/null)" ] && [ "$FORCE" -eq 0 ] && [ "$MODE" = "run" ]; then
    die "output directory is not empty: $OUT_DIR (pass --force to add evidence to it)"
  fi
fi
if [ -n "$SEED_PLAN" ]; then
  resolved=$(find_existing_path "$SEED_PLAN")
  [ -n "$resolved" ] || die "seed plan not found: $SEED_PLAN"
  SEED_PLAN="$resolved"
fi
if [ -n "$CANDIDATE_STATE" ]; then
  case "$CANDIDATE_STATE" in
    /*) ;;
    *) CANDIDATE_STATE="$PWD/$CANDIDATE_STATE" ;;
  esac
fi

REFERENCE_COMMIT="$(parse_reference_commit)"
CANDIDATE_DATABASE="$(parse_candidate_database)"
if [ "$COMPARE_ONLY" -eq 0 ]; then
  set_reference_urls
fi
if ! inventory_manifests; then
  die "cannot read the HTTP manifest registry from $PARITY_HTTP_SOURCE"
fi
resolve_only

if [ "${#SELECTED[@]}" -eq 0 ]; then
  die "no manifest selected"
fi

case "$MODE" in
  list)
    print_manifests
    exit 0
    ;;
  dry-run)
    if [ "$COMPARE_ONLY" -eq 0 ]; then
      set_reference_urls
      if [ -z "$REFERENCE_DIR_ABS" ]; then
        case "$REFERENCE_DIR" in
          /*) REFERENCE_DIR_ABS="$REFERENCE_DIR" ;;
          *) REFERENCE_DIR_ABS="$PWD/$REFERENCE_DIR" ;;
        esac
      fi
      build_compose_arrays || true
    fi
    print_plan
    exit 0
    ;;
  check)
    if preflight; then
      exit 0
    fi
    exit 2
    ;;
  run)
    ;;
esac

# ---------------------------------------------------------------------------
# Run
# ---------------------------------------------------------------------------

mkdir -p "$OUT_DIR" 2>/dev/null || die "cannot create output directory: $OUT_DIR"
OUT_DIR_ABS="$(cd "$OUT_DIR" && pwd -P)"
STARTED_AT="$(now_iso)"

ABORT_STAGE="preflight"
if ! preflight; then
  ABORT_REASON="preflight failed; see the missing prerequisites printed above"
  write_blocked_report "$ABORT_STAGE" "$ABORT_REASON"
  exit 2
fi
mkdir -p "$OUT_DIR_ABS/manifests" "$OUT_DIR_ABS/seed" || die "cannot create output subdirectories: $OUT_DIR_ABS"

if [ -z "$CANDIDATE_STATE" ]; then
  CANDIDATE_STATE="$OUT_DIR_ABS/candidate-state"
fi
CANDIDATE_STATE_ABS="$CANDIDATE_STATE"

if [ "$COMPARE_ONLY" -eq 0 ]; then
  if [ -z "$REFERENCE_DIR_ABS" ]; then
    die "reference checkout was not resolved"
  fi
  if ! build_compose_arrays; then
    die "cannot build the compose command"
  fi
  if ! write_client_address_overlay "$OUT_DIR_ABS/compose.client-address.yml"; then
    ABORT_REASON="cannot write the client-address compose overlay"
    write_blocked_report "preflight" "$ABORT_REASON"
    exit 2
  fi
  if [ -n "$PROGRAMS_FILE" ] && ! jq -e '[.manifests[] | (.environment // {}) | to_entries[] | (.key == "_APP_DOMAIN" and (.value | type == "string" and test("^[a-z0-9]([a-z0-9.-]*[a-z0-9])?$")))] | all' "$PROGRAMS_FILE" >/dev/null; then
    die "$PROGRAMS_FILE: an environment may only set _APP_DOMAIN to a lower-case host name"
  fi
  if ! write_runtime_api_overlay "$OUT_DIR_ABS/compose.runtime-api.yml"; then
    ABORT_REASON="cannot write the runtime API compose overlay"
    write_blocked_report "preflight" "$ABORT_REASON"
    exit 2
  fi
  write_candidate_cf "$OUT_DIR_ABS/candidate-cf.json" || die "cannot write $OUT_DIR_ABS/candidate-cf.json"
fi

if [ "$SKIP_SEED" -eq 1 ]; then
  {
    printf '# --skip-seed: both sides must start from the same empty state.\n'
  } >"$OUT_DIR_ABS/seed-plan.txt"
  SEED_ENTRIES=()
else
  if [ -n "$SEED_PLAN" ]; then
    cp "$SEED_PLAN" "$OUT_DIR_ABS/seed-plan.txt"
  else
    generate_default_seed_plan "$OUT_DIR_ABS/seed-plan.txt"
  fi
  load_seed_entries "$OUT_DIR_ABS/seed-plan.txt"
fi
SEED_PLAN_SHA="$(sha256_file "$OUT_DIR_ABS/seed-plan.txt")"

LOG_DIR="$OUT_DIR_ABS"
if [ -n "$PARTITIONS_FILE" ]; then
  PARTITIONS_SHA="$(sha256_file "$PARTITIONS_FILE")"
  cp "$PARTITIONS_FILE" "$OUT_DIR_ABS/partitions.json"
  load_partitions
  [ "${#PARTITION_IDS[@]}" -gt 0 ] || die "no partition holds a selected manifest"
fi

if [ -n "$PARTITIONS_FILE" ]; then
  : # Boot, seed and comparisons run per group in run_partitioned.
elif [ "$COMPARE_ONLY" -eq 0 ]; then
  boot_reference
  reset_candidate_state
  apply_candidate_migrations
  seed_candidate
  seed_reference
  boot_candidate
else
  note "compare-only: using existing reference $REFERENCE_URL and candidate $CANDIDATE_URL"
  if ! curl -fsS --max-time 5 "$REFERENCE_URL/v1/health/version" >/dev/null 2>&1; then
    ABORT_REASON="reference is not healthy at $REFERENCE_URL/v1/health/version"
    write_blocked_report "health" "$ABORT_REASON"
    exit 1
  fi
  if ! curl -fsS --max-time 5 "$CANDIDATE_URL/v1/health/version" >/dev/null 2>&1; then
    ABORT_REASON="candidate is not healthy at $CANDIDATE_URL/v1/health/version"
    write_blocked_report "health" "$ABORT_REASON"
    exit 1
  fi
fi

if [ -n "$PARTITIONS_FILE" ]; then
  if ! run_partitioned; then
    CAMPAIGN_RESULT="failed"
  else
    CAMPAIGN_RESULT="passed"
  fi
elif ! run_campaign; then
  CAMPAIGN_RESULT="failed"
else
  CAMPAIGN_RESULT="passed"
fi
if ! jq -s -e 'length > 0 and all(.[]; .fatal == false and .states.failed == 0 and .states.blocked == 0 and .scenarios > 0)' "$OUT_DIR_ABS/manifests.jsonl" >/dev/null 2>&1; then
  CAMPAIGN_RESULT="failed"
fi

if [ "$CAMPAIGN_RESULT" = "passed" ]; then
  write_report "passed"
else
  write_report "failed"
fi

SUMMARY_TOTALS=$(jq -r '.totals | "\(.manifests) manifest(s), \(.scenarios) scenario(s), \(.passed) passed, \(.failed) failed, \(.blocked) blocked"' "$OUT_DIR_ABS/report.json")
note ""
note "A/B parity: $CAMPAIGN_STATUS"
note "$SUMMARY_TOTALS"
note "report: $OUT_DIR_ABS/report.md"
note "json:   $OUT_DIR_ABS/report.json"
if [ "$CAMPAIGN_STATUS" = "passed" ]; then
  exit 0
fi
exit 1