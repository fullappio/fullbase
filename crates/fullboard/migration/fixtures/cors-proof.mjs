// CORS layer proof.
//
// Exercises `crates/fullboard/worker/src/cors.rs` and the origin checks it calls,
// through the real Worker bundle:
//
//   * the reference method/header/expose/credentials/max-age lists, including
//     `X-Request-Id` in both the request and response exposure lists;
//   * `OPTIONS` short-circuits to 204 without a project or key lookup, for a
//     registered, unregistered, missing, opaque or malformed origin;
//   * a simple request from a registered origin (exact host, case, custom port)
//     and the HTTPS HSTS variant;
//   * a denied origin gets 403 `general_unknown_origin`, no
//     `Access-Control-Allow-Origin`, and still carries `Vary: Origin`;
//   * a registered origin keeps its ACAO on a 404;
//   * a valid project key lets a server request through without reflecting the
//     caller's origin; a junk key is refused;
//   * admin mode ignores project platforms but accepts the console hosts;
//   * a bare `*` platform allow-list answers with the concrete origin and never
//     the literal `*`, while credentials stay enabled;
//   * `*.example.com` keeps its label boundary: it matches subdomains at any
//     depth but not `example.com` or `notexample.com`.
//
// Run, after building the Worker bundle, against a disposable persistence
// directory (the proof applies the migrations itself):
//
//   node crates/fullboard/migration/fixtures/cors-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-cors-state
//
// `FULLBOARD_MIGRATIONS_DIR` overrides the migrations directory.

import assert from "node:assert/strict";
import { rmSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { migrate, sha256 } from "./worker-harness.mjs";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node cors-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const migrations = process.env.FULLBOARD_MIGRATIONS_DIR ?? resolve(here, "../../worker/migrations");

const project = "cors-proof";
const suffixProject = "cors-suffix-proof";
const wildcardProject = "cors-wildcard-proof";
const key = "standard_synthetic_cors_proof";
const consoleUrl = "https://console.example.test";
const stamp = "2026-01-01T00:00:00.000+00:00";
const requestId = "cors-proof-request-0001";
const allowedHeaders = [
  "Accept",
  "Origin",
  "Cookie",
  "Set-Cookie",
  "Content-Type",
  "Content-Range",
  "X-Appwrite-Project",
  "X-Appwrite-Key",
  "X-Appwrite-Locale",
  "X-Appwrite-Mode",
  "X-Appwrite-JWT",
  "X-Appwrite-Organization",
  "X-Appwrite-Environment",
  "X-Appwrite-Response-Format",
  "X-Appwrite-Timeout",
  "X-Appwrite-ID",
  "X-Appwrite-Timestamp",
  "X-Appwrite-Session",
  "X-Appwrite-Platform",
  "X-Appwrite-Impersonate-User-Id",
  "X-Appwrite-Impersonate-User-Email",
  "X-Appwrite-Impersonate-User-Phone",
  "X-Appwrite-Reason",
  "X-SDK-Version",
  "X-SDK-Name",
  "X-SDK-Language",
  "X-SDK-Platform",
  "X-SDK-GraphQL",
  "X-SDK-Profile",
  "Range",
  "Cache-Control",
  "Expires",
  "Pragma",
  "X-Fallback-Cookies",
  "X-Requested-With",
  "X-Forwarded-For",
  "X-Forwarded-User-Agent",
  "X-Request-Id",
].join(", ");
const exposedHeaders = "X-Appwrite-Session, X-Fallback-Cookies, X-Request-Id";
const scenarios = [];
const limits = [];
const seen = [];
const passed = (scenario) => {
  scenarios.push({ id: "cors-proof:" + scenario, status: "passed" });
  console.log("passed", scenario);
};

rmSync(dataDirectory, { recursive: true, force: true });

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
    queueProducers: { EVENTS: "cors-proof-events" },
    queueConsumers: { "cors-proof-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_DOMAIN: "api.example.test",
      _APP_CONSOLE_DOMAIN: "localhost",
      _APP_CONSOLE_URL: consoleUrl,
    },
  }),
);

function platform(id, hostname) {
  return JSON.stringify({
    $id: id,
    $createdAt: stamp,
    $updatedAt: stamp,
    name: id,
    type: "web",
    hostname,
    key: "",
    fingerprints: [],
  });
}

