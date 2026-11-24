#!/usr/bin/env bash
#
# Cloudflare provisioning for the Rust Worker in crates/fullboard/worker.
#
# One job: bring the remote account to the state the tracked Wrangler
# configuration describes, in a fixed order, without editing tracked files and
# without ever printing a secret value.
#
# Modes (exactly one):
#   --check     Validate the credentials, the pinned Wrangler, the configuration
#               and the secret inputs, then print the resources that would be
#               created. No Cloudflare API call, nothing created.
#   --dry-run   Print the exact ordered commands for D1, R2, the queue and its
#               DLQ, D1 migrations, secrets, build and deploy. No Cloudflare API
#               call.
#   --apply     Create the resources idempotently, apply migrations, set the
#               secrets, build and deploy. Stops on the first failure. Requires
#               CLOUDFLARE_ACCOUNT_ID and CLOUDFLARE_API_TOKEN.
#
# Order: D1 -> R2 -> queues (DLQ first) -> config promotion -> migrations ->
# secrets -> build -> deploy -> verify. See docs/provisioning.md.
#
# Required environment for --apply:
#   CLOUDFLARE_ACCOUNT_ID   32 hex characters.
#   CLOUDFLARE_API_TOKEN    Token scoped to Workers, D1, R2, Queues, Durable
#                           Objects and (for mail) Email Sending.
#
# Optional environment:
#   FULLBOARD_WORKER_DIR              Worker directory override.
#   FULLBOARD_PROVISION_CONFIG        Wrangler config override.
#   FULLBOARD_PROVISION_WRANGLER      Wrangler binary override (version checked).
#   FULLBOARD_AUTH_EMAIL_FROM         AUTH_EMAIL_FROM value (non-secret sender).
#   FULLBOARD_DOMAIN                  _APP_DOMAIN value (host, no scheme).
#   FULLBOARD_CONSOLE_URL             _APP_CONSOLE_URL value (http(s) URL).
#   FULLBOARD_BASE_URL                Base URL for post-deploy health checks.
#   FULLBOARD_PROVISION_YES=1         Skip the interactive --apply confirmation.
#
# Options:
#   --secrets-file PATH   JSON object or dotenv file with secret values. The
#                         path is the only argument; values are never passed on
#                         argv. Uploaded with `wrangler secret bulk` when the
#                         Worker exists, otherwise attached to the first deploy.
#
# Exit status: 0 success, 1 an apply step failed or stopped, 2 usage or
# preflight blocker.
#
# The script never edits wrangler.toml. Because the tracked configuration names
# local resources and carries a placeholder database id, --apply creates the
# promoted resources, stops, and asks the operator to promote the config before
# it will apply migrations or deploy. A second --apply resumes.

set -euo pipefail

umask 077

# No telemetry, no update-check network call, no banner. The version is printed
# explicitly by --check and by the --apply preflight.
export WRANGLER_SEND_METRICS=false
export WRANGLER_HIDE_BANNER=true

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
REPO_ROOT="$(cd -- "$SCRIPT_DIR/../../.." && pwd -P)"
WORKER_DIR="${FULLBOARD_WORKER_DIR:-$REPO_ROOT/crates/fullboard/worker}"
WRANGLER_CONFIG="${FULLBOARD_PROVISION_CONFIG:-$WORKER_DIR/wrangler.toml}"
WRANGLER="${FULLBOARD_PROVISION_WRANGLER:-$WORKER_DIR/node_modules/.bin/wrangler}"
MIGRATIONS_DIR="$WORKER_DIR/migrations"
PACKAGE_JSON="$WORKER_DIR/package.json"

R2_ORDER=(FILES FUNCTIONS SITES BUILDS AVATARS)
REQUIRED_SECRETS=(_APP_OPENSSL_KEY_V1)
REQUIRED_VALUES=(AUTH_EMAIL_FROM _APP_DOMAIN _APP_CONSOLE_URL)
FORBIDDEN_NAMES=(
  _APP_MOCK_OIDC_PRIVATE_JWK
  APP_OAUTH2_FIXTURE_ORIGIN
  APP_SMTP_DNS_FIXTURE_ORIGIN
  APP_PROXY_FIXTURE_ORIGIN
)

MODE=""
SECRETS_FILE=""
BASE_URL="${FULLBOARD_BASE_URL:-}"

TMP_DIR="$(mktemp -d)"
FINDINGS="$TMP_DIR/findings"
BLOCKERS_PRE=()
BLOCKERS_GATE=()

cleanup() {
  rm -rf -- "$TMP_DIR"
}
trap cleanup EXIT

usage() {
  cat <<'EOF'
Usage: provision-cloudflare.sh <mode> [options]

Modes (exactly one):
  --check       Validate credentials, the pinned Wrangler, the configuration and
                the secret inputs; print the resources that would be created.
                No Cloudflare API call, nothing created.
  --dry-run     Print the exact ordered commands for D1, R2, queue + DLQ, D1
                migrations, secrets, build and deploy. No Cloudflare API call.
  --apply       Create resources idempotently, apply migrations, set secrets,
                build and deploy. Stops at the first failure. Requires
                CLOUDFLARE_ACCOUNT_ID and CLOUDFLARE_API_TOKEN.

Options:
  --secrets-file PATH   JSON object or dotenv file with secret values. Uploaded
                        with `wrangler secret bulk`; values are never passed on
                        argv and never printed.
  -h, --help            Print this help.

Environment: see the header of this script and docs/provisioning.md.

Exit status: 0 success, 1 an apply step failed or stopped, 2 usage or
preflight blocker.
EOF
}

log() { printf '%s\n' "$*"; }
say() { printf '%s\n' "$*"; }
warn() { printf 'warning: %s\n' "$*" >&2; }
die() { printf 'provision-cloudflare: %s\n' "$*" >&2; exit 1; }
usage_error() { printf 'provision-cloudflare: %s\n\n' "$*" >&2; usage >&2; exit 2; }

have() { command -v "$1" >/dev/null 2>&1; }

format_argv() {
  local arg out="" escaped=""
  for arg in "$@"; do
    if [ -n "$arg" ] && [[ "$arg" != *[!A-Za-z0-9_./:=@%+-]* ]]; then
      out+=" $arg"
    else
      escaped="${arg//\'/\'\\\'\'}"
      out+=" '$escaped'"
    fi
  done
  printf '%s' "${out# }"
}

if [ "$WRANGLER" = "$WORKER_DIR/node_modules/.bin/wrangler" ]; then
  WRANGLER_DISPLAY="./node_modules/.bin/wrangler"
else
  WRANGLER_DISPLAY="$WRANGLER"
fi

plan_wr() {
  say "$WRANGLER_DISPLAY $(format_argv "$@")"
}

# --- findings -------------------------------------------------------------

reset_findings() {
  BLOCKERS_PRE=()
  BLOCKERS_GATE=()
  : >"$FINDINGS"
}

# record <section> <status> <label> <detail> <phase>
# phase: pre (blocks any remote mutation), gate (blocks migrations/deploy),
#        none (informational only).
record() {
  local section="$1" status="$2" label="$3" detail="${4:-}" phase="${5:-none}"
  printf '%s\t%s\t%s\t%s\n' "$section" "$status" "$label" "$detail" >>"$FINDINGS"
  if [ "$status" = "fail" ]; then
    case "$phase" in
      pre) BLOCKERS_PRE+=("$label: $detail") ;;
      gate) BLOCKERS_GATE+=("$label: $detail") ;;
    esac
  fi
}

print_findings() {
  local section status label detail current=""
  while IFS=$'\t' read -r section status label detail; do
    if [ "$section" != "$current" ]; then
      say ""
      say "$section"
      current="$section"
    fi
    case "$status" in
      fail) printf '  %-34s FAIL  %s\n' "$label" "$detail" ;;
      warn) printf '  %-34s warn  %s\n' "$label" "$detail" ;;
      pass) printf '  %-34s pass  %s\n' "$label" "$detail" ;;
      info) printf '  %-34s info  %s\n' "$label" "$detail" ;;
      *) printf '  %-34s       %s\n' "$label" "$detail" ;;
    esac
  done <"$FINDINGS"
}

