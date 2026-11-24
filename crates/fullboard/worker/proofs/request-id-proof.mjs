// Request correlation proof.
//
// Boots the built Worker in Miniflare and checks the contract documented in
// `docs/observability-code.md` §7:
//
//   1. a success, a 4xx, a CORS preflight and a 5xx all carry `X-Request-Id`;
//   2. a client-supplied safe id is echoed unchanged and a malformed one is
//      replaced by a generated `req_...` id;
//   3. a missing id falls back to `CF-Ray`;
//   4. a 5xx emits exactly one seven-field `http_error` line whose
//      `request_id` equals the response header;
//   5. a 2xx/4xx emits no `http_error` line;
//   6. the query string, the cookie, the API key and the request id are never
//      echoed outside the fields the line is allowed to carry.
//
// Build the Worker and apply the migrations to a fresh local state first:
//
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//   rm -rf /tmp/fullboard-request-id-state
//   CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
//     --local --persist-to /tmp/fullboard-request-id-state
//
//   cd ../../..
//   node crates/fullboard/worker/proofs/request-id-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-request-id-state/v3
//
// The 5xx is `GET /v1/health/geo` without a configured geo endpoint: the route
// answers the reference's unconfigured error. It needs a project key only to
// pass the `health.read` scope gate, seeded here with a synthetic digest.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node request-id-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../package.json", import.meta.url));
const { Miniflare, Log, LogLevel, convertV4MiniflareOptions } = require("miniflare");

const origin = "http://127.0.0.1";
const project = "console";
const key = "standard_synthetic_request_id_proof";
const geo = "/v1/health/geo";
const fields = ["duration_ms", "error_category", "event", "method", "request_id", "route", "status"];
const stripAnsi = (value) => value.replace(/\u001b\[[0-9;]*m/g, "");
const scenarios = [];
const passed = (scenario) => scenarios.push(`request-id-proof:${scenario}`);

// The Worker sends `console.error!` to `/core/log`, which Miniflare forwards to
// its own logger. Overriding `log` keeps every line for the assertions instead
// of printing it.
const lines = [];
class CaptureLog extends Log {
  log(message) {
    lines.push(stripAnsi(message));
  }
  error(message) {
    lines.push(stripAnsi(message.stack ?? String(message)));
  }
}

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
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: { APP_LOCALE: "en", APP_STORAGE_ANTIVIRUS: "disabled", APP_STORAGE_SIGNATURE: "local" },
    log: new CaptureLog(LogLevel.DEBUG),
  }),
);

const database = await runtime.getD1Database("PLATFORM");
await database
  .prepare("INSERT OR REPLACE INTO platform_project_keys(project_id,secret_digest,scopes,id) VALUES(?1,?2,'[\"health.read\"]','request-id-proof')")
  .bind(project, createHash("sha256").update(key).digest("hex"))
  .run();

const errorEvents = () =>
  lines.flatMap((line) => {
    const start = line.indexOf('{"event":"http_error"');
    if (start < 0) return [];
    return [JSON.parse(line.slice(start))];
  });
const eventsFor = (requestId) => errorEvents().filter((event) => event.request_id === requestId);

async function call({ path, method = "GET", headers = {} }) {
  const response = await runtime.dispatchFetch(origin + path, { method, headers });
  // Drain the body so the request finishes before the next scenario.
  await response.text();
  return { status: response.status, header: response.headers.get("x-request-id"), headers: response.headers };
}

try {
  const success = await call({ path: "/v1/health/version", headers: { "x-request-id": "proof-success-0001" } });
  assert.equal(success.status, 200);
  assert.equal(success.header, "proof-success-0001");
  assert.equal(eventsFor("proof-success-0001").length, 0);
  passed("success-carries-request-id-without-an-error-line");

  const missing = await call({ path: "/v1/not-a-route", headers: { "x-request-id": "proof-404-0001" } });
  assert.equal(missing.status, 404);
  assert.equal(missing.header, "proof-404-0001");
  assert.equal(eventsFor("proof-404-0001").length, 0);
  passed("client-error-carries-request-id-without-an-error-line");

  const preflight = await call({
    path: "/v1/health/version",
    method: "OPTIONS",
    headers: {
      "x-request-id": "proof-preflight-0001",
      origin: "https://proof.example",
      "access-control-request-method": "GET",
      "access-control-request-headers": "x-request-id",
    },
  });
  assert.equal(preflight.status, 204);
  assert.equal(preflight.header, "proof-preflight-0001");
  assert.match(preflight.headers.get("access-control-allow-headers") ?? "", /(^|,)\s*X-Request-Id\s*(,|$)/i);
  assert.match(preflight.headers.get("access-control-expose-headers") ?? "", /(^|,)\s*X-Request-Id\s*(,|$)/i);
  assert.equal(eventsFor("proof-preflight-0001").length, 0);
  passed("cors-preflight-carries-and-exposes-request-id");

  const failure = await call({
    path: geo + "?token=synthetic-proof-query-secret",
    headers: {
      "x-request-id": "proof-error-0001",
      "x-appwrite-project": project,
      "x-appwrite-key": key,
      cookie: "a_session=synthetic-proof-cookie",
    },
  });
  assert.equal(failure.status, 500);
  assert.equal(failure.header, "proof-error-0001");
  const failureEvents = eventsFor("proof-error-0001");
  assert.equal(failureEvents.length, 1);
  const event = failureEvents[0];
  assert.deepEqual(Object.keys(event).sort(), fields);
  assert.equal(event.event, "http_error");
  assert.equal(event.route, geo);
  assert.equal(event.method, "GET");
  assert.equal(event.status, 500);
  assert.equal(event.request_id, "proof-error-0001");
  assert.equal(event.error_category, "internal");
  assert.ok(Number.isInteger(event.duration_ms) && event.duration_ms >= 0);
  const serialized = JSON.stringify(errorEvents());
  for (const secret of ["synthetic-proof-query-secret", "synthetic-proof-cookie", key]) {
    assert.ok(!serialized.includes(secret), "a redacted value must never reach an error line");
  }
  passed("server-error-emits-one-seven-field-line-for-the-response-id");

  const generated = await call({ path: "/v1/health/version", headers: { "x-request-id": "bad id with spaces" } });
  assert.equal(generated.status, 200);
  assert.match(generated.header ?? "", /^req_[0-9a-f]{32}$/);
  assert.equal(eventsFor(generated.header).length, 0);
  passed("malformed-id-is-replaced");

  const ray = await call({
    path: geo,
    headers: { "cf-ray": "8c1f2a3b4c5d6e7f-CDG", "x-appwrite-project": project, "x-appwrite-key": key },
  });
  assert.equal(ray.status, 500);
  assert.equal(ray.header, "8c1f2a3b4c5d6e7f-CDG");
  assert.equal(eventsFor("8c1f2a3b4c5d6e7f-CDG").length, 1);
  passed("cf-ray-fallback-is-echoed-in-the-header-and-the-line");

  const uncorrelated = await call({
    path: geo,
    headers: { "x-request-id": "bad id", "x-appwrite-project": project, "x-appwrite-key": key },
  });
  assert.equal(uncorrelated.status, 500);
  assert.match(uncorrelated.header ?? "", /^req_[0-9a-f]{32}$/);
  assert.equal(eventsFor(uncorrelated.header).length, 1);
  passed("header-and-line-share-the-generated-id");

  assert.equal(errorEvents().length, 3, "exactly the three 5xx responses are logged, once each");
  passed("no-double-logging");

  for (const scenario of scenarios) console.log(`ok ${scenario}`);
} finally {
  await runtime.dispose();
}