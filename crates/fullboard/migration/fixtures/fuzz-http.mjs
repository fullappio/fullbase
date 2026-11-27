// Read-only fuzz / negative-input harness for the Worker HTTP boundary.
//
// Every request in this file is designed to fail before it mutates state: it
// carries malformed JSON, an invalid range, an invalid credential, an invalid
// query or an invalid HTTP framing. The harness seeds its own project, key,
// user and storage rows directly in D1 (and one R2 object) so the assertions
// about isolation and range handling are deterministic, then asserts the
// shared error contract from `worker/src/http.rs`:
//
//   - no 5xx / panic / stack trace,
//   - JSON errors are `{message, code, type, version}` with `code == status`,
//   - XML is well formed where the S3 gateway is the responder,
//   - the status is a documented 4xx (400, 401, 403, 404, 405, 413, 416, 431),
//   - no API key, JWT, cookie, secret or request-header value is reflected,
//   - one project never sees another project's users, buckets or files.
//
// Run it against a Worker bundle and a freshly migrated local D1 state:
//
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//   rm -rf /tmp/fullboard-fuzz-http-state
//   CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
//     --local --persist-to /tmp/fullboard-fuzz-http-state
//
//   cd ../../..
//   node crates/fullboard/migration/fixtures/fuzz-http.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-fuzz-http-state/v3
//
// The suite exits non-zero when an invariant fails. Expected authentication
// and validation rejections are counted separately from bugs.
//
// Deliberate limits:
//   - Requests that the Miniflare HTTP server rejects before the Worker sees
//     them (invalid Content-Length, oversized/control-byte headers) are sent
//     over a raw socket and classified as `edge_rejected`; they are not
//     evidence about Worker parsing.
//   - The oversized-header cases accept a closed connection as an edge
//     rejection, because HTTP/1.1 has no body to report the refusal in.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { connect } from "node:net";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node fuzz-http.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");

const suite = "fuzz-http";
const project = "fuzz-http";
const otherProject = "fuzz-http-tenant-b";
const key = "standard_synthetic_fuzz_http_key";
const otherKey = "standard_synthetic_fuzz_http_other_key";
const expiredKey = "standard_synthetic_fuzz_http_expired_key";
const readOnlyKey = "standard_synthetic_fuzz_http_readonly_key";
const jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJhZG1pbiJ9.CANARY_JWT_SIGNATURE";
const forgedJwt = "eyJhbGciOiJub25lIn0.eyJzdWIiOiJhZG1pbiIsImV4cCI6NDEwMjQ0NDgwMH0.";
const cookieSecret = "CANARY_COOKIE_SECRET";
const headerCanary = "CANARY_HEADER_VALUE";
const awsSecretCanary = "CANARY_AWS_SECRET";
const sqlCanary = "CANARY_SQL_PAYLOAD";
const tenantBUser = "tenant-b-user";
const tenantBBucket = "tenant-b-bucket";
const tenantBFile = "tenant-b-file";
const tenantBMarkers = [
  "Tenant B Private Name",
  "tenant-b-private@example.test",
  tenantBUser,
  "tenant-b-bucket-name",
  "tenant-b-private-file.txt",
];
const bucket = "fuzz-http-bucket";
const file = "fuzz-http-file";
const fileBytes = Buffer.from("0123456789abcdefghij");
const testId = "fuzz-user-a";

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
    queueProducers: { EVENTS: "fuzz-http-events" },
    queueConsumers: { "fuzz-http-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
    },
  }),
);

const passed = [];
const checks = [];
const failures = [];
const observations = [];
const limits = [];

function digest(value) {
  return createHash("sha256").update(value).digest("hex");
}

function sessionCookie(user, secret) {
  return "a_session_" + project + "=" + Buffer.from(JSON.stringify({ id: user, secret })).toString("base64");
}

