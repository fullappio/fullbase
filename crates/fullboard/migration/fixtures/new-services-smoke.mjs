// New-services HTTP smoke test.
//
// Candidate-only pass over the service routes ported after the core API:
// avatars, webhooks, videos, migrations, reviews/reports, notifications, usage,
// VCS installations, the S3 gateway, alerts/monitors, the mock locale route,
// embeddings and the account session probe. Every route must answer its
// documented shape; a 404/501 is a missing route, not a pass.
//
// The proof seeds one project with one scoped key, one console user/session
// with a notification, and one stored video source. It runs against a fresh
// local D1 state:
//
//   cd crates/fullboard/worker
//   CI=1 ./node_modules/.bin/wrangler d1 migrations apply fullboard-platform-local \
//     --local --persist-to /tmp/opencode/new-services-smoke-state
//
//   cd ../../..
//   node crates/fullboard/migration/fixtures/new-services-smoke.mjs \
//     crates/fullboard/worker/build \
//     /tmp/opencode/new-services-smoke-state/v3
//
// A route that needs an account session is marked `expected-auth`; documented
// parameter validation (400) and the offline embedding provider (503) are
// marked `expected-*` separately from bugs.

import assert from "node:assert/strict";
import { createCipheriv, createHash, createHmac, randomBytes } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node new-services-smoke.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");

const project = "new-services-smoke";
const consoleProject = "console";
const key = "standard_synthetic_new_services_smoke_key";
const instanceKey = "synthetic-new-services-smoke-key";
const consoleUser = "smoke-console-user";
const consoleSession = "smoke-console-session";
const stamp = "2026-01-01T00:00:00.000+00:00";
const scopes = [
  "webhooks.read",
  "webhooks.write",
  "project.read",
  "project.write",
  "videos.read",
  "videos.write",
  "videos.play",
  "migrations.read",
  "migrations.write",
  "reviews.read",
  "reviews.write",
  "reports.read",
  "reports.write",
  "insights.read",
  "usage.read",
  "vcs.read",
  "vcs.write",
  "alerts.read",
  "alerts.write",
  "monitors.read",
  "monitors.write",
  "embeddings.write",
  "buckets.read",
  "buckets.write",
  "files.read",
  "files.write",
];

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
    queueProducers: { EVENTS: "new-services-smoke-events" },
    queueConsumers: { "new-services-smoke-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS", "AVATARS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_OPENSSL_KEY_V1: instanceKey,
    },
    // The embedding route retries a failed provider; answer every outbound call
    // with 503 so the proof never leaves the sandbox.
    outboundService() {
      return new Response("Outbound traffic disabled", { status: 503 });
    },
  }),
);

const { host } = await runtime.ready;
const db = await runtime.getD1Database("PLATFORM");

const hash = (value) => createHash("sha256").update(value).digest("hex");

/**
 * Sealed secret for the S3 gateway: AES-256-GCM under the instance key, with
 * the record identity as associated data (`utopia_auth::secrets::Sealed`).
 */
function seal(projectId, id, value) {
  const derived = createHash("sha256")
    .update(Buffer.concat([Buffer.from("appwrite cloudflare auth storage v1\0"), Buffer.from(instanceKey)]))
    .digest();
  const associatedData = Buffer.from(JSON.stringify([projectId, "", "project-api-key", id]));
  const nonce = randomBytes(12);
  const cipher = createCipheriv("aes-256-gcm", derived, nonce);
  cipher.setAAD(associatedData);
  const ciphertext = Buffer.concat([cipher.update(value, "utf8"), cipher.final(), cipher.getAuthTag()]);
  return JSON.stringify({ version: 1, nonce: nonce.toString("base64"), data: ciphertext.toString("base64") });
}

function statement(sql, ...values) {
  return db.prepare(sql).bind(...values);
}

