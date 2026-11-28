#!/usr/bin/env bash
# Workers Builds build command for the `fullbase-admin` Console Worker.
# Builds the Console as a static SPA (apps/console/scripts/cloudflare-spa.sh) against
# the environment's API. Connection settings: root directory `apps/console` (Workers
# Builds installs its bun.lock), build command `bash ../../deploy/build-admin.sh`,
# deploy command `bash ../../deploy/deploy-admin.sh`, build variable FULLBASE_ENV.
. "$(dirname "$0")/lib.sh"

npm --prefix "$WORKER" ci --no-audit --no-fund   # the pinned Wrangler used to deploy

export VITE_APPWRITE_ENDPOINT="https://$API_HOST/v1"
export VITE_CONSOLE_PROFILE=self-hosted
# The build machine has 8 GB; leave room for the bundler's native threads.
export NODE_OPTIONS="${NODE_OPTIONS:+$NODE_OPTIONS }--max-old-space-size=6144"
bash "$CONSOLE/scripts/cloudflare-spa.sh"
echo "built fullbase-admin for $FULLBASE_ENV at $COMMIT against $VITE_APPWRITE_ENDPOINT"
