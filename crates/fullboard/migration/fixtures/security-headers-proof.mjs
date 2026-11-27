// Security headers / HTTP hardening proof.
//
// Drives the Worker bundle with Miniflare and pins the response-header contract
// that `docs/http-security.md` audits. The proof covers:
//
//   * the CORS baseline on every main-dispatch and static-site response:
//     methods/headers/expose/credentials/max-age lists, `Vary: Origin` (also
//     appended to an existing `Vary: Accept-Encoding`), the reflected concrete
//     origin and its absence when the origin is not allow-listed;
//   * `Server: Appwrite`, `X-Content-Type-Options: nosniff` and HSTS
//     (`max-age=10886400`, HTTPS only, no `includeSubDomains`/`preload`);
//   * the deliberate absence of CSP, `Referrer-Policy`, `Permissions-Policy`,
//     `X-Frame-Options`, COOP/COEP/CORP and a default `Cache-Control` where the
//     PHP reference omits them, plus the console `web` headers and the two
//     positive hardening surfaces (`Referrer-Policy: no-referrer` on a static
//     preview redirect and the avatar-SVG CSP);
//   * sensitive-response cache headers: API errors, static errors, preview
//     redirects and session JSON are no-store; static assets/404/405/308 keep
//     the public revalidating policy;
//   * session cookie attributes on HTTP and HTTPS: `Path`, `Expires`,
//     `HttpOnly`, `SameSite=None` on the primary cookie only, `Secure` on
//     HTTPS, `Domain=.<host>` on a non-local host, and no `Max-Age` on create;
//     `X-Fallback-Cookies` is present only for a non-browser request;
//   * origin denial (403 `general_unknown_origin`, no ACAO, still `Vary:
//     Origin`) versus a static-site unknown origin (200, no ACAO), and API
//     preflight (204, reflects any well-formed origin, no nosniff/HSTS) versus
//     static OPTIONS (204, `Allow`, baseline, reflects a well-formed origin);
//   * no header leakage on errors: generic bodies do not echo a query secret
//     and errors carry no `Set-Cookie`, `X-Fallback-Cookies`,
//     `X-Appwrite-Session`, `Location`, `Content-Disposition` or debug header.
//
// Run after building the Worker bundle, against a disposable persistence
// directory (the proof applies the migrations itself):
//
//   node crates/fullboard/migration/fixtures/security-headers-proof.mjs \
//     crates/fullboard/worker/build /tmp/opencode/security-headers-proof-state
//
// `FULLBOARD_MIGRATIONS_DIR` overrides the migrations directory.

import assert from "node:assert/strict";
import { rmSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { brotliCompressSync } from "node:zlib";

import { migrate } from "./worker-harness.mjs";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node security-headers-proof.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const migrations = process.env.FULLBOARD_MIGRATIONS_DIR ?? resolve(here, "../../worker/migrations");

const project = "security-headers-proof";
const siteId = "security-site";
const deploymentId = "security-deployment";
const digest = "0123456789abcdef".repeat(4);
const modifiedAt = 1_767_225_600; // Thu, 01 Jan 2026 00:00:00 GMT
const consoleUrl = "https://console.example.test";
const signingKey = "synthetic-security-headers-proof-key";
const secret = "synthetic-secret-that-must-not-leak";

const html = "text/html; charset=utf-8";
const jsonContentType = "application/json; charset=UTF-8";
const textContentType = "text/javascript";
const binaryContentType = "application/octet-stream";

const allowedMethods = "GET, POST, PUT, PATCH, DELETE";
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
].join(", ");
const exposedHeaders = "X-Appwrite-Session, X-Fallback-Cookies";
const hsts = "max-age=10886400";
const staticCache = "public, max-age=0, must-revalidate";
const errorCache = "no-cache, no-store, must-revalidate";
const previewCache = "no-store, no-cache, must-revalidate, max-age=0";

const scenarios = [];
const limits = [];
const seen = [];
const passed = (scenario) => {
  scenarios.push({ id: "security-headers-proof:" + scenario, status: "passed" });
  console.log("passed", scenario);
};

rmSync(dataDirectory, { recursive: true, force: true });

const outbound = [];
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
    queueProducers: { EVENTS: "security-headers-proof-events" },
    queueConsumers: { "security-headers-proof-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    outboundService: async (request) => {
      const url = new URL(request.url);
      outbound.push(url.toString());
      if (url.hostname !== "icons.example.com") {
        return new Response("unexpected outbound host", { status: 502 });
      }
      if (url.pathname === "/page.html") {
        return new Response('<!doctype html><link rel="icon" href="/icon.svg" type="image/svg+xml">', {
          headers: { "content-type": "text/html" },
        });
      }
      if (url.pathname === "/icon.svg") {
        return new Response(
          '<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8"/></svg>',
          { headers: { "content-type": "image/svg+xml" } },
        );
      }
      return new Response("not found", { status: 404 });
    },
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_OPTIONS_FORCE_HTTPS: "disabled",
      _APP_OPTIONS_ABUSE: "disabled",
      _APP_DOMAIN: "api.example.test",
      _APP_CONSOLE_DOMAIN: "localhost",
      _APP_CONSOLE_URL: consoleUrl,
      _APP_OPENSSL_KEY_V1: signingKey,
    },
  }),
);