async function request(method, path, { origin, target = project, projectKey, mode, headers = {}, secure = false } = {}) {
  const merged = { ...headers };
  if (target !== null) {
    merged["x-appwrite-project"] = target;
  }
  if (origin !== undefined) {
    merged.origin = origin;
  }
  if (projectKey) {
    merged["x-appwrite-key"] = projectKey;
  }
  if (mode) {
    merged["x-appwrite-mode"] = mode;
  }
  const url = (secure ? "https://127.0.0.1" : "http://127.0.0.1") + path;
  const response = await runtime.dispatchFetch(url, { method, headers: merged, redirect: "manual" });
  const text = await response.text();
  const kind = response.headers.get("content-type") || "";
  const record = {
    method,
    path,
    status: response.status,
    headers: response.headers,
    text,
    body: text && kind.split(";")[0].trim() === "application/json" ? JSON.parse(text) : null,
    acao: response.headers.get("access-control-allow-origin"),
    vary: response.headers.get("vary"),
    credentials: response.headers.get("access-control-allow-credentials"),
    secure,
  };
  seen.push(record);
  return record;
}

function assertLists(record) {
  const where = `${record.method} ${record.path} (origin ${record.acao === null ? "none" : record.acao})`;
  assert.equal(record.headers.get("access-control-allow-methods"), "GET, POST, PUT, PATCH, DELETE", where);
  assert.equal(record.headers.get("access-control-allow-headers"), allowedHeaders, where);
  assert.equal(record.headers.get("access-control-expose-headers"), exposedHeaders, where);
  assert.equal(record.credentials, "true", where);
  assert.equal(record.headers.get("access-control-max-age"), "86400", where);
  assert.equal(record.headers.get("server"), "Appwrite", where);
  assert.equal(record.vary, "Origin", where);
}

function assertCorsOnly(record) {
  assertLists(record);
  assert.equal(record.headers.get("x-content-type-options"), "nosniff", `${record.path}: nosniff`);
  assert.equal(
    record.headers.get("strict-transport-security"),
    record.secure ? "max-age=10886400" : null,
    `${record.path}: HSTS follows the request scheme`,
  );
}

function assertOrigin(record, expected, label = "") {
  assert.equal(record.acao, expected, `${label}${label ? ": " : ""}Access-Control-Allow-Origin`);
  assert.notEqual(record.acao, "*", "the literal wildcard is never echoed");
}

function assertPreflight(record) {
  assert.equal(record.status, 204, `${record.path}: preflight status`);
  assert.equal(record.text, "", `${record.path}: preflight body`);
  assertLists(record);
  assert.equal(record.headers.get("x-content-type-options"), null, `${record.path}: preflight has no nosniff`);
  assert.equal(record.headers.get("strict-transport-security"), null, `${record.path}: preflight has no HSTS`);
}

function assertSimpleStatus(record, status) {
  assert.equal(record.status, status, `${record.method} ${record.path}: ${record.text}`);
  assertCorsOnly(record);
}

