#!/usr/bin/env bash
# Workers Builds deploy command for the `fullbase-admin` Console Worker (static assets only).
. "$(dirname "$0")/lib.sh"

client="$CONSOLE/dist/client"
grep -a -qF "\"appwriteEndpoint\":\"https://$API_HOST/v1\"" "$client/index.html" \
  || { echo "the built Console does not point at https://$API_HOST/v1" >&2; exit 1; }

config="$CONSOLE/wrangler.deploy.toml"
cat > "$config" <<TOML
name = "fullbase-admin"
compatibility_date = "2026-11-19"
workers_dev = true
preview_urls = false
routes = [{ pattern = "$ADMIN_HOST", custom_domain = true }]

[assets]
directory = "./dist/client"
not_found_handling = "single-page-application"
TOML
deploy_with_retry --config "$config" --tag "$VERSION_TAG" --message "$VERSION_MESSAGE"
rm -f "$config"
echo "deployed $VERSION_TAG to https://$ADMIN_HOST"