# --- configuration --------------------------------------------------------

CFG_WORKER_NAME=""
CFG_MAIN=""
CFG_COMPAT_DATE=""
CFG_ENV_SECTIONS=""
CFG_MIGRATION_FILES=0
CFG_D1_COUNT=0
CFG_D1_BINDING=""
CFG_D1_NAME=""
CFG_D1_ID=""
CFG_D1_MIGRATIONS=""
CFG_EMAIL_COUNT=0
CFG_LOADER_COUNT=0

declare -A CFG_R2=()
declare -A CFG_QUEUE=()
declare -A CFG_DLQ=()
declare -A CFG_VARS=()
declare -A R2_PROD=()
declare -a CFG_ROUTES=()
declare -a CFG_DO_TAGS=()

D1_PROD=""
QUEUE_PROD=""
DLQ_PROD=""

load_configuration() {
  local records="$TMP_DIR/config.records" errors="$TMP_DIR/config.errors"
  local kind key value
  if ! python3 - "$WRANGLER_CONFIG" "$MIGRATIONS_DIR" >"$records" 2>"$errors" <<'PY'
import pathlib
import sys
import tomllib


def emit(kind: str, key: object, value: object) -> None:
    text = "" if value is None else str(value)
    text = text.replace("\t", " ").replace("\n", " ")
    sys.stdout.write(f"{kind}\t{key}\t{text}\n")


def patterns(value: object):
    for entry in value or []:
        if isinstance(entry, str):
            yield entry
        elif isinstance(entry, dict):
            yield str(entry.get("pattern") or entry.get("name") or "")


def main() -> int:
    config_path = pathlib.Path(sys.argv[1])
    migrations_dir = pathlib.Path(sys.argv[2])
    try:
        with config_path.open("rb") as handle:
            raw = tomllib.load(handle)
    except OSError as error:
        sys.stderr.write(f"cannot read {config_path}: {error}\n")
        return 1
    except tomllib.TOMLDecodeError as error:
        sys.stderr.write(f"invalid TOML in {config_path}: {error}\n")
        return 1

    emit("meta", "name", raw.get("name"))
    emit("meta", "main", raw.get("main"))
    emit("meta", "compatibility_date", raw.get("compatibility_date"))
    emit("meta", "env_sections", ",".join(sorted((raw.get("env") or {}).keys())))

    for entry in raw.get("d1_databases") or []:
        binding = str(entry.get("binding", ""))
        emit("d1", binding, entry.get("database_name"))
        emit("d1_id", binding, entry.get("database_id"))
        emit("d1_migrations", binding, entry.get("migrations_dir"))

    for entry in raw.get("r2_buckets") or []:
        emit("r2", str(entry.get("binding", "")), entry.get("bucket_name"))

    queues = raw.get("queues") or {}
    for entry in queues.get("producers") or []:
        emit("queue", str(entry.get("binding", "")), entry.get("queue"))
    for entry in queues.get("consumers") or []:
        emit("consumer", str(entry.get("queue", "")), entry.get("dead_letter_queue"))

    for entry in raw.get("send_email") or []:
        emit("email", str(entry.get("name", "")), "")

    for entry in raw.get("worker_loaders") or []:
        emit("loader", str(entry.get("binding", "")), "")

    for name, value in (raw.get("vars") or {}).items():
        emit("var", str(name), value)

    for entry in raw.get("routes") or []:
        for pattern in patterns([entry]):
            emit("route", pattern, "")

    for entry in raw.get("custom_domains") or []:
        for pattern in patterns([entry]):
            emit("domain", pattern, "")

    for entry in raw.get("migrations") or []:
        if isinstance(entry, dict) and entry.get("tag"):
            classes = entry.get("new_sqlite_classes") or entry.get("new_classes") or []
            emit("do_tag", str(entry["tag"]), ",".join(str(item) for item in classes))

    count = len(list(migrations_dir.glob("*.sql"))) if migrations_dir.is_dir() else 0
    emit("meta", "migration_files", count)
    return 0


if __name__ == "__main__":
    sys.exit(main())
PY
  then
    sed 's/^/  /' "$errors" >&2
    printf 'provision-cloudflare: cannot parse %s\n' "$WRANGLER_CONFIG" >&2
    return 1
  fi

  while IFS=$'\t' read -r kind key value; do
    case "$kind" in
      meta)
        case "$key" in
          name) CFG_WORKER_NAME="$value" ;;
          main) CFG_MAIN="$value" ;;
          compatibility_date) CFG_COMPAT_DATE="$value" ;;
          env_sections) CFG_ENV_SECTIONS="$value" ;;
          migration_files) CFG_MIGRATION_FILES="$value" ;;
        esac
        ;;
      d1)
        CFG_D1_COUNT=$((CFG_D1_COUNT + 1))
        CFG_D1_BINDING="$key"
        CFG_D1_NAME="$value"
        ;;
      d1_id) CFG_D1_ID="$value" ;;
      d1_migrations) CFG_D1_MIGRATIONS="$value" ;;
      r2) CFG_R2["$key"]="$value" ;;
      queue) CFG_QUEUE["$key"]="$value" ;;
      consumer) CFG_DLQ["$key"]="$value" ;;
      var) CFG_VARS["$key"]="$value" ;;
      route) CFG_ROUTES+=("$key") ;;
      domain) CFG_ROUTES+=("$key") ;;
      email) CFG_EMAIL_COUNT=$((CFG_EMAIL_COUNT + 1)) ;;
      loader) CFG_LOADER_COUNT=$((CFG_LOADER_COUNT + 1)) ;;
      do_tag) CFG_DO_TAGS+=("$key") ;;
    esac
  done <"$records"

  D1_PROD="$(promoted_name "$CFG_D1_NAME")"
  QUEUE_PROD="$(promoted_name "${CFG_QUEUE[EVENTS]:-}")"
  DLQ_PROD="$(promoted_name "$(consumer_dlq_name)")"
  local binding
  for binding in "${R2_ORDER[@]}"; do
    R2_PROD["$binding"]="$(promoted_name "${CFG_R2[$binding]:-}")"
  done
}

consumer_dlq_name() {
  local producer="${CFG_QUEUE[EVENTS]:-}"
  if [ -z "$producer" ]; then
    return 0
  fi
  printf '%s' "${CFG_DLQ[$producer]:-}"
}

promoted_name() {
  local name="$1"
  case "$name" in
    *-local) printf '%s' "${name%-local}" ;;
    *) printf '%s' "$name" ;;
  esac
}

is_local_name() {
  case "$1" in
    *-local) return 0 ;;
    *) return 1 ;;
  esac
}

is_placeholder_id() {
  local digits="${1//-/}"
  [ -z "$digits" ] && return 0
  case "$digits" in
    *[!0]*) return 1 ;;
    *) return 0 ;;
  esac
}

is_database_id() {
  [[ "$1" =~ ^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$ ]]
}

is_account_id() {
  [[ "$1" =~ ^[0-9a-f]{32}$ ]]
}

# --- credential and tooling findings --------------------------------------

