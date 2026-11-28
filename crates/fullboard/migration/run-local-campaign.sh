#!/usr/bin/env bash
#
# Local campaign runner for the Rust/Cloudflare migration proofs.
#
# The runner discovers the proof artifacts under
# crates/fullboard/migration/fixtures, gives each automated proof a fresh D1/R2
# state, applies the Worker migrations with the Wrangler pinned in
# crates/fullboard/worker/package-lock.json, runs the proof, and records the
# exact command, exit status, stdout and stderr.
#
# It never builds Rust or the Worker bundle, never starts the PHP reference,
# and never contacts Cloudflare: Wrangler always runs with --local and every
# proof binds Miniflare on 127.0.0.1 with an ephemeral port.
#
# Usage:
#   crates/fullboard/migration/run-local-campaign.sh <worker-bundle-dir> <work-dir> [options]
#   crates/fullboard/migration/run-local-campaign.sh --dry-run [options]
#   crates/fullboard/migration/run-local-campaign.sh --list
#
# Options:
#   --only <name>[,<name>...]  Run only these proofs (repeatable). A name is the
#                              fixture filename (`health-proof.mjs`) or, when
#                              unique, its stem (`health-proof`).
#   --dry-run                  Print the planned proof/scenario inventory, every
#                              prerequisite, the expected labelled-check count
#                              from scenarios/campaign.json, and the exact
#                              commands. No state is created and no proof runs.
#                              This is the supported dry-run mode.
#   --list                     Alias of --dry-run, kept for compatibility.
#   --keep-going               Continue after a failing proof. Without it the
#                              campaign stops at the first failure.
#   -h, --help                 Print this help.
#
# Prerequisites are not fatal: a proof whose Worker bundle, migration binary or
# pinned Wrangler is missing is recorded as `skipped` with the reason in
# summary.jsonl/summary.md, and the rest of the campaign still runs.
#
# Environment:
#   FULLBOARD_MIGRATION_BIN    Path to fullboard-migration. Defaults to
#                              <repo>/target/debug/fullboard-migration.
#
# Exit status: 0 when every executed proof passed (manual and skipped proofs do
# not fail the campaign), 1 when a proof failed, 2 for usage errors.

set -uo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "$SCRIPT_DIR/../../.." && pwd)"
MIGRATION_DIR="$REPO_ROOT/crates/fullboard/migration"
FIXTURES_DIR="$MIGRATION_DIR/fixtures"
SCENARIOS_DIR="$MIGRATION_DIR/scenarios"
PARITY_HTTP_SOURCE="$MIGRATION_DIR/src/parity_http.rs"
PARITY_REALTIME_SOURCE="$MIGRATION_DIR/src/parity_realtime.rs"
WORKER_DIR="$REPO_ROOT/crates/fullboard/worker"
WRANGLER="$WORKER_DIR/node_modules/.bin/wrangler"
WRANGLER_CONFIG="$WORKER_DIR/wrangler.toml"
MIGRATIONS_DIR="$WORKER_DIR/migrations"
BINARY="${FULLBOARD_MIGRATION_BIN:-$REPO_ROOT/target/debug/fullboard-migration}"
DATABASE="fullboard-platform-local"
CAMPAIGN_INDEX="$SCENARIOS_DIR/campaign.json"

BUNDLE=""
WORK_DIR=""
LIST=0
DRY_RUN=0
KEEP_GOING=0
BUNDLE_OK=0
BINARY_OK=0
WRANGLER_OK=0
BUNDLE_REASON=""
BINARY_REASON=""
WRANGLER_REASON=""

declare -A KIND=()
declare -A MODE=()
declare -A STATE_SPEC=()
declare -A NEEDS_BUNDLE=()
declare -A NEEDS_BINARY=()
declare -A NEEDS_WRANGLER=()
 declare -A NEEDS_WORKER_BUILD=()
declare -A REASON=()
declare -A DOCS=()
declare -A SEEDS=()
declare -A HEADER_ONLY=()
declare -A STEM=()
declare -A ALIAS=()
declare -A STEM_COUNTS=()
declare -a ORDER=()

declare -a ARGV=()
declare -a FAILED_NAMES=()
declare -a ONLY_RAW=()
declare -a ONLY=()
declare -A STATUS_COUNT=([passed]=0 [failed]=0 [manual]=0 [skipped]=0)
ABORT_NAME=""
WRANGLER_VERSION=""
ROWS_FILE=""
COMMANDS_FILE=""

usage() {
  sed -n '2,44p' "$0" | sed 's/^# \{0,1\}//'
}

die() {
  printf 'error: %s\n' "$*" >&2
  exit 2
}

warn() {
  printf 'warning: %s\n' "$*" >&2
}

# ---------------------------------------------------------------------------
# Inventory
# ---------------------------------------------------------------------------

# Automated proofs, in campaign order. The canonical proof name is the fixture
# filename; these entries are the stems used to discover and classify the
# automated files. A proof is automated only when its header documents a
# command that needs nothing more than the Worker bundle, a fresh state and
# (for some) the migration binary.
AUTO_MJS=(
  abuse-proof
  abuse-writes-proof
  account-access-proof
  account-auth-proof
  account-router-proof
  compute-execution-proof
  compute-models-proof
  access-proof
  account-flow-proof
  alerts-proof
  auth-secrets-proof
  avatars-proof
  backup-restore-proof
  catalog-schema-proof
  cleanup-indexes-proof
  compute-deployment-index-proof
  compute-runtime-proof
  console-admin-proof
  console-admin-access-proof
  console-key-proof
  cors-proof
  database-aggregate-vector-proof
  database-bulk-concurrency-proof
  database-decode-proof
  database-import-merge-proof
  database-pagination-proof
  database-query-operators-proof
  database-relation-integrity-proof
  database-relation-join-proof
  database-relationship-shape-proof
  database-relationship-writes-proof
  database-transaction-lifecycle-proof
  database-write-semantics-proof
  database-reference-alignment-proof
  embeddings-proof
  fuzz-http
  graphql-proof
  health-proof
  http-core-proof
  impersonation-proof
  importers-proof
  jobs-events-proof
  jwt-jwks-proof
  media-objects-proof
  messaging-delivery-hardening-proof
  messaging-dispatch-proof
  messaging-message-model-proof
  messaging-providers-proof
  messaging-target-sequence-proof
  migrations-api-proof
  migrations-replay-proof
  mock-routes-proof
  new-services-smoke
  notifications-producer-proof
  notifications-usage-proof
  object-keys-proof
  operations-proof
  origin-proof
  outbox-autoincrement-proof
  passkey-device-proof
  permissions-proof
  presences-mqtt-proof
  project-platform-proof
  project-routes-proof
  project-scoped-ids-proof
  project-store-proof
  project-store-routing-proof
  project-store-migration-proof
  project-store-replica-proof
  project-transfers-proof
  realtime-edges-proof
  record-relations-proof
  record-search-index-proof
  record-upsert-reference-proof
  relation-integrity-proof
  retention-proof
  reviews-engine-proof
  reviews-proof
  runtimes-proof
  s3-gateway-proof
  services-proof
  session-lifecycle-proof
  session-refresh-proof
  sql-index-proof
  proxy-rules-proof
  static-sites-proof
  storage-acl-proof
  storage-routes-proof
  storage-compression-proof
  storage-encryption-proof
  storage-pagination-proof
  storage-tokens-proof
  storage-upload-policy-proof
  teams-lifecycle-proof
  users-admin-proof
  users-alerts-unsubscribed-proof
  users-sessions-proof
  vcs-proof
  videos-api-proof
  webhooks-delivery-proof
  webhooks-proof
  worker-delivery-proof
  worker-scheduler-proof
)