async function seed() {
  const bucket = "smoke-bucket";
  const generation = "smoke-generation";
  await db.batch([
    // Re-runnable: the project delete cascades every project row below.
    statement("DELETE FROM platform_projects WHERE id = ?", project),
    statement("DELETE FROM platform_notifications WHERE project_id = 'console' AND id = 'smoke-notification'"),
    statement("DELETE FROM platform_sessions WHERE project_id = 'console' AND user_id = ?", consoleUser),
    statement("DELETE FROM platform_users WHERE project_id = 'console' AND id = ?", consoleUser),
    statement("INSERT INTO platform_projects(id) VALUES(?)", project),
    statement(
      "INSERT INTO platform_project_keys(project_id, id, secret_digest, scopes, sealed_secret) VALUES(?, ?, ?, ?, ?)",
      project,
      "smoke-key",
      hash(key),
      JSON.stringify(scopes),
      seal(project, "smoke-key", key),
    ),
    statement(
      "INSERT INTO platform_users(project_id, id, enabled, password_reset_required, minimum_factors, prefs, account_profile) " +
        "VALUES('console', ?, 1, 0, 1, '{}', ?)",
      consoleUser,
      JSON.stringify({ name: "Smoke Console", email: "smoke@example.test" }),
    ),
    statement(
      "INSERT INTO platform_sessions(project_id, user_id, id, secret_digest, created_at_ms, expires_at_ms, factors) " +
        "VALUES('console', ?, ?, ?, ?, ?, 1)",
      consoleUser,
      consoleSession,
      hash(consoleSession),
      Date.now(),
      Date.now() + 86_400_000,
    ),
    statement(
      "INSERT INTO platform_notifications(project_id, target_project_id, target_project_sequence, id, message_id, " +
        "recipient_hash, type, channel, resource_type, resource_id, resource_internal_id, title, body, read, " +
        "permissions, created_at, updated_at) VALUES('console', ?, '1', 'smoke-notification', 'smoke-message', " +
        "'smoke-recipient', 'info', 'console', 'users', ?, '1', 'Smoke notification', 'Seeded for the smoke run.', 0, ?, ?, ?)",
      project,
      consoleUser,
      JSON.stringify([`read("user:${consoleUser}")`]),
      stamp,
      stamp,
    ),
    statement(
      "INSERT INTO platform_storage_buckets(project_id, id, generation, policy_revision, response) VALUES(?, ?, ?, 0, ?)",
      project,
      bucket,
      generation,
      JSON.stringify({
        $id: bucket,
        name: bucket,
        enabled: true,
        fileSecurity: false,
        maximumFileSize: 10_000_000,
        allowedFileExtensions: [],
        compression: "none",
        encryption: false,
        antivirus: false,
        transformations: true,
        $permissions: [],
        $createdAt: stamp,
        $updatedAt: stamp,
      }),
    ),
    statement(
      "INSERT INTO platform_storage_files(project_id, bucket_id, bucket_generation, id, object_key, state, " +
        "reserved_until_ms, response) VALUES(?, ?, ?, 'smoke-clip', ?, 'ready', 0, ?)",
      project,
      bucket,
      generation,
      `${project}/${bucket}/smoke-clip`,
      JSON.stringify({
        $id: "smoke-clip",
        bucketId: bucket,
        $permissions: [],
        name: "smoke-clip.mp4",
        mimeType: "video/mp4",
        sizeOriginal: 1024,
        sizeActual: 1024,
      }),
    ),
  ]);
}

await seed();

const results = [];
const cookie =
  "a_session_console=" +
  encodeURIComponent(Buffer.from(JSON.stringify({ id: consoleUser, secret: consoleSession })).toString("base64"));

async function call(
  method,
  path,
  { keyed = true, projectId = project, json, headers = {}, origin = "http://127.0.0.1" } = {},
) {
  const merged = { ...headers };
  if (projectId) {
    merged["x-appwrite-project"] = projectId;
  }
  if (keyed) {
    merged["x-appwrite-key"] = key;
  }
  let body;
  if (json !== undefined) {
    merged["content-type"] = "application/json";
    body = JSON.stringify(json);
  }
  const response = await runtime.dispatchFetch(origin + path, { method, headers: merged, body });
  const bytes = Buffer.from(await response.arrayBuffer());
  const contentType = response.headers.get("content-type") ?? "";
  let parsed = null;
  let text = "";
  if (contentType.includes("json") || bytes[0] === 0x7b || bytes[0] === 0x5b) {
    text = bytes.toString("utf8");
    try {
      parsed = JSON.parse(text);
    } catch {
      parsed = null;
    }
  } else if (contentType.startsWith("text/") || contentType.includes("xml")) {
    text = bytes.toString("utf8");
  }
  return { status: response.status, contentType, bytes, text, body: parsed };
}

