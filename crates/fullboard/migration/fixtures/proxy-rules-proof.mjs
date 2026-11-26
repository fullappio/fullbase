// Proxy rule proof: Appwrite-owned domains, the edge redirect they serve, the
// CORS origin they grant, and the rule-list `search` semantics.
//
// Reference behaviour asserted (frozen tree f5ceb0b9):
//   * Proxy/Action.php isAppwriteOwned(): a domain one label under
//     `_APP_DOMAIN_SITES` is created `verified` with no DNS check, so `logs` is
//     empty and `records` is `[]`; validateDomainRestrictions() refuses the
//     `branch-`/`commit-` prefixes and a deeper name with
//     `general_argument_invalid`.
//   * app/controllers/general.php router(): a stored redirect rule answers its
//     host with the stored status and `Location`, and the new rule's domain is
//     an allowed CORS origin of its project.
//   * Rules/XList.php `search`: Builder\PostgreSQL::compileSearchExpression()
//     joins the words with ` or ` for `websearch_to_tsquery`, after
//     PreparesSearchTerms turned every separator into a space, so a hyphenated
//     term matches any of its words and English stop words (`a`) match nothing.
//
// Prerequisites: a built Worker bundle and a migrated local D1 state (the
// campaign runner passes `<state>/v3`).
//
// Usage:
//   node crates/fullboard/migration/fixtures/proxy-rules-proof.mjs \
//     <worker bundle directory> <local D1 persistence directory>

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node proxy-rules-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}
const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");

const project = "proxy-rules-proof";
const key = "standard_synthetic_proxy_rules_proof";
const sites = "proxy-sites.example.com";
const scenarios = [];
const passed = (id) => scenarios.push({ id: `proxy-rules-proof:${id}`, status: "passed" });

const runtime = new Miniflare(
  convertV4MiniflareOptions({
    host: "127.0.0.1",
    port: 0,
    modules: [
      { type: "ESModule", path: resolve(bundle, "index.js") },
      { type: "CompiledWasm", path: resolve(bundle, "index_bg.wasm") },
    ],
    modulesRoot: resolve(bundle),
    compatibilityDate: "2026-11-19",
    compatibilityFlags: ["enable_ctx_exports"],
    d1Databases: { PLATFORM: "00000000-0000-0000-0000-000000000000" },
    resourcePersistencePath: resolve(dataDirectory),
    queueProducers: { EVENTS: "proxy-rules-proof-events" },
    queueConsumers: { "proxy-rules-proof-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      _APP_OPENSSL_KEY_V1: "synthetic-proxy-rules-key",
      _APP_DOMAIN: "127.0.0.1",
      _APP_OPTIONS_FORCE_HTTPS: "disabled",
      _APP_DOMAIN_SITES: sites,
    },
  }),
);

async function api(method, path, { json, status = 200, headers = {} } = {}) {
  const requestHeaders = { "x-appwrite-project": project, "x-appwrite-key": key, ...headers };
  let body;
  if (json !== undefined) {
    requestHeaders["content-type"] = "application/json";
    body = JSON.stringify(json);
  }
  const response = await runtime.dispatchFetch("http://127.0.0.1/v1" + path, { method, headers: requestHeaders, body });
  const text = await response.text();
  assert.equal(response.status, status, `${method} ${path}: ${text}`);
  return text ? JSON.parse(text) : null;
}

try {
  const db = await runtime.getD1Database("PLATFORM");
  const digest = createHash("sha256").update(key).digest("hex");
  await db.batch([
    db
      .prepare("INSERT OR IGNORE INTO platform_projects(id,services) VALUES(?,?)")
      .bind(project, '{"functions":true,"sites":true,"proxy":true}'),
    db
      .prepare("INSERT OR IGNORE INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)")
      .bind(project, digest, JSON.stringify(["rules.read", "rules.write", "sites.read", "sites.write"])),
    db
      .prepare(
        "INSERT OR IGNORE INTO platform_compute_resources(project_id,kind,id,source_sequence,active_deployment_id,enabled,request_timeout_seconds,execute_roles,document) VALUES(?,?,?,?,?,?,?,?,?)",
      )
      .bind(project, "site", "proof-site", "4401", "", 1, 30, '["any"]', "{}"),
  ]);

  const owned = await api("POST", "/proxy/rules/api", { status: 201, json: { domain: `Alpha-One.${sites.toUpperCase()}` } });
  assert.equal(owned.domain, `alpha-one.${sites}`);
  assert.equal(owned.status, "verified");
  assert.equal(owned.logs, "");
  assert.deepEqual(owned.records, []);
  passed("owned_api_domain_verified");

  for (const domain of [`branch-x.${sites}`, `commit-x.${sites}`, `deep.er.${sites}`, sites]) {
    const refused = await api("POST", "/proxy/rules/api", { status: 400, json: { domain } });
    assert.equal(refused.type, "general_argument_invalid", domain);
  }
  passed("reserved_site_names_refused");

  const origin = `http://alpha-one.${sites}`;
  const countries = await runtime.dispatchFetch("http://127.0.0.1/v1/locale/countries", {
    headers: { "x-appwrite-project": project, origin },
  });
  await countries.text();
  assert.equal(countries.status, 200);
  assert.equal(countries.headers.get("access-control-allow-origin"), origin);
  passed("owned_rule_origin_reflected");

  const redirect = await api("POST", "/proxy/rules/redirect", {
    status: 201,
    json: {
      domain: `go-two.${sites}`,
      url: "https://catalog.example.net/old?x=1",
      statusCode: 302,
      resourceType: "site",
      resourceId: "proof-site",
    },
  });
  assert.equal(redirect.status, "verified");
  assert.equal(redirect.redirectStatusCode, 302);
  // Miniflare routes on the request URL, so the rule host is the URL host.
  const served = await runtime.dispatchFetch(`http://go-two.${sites}/catalog/path?keep=1`, { redirect: "manual" });
  await served.text();
  assert.equal(served.status, 302);
  assert.equal(served.headers.get("location"), "https://catalog.example.net/old?x=1");
  passed("owned_redirect_served");

  await api("POST", "/proxy/rules/api", { status: 201, json: { domain: `gamma-a.${sites}` } });
  const search = async (term) =>
    (await api("GET", `/proxy/rules?search=${encodeURIComponent(term)}`)).rules.map((rule) => rule.domain).sort();
  assert.deepEqual(await search("alpha-two"), [`alpha-one.${sites}`, `go-two.${sites}`]);
  assert.deepEqual(await search("gamma-a"), [`gamma-a.${sites}`], "the stop word `a` matches nothing");
  assert.deepEqual(await search("a"), [], "a stop-word-only search matches nothing");
  assert.deepEqual(await search('"alpha one"'), [`alpha-one.${sites}`], "a quoted term stays one phrase");
  passed("search_matches_any_word");

  for (const scenario of scenarios) console.log(JSON.stringify(scenario));
  console.log(`proxy-rules-proof: ${scenarios.length} scenarios passed`);
} finally {
  await runtime.dispose();
}