# Fixtures that are not named `*-proof.mjs` but are runnable end-to-end passes.
EXTRA_MJS=(
  fuzz-http
  new-services-smoke
)

# Non-proof JavaScript under fixtures/: shared helpers and debugging scratch
# copies. They are reported by --dry-run but never executed.
EXCLUDED_MJS=(
  tmp-relation
  tmp-replay
  worker-harness
)

# Pre-migrated by the runner with `wrangler d1 migrations apply --local`, then
# invoked with the Wrangler v3 resource directory (<state>/v3), as the proof
# headers document.
WRANGLER_STATE_MJS=(
  avatars-proof
  database-aggregate-vector-proof
  database-decode-proof
  database-pagination-proof
  database-query-operators-proof
  database-relation-integrity-proof
  database-relation-join-proof
  proxy-rules-proof
  database-relationship-shape-proof
  database-relationship-writes-proof
  database-transaction-lifecycle-proof
  database-write-semantics-proof
  database-reference-alignment-proof
  embeddings-proof
  fuzz-http
  graphql-proof
  health-proof
  http-core-proof
  messaging-dispatch-proof
  new-services-smoke
  notifications-producer-proof
  notifications-usage-proof
  object-keys-proof
  reviews-engine-proof
  reviews-proof
  runtimes-proof
  s3-gateway-proof
  static-sites-proof
  storage-acl-proof
  storage-routes-proof
  storage-compression-proof
  storage-encryption-proof
  storage-pagination-proof
  storage-tokens-proof
  storage-upload-policy-proof
  teams-lifecycle-proof
  videos-api-proof
  webhooks-delivery-proof
  webhooks-proof
)

# Proofs that migrate their own fresh state with node:sqlite or the Miniflare
# D1 API and therefore must not see a pre-migrated directory.
SELF_MIGRATING_MJS=(
  abuse-proof
  abuse-writes-proof
  account-access-proof
  account-auth-proof
  account-router-proof
  compute-execution-proof
  compute-models-proof
  access-proof
  account-flow-proof
  catalog-schema-proof
  compute-deployment-index-proof
  compute-runtime-proof
  console-admin-proof
  console-admin-access-proof
  console-key-proof
  cors-proof
  impersonation-proof
  jobs-events-proof
  jwt-jwks-proof
  messaging-delivery-hardening-proof
  messaging-message-model-proof
  messaging-providers-proof
  migrations-api-proof
  mock-routes-proof
  origin-proof
  passkey-device-proof
  permissions-proof
  presences-mqtt-proof
  project-platform-proof
  project-routes-proof
  project-scoped-ids-proof
  project-store-proof
  project-store-routing-proof
  project-store-migration-proof
  project-store-replica-proof
  realtime-edges-proof
  record-upsert-reference-proof
  session-refresh-proof
  worker-delivery-proof
  session-lifecycle-proof
  users-admin-proof
  users-sessions-proof
  vcs-proof
  worker-scheduler-proof
)

# Proofs that do not touch D1 at all.
NO_STATE_MJS=(
  alerts-proof
  auth-secrets-proof
  backup-restore-proof
  cleanup-indexes-proof
  database-bulk-concurrency-proof
  database-import-merge-proof
  importers-proof
  media-objects-proof
  messaging-target-sequence-proof
  migrations-replay-proof
  operations-proof
  outbox-autoincrement-proof
  project-transfers-proof
  record-relations-proof
  record-search-index-proof
  relation-integrity-proof
  retention-proof
  services-proof
  sql-index-proof
  users-alerts-unsubscribed-proof
)

# Proofs that boot the Worker source tree itself (<worker>/entry.mjs and
# <worker>/build) rather than the bundle supplied on the command line. They are
# skipped when the source build is absent, with that reason recorded.
WORKER_BUILD_MJS=(
  compute-execution-proof
  compute-models-proof
  compute-runtime-proof
  jobs-events-proof
)

has_element() {
  local needle="$1"
  shift
  local item
  for item in "$@"; do
    [ "$item" = "$needle" ] && return 0
  done
  return 1
}

add_proof() {
  local name="$1"
  if [ -n "${KIND[$name]+isset}" ]; then
    die "duplicate proof name: $name"
  fi
  ORDER+=("$name")
}

inventory_mjs() {
  local file base stem name
  shopt -s nullglob
  for file in "$FIXTURES_DIR"/*.mjs; do
    base="$(basename "$file")"
    # Scratch copies and shared helper modules are not proof artifacts and are
    # deliberately left out of the executable inventory.
    case "$base" in
      tmp-*) continue ;;
      worker-harness.mjs) continue ;;
    esac
    stem="${base%.mjs}"
    name="$base"
    STEM["$name"]="$stem"
    if has_element "$stem" "${AUTO_MJS[@]}" || has_element "$stem" "${EXTRA_MJS[@]}"; then
      add_proof "$name"
      KIND["$name"]="mjs"
      MODE["$name"]="auto"
      if has_element "$stem" "${WRANGLER_STATE_MJS[@]}"; then
        STATE_SPEC["$name"]="wrangler"
      elif has_element "$stem" "${NO_STATE_MJS[@]}"; then
        STATE_SPEC["$name"]="none"
      elif has_element "$stem" "${SELF_MIGRATING_MJS[@]}"; then
        STATE_SPEC["$name"]="root"
      else
        die "automated proof $stem has no state mode; add it to WRANGLER_STATE_MJS, SELF_MIGRATING_MJS or NO_STATE_MJS"
      fi
      NEEDS_BUNDLE["$name"]=1
      if has_element "$stem" "${NO_STATE_MJS[@]}"; then
        NEEDS_BUNDLE["$name"]=0
      fi
      NEEDS_BINARY["$name"]=0
      case "$stem" in
        account-auth-proof|account-flow-proof|auth-secrets-proof|database-import-merge-proof|importers-proof|media-objects-proof|session-refresh-proof|messaging-message-model-proof|messaging-target-sequence-proof|operations-proof|passkey-device-proof|project-transfers-proof|realtime-edges-proof|record-relations-proof|record-upsert-reference-proof|services-proof|session-lifecycle-proof|users-alerts-unsubscribed-proof|account-access-proof)
          NEEDS_BINARY["$name"]=1
          ;;
      esac
      NEEDS_WRANGLER["$name"]=0
      if [ "${STATE_SPEC[$name]}" = "wrangler" ] || [ "$stem" = "operations-proof" ]; then
        NEEDS_WRANGLER["$name"]=1
      fi
      continue
    fi

    add_proof "$name"
    KIND["$name"]="mjs"
    MODE["$name"]="manual"
    STATE_SPEC["$name"]="manual"
    NEEDS_BUNDLE["$name"]=0
    NEEDS_BINARY["$name"]=0
    NEEDS_WRANGLER["$name"]=0
    case "$stem" in
      compute-execution-proof)
        REASON["$name"]="Needs the Worker source directory (entry.mjs and build/), not the bundle directory; see the usage in its header."
        DOCS["$name"]="crates/fullboard/migration/fixtures/$base"
        ;;
      config-coverage-proof)
        REASON["$name"]="Needs the cargo check build output (target/*/build/fullboard-worker-*/out), which is not derivable from the Worker bundle."
        DOCS["$name"]="docs/config-coverage.md"
        ;;
      *)
        REASON["$name"]="No automated invocation is mapped in this runner yet; the command below is copied from the file header."
        DOCS["$name"]="crates/fullboard/migration/fixtures/$base"
        HEADER_ONLY["$name"]=1
        ;;
    esac
  done
  shopt -u nullglob
}