collect_credential_findings() {
  local account="${CLOUDFLARE_ACCOUNT_ID:-}" token="${CLOUDFLARE_API_TOKEN:-}" lower=""
  lower="$(printf '%s' "$account" | tr '[:upper:]' '[:lower:]')"
  if [ -z "$account" ]; then
    record credentials fail CLOUDFLARE_ACCOUNT_ID "not set" pre
  elif is_account_id "$lower"; then
    record credentials pass CLOUDFLARE_ACCOUNT_ID "set ($account)" none
  else
    record credentials fail CLOUDFLARE_ACCOUNT_ID "not 32 hex characters" pre
  fi

  if [ -z "$token" ]; then
    record credentials fail CLOUDFLARE_API_TOKEN "not set" pre
  elif [ ${#token} -ge 20 ] && [[ "$token" != *[[:space:]]* ]]; then
    record credentials pass CLOUDFLARE_API_TOKEN "set (${#token} characters, value never printed)" none
  else
    record credentials fail CLOUDFLARE_API_TOKEN "shorter than 20 characters or contains whitespace" pre
  fi
  record credentials info "token validity" "checked only by --apply (wrangler whoami); --check does not call the API" none
}

collect_tooling_findings() {
  if ! have python3; then
    record tooling fail "python3" "not found (3.11+ with tomllib is required)" pre
  else
    local version=""
    if version="$(python3 -c 'import sys, tomllib; print(sys.version.split()[0])' 2>/dev/null)"; then
      record tooling pass "python3 + tomllib" "$version" none
    else
      record tooling fail "python3 + tomllib" "tomllib is missing (Python 3.11+ required)" pre
    fi
  fi

  local pinned=""
  if ! have python3 || [ ! -f "$PACKAGE_JSON" ]; then
    record tooling fail "wrangler pin" "cannot read $PACKAGE_JSON" pre
  elif pinned="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1], encoding="utf-8"))["devDependencies"]["wrangler"])' "$PACKAGE_JSON" 2>/dev/null)" && [ -n "$pinned" ]; then
    record tooling pass "wrangler pin" "$pinned (package.json)" none
  else
    record tooling fail "wrangler pin" "no devDependencies.wrangler in package.json" pre
  fi

  if [ ! -x "$WRANGLER" ]; then
    record tooling fail "wrangler binary" "not executable: $WRANGLER (run npm ci in the Worker directory)" pre
    return 0
  fi
  record tooling pass "wrangler binary" "$WRANGLER" none

  local actual=""
  if ! actual="$("$WRANGLER" --version 2>/dev/null | head -n 1 | tr -d '\r')"; then
    record tooling fail "wrangler version" "wrangler --version failed" pre
    return 0
  fi
  if [ -n "$pinned" ] && [ "$actual" != "$pinned" ]; then
    record tooling fail "wrangler version" "$actual does not match the pinned $pinned" pre
  else
    record tooling pass "wrangler version" "$actual" none
  fi
}

# --- configuration findings ----------------------------------------------

collect_config_findings() {
  if [ ! -f "$WRANGLER_CONFIG" ]; then
    record config fail "wrangler config" "not found: $WRANGLER_CONFIG" pre
    return 0
  fi
  record config pass "wrangler config" "$WRANGLER_CONFIG" none

  if [ -n "$CFG_ENV_SECTIONS" ]; then
    record config fail "environment sections" "found [$CFG_ENV_SECTIONS]; this script resolves the top-level config only" pre
  else
    record config pass "environment sections" "none (single top-level config)" none
  fi

  if [ -z "$CFG_WORKER_NAME" ]; then
    record config fail "worker name" "missing top-level name" pre
  else
    record config pass "worker name" "$CFG_WORKER_NAME" none
  fi

  if [ -z "$CFG_MAIN" ]; then
    record config fail "worker entry point" "missing top-level main" pre
  elif [ ! -f "$WORKER_DIR/$CFG_MAIN" ]; then
    record config fail "worker entry point" "$CFG_MAIN does not exist under the Worker directory" pre
  else
    record config pass "worker entry point" "$CFG_MAIN" none
  fi

  if [ -n "$CFG_COMPAT_DATE" ]; then
    record config pass "compatibility date" "$CFG_COMPAT_DATE" none
  else
    record config fail "compatibility date" "missing top-level compatibility_date" pre
  fi

  if [ "$CFG_D1_COUNT" -ne 1 ]; then
    record config fail "d1 binding PLATFORM" "expected exactly one [[d1_databases]], found $CFG_D1_COUNT" pre
  elif [ "$CFG_D1_BINDING" != "PLATFORM" ]; then
    record config fail "d1 binding PLATFORM" "found binding '$CFG_D1_BINDING'" pre
  elif [ -z "$CFG_D1_NAME" ]; then
    record config fail "d1 database name" "empty" pre
  else
    record config info "d1 binding PLATFORM" "$CFG_D1_NAME" none
  fi

  if [ -n "$CFG_D1_MIGRATIONS" ] && [ -d "$WORKER_DIR/$CFG_D1_MIGRATIONS" ] && [ "$CFG_MIGRATION_FILES" -gt 0 ]; then
    record config pass "d1 migrations" "$CFG_MIGRATION_FILES files in $CFG_D1_MIGRATIONS" none
  else
    record config fail "d1 migrations" "migrations_dir '$CFG_D1_MIGRATIONS' is missing or has no .sql files" pre
  fi

  if is_placeholder_id "$CFG_D1_ID"; then
    record config fail "d1 database id" "placeholder (all zeros or empty); set the id from d1 info after creation" gate
  elif ! is_database_id "$CFG_D1_ID"; then
    record config fail "d1 database id" "not a UUID" gate
  else
    record config pass "d1 database id" "$CFG_D1_ID" none
  fi

  local binding name
  for binding in "${R2_ORDER[@]}"; do
    name="${CFG_R2[$binding]:-}"
    if [ -z "$name" ]; then
      record config fail "r2 binding $binding" "not declared" pre
    else
      record config info "r2 binding $binding" "$name -> ${R2_PROD[$binding]}" none
    fi
  done

  local producer="${CFG_QUEUE[EVENTS]:-}"
  if [ -z "$producer" ]; then
    record config fail "queue producer EVENTS" "not declared" pre
  else
    record config info "queue producer EVENTS" "$producer -> $QUEUE_PROD" none
  fi

  local consumer_dlq=""
  consumer_dlq="$(consumer_dlq_name)"
  if [ -z "$producer" ]; then
    record config fail "queue consumer" "no producer queue to consume" pre
  elif [ -z "${CFG_DLQ[$producer]+set}" ]; then
    record config fail "queue consumer" "no [[queues.consumers]] for $producer" pre
  elif [ -z "$consumer_dlq" ]; then
    record config fail "queue dead-letter" "consumer of $producer has no dead_letter_queue" pre
  else
    record config info "queue consumer" "$producer, dlq $consumer_dlq -> $DLQ_PROD" none
  fi

  if [ "${CFG_DO_TAGS[*]:-}" = "" ]; then
    record config fail "durable object migrations" "no [[migrations]] tags" pre
  else
    record config pass "durable object migrations" "${CFG_DO_TAGS[*]}" none
  fi

  if [ "${#CFG_ROUTES[@]}" -eq 0 ]; then
    record config fail "ingress" "no routes or custom_domains; the Worker is unreachable after deploy (deployment.md B1)" gate
  else
    record config pass "ingress" "${CFG_ROUTES[*]}" none
  fi

  local openssl_var="" openssl_in_vars=0
  for openssl_var in "${!CFG_VARS[@]}"; do
    if [ "$openssl_var" = "_APP_OPENSSL_KEY_V1" ] || [ "${openssl_var#_APP_OPENSSL_KEY_V}" != "$openssl_var" ]; then
      record config fail "secret hygiene" "$openssl_var is a plaintext [vars] entry; it must be a secret" pre
      openssl_in_vars=1
    fi
  done
  if [ "$openssl_in_vars" -eq 0 ]; then
    record config pass "secret hygiene" "_APP_OPENSSL_KEY_V* not declared in [vars]" none
  fi

  if [ "${CFG_VARS[APP_ENV]:-}" = "production" ]; then
    record config pass "APP_ENV" "production" none
  else
    record config warn "APP_ENV" "not 'production' in [vars]; webhook URL rules read it (deployment.md F10)" none
  fi

  if [ "$CFG_EMAIL_COUNT" -gt 0 ]; then
    record config info "send email binding" "declared; needs Email Sending and a verified sender" none
  else
    record config warn "send email binding" "not declared; mail routes answer 503" none
  fi

  if [ "$CFG_LOADER_COUNT" -gt 0 ]; then
    record config info "worker loader" "declared; requires the worker_loaders beta allowlist" none
  else
    record config warn "worker loader" "not declared; Functions and Sites return 501" none
  fi

  local local_count=0 promoted_total=0 name_to_check
  for name_to_check in "$CFG_D1_NAME" "${CFG_R2[FILES]:-}" "${CFG_R2[FUNCTIONS]:-}" \
    "${CFG_R2[SITES]:-}" "${CFG_R2[BUILDS]:-}" "${CFG_R2[AVATARS]:-}" "$producer" "$consumer_dlq"; do
    [ -n "$name_to_check" ] || continue
    promoted_total=$((promoted_total + 1))
    if is_local_name "$name_to_check"; then
      local_count=$((local_count + 1))
    fi
  done
  if [ "$local_count" -gt 0 ]; then
    record config fail "name promotion" "$local_count of $promoted_total names still end in -local" gate
  else
    record config pass "name promotion" "all $promoted_total names are promoted" none
  fi
}

collect_schema_finding() {
  if [ ! -x "$WRANGLER" ] || [ ! -f "$WRANGLER_CONFIG" ]; then
    return 0
  fi
  local directory="$TMP_DIR/schema" output="" bindings=0
  mkdir -p "$directory"
  if ! python3 - "$WRANGLER_CONFIG" "$directory/wrangler.toml" <<'PY'
import sys

source, destination = sys.argv[1], sys.argv[2]
lines, skip = [], False
for line in open(source, encoding="utf-8"):
    stripped = line.strip()
    if stripped.startswith("["):
        skip = stripped == "[build]"
    if not skip:
        lines.append(line)
open(destination, "w", encoding="utf-8").writelines(lines)
PY
  then
    record config fail "wrangler schema" "cannot prepare the build-free config copy" pre
    return 0
  fi

  local main="$CFG_MAIN" migrations="$CFG_D1_MIGRATIONS" link
  for link in "$main" "$migrations" "build" "node_modules"; do
    [ -n "$link" ] || continue
    [ -e "$WORKER_DIR/$link" ] || continue
    mkdir -p "$directory/$(dirname -- "$link")"
    ln -sfn "$WORKER_DIR/$link" "$directory/$link"
  done

  if ! output="$(cd -- "$directory" && "$WRANGLER" deploy --dry-run --no-bundle --outdir "$directory/out" 2>&1)"; then
    printf '%s\n' "$output" | tail -n 20 | sed 's/^/  /' >&2
    record config fail "wrangler schema" "deploy --dry-run --no-bundle failed (see above)" pre
    return 0
  fi
  bindings="$(printf '%s\n' "$output" | awk '/^env[.]/ { count++ } END { print count + 0 }')"
  record config pass "wrangler schema" "$bindings bindings (deploy --dry-run --no-bundle)" none
}

# --- secret inputs --------------------------------------------------------

declare -A SECRET_FILE_KEYS=()
SECRET_FILE_COUNT=0
SECRET_FILE_FORMAT=""
SECRET_FILE_MISSING=()
SECRET_FILE_EMPTY=()
SECRET_FILE_FORBIDDEN=()
SECRET_FILE_DEVELOPMENT=()
SECRET_FILE_NULLS=()
SECRET_FILE_STATE="none"

file_mode() {
  if stat -c '%a' "$1" >/dev/null 2>&1; then
    stat -c '%a' "$1"
  else
    stat -f '%Lp' "$1"
  fi
}

# secrets_query report <path> <required-names> | secrets_query get <path> <name>
# Reads a JSON object or a dotenv file. report prints key names only; get prints
# one value to stdout for the caller to pipe into `wrangler secret put`.
secrets_query() {
  python3 - "$1" "$2" "${3:-}" <<'PY'
import json
import pathlib
import sys


def load(path: pathlib.Path) -> tuple[dict[str, str], set[str]]:
    text = path.read_text(encoding="utf-8")
    if text.lstrip().startswith("{"):
        data = json.loads(text)
        if not isinstance(data, dict):
            raise ValueError("JSON root is not an object")
        nulls = {str(key) for key, value in data.items() if value is None}
        return {str(key): ("" if value is None else str(value)) for key, value in data.items()}, nulls
    values = {}
    for number, line in enumerate(text.splitlines(), 1):
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        if "=" not in stripped:
            raise ValueError(f"line {number}: expected KEY=VALUE")
        key, _, value = stripped.partition("=")
        key, value = key.strip(), value.strip()
        if len(value) >= 2 and value[0] == value[-1] and value[0] in "\"'":
            value = value[1:-1]
        if not key:
            raise ValueError(f"line {number}: empty key")
        values[key] = value
    return values, set()


def main() -> int:
    mode = sys.argv[1]
    path = pathlib.Path(sys.argv[2])
    if not path.is_file():
        sys.stderr.write(f"not a regular file: {path}\n")
        return 1
    try:
        text = path.read_text(encoding="utf-8")
        is_json = text.lstrip().startswith("{")
        values, nulls = load(path)
    except (OSError, ValueError, json.JSONDecodeError) as error:
        sys.stderr.write(f"cannot parse {path}: {error}\n")
        return 1

    if mode == "get":
        name = sys.argv[3]
        if name not in values:
            return 3
        sys.stdout.write(values[name])
        return 0

    sys.stdout.write(f"count={len(values)}\n")
    sys.stdout.write(f"format={'json' if is_json else 'dotenv'}\n")
    for key in sorted(values):
        sys.stdout.write(f"key={key}\n")
    for key in sorted(nulls):
        sys.stdout.write(f"null={key}\n")
    for key in sys.argv[3].split():
        if key not in values:
            sys.stdout.write(f"missing={key}\n")
        elif not values[key]:
            sys.stdout.write(f"empty={key}\n")
    if values.get("_APP_ENV") == "development":
        sys.stdout.write("development=_APP_ENV\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
PY
}

secrets_report() {
  secrets_query report "$1" "${REQUIRED_SECRETS[*]} ${REQUIRED_VALUES[*]}"
}

secrets_value() {
  secrets_query get "$1" "$2"
}

inspect_secrets_file() {
  SECRET_FILE_STATE="none"
  SECRET_FILE_FORMAT=""
  SECRET_FILE_KEYS=()
  SECRET_FILE_MISSING=()
  SECRET_FILE_EMPTY=()
  SECRET_FILE_FORBIDDEN=()
  SECRET_FILE_DEVELOPMENT=()
  SECRET_FILE_NULLS=()
  [ -n "$SECRETS_FILE" ] || return 0

  if [ ! -e "$SECRETS_FILE" ]; then
    SECRET_FILE_STATE="missing"
    return 0
  fi
  if [ ! -f "$SECRETS_FILE" ]; then
    SECRET_FILE_STATE="not-a-file"
    return 0
  fi

  local report="$TMP_DIR/secrets.report" line key
  if ! secrets_report "$SECRETS_FILE" >"$report" 2>"$TMP_DIR/secrets.err"; then
    SECRET_FILE_STATE="invalid"
    return 0
  fi
  SECRET_FILE_STATE="ok"
  while IFS='=' read -r key line; do
    case "$key" in
      count) SECRET_FILE_COUNT="$line" ;;
      format) SECRET_FILE_FORMAT="$line" ;;
      key) SECRET_FILE_KEYS["$line"]=1 ;;
      null) SECRET_FILE_NULLS+=("$line") ;;
      missing) SECRET_FILE_MISSING+=("$line") ;;
      empty) SECRET_FILE_EMPTY+=("$line") ;;
      development) SECRET_FILE_DEVELOPMENT+=("$line") ;;
    esac
  done <"$report"

  local name
  for name in "${FORBIDDEN_NAMES[@]}"; do
    if [ -n "${SECRET_FILE_KEYS[$name]:-}" ]; then
      SECRET_FILE_FORBIDDEN+=("$name")
    fi
  done
}