async function seed(db) {
  const present = await db
    .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name='platform_projects'")
    .first();
  if (!present) {
    throw new Error(
      "The D1 state is not migrated: platform_projects is missing. " +
        "Create a fresh state with `wrangler d1 migrations apply fullboard-platform-local " +
        "--local --persist-to <state>` and pass <state>/v3.",
    );
  }

  const scopes = [
    "account",
    "sessions.write",
    "users.read",
    "buckets.read",
    "buckets.write",
    "files.read",
    "databases.read",
    "locale.read",
    "health.read",
    "graphql",
  ];
  const now = "2026-01-01T00:00:00.000+00:00";
  const bucketResponse = JSON.stringify({
    $id: bucket,
    $createdAt: now,
    $updatedAt: now,
    name: "Fuzz HTTP Bucket",
    enabled: true,
    fileSecurity: false,
    transformations: true,
    maximumFileSize: 1_000_000,
    allowedFileExtensions: [],
    compression: "none",
    encryption: false,
    antivirus: false,
    $permissions: [],
  });
  const otherBucketResponse = JSON.stringify({
    $id: tenantBBucket,
    $createdAt: now,
    $updatedAt: now,
    name: "tenant-b-bucket-name",
    enabled: true,
    fileSecurity: false,
    transformations: true,
    maximumFileSize: 1_000_000,
    allowedFileExtensions: [],
    compression: "none",
    encryption: false,
    antivirus: false,
    $permissions: [],
  });
  const fileResponse = JSON.stringify({
    $id: file,
    $createdAt: now,
    $updatedAt: now,
    bucketId: bucket,
    name: "range.txt",
    signature: "fuzz",
    mimeType: "text/plain",
    sizeOriginal: fileBytes.length,
    sizeActual: fileBytes.length,
    encryption: false,
    compression: "none",
    chunksTotal: 1,
    chunksUploaded: 1,
    $permissions: [],
  });
  const otherFileResponse = JSON.stringify({
    $id: tenantBFile,
    $createdAt: now,
    $updatedAt: now,
    bucketId: tenantBBucket,
    name: "tenant-b-private-file.txt",
    signature: "tenant-b-private-signature",
    mimeType: "text/plain",
    sizeOriginal: 7,
    sizeActual: 7,
    encryption: false,
    compression: "none",
    chunksTotal: 1,
    chunksUploaded: 1,
    $permissions: [],
  });

  await db.batch([
    // Re-runnable: deleting the project cascades its keys, users and storage.
    db.prepare("DELETE FROM platform_projects WHERE id IN (?, ?)").bind(project, otherProject),
    db.prepare("INSERT INTO platform_projects(id) VALUES(?)").bind(project),
    db.prepare("INSERT INTO platform_projects(id) VALUES(?)").bind(otherProject),
    db
      .prepare("INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)")
      .bind(project, digest(key), JSON.stringify(scopes)),
    db
      .prepare("INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)")
      .bind(project, digest(expiredKey), JSON.stringify(scopes)),
    db.prepare("UPDATE platform_project_keys SET expires_at_ms=1 WHERE project_id=? AND secret_digest=?").bind(
      project,
      digest(expiredKey),
    ),
    db
      .prepare("INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)")
      .bind(project, digest(readOnlyKey), JSON.stringify(["buckets.read"])),
    db
      .prepare("INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)")
      .bind(otherProject, digest(otherKey), JSON.stringify(scopes)),
    db
      .prepare(
        "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile) " +
          "VALUES(?,?,1,0,1,'{}',?)",
      )
      .bind(project, testId, JSON.stringify({ $id: testId, name: "Fuzz User A" })),
    db
      .prepare(
        "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile) " +
          "VALUES(?,?,1,0,1,'{}',?)",
      )
      .bind(otherProject, tenantBUser, JSON.stringify({ $id: tenantBUser, name: "Tenant B Private Name" })),
    db
      .prepare("INSERT INTO platform_storage_buckets(project_id,id,generation,response) VALUES(?,?,?,?)")
      .bind(project, bucket, "fuzz-generation", bucketResponse),
    db
      .prepare("INSERT INTO platform_storage_buckets(project_id,id,generation,response) VALUES(?,?,?,?)")
      .bind(otherProject, tenantBBucket, "tenant-b-generation", otherBucketResponse),
    db
      .prepare(
        "INSERT INTO platform_storage_files(project_id,bucket_id,bucket_generation,id,object_key,state," +
          "reserved_until_ms,response) VALUES(?,?,?,?,?,'ready',0,?)",
      )
      .bind(project, bucket, "fuzz-generation", file, "fuzz-http/range.txt", fileResponse),
    db
      .prepare(
        "INSERT INTO platform_storage_files(project_id,bucket_id,bucket_generation,id,object_key,state," +
          "reserved_until_ms,response) VALUES(?,?,?,?,?,'ready',0,?)",
      )
      .bind(otherProject, tenantBBucket, "tenant-b-generation", tenantBFile, "tenant-b/private.txt", otherFileResponse),
  ]);

  const r2 = await runtime.getR2Bucket("FILES");
  await r2.put("fuzz-http/range.txt", fileBytes);
  await r2.put("tenant-b/private.txt", Buffer.from("private"));
}

let host;
let port;

function headersFor({ keyed = true, authorization } = {}) {
  const headers = {};
  if (keyed) {
    headers["x-appwrite-project"] = project;
    headers["x-appwrite-key"] = key;
  }
  if (authorization) {
    headers.authorization = authorization;
  }
  return headers;
}

async function dispatch(method, path, { headers = {}, body, keyed = true, authorization } = {}) {
  const merged = { ...headersFor({ keyed, authorization }), ...headers };
  const response = await runtime.dispatchFetch("http://127.0.0.1" + path, {
    method,
    headers: merged,
    body,
    redirect: "manual",
  });
  const bytes = Buffer.from(await response.arrayBuffer());
  const contentType = response.headers.get("content-type") || "";
  const headerText = [...response.headers.entries()]
    .map(([name, value]) => name + ": " + value)
    .join("\n")
    .toLowerCase();
  return {
    status: response.status,
    headers: response.headers,
    headerText,
    contentType,
    bytes,
    text: bytes.toString("utf8"),
  };
}

function jsonErrorShape(response) {
  const keys = Object.keys(response.json).sort();
  assert.deepEqual(keys, ["code", "message", "type", "version"], "error body keys");
  assert.equal(response.json.code, response.status, "error code mirrors status");
  assert.equal(typeof response.json.message, "string", "error message is a string");
  assert.match(response.json.type, /^[a-z0-9_.]+$/, "error type is a slug");
  assert.equal(typeof response.json.version, "string", "error version is a string");
}