inventory_sql() {
  local file base stem name
  shopt -s nullglob
  for file in "$FIXTURES_DIR"/*.sql; do
    base="$(basename "$file")"
    stem="${base%.sql}"
    name="$base"
    STEM["$name"]="$stem"
    add_proof "$name"
    KIND["$name"]="sql"
    NEEDS_BUNDLE["$name"]=0
    NEEDS_BINARY["$name"]=0
    NEEDS_WRANGLER["$name"]=0
    case "$base" in
      *-state.sql)
        MODE["$name"]="seed"
        STATE_SPEC["$name"]="none"
        REASON["$name"]="Input state for the deferred-transaction/realtime campaigns; not an executable proof."
        ;;
      *evidence.sql)
        MODE["$name"]="manual"
        STATE_SPEC["$name"]="manual"
        REASON["$name"]="Evidence queries; expected values are comments and are not machine-checked. The campaign state must be prepared by hand."
        ;;
      *)
        MODE["$name"]="manual"
        STATE_SPEC["$name"]="manual"
        if [ -f "$FIXTURES_DIR/$stem.md" ]; then
          REASON["$name"]="D1 assertions with expected values in comments; run the documented reference/candidate sequence in $stem.md. There is no machine comparator in this runner."
          DOCS["$name"]="crates/fullboard/migration/fixtures/$stem.md"
        else
          REASON["$name"]="D1 assertions with expected values in comments; the campaign state (usually a reference run) must be produced by hand and this runner has no comparator for the rows."
        fi
        ;;
    esac
  done
  shopt -u nullglob
}

build_aliases() {
  local name stem
  for name in "${ORDER[@]}"; do
    stem="${STEM[$name]}"
    STEM_COUNTS["$stem"]=$(( ${STEM_COUNTS["$stem"]:-0} + 1 ))
  done
  for name in "${ORDER[@]}"; do
    stem="${STEM[$name]}"
    if [ "${STEM_COUNTS[$stem]}" -eq 1 ]; then
      ALIAS["$stem"]="$name"
    fi
  done
}

inventory() {
  inventory_mjs
  inventory_sql
  build_aliases
}

# ---------------------------------------------------------------------------
# Command construction
# ---------------------------------------------------------------------------

# build_argv <name> <state-root> <state-argument>
build_argv() {
  local name="$1"
  local state_root="$2"
  local state_arg="$3"
  local stem="${STEM[$name]}"
  ARGV=()
  case "$stem" in
    alerts-proof|backup-restore-proof|cleanup-indexes-proof|database-bulk-concurrency-proof|migrations-replay-proof|outbox-autoincrement-proof|record-search-index-proof|relation-integrity-proof|retention-proof|sql-index-proof)
      ARGV=(node "$FIXTURES_DIR/$stem.mjs")
      ;;
    auth-secrets-proof|database-import-merge-proof|importers-proof|media-objects-proof|messaging-target-sequence-proof|project-transfers-proof|record-relations-proof|services-proof|users-alerts-unsubscribed-proof)
      ARGV=(node "$FIXTURES_DIR/$stem.mjs" "$BINARY")
      ;;
    operations-proof)
      ARGV=(node "$FIXTURES_DIR/$stem.mjs" "$BINARY" "$WRANGLER" "$WRANGLER_CONFIG")
      ;;
    migrations-api-proof)
      ARGV=(node "$FIXTURES_DIR/$stem.mjs" "$BUNDLE")
      ;;
    compute-execution-proof|compute-models-proof|compute-runtime-proof|jobs-events-proof)
      ARGV=(node "$FIXTURES_DIR/$stem.mjs" "$WORKER_DIR" "$state_root")
      ;;
    compute-deployment-index-proof)
      ARGV=(node "$FIXTURES_DIR/$stem.mjs" "$WORKER_DIR" "$BUNDLE" "$state_root")
      ;;
    http-core-proof|health-proof|proxy-rules-proof|avatars-proof|object-keys-proof|embeddings-proof|graphql-proof|reviews-proof|runtimes-proof|s3-gateway-proof|static-sites-proof|teams-lifecycle-proof|videos-api-proof|webhooks-proof|notifications-usage-proof|database-query-operators-proof|database-transaction-lifecycle-proof|database-write-semantics-proof|database-reference-alignment-proof|messaging-dispatch-proof|storage-acl-proof|storage-compression-proof|storage-encryption-proof|storage-tokens-proof|storage-upload-policy-proof|database-aggregate-vector-proof|database-pagination-proof|database-relation-integrity-proof|database-relation-join-proof|database-relationship-shape-proof|storage-pagination-proof|storage-routes-proof|webhooks-delivery-proof|fuzz-http|new-services-smoke|notifications-producer-proof|reviews-engine-proof|compute-runtime-proof|database-relationship-writes-proof|database-decode-proof)
      ARGV=(node "$FIXTURES_DIR/$stem.mjs" "$BUNDLE" "$state_arg")
      ;;
    account-auth-proof|account-flow-proof|passkey-device-proof|session-refresh-proof|messaging-message-model-proof|account-access-proof)
      ARGV=(node "$FIXTURES_DIR/$stem.mjs" "$BUNDLE" "$state_root" "$BINARY")
      ;;
    realtime-edges-proof|record-upsert-reference-proof|session-lifecycle-proof)
      ARGV=(node "$FIXTURES_DIR/$stem.mjs" "$BUNDLE" "$state_root" "$BINARY")
      ;;
    abuse-proof|abuse-writes-proof|access-proof|catalog-schema-proof|account-router-proof|console-admin-proof|console-admin-access-proof|console-key-proof|cors-proof|impersonation-proof|jwt-jwks-proof|permissions-proof|worker-delivery-proof|messaging-delivery-hardening-proof|messaging-providers-proof|mock-routes-proof|origin-proof|presences-mqtt-proof|project-platform-proof|project-routes-proof|project-scoped-ids-proof|project-store-proof|project-store-routing-proof|project-store-migration-proof|project-store-replica-proof|users-admin-proof|users-sessions-proof|vcs-proof|worker-scheduler-proof)
      ARGV=(node "$FIXTURES_DIR/$stem.mjs" "$BUNDLE" "$state_root")
      ;;
    *)
      return 1
      ;;
  esac
  return 0
}

sql_inspection_command() {
  local stem="$1"
  local state="$2"
  printf 'cd crates/fullboard/worker\n'
  printf 'CI=1 ./node_modules/.bin/wrangler d1 execute %s --local --persist-to %q --file ../migration/fixtures/%s.sql\n' \
    "$DATABASE" "$state" "$stem"
}

header_usage() {
  local file="$1"
  local text
  text=$(awk '
    NR == 1 && $0 !~ /^\/\// { exit }
    /^\/\// {
      line = $0
      sub(/^\/\/ ?/, "", line)
      if (line ~ /^(Usage|Run after)/) { start = 1 }
      if (start) { print line }
      next
    }
    { exit }
  ' "$file")
  if [ -n "$text" ]; then
    printf '%s\n' "$text"
  else
    printf '# No usage block in %s; inspect the file before running it.\n' "${file#"$REPO_ROOT"/}"
  fi
}

manual_command() {
  local name="$1"
  local stem="${STEM[$name]}"
  local state="$WORK_DIR/proofs/$name/state"
  if [ -n "${HEADER_ONLY[$name]:-}" ]; then
    header_usage "$FIXTURES_DIR/$stem.mjs"
    return
  fi
  case "$stem" in
    compute-execution-proof)
      printf 'node crates/fullboard/migration/fixtures/compute-execution-proof.mjs <worker-source-directory> %q\n' "$state"
      ;;
    config-coverage-proof)
      printf 'cargo +1.99.1 check -p fullboard-worker --offline\nnode crates/fullboard/migration/fixtures/config-coverage-proof.mjs\n'
      ;;
    collection-deletes-proof)
      cat <<EOF
cd crates/fullboard/migration
target/debug/fullboard-migration projects-sql < fixtures/collection-deletes-projects.jsonl
target/debug/fullboard-migration databases-sql < fixtures/collection-deletes-databases.jsonl
target/debug/fullboard-migration collections-sql < fixtures/collection-deletes-collections.jsonl
target/debug/fullboard-migration records-sql < fixtures/collection-deletes-records.jsonl
target/debug/fullboard-migration parity-http <reference> <candidate> scenarios/database-collection-deletes.json
$(sql_inspection_command "$stem" "$state")
EOF
      ;;
    database-encryption-proof)
      cat <<EOF
cd crates/fullboard/migration
target/debug/fullboard-migration projects-sql < fixtures/database-encryption-projects.jsonl
target/debug/fullboard-migration databases-sql < fixtures/database-encryption-databases.jsonl
target/debug/fullboard-migration collections-sql < fixtures/database-encryption-collections.jsonl
cp fixtures/database-encryption.dev.vars ../worker/.dev.vars
target/debug/fullboard-migration parity-http <reference> <candidate> scenarios/database-encryption.json
$(sql_inspection_command "$stem" "$state")
EOF
      ;;
    database-transaction-encryption-proof)
      cat <<EOF
cd crates/fullboard/migration
target/debug/fullboard-migration projects-sql < fixtures/database-transaction-encryption-projects.jsonl
target/debug/fullboard-migration databases-sql < fixtures/database-transaction-encryption-databases.jsonl
target/debug/fullboard-migration collections-sql < fixtures/database-transaction-encryption-collections.jsonl
cp fixtures/database-transaction-encryption.dev.vars ../worker/.dev.vars
target/debug/fullboard-migration parity-http <reference> <candidate> scenarios/database-transaction-encryption.json
$(sql_inspection_command "$stem" "$state")
EOF
      ;;
    realtime-admin-proof)
      cat <<EOF
cd crates/fullboard/migration
for f in projects teams users databases collections; do
  target/debug/fullboard-migration "\$f-sql" < "fixtures/realtime-admin-\$f.jsonl"
done
target/debug/fullboard-migration parity-realtime <reference> <candidate> scenarios/realtime-admin-impersonation.json
target/debug/fullboard-migration realtime-proof <candidate> scenarios/realtime-admin-impersonation-proof.json
$(sql_inspection_command "$stem" "$state")
EOF
      ;;
    realtime-edges-proof)
      local state_q
      state_q=$(printf '%q' "$state")
      cat <<EOF
node crates/fullboard/migration/fixtures/realtime-edges-proof.mjs <bundle> $state_q <binary>
$(sql_inspection_command "$stem" "$state")
EOF
      ;;
    *)
      # The file header and RFC section 3 own the seed/parity sequence. Do not
      # invent one here; only the inspection command is unambiguous.
      printf '# Seed the campaign state described by the file header and rfc/migration-rust-cloudflare.md section 3, then run:\n'
      sql_inspection_command "$stem" "$state"
      ;;
  esac
}

command_hint() {
  local name="$1"
  local saved_bundle="$BUNDLE"
  local saved_work="$WORK_DIR"
  [ -n "$BUNDLE" ] || BUNDLE="<worker-bundle>"
  [ -n "$WORK_DIR" ] || WORK_DIR="<work>"
  local state_root="$WORK_DIR/proofs/$name/state"
  local state_arg="$state_root"
  [ "${STATE_SPEC[$name]}" = "wrangler" ] && state_arg="$state_root/v3"
  case "${MODE[$name]}" in
    auto)
      if build_argv "$name" "$state_root" "$state_arg"; then
        printf '%s ' "${ARGV[@]}"
      else
        printf '<no mapping>'
      fi
      ;;
    manual)
      manual_command "$name" | tr '\n' ' ' | sed 's/  */ /g; s/\\</</g; s/\\>/>/g'
      ;;
    seed)
      printf '<state seed>'
      ;;
  esac
  BUNDLE="$saved_bundle"
  WORK_DIR="$saved_work"
}