collect_secret_findings() {
  local name source
  if [ -n "$SECRETS_FILE" ]; then
    case "$SECRET_FILE_STATE" in
      missing) record secrets fail "--secrets-file" "not found: $SECRETS_FILE" pre; return 0 ;;
      not-a-file) record secrets fail "--secrets-file" "not a regular file: $SECRETS_FILE" pre; return 0 ;;
      invalid) record secrets fail "--secrets-file" "cannot parse (JSON object or KEY=VALUE expected)" pre; return 0 ;;
    esac
    record secrets pass "--secrets-file" "$SECRET_FILE_COUNT key(s), $SECRET_FILE_FORMAT, values never printed" none

    if [ "$SECRET_FILE_FORMAT" = "dotenv" ]; then
      record secrets warn "secrets-file format" "dotenv: Wrangler expands \$VAR and \${VAR} in values; prefer JSON" none
    fi
    if [ "${#SECRET_FILE_NULLS[@]}" -gt 0 ]; then
      record secrets warn "null values" "${SECRET_FILE_NULLS[*]} would be deleted from the Worker by secret bulk" none
    fi

    local mode=""
    mode="$(file_mode "$SECRETS_FILE")"
    if [ $((8#$mode & 8#077)) -ne 0 ]; then
      record secrets warn "--secrets-file mode" "readable by group or other ($mode); chmod 600 recommended" none
    else
      record secrets pass "--secrets-file mode" "$mode" none
    fi

    if [ "${#SECRET_FILE_FORBIDDEN[@]}" -gt 0 ]; then
      record secrets fail "forbidden names" "${SECRET_FILE_FORBIDDEN[*]} must never be uploaded to production" pre
    fi
    if [ "${#SECRET_FILE_DEVELOPMENT[@]}" -gt 0 ]; then
      record secrets fail "_APP_ENV" "the file sets _APP_ENV=development; mock routes would be enabled" pre
    fi
    if [ "${#SECRET_FILE_MISSING[@]}" -gt 0 ]; then
      record secrets warn "missing from file" "${SECRET_FILE_MISSING[*]} will be prompted or read from the environment" none
    fi
    if [ "${#SECRET_FILE_EMPTY[@]}" -gt 0 ]; then
      record secrets fail "empty values" "${SECRET_FILE_EMPTY[*]}" pre
    fi
  fi

  for name in "${REQUIRED_SECRETS[@]}" "${REQUIRED_VALUES[@]}"; do
    if [ "$name" != "_APP_OPENSSL_KEY_V1" ] && [ -n "${CFG_VARS[$name]:-}" ]; then
      record secrets pass "$name" "declared in [vars]; the script will not shadow it" none
      if [ -n "$SECRETS_FILE" ] && [ -n "${SECRET_FILE_KEYS[$name]:-}" ]; then
        record secrets warn "$name" "also in --secrets-file; the bulk upload creates a secret that shadows the var" none
      fi
      continue
    fi
    source="$(secret_source "$name")"
    case "$source" in
      file) record secrets pass "$name" "from --secrets-file" none ;;
      env) record secrets pass "$name" "from the environment" none ;;
      prompt)
        if [ -t 0 ] && [ -t 1 ]; then
          record secrets pass "$name" "interactive prompt (input hidden)" none
        else
          record secrets warn "$name" "not in --secrets-file or the environment; --apply needs a TTY" none
        fi
        ;;
      *) record secrets warn "$name" "no source" none ;;
    esac
  done
}