function signature(result) {
  if (!result) {
    return "<no response>";
  }
  if (result.bytes.length === 0) {
    return "<empty>";
  }
  if (result.body !== null) {
    return JSON.stringify(result.body).replace(/\s+/g, " ").slice(0, 150);
  }
  if (result.contentType.startsWith("image/")) {
    return `${result.bytes.length} bytes, magic ${result.bytes.subarray(0, 4).toString("hex")}`;
  }
  if (result.contentType.includes("xml")) {
    return result.text.replace(/\s+/g, " ").slice(0, 150);
  }
  return result.text.replace(/\s+/g, " ").slice(0, 120);
}

async function run(id, kind, request, check) {
  let result;
  try {
    result = await request();
    check(result);
    results.push({
      id,
      kind,
      status: result.status,
      contentType: result.contentType,
      signature: signature(result),
    });
  } catch (error) {
    results.push({
      id,
      kind: "failed",
      status: result?.status ?? 0,
      contentType: result?.contentType ?? "",
      signature: signature(result),
      error: String(error.message ?? error),
    });
  }
}

// ---- Avatars: public generated pictures (no key) ---------------------------

await run(
  "avatars.initials",
  "passed",
  () => call("GET", "/v1/avatars/initials?name=New%20Services%20Smoke", { keyed: false }),
  (result) => {
    assert.equal(result.status, 200);
    assert.match(result.contentType, /^image\/png/);
    assert.equal(result.bytes.subarray(0, 8).toString("hex"), "89504e470d0a1a0a");
  },
);

await run(
  "avatars.qr",
  "passed",
  () => call("GET", "/v1/avatars/qr?text=new-services-smoke", { keyed: false }),
  (result) => {
    assert.equal(result.status, 200);
    assert.match(result.contentType, /^image\/png/);
    assert.equal(result.bytes.subarray(0, 8).toString("hex"), "89504e470d0a1a0a");
  },
);

await run(
  "avatars.flags.fr",
  "passed",
  () => call("GET", "/v1/avatars/flags/FR", { keyed: false }),
  (result) => {
    assert.equal(result.status, 200);
    assert.match(result.contentType, /^image\/png/);
    assert.equal(result.bytes.subarray(0, 8).toString("hex"), "89504e470d0a1a0a");
  },
);

// ---- Webhooks --------------------------------------------------------------

let webhookId;

await run("webhooks.list", "passed", () => call("GET", "/v1/webhooks"), (result) => {
  assert.equal(result.status, 200);
  assert.equal(result.body.total, 0);
  assert.deepEqual(result.body.webhooks, []);
});

await run(
  "webhooks.create",
  "passed",
  () =>
    call("POST", "/v1/webhooks", {
      json: { name: "Smoke hook", url: "https://appwrite.io/hook", events: ["users.*.create"], enabled: true },
    }),
  (result) => {
    assert.equal(result.status, 201);
    assert.ok(result.body.$id);
    assert.match(result.body.secret, /^[0-9a-f]{128}$/);
    assert.deepEqual(result.body.events, ["users.*.create"]);
    assert.equal(result.body.tls, false);
    webhookId = result.body.$id;
  },
);

await run(
  "webhooks.alias.list",
  "passed",
  () => call("GET", `/v1/projects/${project}/webhooks`),
  (result) => {
    assert.equal(result.status, 200);
    assert.equal(result.body.total, 1);
    assert.equal(result.body.webhooks[0].$id, webhookId);
  },
);

// ---- Videos ----------------------------------------------------------------