# ---------------------------------------------------------------------------
# Execution
# ---------------------------------------------------------------------------

run_env() {
  env \
    CI=1 \
    NO_COLOR=1 \
    WRANGLER_SEND_METRICS=false \
    CLOUDFLARE_API_TOKEN= \
    CLOUDFLARE_API_KEY= \
    CLOUDFLARE_EMAIL= \
    CLOUDFLARE_ACCOUNT_ID= \
    "$@"
}

md_escape() {
  local value="$1"
  value="${value//$'\n'/ }"
  value="${value//|/\\|}"
  printf '%s' "$value"
}

record_result() {
  local name="$1"
  local status="$2"
  local reason="$3"
  local exit_code="$4"
  local command="$5"
  local state="$6"
  local migration_command="${7:-}"
  local stdout_rel=""
  local stderr_rel=""
  local migration_rel=""

  if [ -d "$WORK_DIR/proofs/$name" ]; then
    [ -f "$WORK_DIR/proofs/$name/stdout.log" ] && stdout_rel="proofs/$name/stdout.log"
    [ -f "$WORK_DIR/proofs/$name/stderr.log" ] && stderr_rel="proofs/$name/stderr.log"
    [ -f "$WORK_DIR/proofs/$name/migrations.log" ] && migration_rel="proofs/$name/migrations.log"
  fi

  local json_exit="null"
  [[ "$exit_code" =~ ^[0-9]+$ ]] && json_exit="$exit_code"

  jq -cn \
    --arg name "$name" \
    --arg kind "${KIND[$name]}" \
    --arg mode "${MODE[$name]}" \
    --arg status "$status" \
    --arg reason "$reason" \
    --arg command "$command" \
    --arg state "$state" \
    --argjson exit_status "$json_exit" \
    --arg migration_command "$migration_command" \
    --arg stdout "$stdout_rel" \
    --arg stderr "$stderr_rel" \
    --arg migrations_log "$migration_rel" \
    --arg docs "${DOCS[$name]:-}" \
    '{
      name: $name,
      kind: $kind,
      mode: $mode,
      status: $status,
      reason: $reason,
      command: $command,
      migration_command: $migration_command,
      state: $state,
      exit_status: $exit_status,
      stdout: $stdout,
      stderr: $stderr,
      migrations_log: $migrations_log,
      docs: $docs
    }' >> "$SUMMARY_JSONL"

  STATUS_COUNT["$status"]=$(( ${STATUS_COUNT["$status"]:-0} + 1 ))

  printf '| %s | %s | %s | %s | %s | %s |\n' \
    "$name" "${KIND[$name]}" "${MODE[$name]}" "$status" \
    "$( [ "$json_exit" = "null" ] && printf '-' || printf '%s' "$json_exit" )" \
    "$(md_escape "$reason")" >> "$ROWS_FILE"

  if [ "$status" != "skipped" ]; then
    {
      printf '### %s — %s\n\n' "$name" "$status"
      printf '```sh\n%s\n```\n\n' "$command"
      if [ -n "$migration_command" ]; then
        printf 'Migrations:\n\n```sh\n%s\n```\n\n' "$migration_command"
      fi
      if [ -n "${DOCS[$name]:-}" ]; then
        printf 'Documentation: `%s`\n\n' "${DOCS[$name]}"
      fi
    } >> "$COMMANDS_FILE"
  fi
}

run_migrations() {
  local name="$1"
  local state_root="$2"
  local log="$3"
  local command
  command=$(printf '%q ' run_env "$WRANGLER" d1 migrations apply "$DATABASE" --local --persist-to "$state_root" --config "$WRANGLER_CONFIG")
  command="${command% }"
  printf '%s\n' "$command" > "$WORK_DIR/proofs/$name/migration-command.txt"
  ( cd "$WORKER_DIR" && run_env "$WRANGLER" d1 migrations apply "$DATABASE" --local --persist-to "$state_root" --config "$WRANGLER_CONFIG" ) >"$log" 2>&1
  return $?
}