environment_name() {
  case "$1" in
    AUTH_EMAIL_FROM) printf 'FULLBOARD_AUTH_EMAIL_FROM' ;;
    _APP_DOMAIN) printf 'FULLBOARD_DOMAIN' ;;
    _APP_CONSOLE_URL) printf 'FULLBOARD_CONSOLE_URL' ;;
    *) printf '' ;;
  esac
}

secret_source() {
  local name="$1" variable=""
  if [ "$name" != "_APP_OPENSSL_KEY_V1" ] && [ -n "${CFG_VARS[$name]:-}" ]; then
    printf 'vars'
    return
  fi
  if [ -n "$SECRETS_FILE" ] && [ "$SECRET_FILE_STATE" = "ok" ] && [ -n "${SECRET_FILE_KEYS[$name]:-}" ]; then
    printf 'file'
    return
  fi
  variable="$(environment_name "$name")"
  if [ -n "$variable" ] && [ -n "${!variable:-}" ]; then
    printf 'env'
    return
  fi
  printf 'prompt'
}

value_from_environment() {
  local variable=""
  variable="$(environment_name "$1")"
  [ -n "$variable" ] || return 0
  printf '%s' "${!variable:-}"
}

validate_value() {
  local name="$1" value="$2"
  case "$name" in
    _APP_OPENSSL_KEY_V1)
      [ ${#value} -ge 32 ] || return 1
      [ "$value" != "your-secret-key" ] || return 1
      [ "$value" != "replace-with-a-32-byte-test-key" ] || return 1
      ;;
    AUTH_EMAIL_FROM)
      case "$value" in
        *@*.*) ;;
        *) return 1 ;;
      esac
      [[ "$value" != *[[:space:]]* ]] || return 1
      ;;
    _APP_DOMAIN)
      [ -n "$value" ] || return 1
      case "$value" in
        *://* | */* | *[[:space:]]*) return 1 ;;
      esac
      ;;
    _APP_CONSOLE_URL)
      case "$value" in
        http://* | https://*) ;;
        *) return 1 ;;
      esac
      [[ "$value" != *[[:space:]]* ]] || return 1
      ;;
  esac
  return 0
}

validate_rule() {
  case "$1" in
    _APP_OPENSSL_KEY_V1) printf 'at least 32 characters, not the tracked placeholder' ;;
    AUTH_EMAIL_FROM) printf 'an addr-spec such as noreply@example.com' ;;
    _APP_DOMAIN) printf 'a host without a scheme or path, such as api.example.com' ;;
    _APP_CONSOLE_URL) printf 'an http(s) URL' ;;
    *) printf 'a non-empty value' ;;
  esac
}

# --- remote helpers -------------------------------------------------------

wr() {
  ( cd -- "$WORKER_DIR" && "$WRANGLER" "$@" )
}

wrangler_capture() {
  ( cd -- "$WORKER_DIR" && "$WRANGLER" "$@" 2>&1 )
}

wrangler_json() {
  local destination="$1"
  shift
  ( cd -- "$WORKER_DIR" && "$WRANGLER" "$@" ) >"$destination"
}

# `secret put` creates a draft Worker when the script is missing; `secret bulk`
# does not. Probe once so the first run can attach the secrets file to the
# deploy instead of failing on `secret bulk`.
worker_exists() {
  local output=""
  if output="$(wrangler_capture secret list --format json)"; then
    return 0
  fi
  case "$output" in
    *10007* | *10090* | *"not found"* | *"does not exist"* | *"couldn't find"*) return 1 ;;
  esac
  printf '%s\n' "$output" >&2
  die "cannot read the secret list for $CFG_WORKER_NAME"
}

run_step() {
  local description="$1"
  shift
  say "  $description"
  if ! "$@"; then
    die "command failed: $(format_argv "$@")"
  fi
}

already_exists() {
  local text=""
  text="$(printf '%s' "$1" | tr '[:upper:]' '[:lower:]')"
  case "$text" in
    *"already exists"* | *"already exist"* | *"duplicate"* | *"conflict"* | *"10004"*) return 0 ;;
  esac
  return 1
}

listing_has_name() {
  awk -v name="$2" '
    { for (i = 1; i <= NF; i++) if ($i == name) { found = 1; exit } }
    END { exit(found ? 0 : 1) }
  ' "$1"
}

d1_id_for() {
  local name="$1" listing="$TMP_DIR/d1.json"
  if ! wrangler_json "$listing" d1 list --json; then
    return 1
  fi
  python3 - "$name" "$listing" <<'PY'
import json
import sys

name, path = sys.argv[1], sys.argv[2]
try:
    with open(path, encoding="utf-8") as handle:
        data = json.load(handle)
except (OSError, json.JSONDecodeError):
    sys.exit(1)
items = data if isinstance(data, list) else (data.get("result") or data.get("databases") or [])
for item in items:
    if isinstance(item, dict) and item.get("name") == name:
        value = item.get("uuid") or item.get("id") or item.get("database_id") or ""
        sys.stdout.write(str(value))
        break
PY
}