function header(record, name) {
  return record.headers.get(name);
}

function setCookies(record) {
  return typeof record.headers.getSetCookie === "function"
    ? record.headers.getSetCookie()
    : [record.headers.get("set-cookie")].filter(Boolean);
}

async function request(method, url, { headers = {}, body, preflight = false } = {}) {
  const response = await runtime.dispatchFetch(url, { method, headers, body, redirect: "manual" });
  const text = await response.text();
  const contentType = response.headers.get("content-type") || "";
  const record = {
    method,
    url,
    status: response.status,
    headers: response.headers,
    text,
    body: text && contentType.split(";")[0].trim() === "application/json" ? JSON.parse(text) : null,
    secure: url.startsWith("https://"),
    preflight,
  };
  seen.push(record);
  return record;
}

function assertCors(record, { origin = null, vary = "Origin" } = {}) {
  const where = `${record.method} ${record.url}`;
  assert.equal(header(record, "access-control-allow-methods"), allowedMethods, `${where}: allow methods`);
  assert.equal(header(record, "access-control-allow-headers"), allowedHeaders, `${where}: allow headers`);
  assert.equal(header(record, "access-control-expose-headers"), exposedHeaders, `${where}: expose headers`);
  assert.equal(header(record, "access-control-allow-credentials"), "true", `${where}: allow credentials`);
  assert.equal(header(record, "access-control-max-age"), "86400", `${where}: max age`);
  assert.equal(header(record, "access-control-allow-origin"), origin, `${where}: allow origin`);
  assert.equal(header(record, "vary"), vary, `${where}: vary`);
}

// The baseline every main-dispatch and static response carries. Anything the
// reference deliberately omits is asserted as absent unless the caller pins a
// value (console web headers, the preview referrer policy, the avatar CSP).
function assertBaseline(
  record,
  {
    origin = null,
    vary = "Origin",
    preflight = record.preflight,
    csp = null,
    referrer = null,
    frame = null,
    xss = null,
    ua = null,
    cookies = false,
    location = false,
  } = {},
) {
  const where = `${record.method} ${record.url}`;
  assertCors(record, { origin, vary });
  assert.equal(header(record, "server"), "Appwrite", `${where}: server`);
  assert.equal(
    header(record, "x-content-type-options"),
    preflight ? null : "nosniff",
    `${where}: nosniff`,
  );
  assert.equal(
    header(record, "strict-transport-security"),
    preflight ? null : record.secure ? hsts : null,
    `${where}: HSTS follows the request scheme`,
  );
  assert.equal(header(record, "content-security-policy"), csp, `${where}: CSP`);
  assert.equal(header(record, "referrer-policy"), referrer, `${where}: referrer policy`);
  assert.equal(header(record, "x-frame-options"), frame, `${where}: frame options`);
  assert.equal(header(record, "x-xss-protection"), xss, `${where}: XSS protection`);
  assert.equal(header(record, "x-ua-compatible"), ua, `${where}: UA compatibility`);
  for (const name of [
    "permissions-policy",
    "cross-origin-opener-policy",
    "cross-origin-embedder-policy",
    "cross-origin-resource-policy",
    "x-powered-by",
    "x-debug",
    "x-exception",
    "x-stack",
    "x-appwrite-warning",
    "x-appwrite-session",
    "content-disposition",
  ]) {
    assert.equal(header(record, name), null, `${where}: unexpected ${name}`);
  }
  if (!location) {
    assert.equal(header(record, "location"), null, `${where}: unexpected Location`);
  }
  if (!cookies) {
    assert.equal(header(record, "set-cookie"), null, `${where}: unexpected Set-Cookie`);
    assert.equal(header(record, "x-fallback-cookies"), null, `${where}: unexpected fallback cookies`);
  }
}

function assertNoCache(record) {
  for (const name of ["cache-control", "cdn-cache-control", "expires", "pragma"]) {
    assert.equal(header(record, name), null, `${record.method} ${record.url}: unexpected ${name}`);
  }
}

function assertErrorCache(record) {
  assert.equal(header(record, "cache-control"), errorCache, `${record.method} ${record.url}: error cache`);
  assert.equal(header(record, "expires"), "0", `${record.method} ${record.url}: error Expires`);
  assert.equal(header(record, "pragma"), "no-cache", `${record.method} ${record.url}: error Pragma`);
  assert.equal(header(record, "cdn-cache-control"), null, `${record.method} ${record.url}: CDN cache`);
}