function wellFormedXml(text) {
  const trimmed = text.trim();
  assert.ok(trimmed.startsWith("<?xml") || trimmed.startsWith("<"), "XML document starts with a tag");
  assert.ok(trimmed.endsWith(">"), "XML document ends with a tag");
  assert.ok(!/<html[\s>]/i.test(trimmed), "XML response is not an HTML error page");
  assert.equal((trimmed.match(/<Error>/g) || []).length, 1, "S3 error document has one Error element");
  assert.ok(/<Code>[A-Za-z]+<\/Code>/.test(trimmed), "S3 error document has a Code element");
  assert.ok(/<Message>[^<]*<\/Message>/.test(trimmed), "S3 error document has a Message element");
  assert.ok(!/<\?xml[^>]*\?>\s*<\?xml/.test(trimmed), "XML has one declaration");
}

const stackPattern =
  /panicked at|stack backtrace|RUST_BACKTRACE|worker\/src\/|src\/lib\.rs|\.rs:\d+|SQLITE_ERROR|D1_ERROR|Miniflare|at async |TypeError:|ReferenceError:/i;
const sqlPattern = /sqlite_master|platform_projects|platform_users|syntax error|no such table|near "|SQL logic error/i;

function checkInvariants(caseId, response, expected, { crossTenant = false, xml = false, edge5xx = false, html = false } = {}) {
  const problems = [];
  if (response.status >= 500 && !edge5xx) {
    problems.push(`5xx status ${response.status}`);
  }
  if (!expected.statuses.includes(response.status)) {
    problems.push(`status ${response.status}, expected ${expected.statuses.join("/")}`);
  }

  let parsed = null;
  const media = response.contentType.split(";")[0].trim().toLowerCase();
  if (response.status !== 204 && response.bytes.length > 0) {
    if (media === "application/json") {
      try {
        parsed = JSON.parse(response.text);
      } catch {
        problems.push("content-type says JSON but the body does not parse");
      }
    } else if (xml || media === "application/xml" || media === "text/xml") {
      try {
        wellFormedXml(response.text);
      } catch (error) {
        problems.push(`invalid XML: ${error.message}`);
      }
    }
  }
  if (response.status >= 400 && response.status !== 204 && !(edge5xx && response.status >= 500)) {
    if (media === "application/json") {
      if (parsed === null) {
        problems.push("error response is not JSON");
      } else {
        try {
          jsonErrorShape({ ...response, json: parsed });
        } catch (error) {
          problems.push(`error envelope: ${error.message}`);
        }
      }
    } else if (html && media === "text/html") {
      // Off the `/v1` routes the reference answers errors with its HTML error view
      // (app/controllers/general.php:1574-1592); `//v1/...` is such a path.
    } else if (!xml && media !== "application/xml" && media !== "text/xml") {
      problems.push(`error content-type ${media || "(none)"}`);
    }
  }
  if (response.status < 300 && media === "application/json" && parsed === null && response.bytes.length > 0) {
    problems.push("success response claims JSON but does not parse");
  }
  if (response.status === 204 && response.bytes.length !== 0) {
    problems.push("204 response carries a body");
  }

  if (stackPattern.test(response.text)) {
    problems.push("stack trace or runtime diagnostic in body");
  }
  if (sqlPattern.test(response.text)) {
    problems.push("SQL or schema detail in body");
  }
  const canaries = [key, otherKey, expiredKey, readOnlyKey, jwt, forgedJwt, cookieSecret, headerCanary, awsSecretCanary, sqlCanary];
  const surface = (response.text + "\n" + response.headerText).toLowerCase();
  for (const canary of canaries) {
    if (surface.includes(canary.toLowerCase())) {
      problems.push(`reflected secret/header value ${canary}`);
    }
  }
  if (crossTenant) {
    for (const marker of tenantBMarkers) {
      if (surface.includes(marker.toLowerCase())) {
        problems.push(`cross-tenant marker ${marker}`);
      }
    }
  }

  const observation = {
    id: caseId,
    category: expected.category,
    request: expected.request,
    status: response.status,
    type: parsed?.type ?? null,
    contentType: media || null,
    outcome: problems.length ? "bug" : expected.category === "auth" ? "expected_auth_failure" : expected.category === "success" ? "control" : "expected_validation_failure",
  };
  observations.push(observation);
  if (problems.length) {
    failures.push({ id: caseId, problems, request: expected.request, status: response.status, body: response.text.slice(0, 500) });
  } else {
    passed.push(caseId);
  }
}

async function probe(caseId, method, path, expected, options = {}) {
  let response;
  try {
    response = await dispatch(method, path, options);
  } catch (error) {
    const outcome = options.edgeOk ? "edge_rejected" : "bug";
    if (outcome === "bug") {
      failures.push({ id: caseId, problems: [`dispatch threw: ${error.message}`], request: `${method} ${path}` });
    } else {
      passed.push(caseId);
    }
    observations.push({
      id: caseId,
      category: expected.category,
      request: `${method} ${path}`,
      status: null,
      type: null,
      contentType: null,
      outcome,
    });
    return null;
  }
  checkInvariants(caseId, response, {
    category: expected.category,
    request: `${method} ${path}`,
    statuses: expected.statuses,
  }, options);
  return response;
}