ensure_d1() {
  local name="$1" identifier="" output=""
  say "  D1 database $name"
  if identifier="$(d1_id_for "$name")" && [ -n "$identifier" ]; then
    say "    exists  $identifier"
    D1_ID="$identifier"
    return 0
  fi
  if ! output="$(wrangler_capture d1 create "$name")"; then
    if already_exists "$output"; then
      warn "d1 create reported an existing database; reading its id"
    else
      printf '%s\n' "$output" >&2
      die "wrangler d1 create $name failed"
    fi
  else
    say "    created"
  fi
  if ! identifier="$(d1_id_for "$name")" || [ -z "$identifier" ]; then
    die "cannot read the id of D1 database $name (wrangler d1 list --json)"
  fi
  D1_ID="$identifier"
  say "    database_id $D1_ID"
}

ensure_r2() {
  local name="$1" listing="$TMP_DIR/r2.txt" output=""
  if [ "$R2_LISTED" -eq 0 ]; then
    if ! wrangler_json "$listing" r2 bucket list; then
      die "wrangler r2 bucket list failed"
    fi
    R2_LISTED=1
  fi
  if listing_has_name "$listing" "$name"; then
    say "    exists  $name"
    return 0
  fi
  if ! output="$(wrangler_capture r2 bucket create "$name")"; then
    if already_exists "$output"; then
      say "    exists  $name"
      return 0
    fi
    printf '%s\n' "$output" >&2
    die "wrangler r2 bucket create $name failed"
  fi
  say "    created $name"
}

ensure_queue() {
  local name="$1" listing="$TMP_DIR/queues.txt" output=""
  if [ "$QUEUE_LISTED" -eq 0 ]; then
    if ! wrangler_json "$listing" queues list; then
      die "wrangler queues list failed"
    fi
    QUEUE_LISTED=1
  fi
  if listing_has_name "$listing" "$name"; then
    say "    exists  $name"
    return 0
  fi
  if ! output="$(wrangler_capture queues create "$name")"; then
    if already_exists "$output"; then
      say "    exists  $name"
      return 0
    fi
    printf '%s\n' "$output" >&2
    die "wrangler queues create $name failed"
  fi
  say "    created $name"
}

applied_migrations() {
  local output="$TMP_DIR/applied.json"
  if ! wrangler_json "$output" d1 execute PLATFORM --remote --yes --json \
    --command "SELECT count(*) AS applied FROM d1_migrations;"; then
    return 1
  fi
  python3 - "$output" <<'PY'
import json
import sys

try:
    with open(sys.argv[1], encoding="utf-8") as handle:
        data = json.load(handle)
except (OSError, json.JSONDecodeError):
    sys.exit(1)
rows = []
if isinstance(data, list):
    for entry in data:
        if isinstance(entry, dict) and isinstance(entry.get("results"), list):
            rows.extend(entry["results"])
if not rows:
    sys.exit(1)
sys.stdout.write(str(rows[0].get("applied")))
PY
}

# --- plan output ----------------------------------------------------------

print_resource_plan() {
  say ""
  say "resources the script would ensure exist (created only when absent):"
  printf '  %-8s %s\n' "D1" "$D1_PROD (from $CFG_D1_NAME)"
  local binding
  binding="${R2_ORDER[0]}"
  printf '  %-8s %s (from %s)\n' "R2" "${R2_PROD[$binding]}" "${CFG_R2[$binding]:-?}"
  for binding in "${R2_ORDER[@]:1}"; do
    printf '  %-8s %s (from %s)\n' "" "${R2_PROD[$binding]}" "${CFG_R2[$binding]:-?}"
  done
  printf '  %-8s %s (DLQ, created first)\n' "queue" "$DLQ_PROD"
  printf '  %-8s %s\n' "queue" "$QUEUE_PROD"
  printf '  %-8s %s\n' "worker" "$CFG_WORKER_NAME"
  printf '  %-8s %s\n' "migrations" "$CFG_MIGRATION_FILES files -> PLATFORM (remote)"
  printf '  %-8s %s, %s, %s, %s\n' "secrets" "${REQUIRED_SECRETS[0]}" \
    "${REQUIRED_VALUES[0]}" "${REQUIRED_VALUES[1]}" "${REQUIRED_VALUES[2]}"
}

print_promotion_edits() {
  say ""
  say "config promotion required before migrations and deploy (the script never edits tracked files):"
  say "  [[d1_databases]] database_id = \"<uuid from: $WRANGLER_DISPLAY d1 info $D1_PROD --json>\""
  if [ "$CFG_D1_NAME" != "$D1_PROD" ]; then
    say "  [[d1_databases]] database_name  $CFG_D1_NAME -> $D1_PROD"
  fi
  local binding
  for binding in "${R2_ORDER[@]}"; do
    if [ "${CFG_R2[$binding]:-}" != "${R2_PROD[$binding]}" ]; then
      say "  [[r2_buckets]] $binding  ${CFG_R2[$binding]:-?} -> ${R2_PROD[$binding]}"
    fi
  done
  if [ -n "${CFG_QUEUE[EVENTS]:-}" ] && [ "${CFG_QUEUE[EVENTS]}" != "$QUEUE_PROD" ]; then
    say "  [[queues.producers]] queue  ${CFG_QUEUE[EVENTS]} -> $QUEUE_PROD"
  fi
  if [ -n "$(consumer_dlq_name)" ] && [ "$(consumer_dlq_name)" != "$DLQ_PROD" ]; then
    say "  [[queues.consumers]] queue + dead_letter_queue  ${CFG_QUEUE[EVENTS]:-?} / $(consumer_dlq_name) -> $QUEUE_PROD / $DLQ_PROD"
  fi
  if [ "${#CFG_ROUTES[@]}" -eq 0 ]; then
    say "  routes or custom_domains for the API host (deployment.md B1, e.g. routes = [{ pattern = \"api.example.com\", custom_domain = true }])"
  fi
  say "  see docs/provisioning.md and docs/deployment.md section 15.3"
}