function assertStaticCache(record) {
  assert.equal(header(record, "cache-control"), staticCache, `${record.method} ${record.url}: static cache`);
  assert.equal(header(record, "cdn-cache-control"), "no-store", `${record.method} ${record.url}: CDN cache`);
  assert.equal(header(record, "expires"), null, `${record.method} ${record.url}: static Expires`);
  assert.equal(header(record, "pragma"), null, `${record.method} ${record.url}: static Pragma`);
}

try {
  const db = await runtime.getD1Database("PLATFORM");
  const sites = await runtime.getR2Bucket("SITES");
  await migrate(db, migrations);

  await db
    .prepare(
      "INSERT INTO platform_projects(id,display_name,project_metadata,platform_hosts) VALUES(?1,?2,?3,?4)",
    )
    .bind(
      project,
      "Security proof",
      JSON.stringify({ sourceSequence: "901" }),
      JSON.stringify(["browser.example.com"]),
    )
    .run();

  // One static site with an index, a clean URL, a directory, a precompressed
  // variant and an asset that exists only in the manifest (R2 refuses it, 503).
  const files = [
    { path: "index.html", body: "<h1>Security index</h1>", type: html },
    { path: "docs/index.html", body: "<h1>Docs</h1>", type: html },
    { path: "assets/app.js", body: "console.log('security')", type: textContentType },
    { path: "assets/app.js.br", body: brotliCompressSync(Buffer.from("console.log('security')")), type: textContentType },
    { path: "assets/missing.bin", body: Buffer.from("manifest-only"), type: binaryContentType, object: false },
  ];
  const parents = new Set();
  for (const file of files) {
    const parts = file.path.split("/");
    for (let index = 1; index < parts.length; index += 1) {
      parents.add(parts.slice(0, index).join("/"));
    }
  }
  await db
    .prepare(
      "INSERT INTO platform_compute_resources(project_id,kind,id,source_sequence,active_deployment_id,enabled,execute_roles) " +
        "VALUES(?1,?2,?3,?4,?5,?6,?7)",
    )
    .bind(project, "site", siteId, "901", deploymentId, 1, "[]")
    .run();
  await db
    .prepare(
      "INSERT INTO platform_compute_deployments(project_id,id,resource_kind,resource_id,resource_sequence," +
        "source_sequence,created_at_ms,status,adapter,fallback_file) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
    )
    .bind(project, deploymentId, "site", siteId, "901", "902", 0, "ready", "static", "")
    .run();
  await db
    .prepare("INSERT INTO platform_site_asset_sets(project_id,deployment_id,site_id,digest,entries) VALUES(?1,?2,?3,?4,?5)")
    .bind(project, deploymentId, siteId, digest, files.length + parents.size)
    .run();
  const rows = [];
  for (const directory of parents) {
    rows.push(
      db
        .prepare(
          "INSERT INTO platform_site_assets(project_id,deployment_id,asset_set,path,directory,sha256,size," +
            "modified_at,content_type) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        )
        .bind(project, deploymentId, digest, directory, 1, "", 0, 0, ""),
    );
  }
  for (const file of files) {
    const bytes = Buffer.from(file.body);
    rows.push(
      db
        .prepare(
          "INSERT INTO platform_site_assets(project_id,deployment_id,asset_set,path,directory,sha256,size," +
            "modified_at,content_type) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        )
        .bind(
          project,
          deploymentId,
          digest,
          file.path,
          0,
          "0123456789abcdef".repeat(4),
          bytes.length,
          modifiedAt,
          file.type,
        ),
    );
    if (file.object !== false) {
      await sites.put(`site-deployments/${project}/${siteId}/${deploymentId}/${digest}/${file.path}`, bytes, {
        httpMetadata: { contentType: file.type },
      });
    }
  }
  await db.batch(rows);
  await db
    .prepare("INSERT INTO platform_site_publications(project_id,deployment_id,asset_set) VALUES(?1,?2,?3)")
    .bind(project, deploymentId, digest)
    .run();

  const rule = (id, domain, target, trigger = "manual") =>
    db
      .prepare(
        "INSERT INTO platform_proxy_rules(project_id,id,domain,route_enabled,metadata,document) VALUES(?1,?2,?3,?4,?5,?6)",
      )
      .bind(
        project,
        id,
        domain,
        1,
        "{}",
        JSON.stringify({
          $id: id,
          domain,
          type: "deployment",
          status: "verified",
          trigger,
          deploymentId: target,
          deploymentResourceType: "site",
          deploymentResourceId: siteId,
        }),
      )
      .run();
  await rule("rule-static", "static-a.test", deploymentId);
  await rule("rule-preview", "preview-a.test", deploymentId, "deployment");
  await rule("rule-missing", "missing-a.test", "security-absent");

  // 1. API JSON success: the reference baseline, no CSP/referrer/frame and no
  //    default cache policy. A registered origin is reflected lowercased.
  let response = await request("GET", "http://127.0.0.1/v1/health/version", {
    headers: { "x-appwrite-project": project },
  });
  assert.equal(response.status, 200, response.text);
  assert.equal(header(response, "content-type"), jsonContentType);
  assertBaseline(response);
  assertNoCache(response);
  passed("api_success_baseline");

  response = await request("GET", "http://127.0.0.1/v1/health/version", {
    headers: { origin: "https://Browser.Example.COM", "x-appwrite-project": project },
  });
  assert.equal(response.status, 200, response.text);
  assertBaseline(response, { origin: "https://browser.example.com" });
  assertNoCache(response);
  passed("api_registered_origin_is_lowercased");

  response = await request("GET", "https://api.example.test/v1/health/version", {
    headers: { "x-appwrite-project": project },
  });
  assert.equal(response.status, 200, response.text);
  assertBaseline(response);
  assert.equal(header(response, "strict-transport-security"), hsts);
  assertNoCache(response);
  passed("api_https_hsts");

  // 2. API errors: cache is no-store with the reference expiry, the baseline is
  //    intact, and the generic body never echoes the query secret.
  response = await request("GET", `http://127.0.0.1/v1/security-proof/missing?token=${secret}`, {
    headers: { "x-appwrite-project": project },
  });
  assert.equal(response.status, 404, response.text);
  assert.equal(response.body?.type, "general_route_not_found");
  assertBaseline(response);
  assertErrorCache(response);
  assert.doesNotMatch(response.text, new RegExp(secret));
  passed("api_error_no_cache_and_no_secret");

  response = await request("GET", `http://127.0.0.1/v1/security-proof/missing?token=${secret}`, {
    headers: { origin: "https://browser.example.com", "x-appwrite-project": project },
  });
  assert.equal(response.status, 404, response.text);
  assert.equal(response.body?.type, "general_route_not_found");
  assertBaseline(response, { origin: "https://browser.example.com" });
  assertErrorCache(response);
  passed("api_error_keeps_registered_acao");

  response = await request("GET", `https://api.example.test/v1/security-proof/missing?token=${secret}`, {
    headers: { "x-appwrite-project": project },
  });
  assert.equal(response.status, 404, response.text);
  assert.equal(response.body?.type, "general_route_not_found");
  assertBaseline(response);
  assert.equal(header(response, "strict-transport-security"), hsts);
  assertErrorCache(response);
  assert.doesNotMatch(response.text, new RegExp(secret));
  passed("api_error_https_hsts_and_no_secret");

  // 3. API origin denial: 403 before dispatch, no ACAO, still Vary: Origin and
  //    the full CORS/security baseline. Nothing credential-shaped leaks.
  response = await request("GET", "http://127.0.0.1/v1/health/version", {
    headers: { origin: "https://evil.example", "x-appwrite-project": project },
  });
  assert.equal(response.status, 403, response.text);
  assert.equal(response.body?.type, "general_unknown_origin");
  assert.match(response.body?.message ?? "", /Invalid Origin/);
  assertBaseline(response);
  assertErrorCache(response);
  passed("api_origin_denial");

  response = await request("GET", "https://api.example.test/v1/health/version", {
    headers: { origin: "https://evil.example", "x-appwrite-project": project },
  });
  assert.equal(response.status, 403, response.text);
  assert.equal(response.body?.type, "general_unknown_origin");
  assertBaseline(response);
  assert.equal(header(response, "strict-transport-security"), hsts);
  assertErrorCache(response);
  passed("api_origin_denial_https_hsts");

  // 4. API preflight: 204, no body, lists, credentials, Vary: Origin and the
  //    reflected well-formed origin. It deliberately has no nosniff/HSTS/cache.
  response = await request("OPTIONS", "http://127.0.0.1/v1/health/version", {
    headers: { origin: "https://browser.example.com" },
    preflight: true,
  });
  assert.equal(response.status, 204, response.text);
  assert.equal(response.text, "");
  assert.equal(header(response, "content-type"), null);
  assert.equal(header(response, "allow"), null);
  assertBaseline(response, { origin: "https://browser.example.com" });
  assertNoCache(response);
  passed("api_preflight_registered");

  response = await request("OPTIONS", "http://127.0.0.1/v1/health/version", {
    headers: { origin: "https://Unregistered.INVALID" },
    preflight: true,
  });
  assert.equal(response.status, 204, response.text);
  assertBaseline(response, { origin: "https://unregistered.invalid" });
  assertNoCache(response);
  passed("api_preflight_unregistered_is_reflected");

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
    "null",
  ]) {
    response = await request("OPTIONS", "http://127.0.0.1/v1/health/version", {
      headers: { origin },
      preflight: true,
    });
    assert.equal(response.status, 204, `${origin}: ${response.text}`);
    assertBaseline(response);
    assertNoCache(response);
  }
  passed("api_preflight_malformed_origins_are_not_reflected");

  response = await request("OPTIONS", "http://127.0.0.1/v1/health/version", { preflight: true });
  assert.equal(response.status, 204, response.text);
  assertBaseline(response);
  assertNoCache(response);
  passed("api_preflight_without_origin");

  response = await request("OPTIONS", "https://api.example.test/v1/health/version", {
    headers: { origin: "https://browser.example.com" },
    preflight: true,
  });
  assert.equal(response.status, 204, response.text);
  assertBaseline(response, { origin: "https://browser.example.com" });
  assert.equal(header(response, "strict-transport-security"), null);
  assertNoCache(response);
  passed("api_preflight_https_has_no_hsts");

  // 5. Console web responses: `/versions` and the signed-out redirects add the
  //    reference `X-Frame-Options`/`X-XSS-Protection`/`X-UA-Compatible`, but no
  //    CSP, referrer policy or cache directive.
  response = await request("GET", "http://127.0.0.1/versions", {
    headers: { origin: consoleUrl, "x-appwrite-project": project },
  });
  assert.equal(response.status, 200, response.text);
  assert.equal(header(response, "content-type"), jsonContentType);
  assertBaseline(response, {
    origin: consoleUrl,
    frame: "SAMEORIGIN",
    xss: "1; mode=block; report=/v1/xss?url=%2Fversions",
    ua: "IE=Edge",
  });
  assertNoCache(response);
  passed("console_versions_web_headers");

  response = await request("GET", "https://api.example.test/versions", {
    headers: { "x-appwrite-project": project },
  });
  assert.equal(response.status, 200, response.text);
  assertBaseline(response, {
    frame: "SAMEORIGIN",
    xss: "1; mode=block; report=/v1/xss?url=%2Fversions",
    ua: "IE=Edge",
  });
  assert.equal(header(response, "strict-transport-security"), hsts);
  assertNoCache(response);
  passed("console_versions_https_hsts");

  response = await request("GET", "http://127.0.0.1/login?redirect=%2Fconsole", {
    headers: { "x-appwrite-project": project },
  });
  assert.equal(response.status, 302, response.text);
  assert.equal(header(response, "location"), "https://console.example.test/sign-in?redirect=%2Fconsole");
  assertBaseline(response, {
    frame: "SAMEORIGIN",
    xss: "1; mode=block; report=/v1/xss?url=%2Flogin%3Fredirect%3D%252Fconsole",
    ua: "IE=Edge",
    location: true,
  });
  assertNoCache(response);
  passed("console_redirect_web_headers");

  // The credential-bearing recovery redirect copies `userId`/`secret` into
  // Location, exactly like the reference, and still has no no-store/referrer.
  response = await request(
    "GET",
    `http://127.0.0.1/recover?userId=user-1&secret=${secret}`,
    { headers: { "x-appwrite-project": project } },
  );
  assert.equal(response.status, 302, response.text);
  assert.equal(
    header(response, "location"),
    `https://console.example.test/reset?userId=user-1&secret=${secret}`,
  );
  assertBaseline(response, {
    frame: "SAMEORIGIN",
    xss: `1; mode=block; report=/v1/xss?url=%2Frecover%3FuserId%3Duser-1%26secret%3D${secret}`,
    ua: "IE=Edge",
    location: true,
  });
  assertNoCache(response);
  passed("console_recovery_redirect_has_no_referrer_or_cache");

  // 6. Static assets: public revalidating cache, the CORS/security baseline,
  //    and the intentional absence of CSP/referrer/frame on active content.
  response = await request("GET", "http://static-a.test/");
  assert.equal(response.status, 200, response.text);
  assert.equal(response.text, "<h1>Security index</h1>");
  assert.equal(header(response, "content-type"), html);
  assertStaticCache(response);
  assertBaseline(response);
  assert.equal(header(response, "accept-ranges"), "bytes");
  passed("static_asset_baseline");

  response = await request("GET", "http://static-a.test/", {
    headers: { origin: "http://static-a.test" },
  });
  assert.equal(response.status, 200, response.text);
  assertStaticCache(response);
  assertBaseline(response, { origin: "http://static-a.test" });
  passed("static_asset_reflects_rule_host");

  response = await request("GET", "http://static-a.test/", {
    headers: { origin: "https://browser.example.com" },
  });
  assert.equal(response.status, 200, response.text);
  assertStaticCache(response);
  assertBaseline(response, { origin: "https://browser.example.com" });
  passed("static_asset_reflects_project_platform");

  // A static site does not refuse an unknown origin: the asset is served and
  // the response simply has no ACAO (the API's 403 denial is separate).
  response = await request("GET", "http://static-a.test/", {
    headers: { origin: "https://evil.test" },
  });
  assert.equal(response.status, 200, response.text);
  assertStaticCache(response);
  assertBaseline(response);
  passed("static_unknown_origin_is_not_denied");

  response = await request("GET", "https://static-a.test/");
  assert.equal(response.status, 200, response.text);
  assertStaticCache(response);
  assertBaseline(response);
  assert.equal(header(response, "strict-transport-security"), hsts);
  passed("static_https_hsts");

  // `Vary: Accept-Encoding` from the precompressed variant is preserved and
  // Origin is appended, matching `vary_with_origin`.
  response = await request("GET", "http://static-a.test/assets/app.js", {
    headers: { "accept-encoding": "br" },
  });
  assert.equal(response.status, 200, response.text);
  // Miniflare 5's `dispatchFetch` moves the Worker's `Content-Encoding` to
  // `MF-Content-Encoding` before returning the response (miniflare
  // dist/src/index.js, `dispatchFetch`), the same rewrite
  // `static-sites-proof.mjs` reads through. The ETag suffix names the
  // representation the Worker chose; the client decodes the stored variant
  // exactly once (a second runtime compression would leave Brotli bytes).
  assert.equal(header(response, "mf-content-encoding"), "br");
  assert.match(header(response, "etag") ?? "", /-br"$/);
  assert.equal(response.text, "console.log('security')");
  assert.equal(header(response, "content-type"), textContentType);
  assertStaticCache(response);
  assertBaseline(response, { vary: "Accept-Encoding, Origin" });
  passed("static_vary_preserves_accept_encoding");

  // 7. Static 404/405/308: the platform 404 page and metadata-only responses
  //    keep the public revalidating cache and the baseline, but no CSP/XFO.
  response = await request("GET", `http://static-a.test/missing?token=${secret}`);
  assert.equal(response.status, 404, response.text);
  assert.equal(header(response, "content-type"), html);
  assert.match(response.text, /404 Not Found/);
  assert.doesNotMatch(response.text, new RegExp(secret));
  assertStaticCache(response);
  assertBaseline(response);
  passed("static_404_cache_and_no_secret");

  response = await request("POST", "http://static-a.test/");
  assert.equal(response.status, 405, response.text);
  assert.equal(header(response, "allow"), "GET, HEAD, OPTIONS");
  assert.equal(header(response, "content-type"), null);
  assertStaticCache(response);
  assertBaseline(response);
  passed("static_405_baseline");

  response = await request("GET", "http://static-a.test/docs?lang=fr");
  assert.equal(response.status, 308, response.text);
  assert.equal(header(response, "location"), "/docs/?lang=fr");
  assertStaticCache(response);
  assertBaseline(response, { location: true });
  passed("static_308_baseline");

  // Static OPTIONS is answered by the site router, not by the API preflight:
  // it keeps `Allow`, the public cache and nosniff, and reflects any well-formed
  // origin (the same OPTIONS parity gap as the API preflight).
  response = await request("OPTIONS", "http://static-a.test/", {
    headers: { origin: "https://evil.test" },
  });
  assert.equal(response.status, 204, response.text);
  assert.equal(response.text, "");
  assert.equal(header(response, "allow"), "GET, HEAD, OPTIONS");
  assert.equal(header(response, "accept-ranges"), "bytes");
  assertStaticCache(response);
  assertBaseline(response, { origin: "https://evil.test" });
  passed("static_options_baseline_and_origin_reflection");

  // 8. Static preview: the private cache chain plus `Referrer-Policy:
  //    no-referrer`; anonymous requests get no preview cookie. The internal
  //    authorize exchange refuses an absolute path without Location/Set-Cookie.
  // Response::redirect() defaults to 301 (packages/http/src/Response.php).
  response = await request("GET", "http://preview-a.test/assets/app.js?download=1");
  assert.equal(response.status, 301, response.text);
  assert.equal(
    header(response, "location"),
    // general.php redirects to `platform['consoleUrl']`, which is
    // `_APP_CONSOLE_URL` when set (app/config/platform.php:24).
    consoleUrl + "/auth/preview?projectId=security-headers-proof" +
      "&origin=http%3A%2F%2Fpreview-a.test&path=%2Fassets%2Fapp.js%3Fdownload%3D1",
  );
  assert.equal(header(response, "cache-control"), previewCache);
  assert.equal(header(response, "cdn-cache-control"), "no-store");
  assert.equal(header(response, "pragma"), "no-cache");
  assertBaseline(response, { referrer: "no-referrer", location: true });
  passed("static_preview_redirect_headers");

  response = await request("GET", "http://preview-a.test/_appwrite/authorize?path=%2F%2Fevil.test");
  assert.equal(response.status, 400, response.text);
  assert.equal(response.body?.type, "general_argument_invalid");
  assert.equal(header(response, "cache-control"), previewCache);
  assert.equal(header(response, "cdn-cache-control"), "no-store");
  assert.equal(header(response, "pragma"), "no-cache");
  assertBaseline(response, { referrer: "no-referrer" });
  assert.equal(header(response, "location"), null);
  assert.equal(header(response, "set-cookie"), null);
  passed("static_preview_authorize_error_has_no_location_or_cookie");

  // 9. Static platform errors: a missing deployment page and an unavailable R2
  //    object are no-store, keep the baseline, and leak no redirect/cookie.
  response = await request("GET", "http://missing-a.test/");
  assert.equal(response.status, 404, response.text);
  assert.equal(header(response, "content-type"), html);
  assert.match(response.text, /No active deployments/);
  assertErrorCache(response);
  assertBaseline(response);
  passed("static_missing_deployment_error");

  response = await request("GET", "http://static-a.test/assets/missing.bin");
  assert.equal(response.status, 503, response.text);
  assert.equal(response.body?.type, "general_service_unavailable");
  assert.equal(header(response, "content-type"), jsonContentType);
  assertErrorCache(response);
  assertBaseline(response);
  assert.equal(header(response, "location"), null);
  assert.equal(header(response, "set-cookie"), null);
  passed("static_unavailable_asset_error");

  // 10. Session cookies on plain HTTP: host-only (127.0.0.1), primary
  //     `SameSite=None` without Secure, legacy duplicate without SameSite, and
  //     the credential also repeated in `X-Fallback-Cookies` only when the
  //     request has no Origin. The JSON response is private/no-store.
  response = await request("POST", "http://127.0.0.1/v1/account/sessions/anonymous", {
    headers: { "x-appwrite-project": project },
  });
  assert.equal(response.status, 201, response.text);
  assert.equal(header(response, "content-type"), jsonContentType);
  assert.equal(header(response, "cache-control"), "private, no-store");
  assert.equal(header(response, "expires"), null);
  assert.equal(header(response, "pragma"), null);
  assertBaseline(response, { cookies: true });
  assert.equal(header(response, "access-control-allow-origin"), null);
  assert.equal(response.body?.provider, "anonymous");
  assert.ok(response.body?.userId, "anonymous user id");

  const httpCookies = setCookies(response);
  const primary = httpCookies.find((line) => line.startsWith(`a_session_${project}=`));
  const legacy = httpCookies.find((line) => line.startsWith(`a_session_${project}_legacy=`));
  assert.ok(primary, "primary session cookie");
  assert.ok(legacy, "legacy session cookie");
  assert.match(primary, /; Path=\//);
  assert.match(primary, /; Expires=/);
  assert.match(primary, /; HttpOnly/);
  assert.match(primary, /; SameSite=None/);
  assert.doesNotMatch(primary, /; Secure/);
  assert.doesNotMatch(primary, /; Domain=/);
  assert.doesNotMatch(primary, /; Max-Age=/);
  assert.doesNotMatch(primary, /^__Host-/);
  assert.match(legacy, /; Path=\//);
  assert.match(legacy, /; Expires=/);
  assert.match(legacy, /; HttpOnly/);
  assert.doesNotMatch(legacy, /; SameSite/);
  assert.doesNotMatch(legacy, /; Secure/);
  assert.doesNotMatch(legacy, /; Domain=/);
  assert.doesNotMatch(legacy, /; Max-Age=/);
  const fallback = header(response, "x-fallback-cookies");
  assert.ok(fallback?.startsWith(`{"a_session_${project}":"`), "fallback carries the session credential");
  passed("session_cookie_flags_http_and_fallback");

  response = await request("POST", "http://127.0.0.1/v1/account/sessions/anonymous", {
    headers: { origin: "https://browser.example.com", "x-appwrite-project": project },
  });
  assert.equal(response.status, 201, response.text);
  assert.equal(header(response, "cache-control"), "private, no-store");
  assertBaseline(response, { origin: "https://browser.example.com", cookies: true });
  // The reference sends the fallback unless `domainVerification` holds
  // (app/init/resources/request.php:335-342, Account/Base.php:270-272); an IP
  // API host has no registrable domain, so a browser origin gets it too.
  assert.ok(
    header(response, "x-fallback-cookies")?.startsWith(`{"a_session_${project}":"`),
    "browser origin on another domain receives the fallback credential",
  );
  assert.ok(setCookies(response).some((line) => line.startsWith(`a_session_${project}=`)));
  response = await request("POST", "https://api.example.com/v1/account/sessions/anonymous", {
    headers: { origin: "https://browser.example.com", "x-appwrite-project": project },
  });
  assert.equal(response.status, 201, response.text);
  assert.equal(header(response, "x-fallback-cookies"), null, "a verified domain keeps the credential in the cookie");
  passed("session_fallback_follows_domain_verification");

  // 11. The HTTPS session cookie adds Secure and scopes Domain to the API host;
  //     the legacy duplicate still has no SameSite and no Max-Age.
  response = await request("POST", "https://api.example.test/v1/account/sessions/anonymous", {
    headers: { "x-appwrite-project": project },
  });
  assert.equal(response.status, 201, response.text);
  assert.equal(header(response, "cache-control"), "private, no-store");
  assertBaseline(response, { cookies: true });
  assert.equal(header(response, "strict-transport-security"), hsts);
  const secureCookies = setCookies(response);
  const securePrimary = secureCookies.find((line) => line.startsWith(`a_session_${project}=`));
  const secureLegacy = secureCookies.find((line) => line.startsWith(`a_session_${project}_legacy=`));
  assert.ok(securePrimary, "secure primary session cookie");
  assert.ok(secureLegacy, "secure legacy session cookie");
  assert.match(securePrimary, /; Domain=\.api\.example\.test/);
  assert.match(securePrimary, /; Secure/);
  assert.match(securePrimary, /; SameSite=None/);
  assert.doesNotMatch(securePrimary, /; Max-Age=/);
  assert.match(secureLegacy, /; Domain=\.api\.example\.test/);
  assert.match(secureLegacy, /; Secure/);
  assert.doesNotMatch(secureLegacy, /; SameSite/);
  assert.doesNotMatch(secureLegacy, /; Max-Age=/);
  passed("session_cookie_flags_https");

  // 12. CSP where it is actually applicable in this fixture: an inline SVG
  //     favicon is served under `default-src 'none'; sandbox`, with the private
  //     avatar cache and no framing/referrer/content-disposition.
  const faviconUrl = `http://127.0.0.1/v1/avatars/favicon?url=${encodeURIComponent("https://icons.example.com/page.html")}`;
  response = await request("GET", faviconUrl);
  assert.equal(response.status, 200, response.text);
  assert.equal(header(response, "content-type"), "image/svg+xml");
  assert.equal(header(response, "content-security-policy"), "default-src 'none'; sandbox");
  assert.equal(header(response, "cache-control"), "private, max-age=2592000");
  assert.equal(header(response, "x-content-type-options"), "nosniff");
  assertBaseline(response, { csp: "default-src 'none'; sandbox" });
  assert.deepEqual(outbound, ["https://icons.example.com/page.html", "https://icons.example.com/icon.svg"]);
  passed("avatar_svg_csp");

  // 13. The invariant over every response collected above: no literal wildcard
  //     ACAO, credentials always pair with a concrete origin or no ACAO, Vary
  //     always names Origin, Server is constant, and nosniff/HSTS follow the
  //     preflight/scheme rules.
  for (const record of seen) {
    const where = `${record.method} ${record.url}`;
    const acao = header(record, "access-control-allow-origin");
    assert.notEqual(acao, "*", `${where}: literal wildcard ACAO`);
    assert.match(header(record, "vary") ?? "", /(^|,\s*)origin(\s*,|$)/i, `${where}: Vary: Origin`);
    assert.equal(header(record, "server"), "Appwrite", `${where}: Server`);
    if (record.preflight) {
      assert.equal(header(record, "x-content-type-options"), null, `${where}: preflight nosniff`);
      assert.equal(header(record, "strict-transport-security"), null, `${where}: preflight HSTS`);
    } else {
      assert.equal(header(record, "x-content-type-options"), "nosniff", `${where}: nosniff`);
      assert.equal(
        header(record, "strict-transport-security"),
        record.secure ? hsts : null,
        `${where}: HSTS`,
      );
    }
    if (header(record, "access-control-allow-credentials") === "true") {
      assert.ok(
        acao === null || /^[a-z][a-z0-9+.-]*:\/\//i.test(acao),
        `${where}: credentials require a concrete origin or no ACAO`,
      );
    }
  }
  passed("header_invariants");

  limits.push(
    "The Worker does not redirect HTTP to HTTPS or enforce `_APP_OPTIONS_FORCE_HTTPS` on the main router; HSTS only appears after an HTTPS request (http-security.md finding 1). The proof pins HSTS on HTTPS and its absence on HTTP.",
    "CORS preflight reflects any well-formed origin with `Access-Control-Allow-Credentials: true`; the following real request is still refused by `Cors::inspect` (finding 7). Static OPTIONS has the same reflection through `site_headers`.",
    "Session cookies use `Domain=.<host>`, the primary cookie is always `SameSite=None` (including plain HTTP where `Secure` is omitted), and the legacy duplicate has no `SameSite` (finding 3). These are reference-parity gaps, not port regressions.",
    "Authenticated JSON successes and S3 XML have no default `private, no-store`; `Vary` covers only `Origin`, not Cookie/Authorization/Appwrite headers (finding 4). The proof pins the absence on the API success path.",
    "Console redirects copy recovery/invite secrets into `Location` but send no `Cache-Control` and no `Referrer-Policy` (finding 11); the proof pins that absence.",
    "Static platform HTML (asset, 404, 405/OPTIONS, redirect, error page) intentionally carries no CSP, `Referrer-Policy` or `X-Frame-Options` (finding 10); only the static preview redirect adds `Referrer-Policy: no-referrer`. CSP is applied on storage/S3/avatar SVG paths, not on API/console/static responses.",
    "HSTS is `max-age=10886400` without `includeSubDomains` or `preload` (finding 12); the proof asserts the exact value and the absence of the directives.",
    "MQTT/WebSocket upgrade and custom-domain proxy redirects return before `Cors::apply()` (finding 2); this fixture covers API, console and static-site responses only.",
  );

  process.stdout.write(
    JSON.stringify({ suite: "security-headers-proof", scope: "candidate", status: "passed", scenarios, limits }) +
      "\n",
  );
} finally {
  await runtime.dispose();
}