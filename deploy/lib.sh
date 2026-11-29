# Shared helpers for the Workers Builds scripts in deploy/. Sourced, not executed.
# The repository root, the selected environment and the commit being deployed.

set -euo pipefail

ROOT=$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)
WORKER="$ROOT/crates/fullboard/worker"
CONSOLE="$ROOT/apps/console"

# FULLBASE_ENV is a build variable set on each Workers Builds connection
# (mabza, vocostar or fullapp); it selects deploy/environments/<env>.env.
: "${FULLBASE_ENV:?set the FULLBASE_ENV build variable (mabza, vocostar or fullapp)}"
ENV_FILE="$ROOT/deploy/environments/$FULLBASE_ENV.env"
[[ -f "$ENV_FILE" ]] || { echo "unknown environment: $FULLBASE_ENV" >&2; exit 2; }
# shellcheck disable=SC1090
. "$ENV_FILE"

COMMIT=${WORKERS_CI_COMMIT_SHA:-$(git -C "$ROOT" rev-parse HEAD)}
BRANCH_NAME=${WORKERS_CI_BRANCH:-$(git -C "$ROOT" rev-parse --abbrev-ref HEAD)}

# Refuse to deploy an environment from a branch it does not belong to.
if [[ "$BRANCH_NAME" != "$BRANCH" ]]; then
  echo "environment $FULLBASE_ENV deploys from $BRANCH, not $BRANCH_NAME" >&2
  exit 3
fi

# Version tag and message shown in the dashboard and `wrangler deployments list`.
VERSION_TAG="${BRANCH_NAME}-${COMMIT:0:12}"
VERSION_MESSAGE="fullbase ${BRANCH_NAME} ${COMMIT}"

# The pinned Wrangler from the Worker's lockfile.
wrangler() { "$WORKER/node_modules/.bin/wrangler" "$@"; }

# Retry a deploy up to three times: a Cloudflare upload can drop mid-way, and redeploying
# the same version is idempotent.
deploy_with_retry() {
  local attempt
  for attempt in 1 2 3; do
    if wrangler deploy "$@"; then return 0; fi
    echo "wrangler deploy failed (attempt $attempt of 3)" >&2
    sleep $((attempt * 15))
  done
  return 1
}