await run("videos.list", "passed", () => call("GET", "/v1/videos"), (result) => {
  assert.equal(result.status, 200);
  assert.equal(result.body.total, 0);
  assert.deepEqual(result.body.videos, []);
});

await run(
  "videos.create",
  "passed",
  () =>
    call("POST", "/v1/videos", {
      json: { bucketId: "smoke-bucket", fileId: "smoke-clip", name: "Smoke clip" },
    }),
  (result) => {
    assert.equal(result.status, 201);
    assert.ok(result.body.$id);
    assert.equal(result.body.name, "Smoke clip");
    assert.equal(result.body.size, 1024);
    assert.equal(result.body.timelineStatus, "pending");
  },
);

await run("videos.codecs", "passed", () => call("GET", "/v1/videos/codecs"), (result) => {
  assert.equal(result.status, 200);
  assert.equal(result.body.total, 1);
  assert.equal(result.body.codecs[0].$id, "h264");
});

// ---- Migrations ------------------------------------------------------------

await run("migrations.list", "passed", () => call("GET", "/v1/migrations"), (result) => {
  assert.equal(result.status, 200);
  assert.equal(result.body.total, 0);
  assert.deepEqual(result.body.migrations, []);
});

await run(
  "migrations.json-export-validation",
  "expected-validation",
  () => call("POST", "/v1/migrations/json/exports", { json: {} }),
  (result) => {
    assert.equal(result.status, 400);
    assert.equal(result.body.type, "general_argument_invalid");
    assert.match(result.body.message, /databaseId/);
  },
);

// ---- Reviews and reports ---------------------------------------------------

await run("reviews.list", "passed", () => call("GET", "/v1/reviews"), (result) => {
  assert.equal(result.status, 200);
  assert.equal(result.body.total, 0);
  assert.deepEqual(result.body.reviews, []);
});

await run("reviews.categories", "passed", () => call("GET", "/v1/reviews/categories"), (result) => {
  assert.equal(result.status, 200);
  assert.equal(result.body.total, 0);
  assert.deepEqual(result.body.categories, []);
});

await run("reports.list", "passed", () => call("GET", "/v1/reports"), (result) => {
  assert.equal(result.status, 200);
  assert.equal(result.body.total, 0);
  assert.deepEqual(result.body.reports, []);
});

// ---- Notifications (console account session) -------------------------------

await run(
  "notifications.list",
  "passed",
  () => call("GET", "/v1/notifications", { keyed: false, projectId: consoleProject, headers: { cookie } }),
  (result) => {
    assert.equal(result.status, 200);
    assert.equal(result.body.total, 1);
    assert.equal(result.body.notifications[0].$id, "smoke-notification");
    assert.equal(result.body.notifications[0].projectId, project);
  },
);

// ---- Usage -----------------------------------------------------------------

await run("usage.events", "passed", () => call("GET", "/v1/usage/events"), (result) => {
  assert.equal(result.status, 200);
  assert.equal(typeof result.body.interval, "string");
  assert.ok(Array.isArray(result.body.metrics));
});

await run("usage.gauges", "passed", () => call("GET", "/v1/usage/gauges"), (result) => {
  assert.equal(result.status, 200);
  assert.equal(typeof result.body.interval, "string");
  assert.ok(Array.isArray(result.body.metrics));
});

// ---- VCS installations -----------------------------------------------------

await run("vcs.installations", "passed", () => call("GET", "/v1/vcs/installations"), (result) => {
  assert.equal(result.status, 200);
  assert.equal(result.body.total, 0);
  assert.deepEqual(result.body.installations, []);
});

// ---- S3 gateway (AWS Signature V4) ----------------------------------------

function sha256(value) {
  return createHash("sha256").update(value).digest("hex");
}

function amzDate() {
  return new Date().toISOString().replace(/[:-]|\.\d{3}/g, "");
}

function collapse(value) {
  return String(value).trim().replace(/\s+/g, " ");
}

function signingKey(secret, date) {
  let signing = "AWS4" + secret;
  for (const segment of [date, "us-east-1", "s3", "aws4_request"]) {
    signing = createHmac("sha256", signing).update(segment).digest();
  }
  return signing;
}

