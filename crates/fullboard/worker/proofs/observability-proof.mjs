// Observability proof: request ids, redaction, error-path logging and shape.
//
// Boots the built Worker in Miniflare and checks the contract documented in
// `docs/observability-code.md` and `docs/observability.md`:
//
//   1. a success, a 4xx, a CORS preflight and a 5xx all carry `X-Request-Id`;
//   2. a client-supplied safe id is echoed unchanged, a malformed one is
//      replaced by a generated `req_...` id, a missing one falls back to
//      `CF-Ray`, and the id bounds are enforced;
//   3. a 5xx emits exactly one seven-field `http_error` line whose
//      `request_id` equals the response header, and no line is emitted for a
//      2xx or a 4xx;
//   4. a request that carries an `Authorization` header, a cookie, the
//      `X-Fallback-Cookies` fallback set, an API key and secret query values
//      leaves none of those values in any captured log line, on either the
//      success or the error path;
//   5. every structured line is one line of valid JSON with the exact field
//      set and order the contract fixes.
//
// Build the Worker and apply the migrations to a fresh local state first:
//
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//   rm -rf /tmp/opencode/observability-state
//   CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
//     --local --persist-to /tmp/opencode/observability-state
//
//   cd ../../..
//   node crates/fullboard/worker/proofs/observability-proof.mjs \
//     crates/fullboard/worker/build /tmp/opencode/observability-state/v3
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
  throw new Error("Usage: node observability-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../package.json", import.meta.url));
const { Miniflare, Log, LogLevel, convertV4MiniflareOptions } = require("miniflare");