print_dry_run() {
  say "provision-cloudflare: dry-run - no Cloudflare API call, nothing created"
  say ""
  say "Every command runs from the Worker directory below with WRANGLER_SEND_METRICS=false"
  say "and WRANGLER_HIDE_BANNER=true. Values are never printed or passed on argv."
  say ""
  say "cd $WORKER_DIR"

  say ""
  say "# 0. identity (remote, read-only)"
  plan_wr whoami

  say ""
  say "# 1. D1: create only when absent, then read the id"
  plan_wr d1 list --json
  plan_wr d1 create "$D1_PROD"
  plan_wr d1 info "$D1_PROD" --json

  say ""
  say "# 2. R2 buckets: create only when absent"
  plan_wr r2 bucket list
  local binding
  for binding in "${R2_ORDER[@]}"; do
    plan_wr r2 bucket create "${R2_PROD[$binding]}"
  done

  say ""
  say "# 3. Queues: the DLQ first, so the consumer's dead_letter_queue always exists"
  plan_wr queues list
  plan_wr queues create "$DLQ_PROD"
  plan_wr queues create "$QUEUE_PROD"

  say ""
  say "# 4. Config promotion (manual; the script never edits wrangler.toml)"
  say "#    Set database_id and the promoted names above, then rerun --apply."
  say "#    --apply stops here when the config still names -local resources."

  say ""
  say "# 5. D1 migrations (remote), before the first request"
  plan_wr d1 migrations list PLATFORM --remote
  plan_wr d1 migrations apply PLATFORM --remote --force
  plan_wr d1 execute PLATFORM --remote --yes --json \
    --command "SELECT count(*) AS applied FROM d1_migrations;"

  say ""
  say "# 6. Secrets: values come from stdin or --secrets-file, never argv"
  plan_wr secret list --format json
  say "#    read-only probe; decides how a --secrets-file bundle is uploaded"
  if [ -n "$SECRETS_FILE" ]; then
    say "#    existing Worker:"
    plan_wr secret bulk "$SECRETS_FILE"
    say "#    first run (Worker missing): skip bulk; the file rides with the deploy in step 8"
  fi
  local name env_name
  for name in "${REQUIRED_SECRETS[@]}" "${REQUIRED_VALUES[@]}"; do
    case "$(secret_source "$name")" in
      file) : ;;
      vars)
        say "# $name is declared in [vars]; skipped"
        ;;
      env)
        env_name="$(environment_name "$name")"
        say "# $name comes from \$$env_name; the value stays out of argv"
        say "printf '%s' \"\$$env_name\" | $WRANGLER_DISPLAY secret put $name"
        ;;
      prompt)
        say "$WRANGLER_DISPLAY secret put $name   # hidden interactive prompt"
        ;;
    esac
  done

  say ""
  say "# 7. Build: runs the config [build] hook and bundles; no upload"
  plan_wr deploy --dry-run

  say ""
  say "# 8. Deploy: re-runs the cached build, uploads, applies DO migrations"
  if [ -n "$SECRETS_FILE" ]; then
    say "#    first run (Worker missing), secrets applied with the version:"
    plan_wr deploy --secrets-file "$SECRETS_FILE" --message "provision-cloudflare.sh <UTC timestamp>"
    say "#    existing Worker:"
  fi
  plan_wr deploy --message "provision-cloudflare.sh <UTC timestamp>"

  say ""
  say "# 9. Verify"
  plan_wr deployments list
  plan_wr secret list --format json
  if [ -n "$BASE_URL" ]; then
    say "curl -fsS $BASE_URL/v1/health"
    say "curl -fsS $BASE_URL/v1/health/db"
    say "curl -fsS $BASE_URL/v1/health/storage"
    say "curl -fsS $BASE_URL/v1/health/cache"
    say "curl -fsS $BASE_URL/v1/health/pubsub"
  else
    say "# set FULLBOARD_BASE_URL to add the HTTP health checks"
  fi

  print_promotion_edits
}

# --- apply preflight ------------------------------------------------------

confirm_apply() {
  if [ "${FULLBOARD_PROVISION_YES:-0}" = "1" ]; then
    return 0
  fi
  if [ ! -t 0 ]; then
    die "refusing to apply without confirmation: stdin is not a TTY (set FULLBOARD_PROVISION_YES=1 for CI)"
  fi
  local answer=""
  printf 'Type the Worker name (%s) to provision: ' "$CFG_WORKER_NAME" >&2
  read -r answer
  if [ "$answer" != "$CFG_WORKER_NAME" ]; then
    die "aborted"
  fi
}

apply_preflight() {
  local version="unknown"
  version="$("$WRANGLER" --version 2>/dev/null | head -n 1 | tr -d '\r' || true)"
  say "provision-cloudflare: apply"
  say "  account   ${CLOUDFLARE_ACCOUNT_ID:-<unset>}"
  say "  worker    $CFG_WORKER_NAME"
  say "  config    $WRANGLER_CONFIG"
  say "  wrangler  ${version:-unknown} (pinned)"
  say ""

  if [ "${#BLOCKERS_PRE[@]}" -gt 0 ]; then
    local blocker
    for blocker in "${BLOCKERS_PRE[@]}"; do
      printf '  blocker: %s\n' "$blocker" >&2
    done
    printf 'provision-cloudflare: preflight failed; nothing was created (run --check for the full report)\n' >&2
    exit 2
  fi

  say "  verifying the token against the account (wrangler whoami)"
  if ! wrangler_capture whoami; then
    die "wrangler whoami failed; check CLOUDFLARE_API_TOKEN and its scopes"
  fi
  say ""
  confirm_apply
}

# --- apply stages ---------------------------------------------------------

D1_ID=""
R2_LISTED=0
QUEUE_LISTED=0
DEPLOY_SECRETS_FILE=""

stage_resources() {
  say ""
  say "stage 1/6: resources"
  ensure_d1 "$D1_PROD"
  say "  R2 buckets"
  local binding
  for binding in "${R2_ORDER[@]}"; do
    ensure_r2 "${R2_PROD[$binding]}"
  done
  say "  queues"
  ensure_queue "$DLQ_PROD"
  ensure_queue "$QUEUE_PROD"
}

gate_promotion() {
  local problems=() binding
  if is_placeholder_id "$CFG_D1_ID"; then
    problems+=("[[d1_databases]] database_id is the placeholder; set it to $D1_ID")
  elif ! is_database_id "$CFG_D1_ID"; then
    problems+=("[[d1_databases]] database_id is not a UUID")
  elif [ "$(printf '%s' "$CFG_D1_ID" | tr '[:upper:]' '[:lower:]')" != "$(printf '%s' "$D1_ID" | tr '[:upper:]' '[:lower:]')" ]; then
    problems+=("[[d1_databases]] database_id does not match the provisioned database ($D1_ID)")
  fi
  if [ "$CFG_D1_NAME" != "$D1_PROD" ]; then
    problems+=("[[d1_databases]] database_name: $CFG_D1_NAME -> $D1_PROD")
  fi
  for binding in "${R2_ORDER[@]}"; do
    if [ "${CFG_R2[$binding]:-}" != "${R2_PROD[$binding]}" ]; then
      problems+=("[[r2_buckets]] $binding: ${CFG_R2[$binding]:-?} -> ${R2_PROD[$binding]}")
    fi
  done
  if [ "${CFG_QUEUE[EVENTS]:-}" != "$QUEUE_PROD" ]; then
    problems+=("[[queues.producers]] queue: ${CFG_QUEUE[EVENTS]:-?} -> $QUEUE_PROD")
  fi
  if [ "$(consumer_dlq_name)" != "$DLQ_PROD" ]; then
    problems+=("[[queues.consumers]] queue and dead_letter_queue -> $QUEUE_PROD / $DLQ_PROD")
  fi
  if [ "${#CFG_ROUTES[@]}" -eq 0 ]; then
    problems+=("add routes or custom_domains for the API host (deployment.md B1)")
  fi

  if [ "${#problems[@]}" -eq 0 ]; then
    return 0
  fi

  say ""
  say "stopping: the config is not promoted for the resources just created."
  say "No migration was applied and nothing was deployed. Edit $WRANGLER_CONFIG:"
  local problem
  for problem in "${problems[@]}"; do
    say "  - $problem"
  done
  say ""
  say "The tracked config is intentionally never edited by this script."
  say "Rerun --apply after the edit; resource creation is idempotent."
  die "config promotion required (docs/provisioning.md section 5)"
}

stage_migrations() {
  say ""
  say "stage 2/6: D1 migrations"
  run_step "wrangler d1 migrations list PLATFORM --remote" wr d1 migrations list PLATFORM --remote
  run_step "wrangler d1 migrations apply PLATFORM --remote --force" \
    wr d1 migrations apply PLATFORM --remote --force

  local applied=""
  if ! applied="$(applied_migrations)"; then
    die "cannot read d1_migrations from the remote database"
  fi
  if [ "$applied" != "$CFG_MIGRATION_FILES" ]; then
    die "d1_migrations has $applied rows, expected $CFG_MIGRATION_FILES migration files"
  fi
  say "  $applied of $CFG_MIGRATION_FILES migrations applied"
}

declare -a SET_SECRETS=()

prompt_secret() {
  local name="$1" value=""
  if [ ! -t 0 ] || [ ! -t 1 ]; then
    die "$name must come from --secrets-file or an interactive terminal"
  fi
  printf '  %s (input hidden): ' "$name" >&2
  read -r -s value
  printf '\n' >&2
  printf '%s' "$value"
}

put_secret() {
  local name="$1" value="$2"
  if ! printf '%s' "$value" | ( cd -- "$WORKER_DIR" && "$WRANGLER" secret put "$name" ) >/dev/null; then
    die "wrangler secret put $name failed"
  fi
  say "  set $name"
  SET_SECRETS+=("$name")
}