function signatureFor(stringToSign, secret, date) {
  return createHmac("sha256", signingKey(secret, date.slice(0, 8))).update(stringToSign).digest("hex");
}

function signedListBuckets() {
  const date = amzDate();
  const payloadHash = sha256(Buffer.alloc(0));
  const headers = { host, "x-amz-content-sha256": payloadHash, "x-amz-date": date };
  const names = Object.keys(headers).sort();
  const canonicalHeaders = names.map((name) => `${name}:${collapse(headers[name])}\n`).join("");
  const canonicalRequest = ["GET", "/v1/s3", "", canonicalHeaders, names.join(";"), payloadHash].join("\n");
  const scope = `${date.slice(0, 8)}/us-east-1/s3/aws4_request`;
  const stringToSign = `AWS4-HMAC-SHA256\n${date}\n${scope}\n${sha256(canonicalRequest)}`;
  const authorization =
    `AWS4-HMAC-SHA256 Credential=${project}/${scope}, ` +
    `SignedHeaders=${names.join(";")}, Signature=${signatureFor(stringToSign, key, date)}`;
  return call("GET", "/v1/s3", {
    keyed: false,
    headers: {
      authorization,
      "x-amz-content-sha256": payloadHash,
      "x-amz-date": date,
      "accept-encoding": "identity",
    },
    origin: `http://${host}`,
  });
}

await run("s3.list-buckets", "passed", signedListBuckets, (result) => {
  assert.equal(result.status, 200);
  assert.match(result.contentType, /xml/);
  assert.match(result.text, /ListAllMyBucketsResult/);
  assert.match(result.text, /smoke-bucket/);
});

// ---- Alerts and monitors ---------------------------------------------------

await run("alerts.list", "passed", () => call("GET", "/v1/alerts"), (result) => {
  assert.equal(result.status, 200);
  assert.equal(result.body.total, 0);
  assert.deepEqual(result.body.alerts, []);
});

await run("monitors.list", "passed", () => call("GET", "/v1/monitors"), (result) => {
  assert.equal(result.status, 200);
  assert.equal(result.body.total, 0);
  assert.deepEqual(result.body.monitors, []);
});

// ---- Mock locale -----------------------------------------------------------

await run("mock.locale", "passed", () => call("GET", "/v1/mock/tests/locale", { keyed: false }), (result) => {
  assert.equal(result.status, 200);
  assert.match(result.contentType, /^text\/html/);
  assert.match(result.text, /mock translation/);
});

// ---- Embeddings ------------------------------------------------------------

await run(
  "embeddings.validation",
  "expected-validation",
  () => call("POST", "/v1/embeddings/text", { json: {} }),
  (result) => {
    assert.equal(result.status, 400);
    assert.equal(result.body.type, "general_argument_invalid");
    assert.match(result.body.message, /texts/);
  },
);

await run(
  "embeddings.provider-unavailable",
  "expected-provider",
  () => call("POST", "/v1/embeddings/text", { json: { texts: ["new services smoke"] } }),
  (result) => {
    assert.equal(result.status, 503);
    assert.equal(result.body.type, "general_embedding_unavailable");
  },
);

// ---- Account session probe -------------------------------------------------

await run(
  "account.sessions.probe",
  "expected-auth",
  () => call("GET", "/v1/account/sessions", { keyed: false }),
  (result) => {
    assert.equal(result.status, 401);
    assert.ok(result.body, "denial carries a JSON body");
    assert.ok(/unauthorized/.test(result.body.type), "denial type names the missing session");
  },
);

await runtime.dispose();

const counts = results.reduce(
  (totals, entry) => {
    totals[entry.kind] = (totals[entry.kind] ?? 0) + 1;
    return totals;
  },
  { passed: 0, "expected-auth": 0, "expected-validation": 0, "expected-provider": 0, failed: 0 },
);

const summary = { suite: "new-services-smoke", scope: "candidate", counts, results };
process.stdout.write(JSON.stringify(summary, null, 2) + "\n");

if (counts.failed > 0) {
  process.exitCode = 1;
}