try {
  const db = await runtime.getD1Database("PLATFORM");
  await migrate(db, migrations);
  const exec = (sql, ...values) => db.prepare(sql).bind(...values).run();

  for (const id of [project, suffixProject, wildcardProject]) {
    await exec("INSERT INTO platform_projects(id) VALUES(?)", id);
  }
  await exec(
    "INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)",
    project,
    sha256(key),
    JSON.stringify(["locale.read"]),
  );
  const registrations = [
    [project, "platform-web", "browser.example.com"],
    [project, "platform-mixed", "Mixed.Example.COM"],
    [suffixProject, "platform-suffix", "*.example.com"],
    [wildcardProject, "platform-wildcard", "*"],
  ];
  for (const [id, platformId, hostname] of registrations) {
    await exec(
      "INSERT INTO platform_client_registrations(project_id,id,document) VALUES(?,?,?)",
      id,
      platformId,
      platform(platformId, hostname),
    );
  }
  const stored = await db
    .prepare("SELECT platform_hosts FROM platform_projects WHERE id=?1")
    .bind(project)
    .first();
  assert.deepEqual(JSON.parse(stored.platform_hosts), ["browser.example.com", "mixed.example.com"]);
  passed("platform_hosts_fold_and_lowercase");

  // 1. A preflight is answered before any project or key lookup. A registered,
  //    unregistered but well-formed, or even unknown-path request gets 204.
  let response = await request("OPTIONS", "/v1/health/version", { origin: "https://browser.example.com" });
  assertPreflight(response);
  assertOrigin(response, "https://browser.example.com", "preflight registered");
  passed("preflight_registered_origin");

  response = await request("OPTIONS", "/v1/cors-proof/missing", {
    origin: "https://Unregistered.INVALID",
    target: null,
  });
  assertPreflight(response);
  assertOrigin(response, "https://unregistered.invalid", "preflight unregistered");
  passed("preflight_short_circuits_dispatch");

  response = await request("OPTIONS", "/v1/health/version", { origin: undefined, target: null });
  assertPreflight(response);
  assertOrigin(response, null, "preflight without origin");
  passed("preflight_without_origin");

  response = await request("OPTIONS", "/v1/health/version", { origin: "null", target: null });
  assertPreflight(response);
  assertOrigin(response, null, "opaque origin");
  passed("preflight_opaque_origin");

  for (const origin of [
    "https://user@browser.example.com",
    "https://user:pass@browser.example.com",
    "https://browser.example.com\\@evil.example",
    "https://browser.example.com.",
    "https://browser.example.com:",
    "https://browser.example.com:99999",
    "https://browser.example.com:80:90",
    "https://*",
    "*",
  ]) {
    response = await request("OPTIONS", "/v1/health/version", { origin, target: null });
    assertPreflight(response);
    assertOrigin(response, null, `preflight malformed ${origin}`);
  }
  passed("preflight_rejects_malformed_authorities");

  // 2. A simple request from a registered origin echoes that origin, normalized
  //    to lowercase, and the HSTS baseline follows the request scheme.
  response = await request("GET", "/v1/health/version", { origin: "https://browser.example.com" });
  assertSimpleStatus(response, 200);
  assertOrigin(response, "https://browser.example.com", "simple registered");
  passed("simple_request_registered_origin");

  response = await request("GET", "/v1/health/version", { origin: "https://Browser.Example.COM" });
  assertSimpleStatus(response, 200);
  assertOrigin(response, "https://browser.example.com", "case normalized");
  passed("simple_request_origin_is_lowercased");

  response = await request("GET", "/v1/health/version", { origin: "https://browser.example.com:8443" });
  assertSimpleStatus(response, 200);
  assertOrigin(response, "https://browser.example.com:8443", "custom port");
  passed("simple_request_keeps_custom_port");

  response = await request("GET", "/v1/health/version", { origin: "https://browser.example.com", secure: true });
  assertSimpleStatus(response, 200);
  assert.equal(response.headers.get("strict-transport-security"), "max-age=10886400");
  assertOrigin(response, "https://browser.example.com", "https");
  passed("simple_request_https_hsts");

  response = await request("GET", "/v1/health/version", {
    origin: "https://browser.example.com",
    headers: { "x-request-id": requestId },
  });
  assertSimpleStatus(response, 200);
  assert.equal(response.headers.get("x-request-id"), requestId);
  assert.equal(response.headers.get("access-control-expose-headers"), exposedHeaders);
  passed("request_id_is_allowed_exposed_and_echoed");

  // 3. A denied origin gets the reference error and no ACAO, but still varies.
  response = await request("GET", "/v1/health/version", { origin: "https://evil.example" });
  assertSimpleStatus(response, 403);
  assert.equal(response.body?.type, "general_unknown_origin");
  assert.match(response.body?.message ?? "", /Invalid Origin/);
  assertOrigin(response, null, "denied origin");
  passed("simple_request_denied_origin_has_no_acao");

  response = await request("GET", "/v1/cors-proof/missing", { origin: "https://browser.example.com" });
  assertSimpleStatus(response, 404);
  assert.equal(response.body?.type, "general_route_not_found");
  assertOrigin(response, "https://browser.example.com", "registered 404");
  passed("registered_origin_keeps_acao_on_error");

  response = await request("GET", "/v1/cors-proof/missing", { origin: "https://evil.example" });
  assertSimpleStatus(response, 403);
  assert.equal(response.body?.type, "general_unknown_origin");
  assertOrigin(response, null, "denied 404");
  passed("denied_origin_wins_over_route_lookup");

  // 4. Server credentials bypass the browser-origin refusal, never the echo.
  response = await request("GET", "/v1/health/version", { origin: "https://evil.example", projectKey: key });
  assertSimpleStatus(response, 200);
  assertOrigin(response, null, "keyed server request");
  passed("valid_key_allows_without_reflection");

  response = await request("GET", "/v1/health/version", { origin: "https://evil.example", projectKey: "standard_junk" });
  assertSimpleStatus(response, 403);
  assert.equal(response.body?.type, "general_unknown_origin");
  assertOrigin(response, null, "junk key");
  passed("junk_key_does_not_bypass_origin");

  // 5. Admin mode drops project platforms and keeps the console hosts.
  response = await request("GET", "/v1/health/version", { origin: "https://browser.example.com", mode: "admin" });
  assertSimpleStatus(response, 403);
  assert.equal(response.body?.type, "general_unknown_origin");
  assertOrigin(response, null, "admin project platform");
  passed("admin_mode_ignores_project_platforms");

  response = await request("GET", "/v1/health/version", { origin: consoleUrl, mode: "admin" });
  assertCorsOnly(response);
  assert.notEqual(response.body?.type, "general_unknown_origin", `admin console host refused CORS: ${response.text}`);
  assertOrigin(response, consoleUrl, "admin console URL");
  passed("admin_mode_allows_console_url_host");

  response = await request("GET", "/v1/health/version", { origin: "http://localhost:3000", mode: "admin" });
  assertCorsOnly(response);
  assert.notEqual(response.body?.type, "general_unknown_origin", `admin console domain refused CORS: ${response.text}`);
  assertOrigin(response, "http://localhost:3000", "admin console domain");
  passed("admin_mode_allows_console_domain_host");

  // 6. A bare `*` allow-list reflects the concrete caller origin, never `*`.
  response = await request("GET", "/v1/health/version", {
    origin: "https://anywhere.example",
    target: wildcardProject,
  });
  assertSimpleStatus(response, 200);
  assertOrigin(response, "https://anywhere.example", "wildcard project");
  assert.equal(response.credentials, "true");
  passed("wildcard_allow_list_echoes_concrete_origin");

  response = await request("OPTIONS", "/v1/health/version", {
    origin: "https://anywhere.example",
    target: wildcardProject,
  });
  assertPreflight(response);
  assertOrigin(response, "https://anywhere.example", "wildcard preflight");
  passed("wildcard_allow_list_preflight_echoes_concrete_origin");

  response = await request("GET", "/v1/health/version", {
    origin: "https://user@anywhere.example",
    target: wildcardProject,
  });
  assertSimpleStatus(response, 403);
  assert.equal(response.body?.type, "general_unknown_origin");
  assertOrigin(response, null, "wildcard malformed");
  passed("wildcard_allow_list_still_rejects_malformed_origin");

  // 7. `*.example.com` keeps its label boundary: subdomains pass, the root and
  //    a suffix lookalike without the separating dot do not.
  for (const origin of ["https://pr-1.example.com", "https://a.b.example.com"]) {
    response = await request("GET", "/v1/health/version", { origin, target: suffixProject });
    assertSimpleStatus(response, 200);
    assertOrigin(response, origin, `suffix subdomain ${origin}`);
  }
  passed("suffix_wildcard_matches_subdomains");

  for (const origin of [
    "https://example.com",
    "https://notexample.com",
    "https://evil-example.com",
    "https://example.com.evil",
  ]) {
    response = await request("GET", "/v1/health/version", { origin, target: suffixProject });
    assertSimpleStatus(response, 403);
    assert.equal(response.body?.type, "general_unknown_origin");
    assertOrigin(response, null, `suffix lookalike ${origin}`);
  }
  passed("suffix_wildcard_keeps_label_boundary");

  // 8. The invariant over every response collected above: the literal wildcard
  //    never appears, credentials always pair with a concrete origin or with no
  //    ACAO at all, and every response varies on Origin.
  for (const record of seen) {
    const where = `${record.method} ${record.path}`;
    assert.notEqual(record.acao, "*", `${where}: wildcard ACAO`);
    assert.match(record.vary ?? "", /(^|,\s*)origin(\s*,|$)/i, `${where}: Vary: Origin`);
    assert.equal(record.headers.get("access-control-expose-headers"), exposedHeaders, `${where}: expose list`);
    if (record.credentials === "true") {
      assert.ok(record.acao === null || record.acao.startsWith("http") || record.acao.includes("://"), `${where}: credentials`);
    }
  }
  passed("wildcard_and_credentials_invariant");

  limits.push(
    "Preflight reflects any well-formed origin with credentials because the reference adds the request origin host to the OPTIONS allow-list (`allowedHostnames` in `app/init/resources/request.php`). The following request is still refused by `Cors::inspect`, so this is parity, not a data-read bypass (http-security.md finding 7).",
    "A wildcard platform (`*`) is answered with the concrete request origin, never the literal `*`; `Access-Control-Allow-Credentials: true` is then valid for the browser.",
    "An allow-list entry that starts with `*` but has no separating dot follows the reference `Hostname` validator: `ends_with` is a raw suffix match, so `*example.com` matches `notexample.com`. `*.example.com` keeps the dot boundary. The proof pins the dotted form.",
    "A valid project key lets a server request skip the browser-origin refusal, but the response never gains an ACAO: a browser still cannot read it.",
    "Admin mode only trusts the instance/console hosts and trusted proxy rules; project platforms are not reflected.",
  );

  process.stdout.write(
    JSON.stringify({ suite: "cors-proof", scope: "candidate", status: "passed", scenarios, limits }) + "\n",
  );
} finally {
  await runtime.dispose();
}