seed_fixtures() {
  local name="$1"
  local state_root="$2"
  local log="$3"
  local entries="${SEEDS[$name]:-}"
  [ -z "$entries" ] && return 0
  local entry importer fixture generated counter=0
  local -a parts
  IFS=',' read -r -a parts <<< "$entries"
  for entry in "${parts[@]}"; do
    importer="${entry%%:*}"
    fixture="${entry#*:}"
    generated="$WORK_DIR/proofs/$name/seed-$counter.sql"
    if ! "$BINARY" "$importer" < "$FIXTURES_DIR/$fixture" > "$generated"; then
      printf 'seed importer %s failed for %s\n' "$importer" "$fixture" >> "$log"
      return 1
    fi
    if ! ( cd "$WORKER_DIR" && run_env "$WRANGLER" d1 execute "$DATABASE" --local --persist-to "$state_root" --config "$WRANGLER_CONFIG" --file "$generated" ) >> "$log" 2>&1; then
      printf 'seed application failed for %s\n' "$fixture" >> "$log"
      return 1
    fi
    counter=$((counter + 1))
  done
  return 0
}

run_auto() {
  local name="$1"
  local run_dir="$WORK_DIR/proofs/$name"
  local state_root="$run_dir/state"
  local state_arg="$state_root"
  local stdout="$run_dir/stdout.log"
  local stderr="$run_dir/stderr.log"
  local migrations_log="$run_dir/migrations.log"
  local command
  local migration_command=""
  local migration_status=0
  local exit_code=1
  local status="failed"
  local reason=""

  [ "${STATE_SPEC[$name]}" = "wrangler" ] && state_arg="$state_root/v3"

  rm -rf "$run_dir"
  mkdir -p "$run_dir" "$state_root" || {
    record_result "$name" "failed" "could not create $state_root" 1 "<none>" "$state_root"
    return 1
  }

  if ! build_argv "$name" "$state_root" "$state_arg"; then
    record_result "$name" "failed" "no argv mapping in build_argv" 1 "<none>" "$state_arg"
    return 1
  fi
  command=$(printf '%q ' "${ARGV[@]}")
  command="${command% }"
  printf '%s\n' "$command" > "$run_dir/command.txt"

  if [ "${STATE_SPEC[$name]}" = "wrangler" ]; then
    run_migrations "$name" "$state_root" "$migrations_log"
    migration_status=$?
    migration_command=$(cat "$WORK_DIR/proofs/$name/migration-command.txt")
    if [ "$migration_status" -ne 0 ]; then
      record_result "$name" "failed" "wrangler d1 migrations apply failed; see proofs/$name/migrations.log" "$migration_status" "$command" "$state_arg" "$migration_command"
      return 1
    fi
    if ! seed_fixtures "$name" "$state_root" "$migrations_log"; then
      record_result "$name" "failed" "fixture seeding failed; see proofs/$name/migrations.log" 1 "$command" "$state_arg" "$migration_command"
      return 1
    fi
  elif [ -n "${SEEDS[$name]:-}" ]; then
    record_result "$name" "failed" "fixture seeds require a Wrangler-migrated state; add the proof to WRANGLER_STATE_MJS" 1 "$command" "$state_arg"
    return 1
  fi

  ( cd "$REPO_ROOT" && run_env "${ARGV[@]}" ) >"$stdout" 2>"$stderr"
  exit_code=$?

  if [ "$exit_code" -eq 0 ]; then
    status="passed"
    reason=""
  else
    reason="proof exited $exit_code; see proofs/$name/stdout.log and proofs/$name/stderr.log"
  fi
  record_result "$name" "$status" "$reason" "$exit_code" "$command" "$state_arg" "$migration_command"
  [ "$status" = "passed" ]
}

# ---------------------------------------------------------------------------
# Manifests
# ---------------------------------------------------------------------------

manifest_list() {
  local source="$1"
  local function="$2"
  awk -v fn="$function" '
    $0 ~ "^pub fn " fn "\\(" { inside = 1 }
    inside && /^}/ { exit }
    inside { print }
  ' "$source" | grep -o 'scenarios/[a-z0-9-]*\.json' | sed 's|^scenarios/||' | sort
}

print_manifests() {
  local http_file="$1"
  local realtime_file="$2"
  local http_count realtime_count
  http_count=$(wc -l < "$http_file")
  realtime_count=$(wc -l < "$realtime_file")
  printf '\nRegistered parity manifests: %d (%d HTTP + %d realtime)\n' \
    "$((http_count + realtime_count))" "$http_count" "$realtime_count"
  printf 'Each needs two isolated loopback endpoints (reference and candidate); they are not executed by this runner.\n'
  local name
  while IFS= read -r name; do
    printf '  http      target/debug/fullboard-migration parity-http <reference> <candidate> crates/fullboard/migration/scenarios/%s\n' "$name"
  done < "$http_file"
  while IFS= read -r name; do
    printf '  realtime  target/debug/fullboard-migration parity-realtime <reference> <candidate> crates/fullboard/migration/scenarios/%s\n' "$name"
  done < "$realtime_file"
}

candidate_only_manifests() {
  local registered="$1"
  local all="$2"
  comm -13 "$registered" "$all"
}

# ---------------------------------------------------------------------------
# Summary
# ---------------------------------------------------------------------------

write_summary() {
  local started="$1"
  local http_count="$2"
  local realtime_count="$3"
  local mode="fail-fast"
  [ "$KEEP_GOING" -eq 1 ] && mode="keep-going"

  {
    printf '# Local campaign summary\n\n'
    printf -- '- Started: %s\n' "$started"
    printf -- '- Finished: %s\n' "$(date -Iseconds)"
    printf -- '- Mode: %s\n' "$mode"
    printf -- '- Worker bundle: `%s`\n' "${BUNDLE:-<not provided>}"
    printf -- '- Work directory: `%s`\n' "$WORK_DIR"
    printf -- '- Wrangler: `%s` (%s)\n' "$WRANGLER" "${WRANGLER_VERSION:-unknown}"
    printf -- '- Migration binary: `%s`\n' "$BINARY"
    printf -- '- Proofs: %d total, %d passed, %d failed, %d manual, %d skipped\n' \
      "${#ORDER[@]}" "${STATUS_COUNT[passed]}" "${STATUS_COUNT[failed]}" \
      "${STATUS_COUNT[manual]}" "${STATUS_COUNT[skipped]}"
    printf -- '- Registered parity manifests: %d (%d HTTP + %d realtime), not executed\n' \
      "$((http_count + realtime_count))" "$http_count" "$realtime_count"
    if [ -n "$ABORT_NAME" ]; then
      printf -- '- Aborted after: `%s`\n' "$ABORT_NAME"
    fi
    printf '\n## Results\n\n'
    printf '| Proof | Kind | Mode | Status | Exit | Reason |\n'
    printf '|---|---|---|---|---:|---|\n'
    cat "$ROWS_FILE"
    printf '\n## Exact commands\n\n'
    printf 'Commands run from `%s` unless the block changes directory.\n\n' "$REPO_ROOT"
    cat "$COMMANDS_FILE"
    printf '## Registered parity manifests\n\n'
    printf 'The following manifests are registered in `parity_http::append_scenario_ids()` and `parity_realtime::scenario_ids()`.\n'
    printf 'They require a running reference implementation and are intentionally outside this candidate-only runner.\n'
    printf 'Use `%s --list` for the full list.\n' "$0"
    if [ "${STATUS_COUNT[failed]}" -gt 0 ]; then
      printf '\n## Failures\n\n'
      local name
      for name in "${FAILED_NAMES[@]}"; do
        printf -- '- `%s`\n' "$name"
      done
    fi
  } > "$SUMMARY_MD"
}