stage_secrets() {
  say ""
  say "stage 3/6: secrets and runtime values"
  local worker_present=0
  if worker_exists; then
    worker_present=1
  fi
  if [ -n "$SECRETS_FILE" ]; then
    if [ "$worker_present" -eq 1 ]; then
      run_step "wrangler secret bulk (values stay in the file)" wr secret bulk "$SECRETS_FILE"
    else
      say "  Worker does not exist yet: the secret bundle rides with the first deploy"
      DEPLOY_SECRETS_FILE="$SECRETS_FILE"
    fi
  fi

  local name source value
  for name in "${REQUIRED_SECRETS[@]}" "${REQUIRED_VALUES[@]}"; do
    if [ "$name" != "_APP_OPENSSL_KEY_V1" ] && [ -n "${CFG_VARS[$name]:-}" ]; then
      say "  $name declared in [vars]; skipped"
      continue
    fi
    if [ -n "$SECRETS_FILE" ] && [ -n "${SECRET_FILE_KEYS[$name]:-}" ]; then
      say "  $name covered by the secret bundle"
      SET_SECRETS+=("$name")
      continue
    fi
    source="$(secret_source "$name")"
    case "$source" in
      file)
        if ! value="$(secrets_value "$SECRETS_FILE" "$name")"; then
          die "cannot read $name from $SECRETS_FILE"
        fi
        ;;
      env)
        value="$(value_from_environment "$name")"
        ;;
      *)
        value="$(prompt_secret "$name")"
        ;;
    esac
    if [ -z "$value" ]; then
      die "$name is empty"
    fi
    if ! validate_value "$name" "$value"; then
      die "$name is invalid: expected $(validate_rule "$name") (value not printed)"
    fi
    put_secret "$name" "$value"
    unset value
  done
}

verify_secret_names() {
  if [ "${#SET_SECRETS[@]}" -eq 0 ]; then
    say "  no secrets were set by this run; nothing to verify"
    return 0
  fi
  local output="$TMP_DIR/secrets.json"
  if ! wrangler_json "$output" secret list --format json; then
    die "wrangler secret list failed"
  fi
  if ! python3 - "$output" "${SET_SECRETS[@]}" <<'PY'
import json
import sys

path, expected = sys.argv[1], sys.argv[2:]
try:
    with open(path, encoding="utf-8") as handle:
        data = json.load(handle)
except (OSError, json.JSONDecodeError) as error:
    sys.stderr.write(f"cannot parse secret list: {error}\n")
    sys.exit(1)
names = {item.get("name") for item in data if isinstance(item, dict)} if isinstance(data, list) else set()
missing = [name for name in expected if name not in names]
if missing:
    sys.stderr.write("missing from the Worker: " + ", ".join(missing) + "\n")
    sys.exit(1)
print("  secrets present: " + ", ".join(expected))
PY
  then
    die "secret verification failed"
  fi
}

stage_build() {
  say ""
  say "stage 4/6: build"
  run_step "wrangler deploy --dry-run (runs the [build] hook, no upload)" wr deploy --dry-run
}

stage_deploy() {
  say ""
  say "stage 5/6: deploy"
  local message=""
  message="provision-cloudflare.sh $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  if [ -n "$DEPLOY_SECRETS_FILE" ]; then
    run_step "wrangler deploy with the secret bundle" \
      wr deploy --secrets-file "$DEPLOY_SECRETS_FILE" --message "$message"
  else
    run_step "wrangler deploy" wr deploy --message "$message"
  fi
}

stage_verify() {
  say ""
  say "stage 6/6: verify"
  run_step "wrangler deployments list" wr deployments list
  verify_secret_names
  if [ -z "$BASE_URL" ]; then
    say "  FULLBOARD_BASE_URL not set; HTTP health checks skipped"
    return 0
  fi
  if ! have curl; then
    warn "curl not found; HTTP health checks skipped"
    return 0
  fi
  local path code
  for path in /v1/health /v1/health/db /v1/health/storage /v1/health/cache /v1/health/pubsub; do
    code="$(curl -s -o /dev/null -w '%{http_code}' --max-time 20 "$BASE_URL$path" || printf '000')"
    if [ "$code" != "200" ]; then
      die "$BASE_URL$path returned $code"
    fi
    say "  200 $path"
  done
}

apply() {
  apply_preflight
  stage_resources
  gate_promotion
  stage_migrations
  stage_secrets
  stage_build
  stage_deploy
  stage_verify
  say ""
  say "done: $CFG_WORKER_NAME is provisioned and deployed."
  say "next: docs/operations.md section 2 (health signals) and section 8 (key rotation)"
}

# --- modes ----------------------------------------------------------------

check() {
  say "provision-cloudflare: check"
  say "config: $WRANGLER_CONFIG"
  say "no Cloudflare API call, nothing created, no secret value read"
  collect_credential_findings
  collect_tooling_findings
  collect_config_findings
  collect_schema_finding
  collect_secret_findings
  print_findings
  print_resource_plan
  print_promotion_edits
  say ""
  if [ "${#BLOCKERS_PRE[@]}" -gt 0 ] || [ "${#BLOCKERS_GATE[@]}" -gt 0 ]; then
    local index=0 blocker
    if [ "${#BLOCKERS_PRE[@]}" -gt 0 ]; then
      say "result: ${#BLOCKERS_PRE[@]} blocker(s) before any remote mutation"
      for blocker in "${BLOCKERS_PRE[@]}"; do
        index=$((index + 1))
        say "  $index. $blocker"
      done
    fi
    if [ "${#BLOCKERS_GATE[@]}" -gt 0 ]; then
      say "result: ${#BLOCKERS_GATE[@]} blocker(s) after resource creation"
      for blocker in "${BLOCKERS_GATE[@]}"; do
        index=$((index + 1))
        say "  $index. $blocker"
      done
    fi
    return 2
  fi
  say "result: ready for --apply"
  return 0
}

dry_run() {
  say "provision-cloudflare: dry-run"
  print_dry_run
  say ""
  say "result: plan printed; no Cloudflare API call, nothing created"
}

# --- main -----------------------------------------------------------------

while [ "$#" -gt 0 ]; do
  case "$1" in
    --check | --dry-run | --apply)
      if [ -n "$MODE" ]; then
        usage_error "choose exactly one of --check, --dry-run, --apply"
      fi
      MODE="${1#--}"
      ;;
    --secrets-file)
      shift
      [ "$#" -gt 0 ] || usage_error "--secrets-file needs a path"
      SECRETS_FILE="$1"
      ;;
    --secrets-file=*)
      SECRETS_FILE="${1#*=}"
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      usage_error "unknown argument: $1"
      ;;
  esac
  shift
done

[ -n "$MODE" ] || usage_error "choose one of --check, --dry-run, --apply"

if [ -n "$SECRETS_FILE" ]; then
  case "$SECRETS_FILE" in
    /*) ;;
    *)
      if [ ! -d "$(dirname -- "$SECRETS_FILE")" ]; then
        usage_error "--secrets-file directory does not exist: $(dirname -- "$SECRETS_FILE")"
      fi
      SECRETS_FILE="$(cd -- "$(dirname -- "$SECRETS_FILE")" && pwd -P)/$(basename -- "$SECRETS_FILE")"
      ;;
  esac
fi
BASE_URL="${BASE_URL%/}"

if ! have python3 || ! python3 -c 'import tomllib' >/dev/null 2>&1; then
  printf 'provision-cloudflare: python3 3.11+ with tomllib is required\n' >&2
  exit 2
fi

load_configuration || exit 2
inspect_secrets_file

reset_findings
case "$MODE" in
  check)
    check
    ;;
  dry-run)
    dry_run
    ;;
  apply)
    collect_credential_findings
    collect_tooling_findings
    collect_config_findings
    collect_schema_finding
    collect_secret_findings
    apply
    ;;
esac