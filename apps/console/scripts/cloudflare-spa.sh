#!/usr/bin/env bash
# Usage: apps/console/scripts/cloudflare-spa.sh [--deploy]
#
# Builds the Console as a static SPA for Cloudflare Workers static assets
# (wrangler.console.toml) and, with --deploy, uploads it.
#
#   1. `vite build` with CONSOLE_SPA=true: the client bundle plus the SPA shell
#      prerendered as dist/client/index.html, with window.__APP_CONFIG__
#      stamped from this environment (runtimeConfigMiddleware);
#   2. checks that the shell carries VITE_APPWRITE_ENDPOINT and the profile;
#   3. writes dist/client/.assetsignore (files over the 25 MiB asset limit) and
#      dist/client/_headers (immutable caching for hashed /assets/*);
#   4. --deploy: `wrangler deploy --config wrangler.console.toml`.
#
# Env: VITE_APPWRITE_ENDPOINT (required, e.g. https://api.example.com/v1). The
# other VITE_* values default to the self-hosted profile used by
# candidate-screens.sh. WRANGLER defaults to the Worker crate's pinned Wrangler.
# CLOUDFLARE_ACCOUNT_ID selects the account when the login has several.
set -euo pipefail

deploy=false
case "${1:-}" in
  --deploy) deploy=true ;;
  '') ;;
  *) echo "usage: cloudflare-spa.sh [--deploy]" >&2; exit 2 ;;
esac

: "${VITE_APPWRITE_ENDPOINT:?set VITE_APPWRITE_ENDPOINT to the API endpoint, ending in /v1}"
export VITE_APPWRITE_ENDPOINT
export VITE_CONSOLE_PROFILE=${VITE_CONSOLE_PROFILE:-self-hosted}
export VITE_CONSOLE_USER_VERIFICATION=${VITE_CONSOLE_USER_VERIFICATION:-false}
export VITE_CONSOLE_COOKIE_BANNER=${VITE_CONSOLE_COOKIE_BANNER:-false}
export VITE_CONSTRUCTION=${VITE_CONSTRUCTION:-false}
export VITE_CONSOLE_PRE_LAUNCH=${VITE_CONSOLE_PRE_LAUNCH:-false}

root=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
console="$root/apps/console"
wrangler=${WRANGLER:-$root/crates/fullboard/worker/node_modules/.bin/wrangler}
client="$console/dist/client"

# The Vite plugin regenerates this tracked file; restore it if it was clean.
route_tree="apps/console/src/routeTree.gen.ts"
route_tree_clean=$(git -C "$root" status --porcelain -- "$route_tree")
restore_route_tree() {
  if [[ -z "$route_tree_clean" ]]; then git -C "$root" checkout -- "$route_tree" 2>/dev/null || true; fi
}
trap restore_route_tree EXIT

cd "$console"
rm -rf dist
CONSOLE_SPA=true NODE_OPTIONS="${NODE_OPTIONS:---max-old-space-size=8192}" \
  node node_modules/.bin/vite build

shell="$client/index.html"
[[ -f "$shell" ]] || { echo "missing SPA shell $shell" >&2; exit 1; }
grep -qF "\"appwriteEndpoint\":\"$VITE_APPWRITE_ENDPOINT\"" "$shell" \
  || { echo "SPA shell does not carry the endpoint $VITE_APPWRITE_ENDPOINT" >&2; exit 1; }
grep -qF "\"consoleProfile\":\"$VITE_CONSOLE_PROFILE\"" "$shell" \
  || { echo "SPA shell does not carry the profile $VITE_CONSOLE_PROFILE" >&2; exit 1; }

# Workers static assets refuse files over 25 MiB (marketing videos); the
# console does not need them.
(cd "$client" && find . -type f -size +25M -printf '%P\n' | sort) > "$client/.assetsignore"
cat > "$client/_headers" <<'EOF'
/assets/*
  Cache-Control: public, max-age=31536000, immutable
EOF

echo "SPA build ready: $client ($(find "$client" -type f | wc -l) files, ignored: $(wc -l < "$client/.assetsignore"))"

if $deploy; then
  "$wrangler" deploy --config "$console/wrangler.console.toml"
fi