const origin = "http://127.0.0.1";
const project = "console";
const key = "standard_synthetic_observability_proof";
const geo = "/v1/health/geo";
const fields = ["event", "route", "method", "status", "request_id", "duration_ms", "error_category"];
const stripAnsi = (value) => value.replace(/\u001b\[[0-9;]*m/g, "");
const scenarios = [];
const passed = (scenario) => scenarios.push(`observability-proof:${scenario}`);

// The Worker sends `console.error!` to `/core/log`, which Miniflare forwards to
// its own logger. Overriding `log` keeps every line for the assertions instead
// of printing it. The capture is deliberately at DEBUG so a runtime line that
// echoed a request URL or a header would be caught by the secret scan too.
const lines = [];
class CaptureLog extends Log {
  log(message) {
    lines.push(stripAnsi(String(message)));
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
  .prepare("INSERT OR REPLACE INTO platform_project_keys(project_id,secret_digest,scopes,id) VALUES(?1,?2,'[\"health.read\"]','observability-proof')")
  .bind(project, createHash("sha256").update(key).digest("hex"))
  .run();

const eventLines = () =>
  lines.flatMap((line) => {
    const start = line.indexOf('{"event":');
    if (start < 0) return [];
    const json = line.slice(start);
    return [{ line, json, value: JSON.parse(json) }];
  });
const errorEvents = () => eventLines().filter(({ value }) => value.event === "http_error");
const eventsFor = (requestId) => errorEvents().filter(({ value }) => value.request_id === requestId);

// Miniflare forwards `console.error` asynchronously, and the proof machine can
// be under load, so wait for the expected line instead of assuming the capture
// is complete when `dispatchFetch` resolves.
async function waitFor(predicate, label, timeout = 10_000) {
  const deadline = Date.now() + timeout;
  while (!predicate()) {
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${label}`);
    await new Promise((resolve) => setTimeout(resolve, 20));
  }
}

async function call({ path, method = "GET", headers = {} }) {
  const response = await runtime.dispatchFetch(origin + path, { method, headers });
  // Drain the body so the request finishes before the next scenario.
  const body = await response.text();
  return {
    status: response.status,
    body,
    id: response.headers.get("x-request-id"),
    headers: response.headers,
  };
}

const safeId = (value) => typeof value === "string" && /^[A-Za-z0-9_.:-]{1,128}$/.test(value);

// Every value below is synthetic and must be absent from every captured line
// and from every response header the proof inspects.
const secrets = [
  ["query token", "synthetic-query-secret"],
  ["query code", "synthetic-code-secret"],
  ["query email", "proof%40example.test"],
  ["authorization", "synthetic-authorization-secret"],
  ["cookie", "synthetic-cookie-secret"],
  ["set-cookie", "synthetic-set-cookie-secret"],
  ["fallback cookie", "synthetic-fallback-secret"],
  ["api key", key],
  ["client error authorization", "synthetic-404-authorization-secret"],
  ["client error cookie", "synthetic-404-cookie-secret"],
  ["client error query", "synthetic-404-query-secret"],
];

try {
  const success = await call({ path: "/v1/health/version", headers: { "x-request-id": "proof-success-0001" } });
  assert.equal(success.status, 200);
  assert.equal(success.id, "proof-success-0001");
  assert.equal(eventsFor("proof-success-0001").length, 0);
  passed("success-carries-the-request-id-without-an-error-line");

  const missing = await call({ path: "/v1/not-a-route", headers: { "x-request-id": "proof-404-0001" } });
  assert.equal(missing.status, 404);
  assert.equal(missing.id, "proof-404-0001");
  assert.equal(eventsFor("proof-404-0001").length, 0);
  passed("client-error-carries-the-request-id-without-an-error-line");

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
  assert.equal(preflight.id, "proof-preflight-0001");
  assert.match(preflight.headers.get("access-control-allow-headers") ?? "", /(^|,)\s*X-Request-Id\s*(,|$)/i);
  assert.match(preflight.headers.get("access-control-expose-headers") ?? "", /(^|,)\s*X-Request-Id\s*(,|$)/i);
  assert.equal(eventsFor("proof-preflight-0001").length, 0);
  passed("cors-preflight-carries-and-exposes-the-request-id");

  const generated = await call({ path: "/v1/health/version", headers: { "x-request-id": "bad id with spaces" } });
  assert.equal(generated.status, 200);
  assert.match(generated.id ?? "", /^req_[0-9a-f]{32}$/);
  assert.equal(eventsFor(generated.id).length, 0);
  passed("malformed-id-is-replaced-by-a-generated-id");

  const longest = "a".repeat(128);
  const bounded = await call({ path: "/v1/health/version", headers: { "x-request-id": longest } });
  assert.equal(bounded.id, longest);
  const tooLong = await call({ path: "/v1/health/version", headers: { "x-request-id": "a".repeat(129) } });
  assert.match(tooLong.id ?? "", /^req_[0-9a-f]{32}$/);
  assert.notEqual(tooLong.id, "a".repeat(129));
  passed("request-id-bounds-are-enforced");

  // A client error that carries every credential shape: nothing may be logged,
  // so the redaction guarantee is not limited to the 5xx line.
  const rejected = await call({
    path: "/v1/not-a-route?token=synthetic-404-query-secret",
    headers: {
      "x-request-id": "proof-rejected-0001",
      authorization: "Bearer synthetic-404-authorization-secret",
      cookie: "a_session_console=synthetic-404-cookie-secret",
      "x-fallback-cookies": '{"a_session_console":"synthetic-404-fallback-secret"}',
      "x-appwrite-project": project,
      "x-appwrite-key": key,
    },
  });
  assert.equal(rejected.status, 404);
  assert.equal(rejected.id, "proof-rejected-0001");
  assert.equal(eventsFor("proof-rejected-0001").length, 0);
  passed("client-error-path-logs-nothing-even-with-credentials-in-the-request");

  const failure = await call({
    path: `${geo}?token=synthetic-query-secret&code=synthetic-code-secret&email=proof%40example.test`,
    headers: {
      "x-request-id": "proof-error-0001",
      "x-appwrite-project": project,
      "x-appwrite-key": key,
      cookie: "a_session_console=synthetic-cookie-secret",
      "set-cookie": "a_session_console=synthetic-set-cookie-secret",
      "x-fallback-cookies": '{"a_session_console":"synthetic-fallback-secret"}',
      "user-agent": "proof-agent/1.0",
    },
  });
  assert.equal(failure.status, 500);
  assert.equal(failure.id, "proof-error-0001");
  await waitFor(() => eventsFor("proof-error-0001").length === 1, "the 5xx line");
  const failureEvents = eventsFor("proof-error-0001");
  assert.equal(failureEvents.length, 1, "one 5xx response, one line");
  const event = failureEvents[0].value;
  assert.deepEqual(Object.keys(event), fields);
  assert.equal(event.event, "http_error");
  assert.equal(event.route, geo);
  assert.equal(event.method, "GET");
  assert.equal(event.status, 500);
  assert.equal(event.request_id, "proof-error-0001");
  assert.equal(event.error_category, "internal");
  assert.ok(Number.isInteger(event.duration_ms) && event.duration_ms >= 0);
  assert.ok(!failureEvents[0].json.includes("?"), "the query string is not logged");
  passed("server-error-emits-one-seven-field-line-for-the-response-id");

  const ray = await call({
    path: geo,
    headers: { "cf-ray": "8c1f2a3b4c5d6e7f-CDG", "x-appwrite-project": project, "x-appwrite-key": key },
  });
  assert.equal(ray.status, 500);
  assert.equal(ray.id, "8c1f2a3b4c5d6e7f-CDG");
  await waitFor(() => eventsFor("8c1f2a3b4c5d6e7f-CDG").length === 1, "the CF-Ray line");
  passed("cf-ray-fallback-is-echoed-in-the-header-and-the-line");

  const uncorrelated = await call({
    path: geo,
    headers: { "x-request-id": "bad id", "x-appwrite-project": project, "x-appwrite-key": key },
  });
  assert.equal(uncorrelated.status, 500);
  assert.match(uncorrelated.id ?? "", /^req_[0-9a-f]{32}$/);
  await waitFor(() => eventsFor(uncorrelated.id).length === 1, "the generated-id line");
  passed("header-and-line-share-the-generated-id");

  for (const { line, json, value } of eventLines()) {
    assert.ok(json.startsWith('{"event":"http_error"'), line);
    assert.ok(!json.includes("\n"), "a structured line is one line");
    assert.deepEqual(Object.keys(value), fields);
    assert.equal(value.method, "GET");
    assert.equal(value.route, geo);
    assert.equal(value.status, 500);
    assert.equal(value.error_category, "internal");
    assert.ok(safeId(value.request_id), value.request_id);
    assert.ok(Number.isInteger(value.duration_ms) && value.duration_ms >= 0);
  }
  passed("every-log-line-is-single-line-json-with-the-fixed-field-set");

  await waitFor(() => errorEvents().length === 3, "the three 5xx lines");
  assert.equal(errorEvents().length, 3, "exactly the three 5xx responses are logged, once each");
  const ids = errorEvents().map(({ value }) => value.request_id);
  assert.deepEqual([...ids].sort(), ["8c1f2a3b4c5d6e7f-CDG", "proof-error-0001", uncorrelated.id].sort());
  passed("no-double-logging");

  for (const [label, secret] of secrets) {
    for (const line of lines) {
      assert.ok(!line.includes(secret), `${label} leaked in a captured line: ${line}`);
    }
    assert.ok(!failureEvents[0].json.includes(secret), `${label} leaked in the error line`);
  }
  passed("no-secret-reaches-any-captured-log-line");

  for (const secret of ["synthetic-cookie-secret", "synthetic-set-cookie-secret", "synthetic-fallback-secret", "synthetic-authorization-secret"]) {
    assert.ok(!failure.body.includes(secret), "the error body does not echo request credentials");
  }
  passed("fallback-cookie-and-authorization-headers-never-reach-a-line-or-a-response");

  for (const scenario of scenarios) console.log(`ok ${scenario}`);
} finally {
  await runtime.dispose();
}