# ---------------------------------------------------------------------------
# Campaign index
# ---------------------------------------------------------------------------

campaign_proof_names() {
  [ -f "$CAMPAIGN_INDEX" ] || return 1
  command -v jq >/dev/null 2>&1 || return 1
  jq -r '.proofs[].name' "$CAMPAIGN_INDEX"
}

campaign_coverage() {
  # Prints the index summary and returns 1 when the index and the executable
  # inventory disagree. The comparison is name-based on purpose: the runner
  # owns argv/state, the index owns prerequisites and expected counts.
  [ -f "$CAMPAIGN_INDEX" ] || {
    printf 'Campaign index: missing (%s)\n' "$CAMPAIGN_INDEX"
    return 1
  }
  command -v jq >/dev/null 2>&1 || {
    printf 'Campaign index: %s (jq unavailable; coverage not checked)\n' "$CAMPAIGN_INDEX"
    return 0
  }

  local total auto manual library expected bundle binary wrangler
  total=$(jq '.proofs | length' "$CAMPAIGN_INDEX")
  auto=$(jq '[.proofs[] | select(.mode == "auto")] | length' "$CAMPAIGN_INDEX")
  manual=$(jq '[.proofs[] | select(.mode == "manual")] | length' "$CAMPAIGN_INDEX")
  library=$(jq '[.proofs[] | select(.mode == "library")] | length' "$CAMPAIGN_INDEX")
  expected=$(jq '[.proofs[].expected_checks] | add // 0' "$CAMPAIGN_INDEX")
  bundle=$(jq '[.proofs[] | select(.prerequisites.bundle)] | length' "$CAMPAIGN_INDEX")
  binary=$(jq '[.proofs[] | select(.prerequisites.binary)] | length' "$CAMPAIGN_INDEX")
  wrangler=$(jq '[.proofs[] | select(.prerequisites.wrangler)] | length' "$CAMPAIGN_INDEX")

  printf 'Campaign index: %s\n' "${CAMPAIGN_INDEX#"$REPO_ROOT"/}"
  printf '  proofs: %d indexed (%d automated, %d manual, %d library)\n' "$total" "$auto" "$manual" "$library"
  printf '  expected labelled checks: %d\n' "$expected"
  printf '  prerequisites: %d need a Worker bundle, %d need the migration binary, %d need pinned Wrangler/D1\n' \
    "$bundle" "$binary" "$wrangler"

  local errors=0
  CAMPAIGN_AUTO=$(mktemp)
  INVENTORY_AUTO=$(mktemp)
  INDEX_MANUAL=$(mktemp)
  jq -r '.proofs[] | select(.mode == "auto") | .name' "$CAMPAIGN_INDEX" | sort > "$CAMPAIGN_AUTO"
  for name in "${ORDER[@]}"; do
    [ "${MODE[$name]}" = "auto" ] && printf '%s\n' "$name"
  done | sort > "$INVENTORY_AUTO"
  jq -r '.proofs[] | select(.mode == "manual") | .name' "$CAMPAIGN_INDEX" | sort > "$INDEX_MANUAL"

  local missing stale missing_file
  missing=$(comm -13 "$CAMPAIGN_AUTO" "$INVENTORY_AUTO" | wc -l)
  stale=$(comm -23 "$CAMPAIGN_AUTO" "$INVENTORY_AUTO" | wc -l)
  missing_file=0
  while IFS= read -r name; do
    [ -f "$FIXTURES_DIR/$name" ] || missing_file=$((missing_file + 1))
  done < <(jq -r '.proofs[].name' "$CAMPAIGN_INDEX")

  if [ "$missing" -ne 0 ]; then
    printf '  coverage error: automated proofs absent from the index:\n'
    comm -13 "$CAMPAIGN_AUTO" "$INVENTORY_AUTO" | sed 's/^/    /'
    errors=1
  fi
  if [ "$stale" -ne 0 ]; then
    printf '  coverage error: indexed proofs that are not automated here:\n'
    comm -23 "$CAMPAIGN_AUTO" "$INVENTORY_AUTO" | sed 's/^/    /'
    errors=1
  fi
  if [ "$missing_file" -ne 0 ]; then
    printf '  coverage error: %d indexed fixture files are missing\n' "$missing_file"
    errors=1
  fi
  if [ "$errors" -eq 0 ]; then
    printf '  coverage: every automated proof is indexed and every indexed file exists\n'
  fi
  rm -f "$CAMPAIGN_AUTO" "$INVENTORY_AUTO" "$INDEX_MANUAL"
  return "$errors"
}