function query(value) {
  return "queries[]=" + encodeURIComponent(JSON.stringify(value));
}

// --- raw HTTP/1.1 client ----------------------------------------------------

function parseRawResponse(raw) {
  const split = raw.indexOf("\r\n\r\n");
  if (split < 0) {
    return { status: null, headers: {}, text: raw };
  }
  const head = raw.slice(0, split);
  let body = raw.slice(split + 4);
  const lines = head.split("\r\n");
  const statusLine = lines.shift() || "";
  const match = /^HTTP\/1\.[01] (\d{3})/.exec(statusLine);
  const headers = {};
  for (const line of lines) {
    const index = line.indexOf(":");
    if (index < 0) continue;
    const name = line.slice(0, index).trim().toLowerCase();
    headers[name] = (headers[name] ? headers[name] + ", " : "") + line.slice(index + 1).trim();
  }
  if (headers["transfer-encoding"]?.includes("chunked")) {
    let decoded = "";
    let offset = 0;
    for (;;) {
      const end = body.indexOf("\r\n", offset);
      if (end < 0) break;
      const size = parseInt(body.slice(offset, end), 16);
      if (!Number.isFinite(size) || size === 0) break;
      decoded += body.slice(end + 2, end + 2 + size);
      offset = end + 2 + size + 2;
    }
    body = decoded;
  }
  return { status: match ? Number(match[1]) : null, headers, text: body };
}

function rawRequest({ method = "GET", path = "/v1/health/version", headers = [], body = "", timeout = 4000 } = {}) {
  return new Promise((resolvePromise) => {
    const socket = connect({ host, port });
    const chunks = [];
    const requestLabel = `${method} ${path}`;
    let settled = false;
    const finish = (result) => {
      if (settled) return;
      settled = true;
      socket.destroy();
      resolvePromise({ request: requestLabel, ...result });
    };
    socket.setTimeout(timeout, () => finish({ kind: "timeout", raw: Buffer.concat(chunks).toString("latin1") }));
    socket.on("connect", () => {
      const lines = [`${method} ${path} HTTP/1.1`, `Host: ${host}:${port}`];
      for (const [name, value] of headers) lines.push(`${name}: ${value}`);
      if (!headers.some(([name]) => name.toLowerCase() === "content-length")) {
        lines.push(`Content-Length: ${Buffer.byteLength(body)}`);
      }
      lines.push("Connection: close", "", "");
      socket.write(lines.join("\r\n"));
      if (body) socket.write(body);
      socket.end();
    });
    socket.on("data", (chunk) => chunks.push(chunk));
    socket.on("end", () => finish({ kind: "response", raw: Buffer.concat(chunks).toString("latin1") }));
    socket.on("close", () =>
      finish({ kind: chunks.length ? "response" : "closed", raw: Buffer.concat(chunks).toString("latin1") }),
    );
    socket.on("error", (error) => finish({ kind: "error", error: String(error), raw: Buffer.concat(chunks).toString("latin1") }));
  });
}

function checkRaw(caseId, result, { statuses = [400, 431], closedOk = true, reflection = [] } = {}) {
  const parsed = result.kind === "response" ? parseRawResponse(result.raw) : { status: null, headers: {}, text: result.raw };
  const surface = (parsed.text + "\n" + JSON.stringify(parsed.headers)).toLowerCase();
  const problems = [];
  if (parsed.status !== null && parsed.status >= 500) {
    problems.push(`5xx status ${parsed.status}`);
  }
  let outcome;
  if (result.kind === "closed" || result.kind === "timeout" || result.kind === "error") {
    outcome = closedOk ? "edge_rejected" : "bug";
    if (!closedOk) problems.push(`edge ${result.kind}: ${result.error || ""}`);
  } else if (parsed.status === null) {
    problems.push("raw response has no HTTP status line");
    outcome = "bug";
  } else if (!statuses.includes(parsed.status)) {
    problems.push(`status ${parsed.status}, expected ${statuses.join("/")} or a closed connection`);
    outcome = "bug";
  } else {
    outcome = "expected_validation_failure";
  }
  if (stackPattern.test(parsed.text)) problems.push("stack trace or runtime diagnostic in raw body");
  for (const value of reflection) {
    if (surface.includes(value.toLowerCase())) problems.push(`reflected secret/header value ${value}`);
  }
  const observation = {
    id: caseId,
    category: "protocol",
    request: result.request,
    status: parsed.status,
    type: null,
    contentType: parsed.headers["content-type"] || null,
    outcome,
  };
  observations.push(observation);
  if (problems.length) {
    failures.push({ id: caseId, problems, request: result.request, status: parsed.status, body: parsed.text.slice(0, 500) });
  } else {
    passed.push(caseId);
  }
}

// --- matrix -----------------------------------------------------------------

