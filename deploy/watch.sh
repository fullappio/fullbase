#!/usr/bin/env bash
# Continuous deployment of fullbase from this machine (mabzawork).
#
# Run every two minutes by the systemd user timer that deploy/install-watcher.sh installs.
# For each branch of https://github.com/fullappio/fullbase (`dev`, `main`) whose head moved,
# it checks the commit out in its own clone, builds the API once, then deploys the API and
# the Console to every environment of that branch (deploy/environments/*.env, BRANCH=...).
# Only pushed commits on those two branches deploy: pull requests and forks never do.
# The result is posted on the commit as the `fullbase/deploy` status.
#
# State, clone, Cargo target and logs: ~/.local/share/fullbase-deploy/.
# Cloudflare: the Wrangler login of this user; account IDs: ~/.config/fullbase/<env>/.
set -euo pipefail

BASE=${FULLBASE_DEPLOY_HOME:-$HOME/.local/share/fullbase-deploy}
REPO_URL=https://github.com/fullappio/fullbase.git
GITHUB_REPO=fullappio/fullbase
BRANCHES=(dev main)
mkdir -p "$BASE/state" "$BASE/logs"
node_bin=$(ls -d "$HOME"/.nvm/versions/node/v24*/bin 2>/dev/null | sort -V | tail -1 || true)
export PATH="${node_bin:+$node_bin:}$HOME/.cargo/bin:$HOME/.local/bin:/usr/local/bin:/usr/bin:/bin"
command -v npm >/dev/null || { echo "npm not found (expected Node 24 under ~/.nvm)" >&2; exit 1; }
export CARGO_TARGET_DIR="$BASE/target"

exec 9>"$BASE/state/lock"
flock -n 9 || exit 0   # a deployment is already running

if [[ -z "${GH_TOKEN:-}" && -r "$HOME/.config/superboard/github-token" ]]; then
  GH_TOKEN=$(<"$HOME/.config/superboard/github-token"); export GH_TOKEN
fi

status() { # <sha> <state> <description> [log]
  [[ -n "${GH_TOKEN:-}" ]] || return 0
  gh api -X POST "repos/$GITHUB_REPO/statuses/$1" -f state="$2" -f context=fullbase/deploy \
    -f description="$3" >/dev/null 2>&1 || true
}

repo="$BASE/repo"
[[ -d "$repo/.git" ]] || git clone --quiet "$REPO_URL" "$repo"
git -C "$repo" fetch --quiet --prune origin "${BRANCHES[@]}"

for branch in "${BRANCHES[@]}"; do
  sha=$(git -C "$repo" rev-parse "origin/$branch")
  [[ "$sha" == "$(cat "$BASE/state/$branch.deployed" 2>/dev/null || true)" ]] && continue
  [[ "$sha" == "$(cat "$BASE/state/$branch.failed" 2>/dev/null || true)" ]] && continue

  envs=()
  for file in "$repo"/deploy/environments/*.env; do
    git -C "$repo" show "$sha:deploy/environments/$(basename "$file")" >/dev/null 2>&1 || continue
    grep -qx "BRANCH=$branch" "$file" && envs+=("$(basename "$file" .env)")
  done

  log="$BASE/logs/$(date -u +%Y%m%dT%H%M%SZ)-$branch-${sha:0:12}.log"
  status "$sha" pending "Deploying $branch to ${envs[*]:-nothing}"
  # Not inside `if`: bash ignores `set -e` in a condition, so a failed step would not stop the run.
  set +e
  (
    set -euo pipefail
    git -C "$repo" checkout --quiet --force --detach "$sha"
    git -C "$repo" clean -ffdxq -e node_modules
    ((${#envs[@]})) || { echo "no environment deploys from $branch"; exit 0; }
    export WORKERS_CI_BRANCH="$branch" WORKERS_CI_COMMIT_SHA="$sha" CI=true
    FULLBASE_ENV=${envs[0]} bash "$repo/deploy/build-api.sh"
    (cd "$repo/apps/console" && bun install --frozen-lockfile)
    for env in "${envs[@]}"; do
      account=$(sed -n 's/^account_id = "\(.*\)"$/\1/p' "$HOME/.config/fullbase/$env/wrangler.production.toml")
      [[ -n "$account" ]] || { echo "no account for $env in ~/.config/fullbase/$env"; exit 1; }
      export FULLBASE_ENV="$env" CLOUDFLARE_ACCOUNT_ID="$account"
      bash "$repo/deploy/deploy-api.sh"
      (cd "$repo/apps/console" && bash ../../deploy/build-admin.sh && bash ../../deploy/deploy-admin.sh)
    done
  ) >"$log" 2>&1
  rc=$?
  set -e
  if ((rc == 0)); then
    echo "$sha" >"$BASE/state/$branch.deployed"
    rm -f "$BASE/state/$branch.failed"
    status "$sha" success "Deployed $branch-${sha:0:12} to ${envs[*]}"
    echo "$(date -u +%FT%TZ) deployed $branch ${sha:0:12} to ${envs[*]} ($log)"
  else
    echo "$sha" >"$BASE/state/$branch.failed"
    status "$sha" failure "Deploy of $branch failed on mabzawork: $(basename "$log")"
    echo "$(date -u +%FT%TZ) FAILED $branch ${sha:0:12}: $log" >&2
  fi
done

# Keep the last 50 logs.
ls -1t "$BASE"/logs/*.log 2>/dev/null | tail -n +51 | xargs -r rm -f