manifest_counts() {
  local http_file="$1"
  local realtime_file="$2"
  local manifest_total=0 scenario_total=0 registered_scenarios=0 candidate_manifests candidate_scenarios
  local file name count
  for file in "$SCENARIOS_DIR"/*.json; do
    name="$(basename "$file")"
    [ "$name" = "campaign.json" ] && continue
    count=$(jq '.scenarios | length' "$file" 2>/dev/null || printf '0')
    manifest_total=$((manifest_total + 1))
    scenario_total=$((scenario_total + count))
  done
  while IFS= read -r name; do
    [ -f "$SCENARIOS_DIR/$name" ] || continue
    count=$(jq '.scenarios | length' "$SCENARIOS_DIR/$name" 2>/dev/null || printf '0')
    registered_scenarios=$((registered_scenarios + count))
  done < <(cat "$http_file" "$realtime_file" | sort -u)
  candidate_manifests=$((manifest_total - $(cat "$http_file" "$realtime_file" | sort -u | wc -l)))
  candidate_scenarios=$((scenario_total - registered_scenarios))
  printf '\nParity manifests: %d total, %d registered, %d candidate-only\n' \
    "$manifest_total" "$(cat "$http_file" "$realtime_file" | sort -u | wc -l)" "$candidate_manifests"
  printf 'Scenarios: %d total, %d registered, %d candidate-only\n' \
    "$scenario_total" "$registered_scenarios" "$candidate_scenarios"
}

# ---------------------------------------------------------------------------
# Prerequisites
# ---------------------------------------------------------------------------


preflight() {
  command -v node >/dev/null 2>&1 || die "node is required (Node 22+ with node:sqlite)"
  command -v jq >/dev/null 2>&1 || die "jq is required for the JSONL summary"

  local major
  major=$(node -p 'process.versions.node.split(".")[0]')
  [ "$major" -ge 22 ] || die "Node 22 or newer is required (found $(node --version))"

  if [ -x "$WRANGLER" ]; then
    WRANGLER_VERSION=$("$WRANGLER" --version 2>/dev/null | head -n 1 | tr -d '\r')
  fi

  local need_bundle=0 need_binary=0 need_wrangler=0
  local name
  for name in "${ORDER[@]}"; do
    [ "${MODE[$name]}" = "auto" ] || continue
    is_selected "$name" || continue
    [ "${NEEDS_BUNDLE[$name]}" = "1" ] && need_bundle=1
    [ "${NEEDS_BINARY[$name]}" = "1" ] && need_binary=1
    [ "${NEEDS_WRANGLER[$name]}" = "1" ] && need_wrangler=1
  done

  BUNDLE_OK=0
  BINARY_OK=0
  WRANGLER_OK=0
  BUNDLE_REASON=""
  BINARY_REASON=""
  WRANGLER_REASON=""

  if [ "$need_bundle" -eq 1 ]; then
    if [ -z "$BUNDLE" ]; then
      BUNDLE_REASON="no Worker bundle directory was supplied; build it with worker-build or pass the existing bundle as the first argument"
    elif [ ! -d "$BUNDLE" ]; then
      BUNDLE_REASON="Worker bundle directory not found: $BUNDLE"
    elif [ ! -f "$BUNDLE/index.js" ]; then
      BUNDLE_REASON="Worker bundle is missing index.js: $BUNDLE"
    elif [ ! -f "$BUNDLE/index_bg.wasm" ]; then
      BUNDLE_REASON="Worker bundle is missing index_bg.wasm: $BUNDLE"
    else
      BUNDLE_OK=1
    fi
  fi

  if [ "$need_binary" -eq 1 ]; then
    if [ ! -x "$BINARY" ]; then
      BINARY_REASON="fullboard-migration not found or not executable: $BINARY (cargo build -p fullboard-migration --offline, or set FULLBOARD_MIGRATION_BIN)"
    else
      BINARY_OK=1
    fi
  fi

  if [ "$need_wrangler" -eq 1 ]; then
    if [ ! -x "$WRANGLER" ]; then
      WRANGLER_REASON="pinned Wrangler not found: $WRANGLER (run npm ci in $WORKER_DIR)"
    elif [ ! -f "$WRANGLER_CONFIG" ]; then
      WRANGLER_REASON="Wrangler config not found: $WRANGLER_CONFIG"
    elif [ ! -d "$MIGRATIONS_DIR" ]; then
      WRANGLER_REASON="Worker migrations directory not found: $MIGRATIONS_DIR"
    else
      local pinned actual
      pinned=$(jq -r '.devDependencies.wrangler // empty' "$WORKER_DIR/package.json")
      actual="$WRANGLER_VERSION"
      if [ -n "$pinned" ] && [ "$actual" != "$pinned" ] && [ "${FULLBOARD_ALLOW_WRANGLER_MISMATCH:-0}" != "1" ]; then
        WRANGLER_REASON="Wrangler version $actual does not match the pinned $pinned (set FULLBOARD_ALLOW_WRANGLER_MISMATCH=1 to override)"
      else
        WRANGLER_OK=1
      fi
    fi
  fi

  [ "$BUNDLE_OK" -eq 1 ] || [ -z "$BUNDLE_REASON" ] || warn "$BUNDLE_REASON; dependent proofs will be skipped"
  [ "$BINARY_OK" -eq 1 ] || [ -z "$BINARY_REASON" ] || warn "$BINARY_REASON; dependent proofs will be skipped"
  [ "$WRANGLER_OK" -eq 1 ] || [ -z "$WRANGLER_REASON" ] || warn "$WRANGLER_REASON; dependent proofs will be skipped"
}

prereq_missing() {
  local name="$1"
  if [ "${NEEDS_BUNDLE[$name]}" = "1" ] && [ "$BUNDLE_OK" -ne 1 ]; then
    printf '%s' "${BUNDLE_REASON:-Worker bundle is unavailable}"
    return 0
  fi
  if [ "${NEEDS_BINARY[$name]}" = "1" ] && [ "$BINARY_OK" -ne 1 ]; then
    printf '%s' "${BINARY_REASON:-fullboard-migration is unavailable}"
    return 0
  fi
  if [ "${NEEDS_WRANGLER[$name]}" = "1" ] && [ "$WRANGLER_OK" -ne 1 ]; then
    printf '%s' "${WRANGLER_REASON:-pinned Wrangler is unavailable}"
    return 0
  fi
  return 1
}


is_selected() {
  local name="$1"
  if [ "${#ONLY[@]}" -eq 0 ]; then
    return 0
  fi
  has_element "$name" "${ONLY[@]}"
}

# ---------------------------------------------------------------------------
# Argument parsing
# ---------------------------------------------------------------------------

while [ "$#" -gt 0 ]; do
  case "$1" in
    --list)
      LIST=1
      shift
      ;;
    --dry-run)
      LIST=1
      DRY_RUN=1
      shift
      ;;
    --keep-going)
      KEEP_GOING=1
      shift
      ;;
    --only)
      [ "$#" -ge 2 ] || die "--only needs a value"
      [ -n "$2" ] || die "--only needs a non-empty value"
      IFS=',' read -r -a _only_parts <<< "$2"
      ONLY_RAW+=("${_only_parts[@]}")
      shift 2
      ;;
    --only=*)
      [ -n "${1#--only=}" ] || die "--only needs a non-empty value"
      IFS=',' read -r -a _only_parts <<< "${1#--only=}"
      ONLY_RAW+=("${_only_parts[@]}")
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    --)
      shift
      while [ "$#" -gt 0 ]; do
        if [ -z "$BUNDLE" ]; then
          BUNDLE="$1"
        elif [ -z "$WORK_DIR" ]; then
          WORK_DIR="$1"
        else
          die "unexpected argument: $1"
        fi
        shift
      done
      ;;
    --*)
      die "unknown option: $1"
      ;;
    *)
      if [ -z "$BUNDLE" ]; then
        BUNDLE="$1"
      elif [ -z "$WORK_DIR" ]; then
        WORK_DIR="$1"
      else
        die "unexpected argument: $1"
      fi
      shift
      ;;
  esac
done

inventory

# --only accepts the exact filename (health-proof.mjs) or the stem when it is
# unique (health-proof). Filenames are canonical because realtime-edges-proof
# exists as both .mjs and .sql.
if [ "$LIST" -eq 0 ]; then
  for _raw in "${ONLY_RAW[@]}"; do
    if [ -n "${KIND[$_raw]+isset}" ]; then
      ONLY+=("$_raw")
    elif [ -n "${ALIAS[$_raw]:-}" ]; then
      ONLY+=("${ALIAS[$_raw]}")
    elif [ "${STEM_COUNTS[$_raw]:-0}" -gt 1 ]; then
      die "ambiguous proof: $_raw exists as multiple files; use the filename (for example $_raw.mjs or $_raw.sql)"
    else
      die "unknown proof: $_raw (use --list)"
    fi
  done
fi

if [ "$LIST" -eq 1 ]; then
  HTTP_MANIFESTS=$(mktemp)
  REALTIME_MANIFESTS=$(mktemp)
  trap 'rm -f "$HTTP_MANIFESTS" "$REALTIME_MANIFESTS"' EXIT
  manifest_list "$PARITY_HTTP_SOURCE" "append_scenario_ids" > "$HTTP_MANIFESTS"
  manifest_list "$PARITY_REALTIME_SOURCE" "scenario_ids" > "$REALTIME_MANIFESTS"

  auto_count=0
  manual_count=0
  seed_count=0
  for name in "${ORDER[@]}"; do
    case "${MODE[$name]}" in
      auto) auto_count=$((auto_count + 1)) ;;
      manual) manual_count=$((manual_count + 1)) ;;
      seed) seed_count=$((seed_count + 1)) ;;
    esac
  done

  mjs_count=0
  sql_count=0
  for name in "${ORDER[@]}"; do
    case "${KIND[$name]}" in
      mjs) mjs_count=$((mjs_count + 1)) ;;
      sql) sql_count=$((sql_count + 1)) ;;
    esac
  done

  printf 'Proof inventory: %d (%d .mjs, %d .sql)\n' "${#ORDER[@]}" "$mjs_count" "$sql_count"
  printf 'Modes: %d automated, %d manual, %d state seed\n' "$auto_count" "$manual_count" "$seed_count"
  printf '\n%-52s %-6s %-8s %-10s %s\n' "PROOF" "KIND" "MODE" "STATE" "COMMAND"
  printf '%-52s %-6s %-8s %-10s %s\n' "-----" "----" "----" "-----" "-------"
  for name in "${ORDER[@]}"; do
    state_label="-"
    case "${STATE_SPEC[$name]}" in
      wrangler) state_label="wrangler" ;;
      root) state_label="self" ;;
      none) state_label="none" ;;
      manual) state_label="manual" ;;
    esac
    printf '%-52s %-6s %-8s %-10s %s\n' \
      "$name" "${KIND[$name]}" "${MODE[$name]}" "$state_label" "$(command_hint "$name")"
  done

  manifest_counts "$HTTP_MANIFESTS" "$REALTIME_MANIFESTS"
  printf '\n'
  campaign_coverage
  CAMPAIGN_STATUS=$?

  # A dry run must state what would happen when no bundle is supplied: the
  # bundle-dependent proofs are skipped with a recorded reason, never fatal.
  missing_bundle=0 missing_binary=0 missing_wrangler=0 planned=0
  for name in "${ORDER[@]}"; do
    [ "${MODE[$name]}" = "auto" ] || continue
    is_selected "$name" || continue
    planned=$((planned + 1))
    if [ "${NEEDS_BUNDLE[$name]}" = "1" ] && ! { [ -n "$BUNDLE" ] && [ -f "$BUNDLE/index.js" ] && [ -f "$BUNDLE/index_bg.wasm" ]; }; then
      missing_bundle=$((missing_bundle + 1))
    fi
    if [ "${NEEDS_BINARY[$name]}" = "1" ] && [ ! -x "$BINARY" ]; then
      missing_binary=$((missing_binary + 1))
    fi
    if [ "${NEEDS_WRANGLER[$name]}" = "1" ] && [ ! -x "$WRANGLER" ]; then
      missing_wrangler=$((missing_wrangler + 1))
    fi
  done
  printf '\nPlanned execution: %d automated proofs selected\n' "$planned"
  if [ "$missing_bundle" -ne 0 ]; then
    printf '  without a Worker bundle: %d would be skipped and recorded\n' "$missing_bundle"
  fi
  if [ "$missing_binary" -ne 0 ]; then
    printf '  without the migration binary: %d would be skipped and recorded\n' "$missing_binary"
  fi
  if [ "$missing_wrangler" -ne 0 ]; then
    printf '  without pinned Wrangler: %d would be skipped and recorded\n' "$missing_wrangler"
  fi

  if [ "$DRY_RUN" -eq 1 ]; then
    printf '\nDry run: no D1 state, no R2 object and no proof was created or executed.\n'
  fi

  print_manifests "$HTTP_MANIFESTS" "$REALTIME_MANIFESTS"

  ALL_MANIFESTS=$(mktemp)
  cat "$HTTP_MANIFESTS" "$REALTIME_MANIFESTS" | sort -u > "$ALL_MANIFESTS"
  CANDIDATE_ONLY=$(mktemp)
  find "$SCENARIOS_DIR" -maxdepth 1 -type f -name '*.json' ! -name 'campaign.json' -printf '%f\n' | sort > "$CANDIDATE_ONLY.all"
  candidate_only_manifests "$ALL_MANIFESTS" "$CANDIDATE_ONLY.all" > "$CANDIDATE_ONLY"
  printf '\nCandidate-only manifests (present under scenarios/, not registered): %d\n' "$(wc -l < "$CANDIDATE_ONLY")"
  while IFS= read -r name; do
    printf '  candidate-only  crates/fullboard/migration/scenarios/%s\n' "$name"
  done < "$CANDIDATE_ONLY"
  rm -f "$ALL_MANIFESTS" "$CANDIDATE_ONLY" "$CANDIDATE_ONLY.all"
  exit "$CAMPAIGN_STATUS"
fi

[ -n "$WORK_DIR" ] || die "missing <work-dir> argument (use --dry-run to see the inventory)"
if [ -n "$BUNDLE" ]; then
  if [ -d "$BUNDLE" ]; then
    BUNDLE="$(cd -- "$BUNDLE" && pwd)"
  else
    warn "Worker bundle directory not found: $BUNDLE; dependent proofs will be skipped"
  fi
else
  warn "no Worker bundle directory supplied; bundle-dependent proofs will be skipped"
fi
mkdir -p "$WORK_DIR" || die "cannot create work directory: $WORK_DIR"
WORK_DIR="$(cd -- "$WORK_DIR" && pwd)"

for name in "${ONLY[@]}"; do
  if [ -z "${KIND[$name]+isset}" ]; then
    die "unknown proof: $name (use --list)"
  fi
done

preflight

SUMMARY_JSONL="$WORK_DIR/summary.jsonl"
SUMMARY_MD="$WORK_DIR/summary.md"
ROWS_FILE="$WORK_DIR/.summary-rows.md"
COMMANDS_FILE="$WORK_DIR/.summary-commands.md"
: > "$SUMMARY_JSONL"
: > "$ROWS_FILE"
: > "$COMMANDS_FILE"
STARTED="$(date -Iseconds)"

printf 'campaign: %d proofs, work directory %s\n' "${#ORDER[@]}" "$WORK_DIR"

for name in "${ORDER[@]}"; do
  if ! is_selected "$name"; then
    record_result "$name" "skipped" "not selected by --only" "-" "<not run>" "-"
    continue
  fi

  case "${MODE[$name]}" in
    seed)
      record_result "$name" "skipped" "${REASON[$name]}" "-" "<not run>" "-"
      ;;
    manual)
      command=$(manual_command "$name")
      record_result "$name" "manual" "${REASON[$name]}" "-" "$command" "-"
      printf 'manual  %s\n' "$name"
      ;;
    auto)
      if [ -n "$ABORT_NAME" ]; then
        record_result "$name" "skipped" "aborted after $ABORT_NAME failed" "-" "<not run>" "-"
        continue
      fi
      missing_reason=$(prereq_missing "$name")
      if [ -n "$missing_reason" ]; then
        command=$(command_hint "$name")
        record_result "$name" "skipped" "$missing_reason" "-" "$command" "-"
        printf 'skip    %s (%s)\n' "$name" "$missing_reason"
        continue
      fi
      printf 'run     %s ... ' "$name"
      if run_auto "$name"; then
        printf 'passed\n'
      else
        printf 'FAILED\n'
        FAILED_NAMES+=("$name")
        if [ "$KEEP_GOING" -eq 0 ]; then
          ABORT_NAME="$name"
        fi
      fi
      ;;
  esac
done

HTTP_MANIFESTS=$(mktemp)
REALTIME_MANIFESTS=$(mktemp)
trap 'rm -f "$HTTP_MANIFESTS" "$REALTIME_MANIFESTS"' EXIT
manifest_list "$PARITY_HTTP_SOURCE" "append_scenario_ids" > "$HTTP_MANIFESTS"
manifest_list "$PARITY_REALTIME_SOURCE" "scenario_ids" > "$REALTIME_MANIFESTS"
HTTP_COUNT=$(wc -l < "$HTTP_MANIFESTS")
REALTIME_COUNT=$(wc -l < "$REALTIME_MANIFESTS")

write_summary "$STARTED" "$HTTP_COUNT" "$REALTIME_COUNT"
rm -f "$ROWS_FILE" "$COMMANDS_FILE"

printf '\n%d passed, %d failed, %d manual, %d skipped\n' \
  "${STATUS_COUNT[passed]}" "${STATUS_COUNT[failed]}" \
  "${STATUS_COUNT[manual]}" "${STATUS_COUNT[skipped]}"
printf 'summary: %s\n' "$SUMMARY_MD"
printf 'jsonl:   %s\n' "$SUMMARY_JSONL"

if [ "${STATUS_COUNT[failed]}" -gt 0 ]; then
  exit 1
fi
exit 0