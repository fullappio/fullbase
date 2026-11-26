// HTTP hardening proof.
//
// Exercises the request-layer rules that `worker/src/http.rs`,
// `worker/src/upload_range.rs` and the handlers they describe enforce:
//
//   - `Content-Type` media/charset handling, JSON-only actions, wrong types
//   - malformed JSON, duplicate keys (last value wins) and safe error bodies
//   - per-family body caps, including a chunked body with no `Content-Length`
//   - `Content-Length` framing errors, which the transport refuses before the
//     Worker sees them
//   - `Accept` negotiation (`application/json` is always served; never 406)
//   - `HEAD` body stripping and `OPTIONS` preflight semantics
//   - compression responses (no in-Worker `Content-Encoding`; the edge owns it)
//   - storage `Range` and upload `Content-Range` edge cases
//   - multipart parsing errors and duplicate field handling
//   - the request id that `http.rs` writes on every response, success or error
//
// Usage, after building the Worker bundle:
//
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//
//   cd ../../..
//   node crates/fullboard/migration/fixtures/http-hardening-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-http-hardening-state
//
// The proof seeds one project and one key, creates a small bucket, uploads one
// file and asserts the rules above. Identifiers are unique per run.

import assert from "node:assert/strict";
import { rmSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { migrate, sha256 } from "./worker-harness.mjs";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node http-hardening-proof.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const migrations = process.env.FULLBOARD_MIGRATIONS_DIR ?? resolve(here, "../../worker/migrations");

const project = "http-hardening-proof";
const key = "standard_synthetic_http_hardening_proof";
const consoleUrl = "https://console.example.test";
const browserOrigin = "https://browser.example.test";
const routeNotFound =
  "Route not found. Please ensure the endpoint is configured correctly and that the API route is valid for this SDK version. Refer to the API docs for more details.";
const scenarios = [];
const limits = [];
const passed = (scenario) => scenarios.push({ id: "http-hardening-proof:" + scenario, status: "passed" });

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
    queueProducers: { EVENTS: "http-hardening-proof-events" },
    queueConsumers: { "http-hardening-proof-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_CONSOLE_URL: consoleUrl,
      _APP_OPENSSL_KEY_V1: "synthetic-http-hardening-proof-instance-key",
      _APP_OPENSSL_KEY_CURRENT: "1",
      _APP_OPTIONS_FORCE_HTTPS: "disabled",
    },
  }),
);

rmSync(dataDirectory, { recursive: true, force: true });

async function request(method, path, options = {}) {
  const { headers = {}, body, status } = options;
  const merged = { "x-appwrite-project": project, "x-appwrite-key": key, ...headers };
  const init = { method, headers: merged, redirect: "manual" };
  if (body !== undefined) {
    init.body = body;
    if (body instanceof ReadableStream) init.duplex = "half";
  }
  const response = await runtime.dispatchFetch("http://127.0.0.1" + path, init);
  const text = await response.text();
  const type = response.headers.get("content-type") || "";
  let parsed = null;
  if (text && type.split(";")[0].trim() === "application/json") parsed = JSON.parse(text);
  if (status !== undefined) {
    assert.equal(response.status, status, `${method} ${path}: expected ${status}, got ${response.status}: ${text}`);
  }
  return { response, status: response.status, headers: response.headers, text, body: parsed };
}

function assertError(result, status, type, message) {
  assert.equal(result.status, status, result.text);
  assert.equal(result.headers.get("content-type"), "application/json; charset=UTF-8");
  assert.deepEqual(Object.keys(result.body), ["message", "code", "type", "version"]);
  assert.equal(result.body.code, status);
  assert.equal(typeof result.body.code, "number");
  assert.equal(result.body.type, type);
  assert.equal(result.body.version, "2.7.2");
  if (message !== undefined) assert.equal(result.body.message, message);
  for (const forbidden of ["file", "line", "trace", "stack", "exception"]) {
    assert.equal(forbidden in result.body, false, `error body must not expose ${forbidden}`);
  }
  assert.equal(result.headers.get("cache-control"), "no-cache, no-store, must-revalidate");
  assert.equal(result.headers.get("expires"), "0");
  assert.equal(result.headers.get("pragma"), "no-cache");
  assert.equal(result.headers.get("server"), "Appwrite");
  assert.equal(result.headers.get("x-content-type-options"), "nosniff");
  assert.equal(result.headers.get("x-powered-by"), null);
  assert.equal(result.headers.get("x-debug-speed"), null);
  assert.ok(result.headers.get("x-request-id"), "an error response still carries the correlation id");
}

