// HTTP core proof.
//
// Exercises the behaviours implemented by `worker/src/http.rs`,
// `worker/src/upload_range.rs` and `worker/src/cors.rs`: error payload shape,
// unknown routes, method mismatch, preflight, CORS on errors, malformed and
// oversized bodies, storage range errors and HEAD responses.
//
// Run against a Worker bundle and a migrated local D1 directory:
//
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//   rm -rf /tmp/fullboard-http-core-state
//   CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
//     --local --persist-to /tmp/fullboard-http-core-state
//
//   cd ../../..
//   node crates/fullboard/migration/fixtures/http-core-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-http-core-state/v3
//
// The proof seeds one project, one key and one registered web platform host,
// creates a bucket, uploads a small file and then asserts the HTTP surface.
// It is idempotent: bucket and file identifiers are unique per run.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node http-core-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");

const project = "http-core-proof";
const key = "standard_synthetic_http_core_proof";
const consoleUrl = "https://console.example.test";
const registeredOrigin = "https://browser.example.com";
const unregisteredOrigin = "https://unregistered.invalid";
const routeNotFound =
  "Route not found. Please ensure the endpoint is configured correctly and that the API route is valid for this SDK version. Refer to the API docs for more details.";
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
const scenarios = [];
const limits = [];
const passed = (scenario) => scenarios.push({ id: "http-core-proof:" + scenario, status: "passed" });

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
    queueProducers: { EVENTS: "http-core-proof-events" },
    queueConsumers: { "http-core-proof-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_CONSOLE_URL: consoleUrl,
    },
  }),
);

async function request(method, path, { headers = {}, body, origin, key: keyed = true, status } = {}) {
  const merged = {};
  if (keyed) {
    merged["x-appwrite-project"] = project;
    merged["x-appwrite-key"] = key;
  }
  Object.assign(merged, headers);
  if (origin !== undefined) {
    merged.origin = origin;
  }
  const response = await runtime.dispatchFetch("http://127.0.0.1" + path, {
    method,
    headers: merged,
    body,
    redirect: "manual",
  });
  const text = await response.text();
  const kind = response.headers.get("content-type") || "";
  let parsed = null;
  if (text && kind.split(";")[0].trim() === "application/json") {
    parsed = JSON.parse(text);
  }
  if (status !== undefined) {
    assert.equal(response.status, status, `${method} ${path}: expected ${status}, got ${response.status}: ${text}`);
  }
  return { response, status: response.status, headers: response.headers, text, body: parsed };
}

function assertError(response, status, type, message) {
  assert.equal(response.status, status);
  assert.equal(response.headers.get("content-type"), "application/json; charset=UTF-8");
  assert.deepEqual(Object.keys(response.body), ["message", "code", "type", "version"]);
  assert.equal(response.body.code, status);
  assert.equal(typeof response.body.code, "number");
  assert.equal(response.body.type, type);
  assert.equal(response.body.version, "2.7.2");
  if (message !== undefined) {
    assert.equal(response.body.message, message);
  }
  for (const forbidden of ["file", "line", "trace", "stack"]) {
    assert.equal(forbidden in response.body, false, `error body must not expose ${forbidden}`);
  }
  assert.equal(response.headers.get("cache-control"), "no-cache, no-store, must-revalidate");
  assert.equal(response.headers.get("expires"), "0");
  assert.equal(response.headers.get("pragma"), "no-cache");
  assert.equal(response.headers.get("server"), "Appwrite");
  assert.equal(response.headers.get("x-content-type-options"), "nosniff");
  assert.equal(response.headers.get("vary"), "Origin");
}

function assertCors(response) {
  assert.equal(response.headers.get("access-control-allow-methods"), "GET, POST, PUT, PATCH, DELETE");
  assert.equal(response.headers.get("access-control-allow-headers"), allowedHeaders);
  assert.equal(
    response.headers.get("access-control-expose-headers"),
    "X-Appwrite-Session, X-Fallback-Cookies",
  );
  assert.equal(response.headers.get("access-control-allow-credentials"), "true");
  assert.equal(response.headers.get("access-control-max-age"), "86400");
}

