#!/usr/bin/env bash
# Workers Builds deploy command for the `fullbase` API Worker.
# Renders deploy/wrangler.api.toml.in for FULLBASE_ENV, applies pending D1
# migrations, then deploys with the commit as the version tag. Runtime secrets
# (_APP_OPENSSL_KEY_V1, _APP_DOMAIN, ...) already live on the Worker and are kept.
. "$(dirname "$0")/lib.sh"

cd "$WORKER"
test -f build/index_bg.wasm || { echo "missing build/index_bg.wasm: run deploy/build-api.sh first" >&2; exit 1; }

D1_DATABASE_ID=$(wrangler d1 list --json | node -e '
  let s = ""; process.stdin.on("data", (d) => (s += d)).on("end", () => {
    const db = JSON.parse(s).find((d) => d.name === "fullbase-platform");
    if (!db) { console.error("no fullbase-platform D1 database in this account"); process.exit(1); }
    process.stdout.write(db.uuid);
  });')

config=wrangler.deploy.toml
sed -e "s#@API_HOST@#$API_HOST#g" -e "s#@MAIL_FROM@#$MAIL_FROM#g" -e "s#@D1_DATABASE_ID@#$D1_DATABASE_ID#g" \
  "$ROOT/deploy/wrangler.api.toml.in" > "$config"
if grep -q '@[A-Z0-9_]*@' "$config"; then echo "unrendered placeholder in $config" >&2; exit 1; fi

wrangler d1 migrations apply fullbase-platform --remote --config "$config"
deploy_with_retry --config "$config" --tag "$VERSION_TAG" --message "$VERSION_MESSAGE"
rm -f "$config"

# Smoke check: the custom domain answers with the deployed bundle. Resolve through Cloudflare's
# DNS over HTTPS: a new API_HOST queried before it existed stays NXDOMAIN in a local resolver
# for the zone's negative TTL (30 minutes), which failed the Vocostar move on 2026-12-04.
for attempt in 1 2 3 4 5 6; do
  status=$(curl -s -o /dev/null -w '%{http_code}' --doh-url https://cloudflare-dns.com/dns-query \
    "https://$API_HOST/v1/health/version" || true)
  [[ "$status" == 200 ]] && { echo "deployed $VERSION_TAG to https://$API_HOST"; exit 0; }
  sleep 5
done
echo "https://$API_HOST/v1/health/version answered $status after the deploy" >&2
exit 1