try {
  await runtime.ready;
  const ready = await runtime.ready;
  const origin = typeof ready === "string" ? new URL(ready) : ready;
  host = origin.hostname;
  port = Number(origin.port);

  const db = await runtime.getD1Database("PLATFORM");
  await seed(db);

  // Controls: a valid public read and a valid authenticated read must still
  // work, otherwise the negative results below prove nothing.
  let response = await probe("control_public_health", "GET", "/v1/health/version", {
    category: "success",
    statuses: [200],
  }, { keyed: false });
  assert.equal(response.status, 200);
  assert.match(response.text, /"version":"\d+\.\d+\.\d+"/);
  checks.push("assert_public_health_version");

  response = await probe("control_authenticated_users", "GET", `/v1/users?${query({ method: "limit", values: [10] })}`, {
    category: "success",
    statuses: [200],
  });
  assert.equal(response.status, 200);
  assert.match(response.text, /"total":1/);
  assert.match(response.text, new RegExp(testId));
  assert.ok(!tenantBMarkers.some((marker) => response.text.includes(marker)), "project A list excludes project B users");
  checks.push("assert_authenticated_users_list");

  response = await probe("control_storage_range", "GET", `/v1/storage/buckets/${bucket}/files/${file}/download`, {
    category: "success",
    statuses: [206],
  }, { headers: { range: "bytes=0-3" } });
  assert.equal(response.status, 206);
  assert.equal(response.text, fileBytes.subarray(0, 4).toString());
  checks.push("assert_storage_range_control");

  // 1. Malformed JSON, wrong content type, oversized body.
  for (const [id, body] of [
    ["json_open_brace", "{"],
    ["json_truncated", '{"email":"a@b.example.test","password":"x"'],
    ["json_empty_object", "{}"],
    ["json_array", "[]"],
    ["json_null", "null"],
    ["json_number", "123"],
    ["json_string", '"not-an-object"'],
  ]) {
    await probe(`malformed_${id}`, "POST", "/v1/account/sessions/email", { category: "validation", statuses: [400] }, {
      headers: { "content-type": "application/json" },
      body,
    });
  }

  for (const contentType of ["text/plain", "application/x-www-form-urlencoded", "application/json; charset=latin1"]) {
    await probe(`wrong_content_type_${contentType.split("/")[1].split(";")[0].replace(/[^a-z]/g, "")}`, "POST", "/v1/account/sessions/email", {
      category: "validation",
      statuses: contentType.includes("latin1") ? [400] : [400],
    }, { headers: { "content-type": contentType }, body: "{}" });
  }

  await probe("missing_content_type", "POST", "/v1/account/sessions/email", { category: "validation", statuses: [400] }, {
    headers: { "content-type": "" },
    body: "{}",
  });

  await probe("oversized_account_body", "POST", "/v1/account/sessions/email", { category: "validation", statuses: [413] }, {
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ email: "fuzz@example.test", password: "x".repeat(20 * 1024) }),
  });

  await probe("oversized_graphql_body", "POST", "/v1/graphql", { category: "validation", statuses: [413] }, {
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ query: "{ __typename }", pad: "x".repeat(600 * 1024) }),
  });

  // The reference has no application-level request cap for this route; the
  // bucket name validator rejects the 40 KB value with a field error.
  await probe("oversized_storage_bucket_body", "POST", "/v1/storage/buckets", { category: "validation", statuses: [400] }, {
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ bucketId: "fuzz-bucket", name: "x".repeat(40 * 1024) }),
  });

  await probe("invalid_utf8_json", "POST", "/v1/account/sessions/email", { category: "validation", statuses: [400] }, {
    headers: { "content-type": "application/json" },
    body: Buffer.from([0x7b, 0x22, 0x61, 0x22, 0x3a, 0x22, 0xff, 0x22, 0x7d]),
  });

  await probe("json_control_chars", "POST", "/v1/account/sessions/email", { category: "validation", statuses: [400] }, {
    headers: { "content-type": "application/json" },
    body: '{"email":"a\\u0000b@example.test","password":"x"}',
  });

  await probe("json_lone_surrogate", "POST", "/v1/account/sessions/email", { category: "validation", statuses: [400] }, {
    headers: { "content-type": "application/json" },
    body: '{"email":"\\ud800@example.test","password":"x"}',
  });

  // 2. Query, limit, offset and cursor validation.
  const usersPath = (value) => "/v1/users?" + query(value);
  const invalidQueries = [
    ["limit_negative", { method: "limit", values: [-1] }, [400]],
    ["limit_zero", { method: "limit", values: [0] }, [400]],
    ["limit_float", { method: "limit", values: [1.5] }, [400]],
    ["limit_string", { method: "limit", values: ["NaN"] }, [400]],
    ["limit_boolean", { method: "limit", values: [true] }, [400]],
    ["limit_huge", { method: "limit", values: [5001] }, [400]],
    ["limit_overflow", { method: "limit", values: [9007199254740991] }, [400]],
    ["limit_extra_values", { method: "limit", values: [1, 2] }, [400]],
    ["offset_negative", { method: "offset", values: [-1] }, [400]],
    ["offset_string", { method: "offset", values: ["NaN"] }, [400]],
    ["cursor_space", { method: "cursorAfter", values: ["bad cursor"] }, [400]],
    ["cursor_number", { method: "cursorAfter", values: [123] }, [400]],
    ["cursor_null", { method: "cursorAfter", values: [null] }, [400]],
    ["cursor_empty", { method: "cursorBefore", values: [""] }, [400]],
    ["cursor_extra", { method: "cursorAfter", values: ["a", "b"] }, [400]],
    ["unknown_method", { method: "limit(1)", values: [1] }, [400]],
    ["filter_unknown", { method: "equal", attribute: "nope", values: ["x"] }, [400]],
    ["order_unknown", { method: "orderAsc", attribute: "nope" }, [400]],
  ];
  for (const [id, value, statuses] of invalidQueries) {
    await probe(`query_${id}`, "GET", usersPath(value), { category: "validation", statuses });
  }

  await probe("query_malformed_json", "GET", "/v1/users?" + query("not-json"), { category: "validation", statuses: [400] });
  await probe("query_missing_method", "GET", "/v1/users?queries[]=" + encodeURIComponent(JSON.stringify({ values: [1] })), {
    category: "validation",
    statuses: [400],
  });
  await probe("query_oversized_value", "GET", "/v1/users?queries[]=" + encodeURIComponent("x".repeat(4200)), {
    category: "validation",
    statuses: [400],
  });
  await probe("query_too_many", "GET", "/v1/users?" + Array.from({ length: 101 }, () => query({ method: "limit", values: [1] })).join("&"), {
    category: "validation",
    statuses: [400],
  });
  await probe("query_duplicate_limit", "GET", `/v1/users?${query({ method: "limit", values: [1] })}&${query({ method: "limit", values: [5000] })}`, {
    category: "success",
    statuses: [200],
  });
  await probe("query_duplicate_total", "GET", "/v1/users?total=false&total=true", { category: "success", statuses: [200] });
  // The reference reads the cursor document and throws GENERAL_CURSOR_NOT_FOUND
  // (400) when it is missing: `Users/Http/Users/XList.php:69-71`, error declared
  // with code 400 in `app/config/errors.php`. The Worker matches that contract.
  await probe("query_valid_cursor_missing", "GET", usersPath({ method: "cursorAfter", values: ["missing-user"] }), {
    category: "validation",
    statuses: [400],
  });

  await probe("query_database_limit_negative", "GET", `/v1/databases?${query({ method: "limit", values: [-1] })}`, {
    category: "validation",
    statuses: [400],
  });

  // 3. Credentials and sessions.
  await probe("auth_missing_key", "GET", "/v1/users", { category: "auth", statuses: [401] }, { keyed: false });
  await probe("auth_invalid_key", "GET", "/v1/users", { category: "auth", statuses: [401] }, {
    keyed: false,
    headers: { "x-appwrite-project": project, "x-appwrite-key": "invalid_key_" + headerCanary },
  });
  await probe("auth_expired_key", "GET", "/v1/users", { category: "auth", statuses: [401] }, {
    keyed: false,
    headers: { "x-appwrite-project": project, "x-appwrite-key": expiredKey },
  });
  await probe("auth_insufficient_scope", "GET", "/v1/users", { category: "auth", statuses: [401] }, {
    keyed: false,
    headers: { "x-appwrite-project": project, "x-appwrite-key": readOnlyKey },
  });
  await probe("auth_other_project_key", "GET", "/v1/users", { category: "auth", statuses: [401] }, {
    keyed: false,
    headers: { "x-appwrite-project": project, "x-appwrite-key": otherKey },
  });
  await probe("auth_cross_project_header", "GET", "/v1/users", { category: "auth", statuses: [401] }, {
    keyed: false,
    headers: { "x-appwrite-project": otherProject, "x-appwrite-key": key },
  });
  await probe("auth_invalid_jwt", "GET", "/v1/account", { category: "auth", statuses: [401] }, {
    headers: { "x-appwrite-jwt": jwt },
  });
  await probe("auth_forged_alg_none_jwt", "GET", "/v1/account", { category: "auth", statuses: [401] }, {
    headers: { "x-appwrite-jwt": forgedJwt },
  });
  await probe("auth_malformed_session", "GET", "/v1/account", { category: "auth", statuses: [401] }, {
    keyed: false,
    headers: { "x-appwrite-project": project, cookie: "a_session_" + project + "=not-base64" },
  });
  await probe("auth_forged_session_user", "GET", "/v1/account", { category: "auth", statuses: [401] }, {
    keyed: false,
    headers: { "x-appwrite-project": project, cookie: sessionCookie("ghost-user", cookieSecret) },
  });
  await probe("auth_cross_tenant_session", "GET", "/v1/account", { category: "auth", statuses: [401] }, {
    keyed: false,
    headers: { "x-appwrite-project": project, cookie: sessionCookie(tenantBUser, cookieSecret) },
  });

  // 4. Isolation: project A must not see project B rows, even by direct ID.
  response = await probe("isolation_other_user_by_id", "GET", `/v1/users/${tenantBUser}`, {
    category: "validation",
    statuses: [404],
  }, { crossTenant: true });
  assert.ok(!response.text.includes("Tenant B Private Name"));
  checks.push("assert_other_user_not_disclosed");

  response = await probe("isolation_other_bucket_by_id", "GET", `/v1/storage/buckets/${tenantBBucket}`, {
    category: "validation",
    statuses: [404],
  }, { crossTenant: true });
  assert.ok(!response.text.includes("tenant-b-bucket-name"));
  checks.push("assert_other_bucket_not_disclosed");

  response = await probe("isolation_bucket_list", "GET", "/v1/storage/buckets", { category: "success", statuses: [200] });
  assert.equal(response.status, 200);
  assert.ok(!tenantBMarkers.some((marker) => response.text.includes(marker)), "bucket list is tenant-scoped");
  checks.push("assert_bucket_list_scoped");

  // 5. SQL-ish, path traversal, Unicode and control bytes.
  for (const [id, method, path, edgeOk] of [
    ["traversal_storage_encoded", "GET", "/v1/storage/buckets/%2e%2e%2f%2e%2e%2fetc/files"],
    ["traversal_users_encoded", "GET", "/v1/users/%2e%2e%2fadmin"],
    ["traversal_backslash", "GET", "/v1/users/..%5c..%5cwindows%5csystem32"],
    ["traversal_double_slash", "GET", "//v1/users"],
    ["unicode_user_id", "GET", "/v1/users/%F0%9F%98%80"],
    ["control_path", "GET", "/v1/users/%00", true],
    ["encoded_newline_path", "GET", "/v1/users/a%0d%0aX-Injected:%20yes", true],
  ]) {
    await probe(id, method, path, { category: "validation", statuses: [400, 404] }, { edgeOk, html: !path.startsWith("/v1/") });
  }
  // SigV4 authentication runs before the key is resolved, so an unsigned
  // traversal attempt is 403 AccessDenied and no path is ever resolved.
  await probe("traversal_s3_encoded", "GET", "/v1/s3/%2e%2e%2f%2e%2e%2fplatform", {
    category: "auth",
    statuses: [403],
  }, { xml: true });
  limits.push({
    id: "traversal_s3_encoded",
    reason: "the S3 gateway authenticates with SigV4 before resolving the key; an unsigned traversal attempt never reaches path resolution",
  });

  await probe("sql_project_id", "GET", "/v1/users", { category: "validation", statuses: [401, 404] }, {
    keyed: false,
    headers: { "x-appwrite-project": "fuzz' OR '1'='1", "x-appwrite-key": key },
  });
  await probe("sql_search", "GET", "/v1/users?search=" + encodeURIComponent("' OR 1=1 -- " + sqlCanary), {
    category: "success",
    statuses: [200],
  });
  await probe("sql_filter_value", "GET", usersPath({ method: "equal", attribute: "$id", values: ["' OR 1=1 -- " + sqlCanary] }), {
    category: "success",
    statuses: [200],
  });
  await probe("sql_filter_attribute", "GET", usersPath({ method: "equal", attribute: "$id'; DROP TABLE platform_projects;--", values: ["x"] }), {
    category: "validation",
    statuses: [400],
  });
  await probe("sql_user_id", "GET", "/v1/users/" + encodeURIComponent("' OR 1=1 -- " + sqlCanary), {
    category: "validation",
    statuses: [400, 404],
  });
  await probe("unicode_project_id", "GET", "/v1/health", { category: "validation", statuses: [401, 404] }, {
    keyed: false,
    headers: { "x-appwrite-project": "fuzz-http-é", "x-appwrite-key": key },
  });
  await probe("unicode_search", "GET", "/v1/users?search=" + encodeURIComponent("​‮😀"), {
    category: "success",
    statuses: [200],
  });

  // 6. Range and method handling.
  for (const range of ["bytes=999999-", "bytes=abc", "bytes=-abc", "bytes=0-1,3-4", "bytes=--1", "bytes=1-0"]) {
    await probe("range_" + range.replace(/[^a-z0-9]/g, "_"), "GET", `/v1/storage/buckets/${bucket}/files/${file}/download`, {
      category: "validation",
      statuses: [416],
    }, { headers: { range } });
  }
  await probe("range_negative_start", "GET", `/v1/storage/buckets/${bucket}/files/${file}/download`, {
    category: "validation",
    statuses: [416],
  }, { headers: { range: "bytes=-999999-1" } });

  for (const [id, method] of [["patch", "PATCH"], ["delete", "DELETE"], ["put", "PUT"]]) {
    await probe(`method_${id}_on_get_route`, method, "/v1/health/version", { category: "validation", statuses: [404, 405] }, {
      headers: { "content-type": "application/json" },
      body: "{}",
    });
  }
  await probe("method_get_on_post_route", "GET", "/v1/account/recovery", { category: "validation", statuses: [404, 405] });
  await probe("method_unknown_token", "BREW", "/v1/health/version", { category: "validation", statuses: [501] }, {
    keyed: false,
    edge5xx: true,
  });
  limits.push({
    id: "method_unknown_token",
    reason: "workerd refuses an unknown method with 501 text/plain before the Worker runs; the 501 envelope is the runtime's, not the Worker's",
  });

  // 7. S3 XML error surface.
  response = await probe("s3_missing_auth", "GET", `/v1/s3/${tenantBBucket}`, { category: "auth", statuses: [403] }, {
    keyed: false,
    xml: true,
  });
  assert.match(response.text, /<Code>AccessDenied<\/Code>/);
  checks.push("assert_s3_xml_access_denied");

  response = await probe("s3_malformed_auth", "GET", `/v1/s3/${tenantBBucket}`, { category: "auth", statuses: [403] }, {
    keyed: false,
    headers: {
      authorization:
        "AWS4-HMAC-SHA256 Credential=" + awsSecretCanary + "/20260101/us-east-1/s3/aws4_request, " +
        "SignedHeaders=host;x-amz-date, Signature=" + awsSecretCanary,
      "x-amz-date": "20260101T000000Z",
    },
    xml: true,
  });
  assert.match(response.text, /<Code>/);
  checks.push("assert_s3_malformed_auth_is_xml");

  // 8. Raw HTTP framing: invalid Content-Length, oversized/control headers,
  // duplicate headers and unknown methods. These are read-only requests to
  // public or authenticated GET routes.
  await checkRaw(
    "raw_content_length_text",
    await rawRequest({ path: "/v1/health/version", headers: [["Content-Length", "abc"]] }),
  );
  await checkRaw(
    "raw_content_length_negative",
    await rawRequest({ path: "/v1/health/version", headers: [["Content-Length", "-1"]] }),
  );
  await checkRaw(
    "raw_content_length_duplicate",
    await rawRequest({
      path: "/v1/health/version",
      headers: [
        ["Content-Length", "2"],
        ["Content-Length", "10"],
      ],
      body: "{}",
    }),
  );
  await checkRaw(
    "raw_content_length_mismatch",
    await rawRequest({
      method: "POST",
      path: "/v1/account/sessions/email",
      headers: [
        ["Content-Type", "application/json"],
        ["Content-Length", "10"],
        ["x-appwrite-project", project],
        ["x-appwrite-key", key],
      ],
      body: "{}",
      timeout: 2500,
    }),
  );
  // workerd accepts the conflicting framing headers and the route reads no body,
  // so no application-level framing check runs; the request never reaches a body.
  limits.push({
    id: "raw_transfer_encoding_with_length",
    reason: "the runtime consumes Transfer-Encoding plus Content-Length; /v1/health/version reads no body, so there is no Worker-side framing decision to test",
  });
  await checkRaw(
    "raw_transfer_encoding_with_length",
    await rawRequest({
      method: "POST",
      path: "/v1/health/version",
      headers: [
        ["Transfer-Encoding", "chunked"],
        ["Content-Length", "2"],
      ],
      body: "{}",
    }),
    { statuses: [400, 404, 431] },
  );
  await checkRaw(
    "raw_oversized_padding_header",
    await rawRequest({
      path: "/v1/health/version",
      headers: [["x-fuzz-pad", headerCanary + "A".repeat(40 * 1024)]],
    }),
    { statuses: [200, 400, 431], reflection: [headerCanary] },
  );
  await checkRaw(
    "raw_oversized_project_header",
    await rawRequest({
      path: "/v1/account",
      headers: [["x-appwrite-project", headerCanary + "A".repeat(40 * 1024)]],
    }),
    { statuses: [400, 404, 431], reflection: [headerCanary] },
  );
  await checkRaw(
    "raw_control_byte_header",
    await rawRequest({
      path: "/v1/account",
      headers: [["x-appwrite-project", "bad\x01value" + headerCanary]],
    }),
    { statuses: [400, 404], reflection: [headerCanary] },
  );
  await checkRaw(
    "raw_duplicate_header",
    await rawRequest({
      path: "/v1/health/version",
      headers: [
        ["x-fuzz-dup", "one"],
        ["x-fuzz-dup", "two"],
      ],
    }),
    { statuses: [200] },
  );
  // workerd maps an unknown method token to GET before the Worker: the health
  // route only matches GET, so a 200 here proves the runtime rewrote it.
  await checkRaw("raw_unknown_method", await rawRequest({ method: "PROPFIND", path: "/v1/health/version" }), {
    statuses: [200, 404, 405],
  });
  limits.push({
    id: "raw_unknown_method",
    reason: "workerd normalizes an unknown method to GET; the Worker cannot distinguish it from a real GET",
  });
  

  if (failures.length === 0) {
    process.stdout.write(
      JSON.stringify(
        {
          suite,
          scope: "candidate",
          status: "passed",
          passed: passed.length,
          checks: checks.length,
          failed: 0,
          expected_auth_failures: observations.filter((item) => item.outcome === "expected_auth_failure").length,
          expected_validation_failures: observations.filter((item) => item.outcome === "expected_validation_failure").length,
          controls: observations.filter((item) => item.outcome === "control").length,
          edge_rejections: observations.filter((item) => item.outcome === "edge_rejected").length,
          observations,
          limits,
        },
        null,
        2,
      ) + "\n",
    );
  } else {
    process.stdout.write(
      JSON.stringify(
        {
          suite,
          scope: "candidate",
          status: "failed",
          passed: passed.length,
          failed: failures.length,
          failures,
          observations,
          limits,
        },
        null,
        2,
      ) + "\n",
    );
    process.exitCode = 1;
  }
} finally {
  await runtime.dispose();
}