async function seed(db) {
  const digest = createHash("sha256").update(key).digest("hex");
  const scopes = ["account", "sessions.write", "buckets.read", "buckets.write", "files.read", "files.write"];
  await db.batch([
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind(project),
    db.prepare("UPDATE platform_projects SET platform_hosts=?2 WHERE id=?1").bind(project, JSON.stringify(["browser.example.com"])),
    db
      .prepare("INSERT OR IGNORE INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)")
      .bind(project, digest, JSON.stringify(scopes)),
  ]);
}

try {
  await seed(await runtime.getD1Database("PLATFORM"));
  const suffix = Date.now().toString(36);
  const bucket = "http-core-" + suffix;
  const file = "http-core-file-" + suffix;
  const payload = Buffer.from("HTTP core range proof");

  const bucketResponse = await request("POST", "/v1/storage/buckets", {
    status: 201,
    headers: { "content-type": "application/json" },
    body: JSON.stringify({
      bucketId: bucket,
      name: "HTTP core proof",
      maximumFileSize: 1_000,
      allowedFileExtensions: [],
      fileSecurity: false,
      enabled: true,
      encryption: false,
      antivirus: false,
      transformations: true,
      stripMetadata: false,
      compression: "none",
      permissions: [],
    }),
  });
  assert.equal(bucketResponse.body.$id, bucket);

  const boundary = "fullboard-http-core-upload";
  const uploadBody = Buffer.concat([
    Buffer.from(
      `--${boundary}\r\nContent-Disposition: form-data; name="fileId"\r\n\r\n${file}\r\n` +
        `--${boundary}\r\nContent-Disposition: form-data; name="file"; filename="http-core.txt"\r\n` +
        "Content-Type: text/plain\r\n\r\n",
    ),
    payload,
    Buffer.from(`\r\n--${boundary}--\r\n`),
  ]);
  const upload = await request("POST", `/v1/storage/buckets/${bucket}/files`, {
    status: 201,
    headers: { "content-type": `multipart/form-data; boundary=${boundary}` },
    body: uploadBody,
  });
  assert.equal(upload.body.sizeOriginal, payload.length);

  // The upload Content-Range parser follows Utopia's ctype_digit checks: a
  // leading plus is refused, while a non-"bytes" unit is accepted because the
  // reference only reads the numbers. An endpoint equal to the declared total
  // is tolerated, an endpoint past it is not.
  async function chunk(id, contentRange, bytes, status) {
    const marker = "fullboard-http-core-chunk-" + id;
    const body = Buffer.concat([
      Buffer.from(
        `--${marker}\r\nContent-Disposition: form-data; name="fileId"\r\n\r\n${id}\r\n` +
          `--${marker}\r\nContent-Disposition: form-data; name="file"; filename="chunk.txt"\r\n` +
          "Content-Type: text/plain\r\n\r\n",
      ),
      bytes,
      Buffer.from(`\r\n--${marker}--\r\n`),
    ]);
    return request("POST", `/v1/storage/buckets/${bucket}/files`, {
      status,
      headers: { "content-type": `multipart/form-data; boundary=${marker}`, "content-range": contentRange },
      body,
    });
  }

  const last = payload.length - 1;
  let chunkResponse = await chunk("chunk-plus-" + suffix, `bytes +0-${last}/${payload.length}`, payload, 400);
  assertError(chunkResponse, 400, "storage_invalid_content_range");
  passed("upload_range_rejects_plus");

  chunkResponse = await chunk("chunk-total-" + suffix, `bytes 0-${payload.length + 1}/${payload.length}`, payload, 400);
  assertError(chunkResponse, 400, "storage_invalid_content_range");
  passed("upload_range_rejects_past_total");

  chunkResponse = await chunk("chunk-unit-" + suffix, `items 0-${last}/${payload.length}`, payload, 201);
  assert.equal(chunkResponse.body.sizeOriginal, payload.length);
  passed("upload_range_accepts_reference_unit");

  chunkResponse = await chunk("chunk-inclusive-" + suffix, `bytes 0-${payload.length}/${payload.length}`, payload, 201);
  assert.equal(chunkResponse.body.sizeOriginal, payload.length);
  passed("upload_range_accepts_inclusive_total");

  // 1. Unknown route, no Origin: the wildcard reference error, no debug trace.
  let response = await request("GET", "/v1/http-core/missing", { status: 404 });
  assertError(response, 404, "general_route_not_found", routeNotFound);
  assertCors(response);
  assert.equal(response.headers.get("access-control-allow-origin"), null);
  assert.equal(response.headers.get("strict-transport-security"), null);
  passed("unknown_route_error_shape");

  // 2. The same error keeps CORS for a registered origin.
  response = await request("GET", "/v1/http-core/missing", { status: 404, origin: registeredOrigin });
  assertError(response, 404, "general_route_not_found", routeNotFound);
  assertCors(response);
  assert.equal(response.headers.get("access-control-allow-origin"), registeredOrigin);
  passed("unknown_route_error_keeps_cors");

  // 3. An unregistered browser origin is denied before routing and still carries CORS.
  response = await request("GET", "/v1/http-core/missing", { status: 403, origin: unregisteredOrigin, key: false });
  assert.equal(response.body.type, "general_unknown_origin");
  assert.match(response.body.message, /Invalid Origin/);
  assert.equal(response.body.code, 403);
  assert.equal(response.headers.get("access-control-allow-origin"), null);
  assert.equal(response.headers.get("vary"), "Origin");
  assertCors(response);
  passed("origin_denied_error_keeps_cors");

  // 4. HTTPS responses carry HSTS; plain HTTP does not.
  const secure = await runtime.dispatchFetch("https://127.0.0.1/v1/http-core/missing", {
    headers: { "x-appwrite-project": project, "x-appwrite-key": key },
  });
  assert.equal(secure.status, 404);
  assert.equal(secure.headers.get("strict-transport-security"), "max-age=10886400");
  await secure.text();
  passed("error_hsts_on_https");

  // 5. A known path with the wrong method falls through the wildcard, as in the reference.
  const health = await request("GET", "/v1/health/version", { status: 200 });
  assert.match(health.body.version, /^\d+\.\d+\.\d+$/);
  response = await request("POST", "/v1/health/version", {
    status: 404,
    headers: { "content-type": "application/json" },
    body: "{}",
  });
  assertError(response, 404, "general_route_not_found", routeNotFound);
  passed("method_mismatch_is_route_not_found");

  // 6. Preflight reflects a syntactically valid origin, even unregistered, with the reference lists.
  response = await runtime.dispatchFetch("http://127.0.0.1/v1/account", {
    method: "OPTIONS",
    headers: { origin: "https://Unregistered.INVALID" },
  });
  assert.equal(response.status, 204);
  assert.equal(response.headers.get("access-control-allow-origin"), unregisteredOrigin);
  assertCors(response);
  assert.equal(response.headers.get("vary"), "Origin");
  assert.equal(response.headers.get("server"), "Appwrite");
  assert.equal(response.headers.get("x-content-type-options"), null);
  assert.equal(response.headers.get("strict-transport-security"), null);
  assert.equal(await response.text(), "");
  passed("preflight_unregistered_origin");

  response = await runtime.dispatchFetch("http://127.0.0.1/v1/account", {
    method: "OPTIONS",
    headers: { origin: "null" },
  });
  assert.equal(response.status, 204);
  assert.equal(response.headers.get("access-control-allow-origin"), null);
  assertCors(response);
  passed("preflight_opaque_origin");

  response = await runtime.dispatchFetch("http://127.0.0.1/v1/locale/countries", { method: "OPTIONS" });
  assert.equal(response.status, 204);
  assert.equal(response.headers.get("access-control-allow-origin"), null);
  assertCors(response);
  passed("preflight_without_origin");

  // Userinfo and a backslash in the authority never reach the response, even
  // when the visible hostname is registered.
  for (const origin of ["https://user@browser.example.com", "https://browser.example.com\\@evil.invalid"]) {
    response = await runtime.dispatchFetch("http://127.0.0.1/v1/account", { method: "OPTIONS", headers: { origin } });
    assert.equal(response.status, 204, origin);
    assert.equal(response.headers.get("access-control-allow-origin"), null, origin);
    assertCors(response);
  }
  passed("preflight_rejects_malformed_authorities");

  // 7. Malformed JSON, wrong content type and oversized bodies are deterministic JSON errors.
  response = await request("POST", "/v1/account/sessions/email", {
    status: 400,
    origin: registeredOrigin,
    headers: { "content-type": "application/json" },
    body: "{",
  });
  assertError(response, 400, "general_argument_invalid", "Invalid JSON object");
  assertCors(response);
  assert.equal(response.headers.get("access-control-allow-origin"), registeredOrigin);
  passed("invalid_json_body_error");

  response = await request("POST", "/v1/account/sessions/email", {
    status: 400,
    headers: { "content-type": "text/plain" },
    body: "{}",
  });
  assertError(response, 400, "general_argument_invalid", "Expected a JSON request body");
  passed("wrong_content_type_error");

  response = await request("POST", "/v1/account/sessions/email", {
    status: 413,
    origin: unregisteredOrigin,
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ email: "proof@example.com", password: "x".repeat(16_500) }),
  });
  assertError(response, 413, "general_payload_too_large", "The request body exceeds the allowed size");
  assertCors(response);
  assert.equal(response.headers.get("access-control-allow-origin"), null);
  passed("oversized_body_is_bounded");

  // 8. Unsatisfiable and malformed ranges answer 416 with the current size, and a
  //    satisfiable range still serves bytes.
  const download = `/v1/storage/buckets/${bucket}/files/${file}/download`;
  response = await request("GET", download, {
    status: 416,
    origin: registeredOrigin,
    headers: { range: "bytes=9999-10000" },
  });
  assertError(response, 416, "storage_invalid_range", "The requested range is not satisfiable. Please check the value of the Range header.");
  assert.equal(response.headers.get("content-range"), `bytes */${payload.length}`);
  assertCors(response);
  assert.equal(response.headers.get("access-control-allow-origin"), registeredOrigin);
  passed("unsatisfiable_range_error");

  response = await request("GET", download, { status: 416, headers: { range: "bytes=abc" } });
  assertError(response, 416, "storage_invalid_range");
  assert.equal(response.headers.get("content-range"), `bytes */${payload.length}`);
  passed("malformed_range_error");

  response = await request("GET", download, { status: 206, headers: { range: "bytes=0-3" } });
  assert.equal(response.headers.get("content-range"), `bytes 0-3/${payload.length}`);
  assert.equal(response.text, payload.subarray(0, 4).toString());
  passed("satisfiable_range");

  // 9. HEAD responses keep their status and headers and carry no body. The
  //    console redirect still resolves for GET; the Worker dispatcher does not
  //    map HEAD to GET (see the limits below), so its HEAD answers with the
  //    wildcard 404 instead of the reference redirect.
  const get = await request("GET", "/login", { key: false });
  assert.equal(get.status, 302);
  assert.equal(get.headers.get("location"), consoleUrl + "/sign-in");
  const headRedirect = await request("HEAD", "/login", { key: false });
  assert.equal(headRedirect.status, 404);
  // `/login` is off the `/v1` routes, so the error is the reference HTML error
  // view (app/controllers/general.php:1574-1592), still without a HEAD body.
  assert.equal(headRedirect.headers.get("content-type"), "text/html; charset=UTF-8");
  assert.equal(headRedirect.text, "");
  passed("head_redirect_is_bodyless");

  const headApi = await request("HEAD", "/v1/health/version");
  assert.equal(headApi.status, 404);
  assert.equal(headApi.headers.get("content-type"), "application/json; charset=UTF-8");
  assert.equal(headApi.text, "");
  passed("head_api_is_bodyless");

  limits.push(
    "HEAD is mapped to GET by Utopia, but the Worker dispatcher matches GET routes strictly: HEAD /v1/health/version and HEAD /login return 404 where the reference returns 200 and 302. The body is empty in every case.",
    "general_payload_too_large with 413 is a Worker limit; the reference error catalogue has no such type and its request cap is the 12 MiB Swoole package length.",
    "Request body limits are per handler (account 16 KiB, GraphQL transport) rather than a single HTTP core cap.",
    "Storage delivery accepts suffix ranges (bytes=-N) while Utopia's range parser rejects them; the shared upload Content-Range parser is strict about digits and chunk boundaries.",
    "HTTP compression and X-Debug-Speed are left to the Cloudflare edge; the reference compresses at 1 KiB and always adds X-Debug-Speed.",
  );

  process.stdout.write(JSON.stringify({ suite: "http-core-proof", scope: "candidate", status: "passed", scenarios, limits }) + "\n");
} finally {
  await runtime.dispose();
}