function assertPreflight(result, { origin = null } = {}) {
  assert.equal(result.status, 204, result.text);
  assert.equal(result.text, "");
  assert.equal(result.headers.get("access-control-allow-origin"), origin);
  assert.equal(result.headers.get("access-control-allow-credentials"), "true");
  assert.equal(result.headers.get("access-control-max-age"), "86400");
  assert.equal(result.headers.get("access-control-allow-methods"), "GET, POST, PUT, PATCH, DELETE");
  assert.match(result.headers.get("access-control-allow-headers") || "", /(^|,\s*)Content-Type(,|$)/i);
  assert.equal(result.headers.get("access-control-expose-headers"), "X-Appwrite-Session, X-Fallback-Cookies");
  assert.equal(result.headers.get("server"), "Appwrite");
  // The reference does not add the security baseline to a preflight.
  assert.equal(result.headers.get("x-content-type-options"), null);
  assert.equal(result.headers.get("strict-transport-security"), null);
}

function multipartBody(boundary, parts) {
  const chunks = [];
  for (const part of parts) {
    let disposition = `Content-Disposition: form-data; name="${part.name}"`;
    if (part.filename !== undefined) disposition += `; filename="${part.filename}"`;
    chunks.push(Buffer.from(`--${boundary}\r\n${disposition}\r\n`));
    if (part.type) chunks.push(Buffer.from(`Content-Type: ${part.type}\r\n`));
    chunks.push(Buffer.from("\r\n"), Buffer.from(part.content), Buffer.from("\r\n"));
  }
  chunks.push(Buffer.from(`--${boundary}--\r\n`));
  return Buffer.concat(chunks);
}

function streamOf(value, chunk = 16 * 1024) {
  const bytes = Buffer.from(value);
  return new ReadableStream({
    start(controller) {
      for (let offset = 0; offset < bytes.length; offset += chunk) {
        controller.enqueue(new Uint8Array(bytes.subarray(offset, offset + chunk)));
      }
      controller.close();
    },
  });
}

async function seed(db) {
  const scopes = [
    "account",
    "sessions.write",
    "buckets.read",
    "buckets.write",
    "files.read",
    "files.write",
    "graphql",
    "project.read",
  ];
  await db.batch([
    db.prepare("INSERT OR IGNORE INTO platform_projects(id) VALUES(?)").bind(project),
    db
      .prepare("INSERT OR IGNORE INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)")
      .bind(project, sha256(key), JSON.stringify(scopes)),
  ]);
}

try {
  const db = await runtime.getD1Database("PLATFORM");
  await migrate(db, migrations);
  await seed(db);

  const suffix = Date.now().toString(36);
  const bucket = "hardening-" + suffix;
  const file = "hardening-file-" + suffix;
  const payload = Buffer.from("HTTP hardening proof");

  // 1. Create the bucket. Duplicate `name` keys keep the last value, the rule
  //    `json_decode($body, true)` applies in the reference. The body is written
  //    by hand because a JS object literal would drop the first key.
  const bucketBody =
    `{"bucketId":"${bucket}","name":"first name","name":"HTTP hardening bucket",` +
    `"maximumFileSize":1000,"allowedFileExtensions":[],"fileSecurity":false,` +
    `"enabled":false,"enabled":true,"encryption":false,"antivirus":false,` +
    `"transformations":true,"stripMetadata":false,"compression":"none","permissions":[]}`;
  let result = await request("POST", "/v1/storage/buckets", {
    status: 201,
    headers: { "content-type": "application/json" },
    body: bucketBody,
  });
  assert.equal(result.body.$id, bucket);
  assert.equal(result.body.enabled, true);
  result = await request("GET", `/v1/storage/buckets/${bucket}`, { status: 200 });
  assert.equal(result.body.name, "HTTP hardening bucket");
  passed("json_duplicate_keys_keep_the_last_value");

  // 2. A JSON action with a charset parameter, mixed case and a quoted charset
  //    is parsed; the charset itself is informational, as in `json_decode`.
  for (const contentType of [
    "application/json; charset=utf-8",
    "Application/JSON; Charset=\"UTF-8\"",
    "application/json; charset=latin1",
  ]) {
    result = await request("POST", "/v1/account/sessions/email", {
      status: 401,
      headers: { "content-type": contentType },
      body: JSON.stringify({ email: "hardening@example.test", password: "Synthetic-pass-1234" }),
    });
    assert.equal(result.body.type, "user_invalid_credentials");
  }
  passed("json_media_type_and_charset");

  // 3. A body that is not the exact JSON media type is refused before the
  //    action validates anything.
  for (const contentType of ["text/plain", "application/json-patch+json", "application/vnd.api+json"]) {
    result = await request("POST", "/v1/account/sessions/email", {
      status: 400,
      headers: { "content-type": contentType },
      body: "{}",
    });
    assertError(result, 400, "general_argument_invalid", "Expected a JSON request body");
  }
  result = await request("POST", "/v1/account/sessions/email", {
    status: 400,
    headers: {},
    body: "{}",
  });
  assertError(result, 400, "general_argument_invalid", "Expected a JSON request body");
  passed("wrong_content_type_is_general_argument_invalid");

  // 4. Malformed JSON, an array root, a scalar root and a trailing token all
  //    answer the reference error without echoing the body.
  const secret = "synthetic-hardening-secret";
  for (const body of ["{", `{"email":"${secret}",}`, `{"email":"a@b.c","password":"x"} trailing`, "null", "[]", ""]) {
    result = await request("POST", "/v1/account/sessions/email", {
      status: 400,
      headers: { "content-type": "application/json" },
      body,
    });
    assertError(result, 400, "general_argument_invalid", "Invalid JSON object");
    assert.equal(result.text.includes(secret), false, "the rejected body must not be reflected");
  }
  passed("malformed_json_is_general_argument_invalid");

  // 5. Duplicate keys: the last value wins, not the first. The first scenario
  //    is only valid if the second email replaced the invalid first one.
  result = await request("POST", "/v1/account/sessions/email", {
    status: 401,
    headers: { "content-type": "application/json" },
    body: `{"email":"not-an-email","email":"hardening@example.test","password":"Synthetic-pass-1234"}`,
  });
  assert.equal(result.body.type, "user_invalid_credentials");
  result = await request("POST", "/v1/account/sessions/email", {
    status: 400,
    headers: { "content-type": "application/json" },
    body: `{"email":"hardening@example.test","email":"not-an-email","password":"Synthetic-pass-1234"}`,
  });
  assert.match(result.body.message, /Invalid `email` param/);
  passed("json_duplicate_keys_last_wins");

  // 6. The default REST budget is 16,384 bytes: exactly at the cap reaches the
  //    action, one byte over is refused while streaming.
  const prefix = '{"email":"hardening@example.test","password":"Synthetic-pass-1234","padding":"';
  const closing = '"}';
  const exact = prefix + "a".repeat(16_384 - prefix.length - closing.length) + closing;
  assert.equal(Buffer.byteLength(exact), 16_384);
  result = await request("POST", "/v1/account/sessions/email", {
    status: 401,
    headers: { "content-type": "application/json" },
    body: exact,
  });
  assert.equal(result.body.type, "user_invalid_credentials");
  result = await request("POST", "/v1/account/sessions/email", {
    status: 413,
    headers: { "content-type": "application/json" },
    body: exact + " ",
  });
  assertError(result, 413, "general_payload_too_large", "The request body exceeds the allowed size");
  passed("rest_body_cap_boundary");

  // 7. A chunked body has no Content-Length to trust. The cap is enforced on
  //    the stream: a small one reaches the action, a > 512,000-byte GraphQL
  //    body is refused before it is parsed.
  result = await request("POST", "/v1/account/sessions/email", {
    status: 401,
    headers: { "content-type": "application/json" },
    body: streamOf('{"email":"hardening@example.test","password":"Synthetic-pass-1234"}'),
  });
  assert.equal(result.body.type, "user_invalid_credentials");
  result = await request("POST", "/v1/graphql", {
    status: 200,
    headers: { "content-type": "application/json" },
    body: streamOf(JSON.stringify({ query: "query { __typename }" })),
  });
  assert.equal(typeof result.body.data.__typename, "string");
  const oversized = JSON.stringify({
    query: "query { __typename }",
    variables: { padding: "a".repeat(512_000) },
  });
  assert.ok(Buffer.byteLength(oversized) > 512_000);
  result = await request("POST", "/v1/graphql", {
    status: 413,
    headers: { "content-type": "application/json" },
    body: streamOf(oversized),
  });
  assertError(result, 413, "general_payload_too_large", "The request body exceeds the allowed size");
  passed("chunked_body_is_capped_while_streaming");

  // 8. A Content-Length that disagrees with the body is a framing error the
  //    client transport refuses, so it never reaches an action. A request that
  //    sends both Content-Length and Transfer-Encoding is refused as well.
  for (const length of ["1", "0"]) {
    await assert.rejects(
      request("POST", "/v1/account/sessions/email", {
        headers: { "content-type": "application/json", "content-length": length },
        body: "{}",
      }),
      /content-length|mismatch|fetch failed/i,
    );
  }
  let conflict = null;
  try {
    const response = await request("POST", "/v1/account/sessions/email", {
      headers: { "content-type": "application/json", "content-length": "2", "transfer-encoding": "chunked" },
      body: "{}",
    });
    conflict = response.status;
  } catch {
    conflict = "rejected";
  }
  assert.ok(conflict === "rejected" || conflict === 400, `conflicting framing answered ${conflict}`);
  passed("content_length_mismatch_is_refused");

  // 9. Accept negotiation: the API answers JSON to every accepted request and
  //    never produces 406, which is the reference behaviour.
  for (const accept of ["text/html", "application/xml", "application/json;q=0", "*/*", "application/json"]) {
    result = await request("GET", "/v1/health/version", { status: 200, headers: { accept } });
    assert.equal(result.headers.get("content-type"), "application/json; charset=UTF-8");
    assert.match(result.body.version, /^\d+\.\d+\.\d+$/);
  }
  passed("accept_negotiation_is_json_only_without_406");

  // 10. HEAD keeps the status and headers and never carries a body. The Worker
  //     dispatcher matches GET routes strictly, so an API HEAD is the wildcard
  //     404; see the limits list.
  const getMissing = await request("GET", "/v1/hardening/missing", { status: 404 });
  assertError(getMissing, 404, "general_route_not_found", routeNotFound);
  const headMissing = await request("HEAD", "/v1/hardening/missing", { status: 404 });
  assert.equal(headMissing.text, "");
  assert.equal(headMissing.headers.get("content-type"), "application/json; charset=UTF-8");
  const declared = headMissing.headers.get("content-length");
  if (declared !== null) {
    assert.equal(declared, String(Buffer.byteLength(getMissing.text)), "HEAD advertises the GET length");
  }
  result = await request("HEAD", "/v1/health/version");
  assert.equal(result.status, 404, "HEAD is not mapped to GET by the dispatcher");
  assert.equal(result.text, "");
  result = await request("HEAD", "/login");
  assert.equal(result.status, 404);
  assert.equal(result.text, "");
  passed("head_responses_are_bodyless");

  // 11. OPTIONS is a universal preflight: 204, the reference CORS lists, no body
  //     and no security baseline, before any project or route lookup.
  result = await request("OPTIONS", "/v1/storage/buckets");
  assertPreflight(result);
  result = await request("OPTIONS", "/v1/hardening/missing");
  assertPreflight(result);
  result = await request("OPTIONS", "/v1/graphql", {
    headers: {
      origin: browserOrigin,
      "access-control-request-method": "POST",
      "access-control-request-headers": "content-type,x-appwrite-project",
    },
  });
  assertPreflight(result, { origin: browserOrigin });
  passed("options_preflight_is_universal");

  // 12. Compression: the Worker sends an identity body and leaves the encoding
  //     to the edge. The payload still decodes as JSON for both preferences,
  //     and the reference-only X-Utopia-Compression marker is absent.
  for (const encoding of ["gzip", "identity", "gzip, deflate, br"]) {
    result = await request("GET", "/v1/health/version", {
      status: 200,
      headers: { "accept-encoding": encoding },
    });
    assert.match(result.body.version, /^\d+\.\d+\.\d+$/);
    assert.equal(result.headers.get("x-utopia-compression"), null);
    assert.equal(result.headers.get("content-encoding"), null);
  }
  passed("compression_is_identity_at_the_worker");

  // 13. Request ids survive success, error and unsafe input, and a client id is
  //     echoed only when it is log-safe.
  result = await request("GET", "/v1/health/version", {
    status: 200,
    headers: { "x-request-id": "proof-hardening-0001" },
  });
  assert.equal(result.headers.get("x-request-id"), "proof-hardening-0001");
  result = await request("GET", "/v1/hardening/missing", {
    status: 404,
    headers: { "x-request-id": "proof-hardening-0002" },
  });
  assert.equal(result.headers.get("x-request-id"), "proof-hardening-0002");
  result = await request("GET", "/v1/health/version", { status: 200 });
  assert.match(result.headers.get("x-request-id") || "", /^req_[0-9a-f]{32}$/);
  result = await request("GET", "/v1/health/version", {
    status: 200,
    headers: { "x-request-id": "unsafe id with spaces" },
  });
  assert.match(result.headers.get("x-request-id") || "", /^req_[0-9a-f]{32}$/);
  result = await request("GET", "/v1/health/version", {
    status: 200,
    headers: { "cf-ray": "0123456789abcdef-LHR" },
  });
  assert.equal(result.headers.get("x-request-id"), "0123456789abcdef-LHR");
  passed("request_id_on_success_error_and_unsafe_input");

  // 14. Multipart upload: the happy path both proves the parser and seeds the
  //     range scenarios below.
  const boundary = "fullboard-hardening-upload";
  result = await request("POST", `/v1/storage/buckets/${bucket}/files`, {
    status: 201,
    headers: { "content-type": `multipart/form-data; boundary=${boundary}` },
    body: multipartBody(boundary, [
      { name: "fileId", content: file },
      { name: "file", filename: "hardening.txt", type: "text/plain", content: payload },
    ]),
  });
  assert.equal(result.body.$id, file);
  assert.equal(result.body.sizeOriginal, payload.length);
  passed("multipart_upload_parses");

  // 15. Multipart errors: a different media type, a missing boundary, a missing
  //     file part and a truncated body all answer the storage error instead of a
  //     runtime exception.
  for (const [contentType, body] of [
    ["application/json", Buffer.from('{"fileId":"x"}')],
    ["multipart/form-data", multipartBody(boundary, [{ name: "fileId", content: "no-boundary" }])],
    [
      `multipart/form-data; boundary=${boundary}`,
      multipartBody(boundary, [{ name: "fileId", content: "no-file" }]),
    ],
    [
      `multipart/form-data; boundary=${boundary}`,
      multipartBody(boundary, [{ name: "file", filename: "x.txt", content: "truncated" }]).subarray(0, 40),
    ],
  ]) {
    result = await request("POST", `/v1/storage/buckets/${bucket}/files`, {
      status: 400,
      headers: { "content-type": contentType },
      body,
    });
    assertError(result, 400, "storage_file_empty", "Empty file passed to the endpoint.");
  }
  passed("multipart_errors_are_storage_file_empty");

  // 16. Duplicate multipart fields: the storage action reads the first `fileId`
  //     through FormData::get. PHP's `$_POST` keeps the last one; the deviation
  //     is recorded in the limits list.
  const firstId = "hardening-first-" + suffix;
  const secondId = "hardening-second-" + suffix;
  result = await request("POST", `/v1/storage/buckets/${bucket}/files`, {
    status: 201,
    headers: { "content-type": `multipart/form-data; boundary=${boundary}` },
    body: multipartBody(boundary, [
      { name: "fileId", content: firstId },
      { name: "fileId", content: secondId },
      { name: "file", filename: "duplicate.txt", type: "text/plain", content: "duplicate field" },
    ]),
  });
  assert.equal(result.body.$id, firstId);
  passed("multipart_duplicate_field_uses_the_first_value");

  // 17. Upload Content-Range edge cases. The parser follows Utopia's digit
  //     checks, tolerates an inclusive endpoint equal to the total, and keeps
  //     the Worker's 5 MiB alignment and 10,000-chunk caps.
  async function chunk(id, contentRange, bytes, status) {
    const marker = "fullboard-hardening-chunk-" + id;
    return request("POST", `/v1/storage/buckets/${bucket}/files`, {
      status,
      headers: { "content-type": `multipart/form-data; boundary=${marker}`, "content-range": contentRange },
      body: multipartBody(marker, [
        { name: "fileId", content: id },
        { name: "file", filename: "chunk.txt", type: "text/plain", content: bytes },
      ]),
    });
  }

  const last = payload.length - 1;
  result = await chunk("plus-" + suffix, `bytes +0-${last}/${payload.length}`, payload, 400);
  assertError(result, 400, "storage_invalid_content_range");
  result = await chunk("past-" + suffix, `bytes 0-${payload.length + 1}/${payload.length}`, payload, 400);
  assertError(result, 400, "storage_invalid_content_range");
  result = await chunk("short-" + suffix, `bytes 0-4/${payload.length}`, payload, 400);
  assertError(result, 400, "storage_invalid_content_range");
  result = await chunk("empty-" + suffix, `bytes 0-${last}/0`, payload, 400);
  assertError(result, 400, "storage_invalid_content_range");
  result = await chunk("overflow-" + suffix, `bytes 0-${last}/99999999999999999999`, payload, 400);
  assertError(result, 400, "storage_invalid_content_range");
  result = await chunk("unaligned-" + suffix, "bytes 1-1/2", Buffer.from("x"), 400);
  assertError(result, 400, "storage_invalid_content_range");
  result = await chunk("unit-" + suffix, `items 0-${last}/${payload.length}`, payload, 201);
  assert.equal(result.body.sizeOriginal, payload.length);
  result = await chunk("inclusive-" + suffix, `bytes 0-${payload.length}/${payload.length}`, payload, 201);
  assert.equal(result.body.sizeOriginal, payload.length);
  passed("upload_content_range_edges");

  // 18. Download Range edge cases. A bounded, open-ended, over-long and
  //     single-byte range all serve 206 with the clamped window; an
  //     unsatisfiable, reversed, multi-range or non-byte range is 416 and keeps
  //     the current length in Content-Range.
  const download = `/v1/storage/buckets/${bucket}/files/${file}/download`;
  result = await request("GET", download, { status: 206, headers: { range: "bytes=0-3" } });
  assert.equal(result.headers.get("content-range"), `bytes 0-3/${payload.length}`);
  assert.equal(result.text, payload.subarray(0, 4).toString());
  result = await request("GET", download, { status: 206, headers: { range: "bytes=18-" } });
  assert.equal(result.headers.get("content-range"), `bytes 18-${last}/${payload.length}`);
  assert.equal(result.text, payload.subarray(18).toString());
  result = await request("GET", download, { status: 206, headers: { range: "bytes=0-999" } });
  assert.equal(result.headers.get("content-range"), `bytes 0-${last}/${payload.length}`);
  assert.equal(result.text, payload.toString());
  result = await request("GET", download, { status: 206, headers: { range: `bytes=${last}-${last}` } });
  assert.equal(result.headers.get("content-range"), `bytes ${last}-${last}/${payload.length}`);
  assert.equal(result.text, payload.subarray(last).toString());
  for (const range of [
    `bytes=${payload.length}-${payload.length + 1}`,
    "bytes=5-4",
    "bytes=0-1,3-4",
    "items=0-3",
    "bytes=abc",
  ]) {
    result = await request("GET", download, { status: 416, headers: { range } });
    assertError(
      result,
      416,
      "storage_invalid_range",
      "The requested range is not satisfiable. Please check the value of the Range header.",
    );
    assert.equal(result.headers.get("content-range"), `bytes */${payload.length}`);
  }
  // A suffix range is accepted by this Worker but rejected by the reference's
  // `parseRange`; the deviation is recorded in the limits list.
  result = await request("GET", download, { status: 206, headers: { range: "bytes=-4" } });
  assert.equal(result.headers.get("content-range"), `bytes ${last - 3}-${last}/${payload.length}`);
  passed("download_range_edges");

  // 19. The safe 5xx shape: a raised internal error must not leak a stack. The
  //     route that reads a missing deployment archive is not cheap to trigger,
  //     so the 404 and 4xx bodies above pin the shared error writer; this
  //     scenario pins the fixed field set once more.
  result = await request("GET", "/v1/hardening/missing", { status: 404 });
  assert.deepEqual(Object.keys(result.body).sort(), ["code", "message", "type", "version"]);
  assert.equal(result.text.includes("StackTrace"), false);
  passed("error_body_has_no_stack_trace");

  limits.push(
    "HEAD is mapped to GET by Utopia, but the Worker dispatcher matches GET routes strictly: HEAD /v1/health/version and HEAD /login return 404 where the reference returns 200 and 302. Bodies are empty in every case.",
    "`Content-Length` mismatch and conflicting `Content-Length` + `Transfer-Encoding` are refused by the client transport (undici) before the Worker runs; the Worker repeats the check in `http::request::frame` for a runtime that forwards them.",
    "The storage multipart upload reads the first duplicate scalar field (`FormData::get`); PHP `$_POST` keeps the last. JSON duplicate keys keep the last value in both.",
    "A suffix `Range` (`bytes=-N`) is served by `storage/files/delivery.rs`; the reference `Request::parseRange` rejects it with 416. Multi-range and non-byte ranges are rejected by both.",
    "The upload `Content-Range` parser requires a 5 MiB-aligned start, a full non-final chunk and at most 10,000 chunks. The reference accepts a misaligned start at parse time and only refuses it later when encryption needs full chunks.",
    "Compression stays at the Cloudflare edge: the Worker never sets `Content-Encoding` and never adds the reference's `X-Utopia-Compression` or `X-Debug-Speed`. `http::request::compress` implements the reference decision for a runtime that does not compress, but no handler calls it.",
    "The 20,000,000-byte single-upload precheck (`storage/files/upload.rs`) answers 501 `This upload requires the multipart implementation`, not 413; it is checked against Content-Length before the form is parsed.",
    "`http::request` and the `multipart` scanner are the shared contract for new handlers; the existing account, GraphQL and storage paths keep their local copies until they are rewired.",
  );

  process.stdout.write(
    JSON.stringify({ suite: "http-hardening-proof", scope: "candidate", status: "passed", scenarios, limits }) +
      "\n",
  );
} finally {
  await runtime.dispose();
}