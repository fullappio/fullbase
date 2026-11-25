/**
 * Webhook delivery proof.
 *
 * Usage:
 *   node webhooks-delivery-proof.mjs <worker bundle> <local D1 persistence directory>
 *
 * The proof starts no network peer. Every outbound delivery is answered by the
 * Miniflare `outboundService` receiver below, in this process: it records the
 * exact request, verifies the signature from the created webhook secret, and
 * changes its response per path to exercise retry, timeout, redirect and
 * auto-disable behaviour. The receiver is local by construction.
 *
 * Preconditions:
 *   crates/fullboard/worker: npx wrangler d1 migrations apply fullboard-platform-local \
 *     --local --persist-to <state> --config wrangler.toml
 *   The second argument is `<state>/v3`, the directory holding the D1 SQLite file.
 */
import assert from "node:assert/strict";
import { createHash, createHmac } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { setTimeout as wait } from "node:timers/promises";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node webhooks-delivery-proof.mjs <worker bundle> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");

const projectA = "delivery-proof-a";
const projectB = "delivery-proof-b";
const adminKey = "delivery-proof-admin-key";
const readOnlyKey = "delivery-proof-read-key";
const projectReadKey = "delivery-proof-project-read-key";
const signingKey = "delivery-proof-encryption-key";
const stamp = "2026-01-01T00:00:00.000+00:00";
const scenarioResults = [];
const passed = (scenario) => {
  scenarioResults.push({ id: "webhooks-delivery-proof:" + scenario, status: "passed" });
  console.log("passed", scenario);
};

// A local receiver, not a public request catcher. Behaviour is per path; a
// sequence of outcomes lets a test fail a few attempts and then recover.
const receiver = {
  requests: [],
  behaviours: new Map(),
  set(path, behaviour) {
    this.behaviours.set(path, behaviour);
  },
  attempts(path) {
    return this.requests.filter((request) => request.path === path).length;
  },
  async respond(request) {
    const body = await request.text();
    const path = new URL(request.url).pathname;
    const attempt = this.requests.length + 1;
    this.requests.push({
      url: request.url,
      path,
      method: request.method,
      headers: Object.fromEntries(request.headers),
      body,
      attempt,
    });
    const behaviour = this.behaviours.get(path);
    if (behaviour === undefined) {
      return new Response(JSON.stringify({ received: true, path }), {
        status: 200,
        headers: { "content-type": "application/json" },
      });
    }
    const outcome = typeof behaviour === "function" ? behaviour(attempt, path) : behaviour;
    if (outcome instanceof Response) {
      return outcome;
    }
    if (outcome === "throw") {
      throw new Error("the local receiver refused the connection");
    }
    if (outcome === "timeout") {
      await wait(1_000);
      return new Response("too late", { status: 200 });
    }
    const delay = outcome.delay ?? 0;
    if (delay > 0) {
      await wait(delay);
    }
    return new Response(outcome.body ?? "ok", {
      status: outcome.status ?? 200,
      headers: { "content-type": "text/plain" },
    });
  },
};

const runtime = new Miniflare(convertV4MiniflareOptions({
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
  queueProducers: { EVENTS: "delivery-proof-events" },
  queueConsumers: { "delivery-proof-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
  durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
  bindings: {
    _APP_OPENSSL_KEY_V1: signingKey,
    APP_ENV: "development",
    _APP_WEBHOOK_MAX_FAILED_ATTEMPTS: "3",
    _APP_WEBHOOK_RETRY_BASE_MS: "400",
    _APP_WEBHOOK_TIMEOUT_MS: "150",
    _APP_EMAIL_SECURITY: "security@example.test",
  },
  r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
  outboundService: (request) => receiver.respond(request),
}));

try {
  const db = await runtime.getD1Database("PLATFORM");
  const stmt = (sql, ...values) => db.prepare(sql).bind(...values);
  const get = (sql, ...values) => stmt(sql, ...values).first();
  const all = (sql, ...values) => stmt(sql, ...values).all().then((result) => result.results);
  const digest = (value) => createHash("sha256").update(value).digest("hex");
  const scopes = JSON.stringify([
    "project.read",
    "project.write",
    "project.videos.profiles.read",
    "project.videos.profiles.write",
    "users.read",
    "users.write",
    "teams.read",
    "teams.write",
    "databases.read",
    "databases.write",
    "collections.read",
    "collections.write",
    "documents.read",
    "documents.write",
    "tables.read",
    "tables.write",
    "rows.read",
    "rows.write",
    "buckets.read",
    "buckets.write",
    "files.read",
    "files.write",
    "webhooks.read",
    "webhooks.write",
  ]);

  await db.batch([
    stmt("INSERT INTO platform_projects(id) VALUES (?), (?)", projectA, projectB),
    stmt(
      "INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES (?,?,?),(?,?,?),(?,?,?),(?,?,?)",
      projectA, digest(adminKey), scopes,
      projectB, digest(adminKey), scopes,
      projectA, digest(readOnlyKey), '["webhooks.read"]',
      projectA, digest(projectReadKey), '["project.read"]',
    ),
  ]);

  async function dispatch(project, method, path, options = {}) {
    const headers = { "x-appwrite-project": project };
    const key = options.key === undefined ? adminKey : options.key;
    if (key !== null) {
      headers["x-appwrite-key"] = key;
    }
    if (options.body !== undefined) {
      headers["content-type"] = options.contentType ?? "application/json";
    }
    const response = await runtime.dispatchFetch("http://127.0.0.1" + path, {
      method,
      headers,
      body: options.body,
    });
    const text = await response.text();
    let parsed = null;
    if (text) {
      try {
        parsed = JSON.parse(text);
      } catch {
        parsed = text;
      }
    }
    if (options.status !== undefined) {
      assert.equal(response.status, options.status, method + " " + path + " -> " + text);
    }
    return { status: response.status, text, body: parsed, headers: response.headers };
  }

  const api = (project, method, path, body, status, key = adminKey) =>
    dispatch(project, method, "/v1/webhooks" + path, {
      status,
      key,
      body: body === undefined ? undefined : JSON.stringify(body),
    }).then((response) => response.body);

  const worker = await runtime.getWorker();
  const scheduled = async () => {
    const result = await worker.scheduled({ scheduledTime: Date.now(), cron: "* * * * *" });
    assert.equal(result.outcome, "ok", "the scheduler drain failed");
  };

  const delivery = (project, webhook, event = null) => get(
    "SELECT status,attempts,response_status,error,next_attempt_at_ms,delivered_at_ms,claim_token"
      + " FROM platform_webhook_deliveries WHERE project_id=? AND webhook_id=?"
      + " AND (?3 IS NULL OR event=?) ORDER BY id DESC LIMIT 1",
    project, webhook, event, event,
  );
  const webhookRow = (project, id) => get(
    "SELECT name,url,events,enabled,tls,http_user,secret,logs,attempts,revision"
      + " FROM platform_webhooks WHERE project_id=? AND id=?",
    project, id,
  );

  const settle = async (project, webhook, event, predicate, rounds = 150) => {
    let row = null;
    for (let round = 0; round < rounds; round += 1) {
      await scheduled();
      row = await delivery(project, webhook, event);
      if (predicate(row)) {
        return row;
      }
      await wait(20);
    }
    return row;
  };

  const createWebhook = async (project, id, events, path, secret, extra = {}) => {
    const created = await api(project, "POST", "", {
      webhookId: id,
      name: extra.name ?? id,
      description: extra.description ?? "",
      events,
      url: "http://request-catcher-webhook:5000" + path,
      secret,
      ...extra,
    }, 201);
    assert.equal(created.secret, secret, "create did not return the signing secret");
    assert.equal(created.authPassword, "", "create returned the HTTP password");
    return created;
  };

  const emit = (project, event, payload, actor = "") => stmt(
    "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)"
      + " VALUES (?,?,?,?,?,?,?)",
    project, actor, event, event.split(".").slice(0, 2).join("."), "proof/" + event, JSON.stringify(payload), stamp,
  ).run();

  const signatureOf = (secret, request) => createHmac("sha1", secret).update(request.url + request.body).digest("base64");
  const requestsFor = (path) => receiver.requests.filter((request) => request.path === path);
  const lastRequest = (path) => requestsFor(path).at(-1);

  // ── One real mutation, signed delivery and payload shape ─────────────────
  receiver.set("/user", { status: 200, body: JSON.stringify({ received: true }) });
  await createWebhook(projectA, "hook-user", ["users.*.create"], "/user", "user-signing-secret", {
    name: "User deliveries",
    description: "A local receiver",
    authUsername: "receiver",
    authPassword: "receiver-password",
  });
  const createdUser = await dispatch(projectA, "POST", "/v1/users", {
    status: 201,
    body: JSON.stringify({
      userId: "delivery-user",
      email: "delivery-user@example.test",
      password: "password123",
      name: "Delivery User",
    }),
  });
  assert.equal(createdUser.body.$id, "delivery-user");
  const userRow = await settle(projectA, "hook-user", "users.delivery-user.create", (row) => row?.status === "delivered");
  assert.equal(userRow.status, "delivered");
  assert.equal(userRow.attempts, 1);
  assert.equal(userRow.response_status, 200);
  assert.ok(userRow.delivered_at_ms > 0);

  const userRequest = lastRequest("/user");
  assert.ok(userRequest, "the receiver saw no delivery");
  assert.equal(userRequest.method, "POST");
  assert.equal(userRequest.url, "http://request-catcher-webhook:5000/user");
  assert.equal(userRequest.headers["x-appwrite-webhook-id"], "hook-user");
  assert.equal(userRequest.headers["x-appwrite-webhook-name"], "User deliveries");
  assert.equal(userRequest.headers["x-appwrite-webhook-project-id"], projectA);
  assert.equal(userRequest.headers["x-appwrite-webhook-user-id"], "");
  assert.match(userRequest.headers["x-appwrite-webhook-delivery-id"], /^\d+-hook-user$/);
  assert.equal(
    userRequest.headers["x-appwrite-webhook-signature"],
    signatureOf("user-signing-secret", userRequest),
  );
  assert.equal(
    userRequest.headers["authorization"],
    "Basic " + Buffer.from("receiver:receiver-password").toString("base64"),
  );
  assert.match(userRequest.headers["content-type"], /^application\/json/);
  assert.equal(
    userRequest.headers["user-agent"],
    "Appwrite-Server v2.7.2. Please report abuse at security@example.test",
  );
  const userEvents = userRequest.headers["x-appwrite-webhook-events"].split(",");
  assert.ok(userEvents.includes("users.delivery-user.create"));
  assert.ok(userEvents.includes("users.*.create"));
  const userPayload = JSON.parse(userRequest.body);
  assert.equal(userPayload.$id, "delivery-user");
  assert.equal(userPayload.name, "Delivery User");
  assert.equal(userPayload.email, "delivery-user@example.test");
  assert.equal(Object.hasOwn(userPayload, "password"), false);
  assert.equal(Object.hasOwn(userPayload, "passwordHash"), false);
  assert.equal((await webhookRow(projectA, "hook-user")).attempts, 0);
  passed("signed_user_delivery_and_payload");

  // ── Every project event family fans out from a real mutation ────────────
  receiver.set("/team", { status: 200 });
  receiver.set("/collection", { status: 200 });
  receiver.set("/record", { status: 200 });
  receiver.set("/bucket", { status: 200 });
  receiver.set("/file", { status: 200 });
  receiver.set("/profile", { status: 200 });
  await createWebhook(projectA, "hook-team", ["teams.*.create"], "/team", "team-signing-secret");
  await createWebhook(projectA, "hook-collection", ["databases.*.collections.*.create"], "/collection", "collection-signing-secret");
  await createWebhook(
    projectA, "hook-record",
    ["databases.*.collections.*.documents.*.create"], "/record", "record-signing-secret",
  );
  await createWebhook(
    projectA, "hook-bucket", ["buckets.*.create", "buckets.*.files.*.create"], "/bucket", "bucket-signing-secret",
  );
  await createWebhook(projectA, "hook-profile", ["projects.*.profiles.*.create"], "/profile", "profile-signing-secret");

  const team = await dispatch(projectA, "POST", "/v1/teams", {
    status: 201,
    body: JSON.stringify({ teamId: "delivery-team", name: "Delivery Team" }),
  });
  assert.equal(team.body.$id, "delivery-team");
  await dispatch(projectA, "POST", "/v1/databases", {
    status: 201,
    body: JSON.stringify({ databaseId: "delivery-db", name: "Delivery DB" }),
  });
  await dispatch(projectA, "POST", "/v1/databases/delivery-db/collections", {
    status: 201,
    body: JSON.stringify({
      collectionId: "delivery-collection",
      name: "Delivery Collection",
      documentSecurity: false,
      permissions: [],
    }),
  });
  await dispatch(projectA, "POST", "/v1/databases/delivery-db/collections/delivery-collection/documents", {
    status: 201,
    body: JSON.stringify({ documentId: "delivery-document", data: {} }),
  });
  await dispatch(projectA, "POST", "/v1/storage/buckets", {
    status: 201,
    body: JSON.stringify({
      bucketId: "delivery-bucket",
      name: "Delivery Bucket",
      maximumFileSize: 1_000_000,
      allowedFileExtensions: [],
      fileSecurity: false,
      encryption: false,
      antivirus: false,
      compression: "none",
      enabled: true,
      permissions: [],
    }),
  });
  const boundary = "delivery-proof-boundary";
  const fileBody = Buffer.concat([
    Buffer.from(
      "--" + boundary + "\r\nContent-Disposition: form-data; name=\"fileId\"\r\n\r\ndelivery-file\r\n",
    ),
    Buffer.from(
      "--" + boundary + "\r\nContent-Disposition: form-data; name=\"file\"; filename=\"delivery.txt\"\r\n"
        + "Content-Type: text/plain\r\n\r\nproof file\r\n",
    ),
    Buffer.from("--" + boundary + "--\r\n"),
  ]);
  await dispatch(projectA, "POST", "/v1/storage/buckets/delivery-bucket/files", {
    status: 201,
    body: fileBody,
    contentType: "multipart/form-data; boundary=" + boundary,
  });
  const profile = await dispatch(projectA, "POST", "/v1/project/videos/profiles", {
    status: 201,
    body: JSON.stringify({
      name: "Delivery Profile",
      videoBitRate: 1000,
      audioBitRate: 128,
      width: 1280,
      height: 720,
    }),
  });
  assert.ok(profile.body.$id);

  await settle(projectA, "hook-team", "teams.delivery-team.create", (row) => row?.status === "delivered");
  await settle(
    projectA, "hook-collection", "databases.delivery-db.collections.delivery-collection.create",
    (row) => row?.status === "delivered",
  );
  await settle(
    projectA, "hook-record",
    "databases.delivery-db.collections.delivery-collection.documents.delivery-document.create",
    (row) => row?.status === "delivered",
  );
  await settle(projectA, "hook-bucket", "buckets.delivery-bucket.create", (row) => row?.status === "delivered");
  await settle(
    projectA, "hook-bucket", "buckets.delivery-bucket.files.delivery-file.create",
    (row) => row?.status === "delivered",
  );
  await settle(
    projectA, "hook-profile", "projects." + projectA + ".profiles." + profile.body.$id + ".create",
    (row) => row?.status === "delivered",
  );

  for (const [path, event, secret, idField, idValue] of [
    ["/team", "teams.delivery-team.create", "team-signing-secret", "$id", "delivery-team"],
    [
      "/collection", "databases.delivery-db.collections.delivery-collection.create",
      "collection-signing-secret", "$id", "delivery-collection",
    ],
    [
      "/record",
      "databases.delivery-db.collections.delivery-collection.documents.delivery-document.create",
      "record-signing-secret", "$id", "delivery-document",
    ],
    ["/bucket", "buckets.delivery-bucket.files.delivery-file.create", "bucket-signing-secret", "$id", "delivery-file"],
    [
      "/profile", "projects." + projectA + ".profiles." + profile.body.$id + ".create",
      "profile-signing-secret", "$id", profile.body.$id,
    ],
  ]) {
    const request = lastRequest(path);
    assert.ok(request, "no delivery for " + event);
    assert.ok(request.headers["x-appwrite-webhook-events"].split(",").includes(event), event + " missing from header");
    assert.equal(request.headers["x-appwrite-webhook-signature"], signatureOf(secret, request));
    assert.equal(JSON.parse(request.body)[idField], idValue, event + " payload");
  }
  passed("event_family_fanout_payloads");

  // ── Exponential backoff, stable delivery id, recovery ───────────────────
  let retryAttempts = 0;
  receiver.set("/retry", () => (++retryAttempts < 3
    ? { status: 503, body: "retry later" }
    : { status: 200, body: "recovered" }));
  await createWebhook(projectA, "hook-retry", ["users.*.update.name"], "/retry", "retry-signing-secret");
  await emit(projectA, "users.retry-user.update.name", { $id: "retry-user", name: "Retry" });
  const first = await settle(projectA, "hook-retry", "users.retry-user.update.name", (row) => row?.attempts >= 1);
  assert.equal(first.status, "pending");
  assert.equal(first.attempts, 1);
  assert.equal(first.response_status, 503);
  assert.match(first.error, /Status code: 503/);
  assert.match(first.error, /retry later/);
  const firstDelay = first.next_attempt_at_ms - Date.now();
  assert.ok(firstDelay >= 20 && firstDelay <= 1_000, "first backoff is " + firstDelay + "ms");

  await wait(120);
  const second = await settle(projectA, "hook-retry", "users.retry-user.update.name", (row) => row?.attempts >= 2);
  assert.equal(second.status, "pending");
  assert.equal(second.attempts, 2);
  assert.equal(second.response_status, 503);
  const secondDelay = second.next_attempt_at_ms - Date.now();
  assert.ok(secondDelay > firstDelay, "backoff did not grow: " + firstDelay + " -> " + secondDelay);

  await wait(220);
  const third = await settle(projectA, "hook-retry", "users.retry-user.update.name", (row) => row?.status === "delivered");
  assert.equal(third.status, "delivered");
  assert.equal(third.attempts, 3);
  assert.equal(third.response_status, 200);
  assert.equal((await webhookRow(projectA, "hook-retry")).attempts, 0, "success did not reset the failure counter");
  const retryRequests = requestsFor("/retry");
  assert.equal(retryRequests.length, 3);
  assert.equal(new Set(retryRequests.map((request) => request.headers["x-appwrite-webhook-delivery-id"])).size, 1);
  for (const request of retryRequests) {
    assert.equal(request.headers["x-appwrite-webhook-signature"], signatureOf("retry-signing-secret", request));
  }
  passed("retry_backoff_stable_delivery_id_and_recovery");

  // ── 4xx and 5xx retry, then auto-disable exactly once ───────────────────
  receiver.set("/bad-request", { status: 400, body: "invalid payload" });
  receiver.set("/upstream-failure", { status: 500, body: "upstream failure" });
  await createWebhook(projectA, "hook-400", ["users.user-400.delete"], "/bad-request", "four-hundred-secret");
  await createWebhook(projectA, "hook-500", ["users.user-500.delete"], "/upstream-failure", "five-hundred-secret");
  await emit(projectA, "users.user-400.delete", { $id: "user-400" });
  await emit(projectA, "users.user-500.delete", { $id: "user-500" });
  const first400 = await settle(projectA, "hook-400", "users.user-400.delete", (row) => row?.attempts >= 1);
  const first500 = await settle(projectA, "hook-500", "users.user-500.delete", (row) => row?.attempts >= 1);
  assert.equal(first400.response_status, 400);
  assert.match(first400.error, /Status code: 400/);
  assert.equal(first500.response_status, 500);
  assert.match(first500.error, /Status code: 500/);

  await wait(100);
  await settle(projectA, "hook-400", "users.user-400.delete", (row) => row?.attempts >= 2);
  await settle(projectA, "hook-500", "users.user-500.delete", (row) => row?.attempts >= 2);
  await wait(200);
  const failed400 = await settle(projectA, "hook-400", "users.user-400.delete", (row) => row?.status === "failed");
  const failed500 = await settle(projectA, "hook-500", "users.user-500.delete", (row) => row?.status === "failed");
  assert.equal(failed400.attempts, 3);
  assert.equal(failed500.attempts, 3);
  assert.equal(failed400.response_status, 400);
  assert.equal(failed500.response_status, 500);
  assert.equal((await webhookRow(projectA, "hook-400")).enabled, 0, "a 4xx failure did not pause the webhook");
  assert.equal((await webhookRow(projectA, "hook-500")).enabled, 0, "a 5xx failure did not pause the webhook");
  assert.equal((await webhookRow(projectA, "hook-400")).attempts, 3);
  assert.equal((await webhookRow(projectA, "hook-500")).attempts, 3);
  for (const id of ["hook-400", "hook-500"]) {
    const pauses = await all(
      "SELECT count(*) AS total FROM platform_outbox WHERE project_id=? AND event=?",
      projectA, "webhooks." + id + ".update",
    );
    assert.equal(pauses[0].total, 1, id + " emitted more than one pause event");
  }
  const callsBeforePause = receiver.requests.length;
  await scheduled();
  await scheduled();
  assert.equal(receiver.requests.length, callsBeforePause, "a paused webhook kept delivering");
  passed("4xx_5xx_retry_and_single_auto_disable");

  // ── Manual retry re-enables, resets both counters, and replays once ─────
  receiver.set("/bad-request", { status: 200, body: "fixed" });
  const retried = await dispatch(projectA, "POST", "/v1/webhooks/hook-400/retry", { status: 200 });
  assert.equal(retried.headers.get("x-appwrite-webhook-retried"), "1");
  assert.equal(retried.body.enabled, true);
  assert.equal(retried.body.attempts, 0);
  assert.equal(retried.body.secret, "");
  const reset = await delivery(projectA, "hook-400", "users.user-400.delete");
  assert.equal(reset.status, "pending");
  assert.equal(reset.attempts, 0);
  const deliveredAgain = await settle(projectA, "hook-400", "users.user-400.delete", (row) => row?.status === "delivered");
  assert.equal(deliveredAgain.attempts, 1);
  assert.equal((await webhookRow(projectA, "hook-400")).attempts, 0);
  const replay = lastRequest("/bad-request");
  assert.match(replay.headers["x-appwrite-webhook-delivery-id"], /^\d+-hook-400$/);
  assert.equal(replay.headers["x-appwrite-webhook-signature"], signatureOf("four-hundred-secret", replay));
  const secondRetry = await dispatch(projectA, "POST", "/v1/webhooks/hook-400/retry", { status: 200 });
  assert.equal(secondRetry.headers.get("x-appwrite-webhook-retried"), "0");
  assert.equal((await webhookRow(projectA, "hook-500")).enabled, 0, "retrying one webhook enabled another");
  assert.equal((await delivery(projectA, "hook-500", "users.user-500.delete")).status, "failed");
  assert.equal(
    (await dispatch(projectA, "POST", "/v1/webhooks/hook-400/retry", { status: 401, key: readOnlyKey })).body.type,
    "general_unauthorized_scope",
  );
  // A retry with nothing left to replay still answers the webhook document with
  // `Retried: 0`: the route is idempotent, and the second call above already
  // proved that. The 404 belongs to the cross-project call below.
  const thirdRetry = await dispatch(projectA, "POST", "/v1/webhooks/hook-400/retry", { status: 200 });
  assert.equal(thirdRetry.headers.get("x-appwrite-webhook-retried"), "0");
  assert.equal(
    (await dispatch(projectB, "POST", "/v1/webhooks/hook-400/retry", { status: 404, key: adminKey })).body.type,
    "webhook_not_found",
  );
  assert.equal(
    (await dispatch(projectA, "POST", "/v1/projects/" + projectA + "/webhooks/hook-400/retry", { status: 200 })).status,
    200,
  );
  passed("manual_retry_reenables_and_replays_once");

  // ── Timeout is a transport failure and a later attempt can recover ──────
  let slowCalls = 0;
  receiver.set("/slow", () => (++slowCalls === 1 ? "timeout" : { status: 200, body: "fast now" }));
  await createWebhook(projectA, "hook-timeout", ["users.timeout-user.create"], "/slow", "timeout-signing-secret");
  await emit(projectA, "users.timeout-user.create", { $id: "timeout-user" });
  const timedOut = await settle(projectA, "hook-timeout", "users.timeout-user.create", (row) => row?.attempts >= 1);
  assert.equal(timedOut.status, "pending");
  assert.equal(timedOut.response_status, null);
  assert.match(timedOut.error, /Client Error: Transport error/);
  assert.equal(timedOut.error.includes("timeout-signing-secret"), false);
  await wait(100);
  const recovered = await settle(projectA, "hook-timeout", "users.timeout-user.create", (row) => row?.status === "delivered");
  assert.equal(recovered.status, "delivered");
  assert.equal(recovered.attempts, 2);
  passed("timeout_is_transport_failure_then_recovers");

  // ── Redirects are failures and never forwarded ──────────────────────────
  // The receiver returns a real Response so the Location header is preserved;
  // the worker must not follow it.
  receiver.set("/redirect", () => new Response("moved", {
    status: 302,
    headers: { location: "http://request-catcher-webhook:5000/redirect-target" },
  }));
  await createWebhook(projectA, "hook-redirect", ["users.redirect-user.create"], "/redirect", "redirect-secret");
  await emit(projectA, "users.redirect-user.create", { $id: "redirect-user" });
  const redirected = await settle(projectA, "hook-redirect", "users.redirect-user.create", (row) => row?.attempts >= 1);
  assert.equal(redirected.status, "pending");
  assert.equal(redirected.response_status, 302);
  assert.match(redirected.error, /Status code: 302/);
  assert.equal(requestsFor("/redirect-target").length, 0, "the delivery followed a redirect");
  await api(projectA, "PATCH", "/hook-redirect", {
    name: "hook-redirect",
    events: ["users.redirect-user.create"],
    url: "http://request-catcher-webhook:5000/redirect",
    enabled: false,
    tls: false,
  }, 200);
  passed("redirect_not_followed");

  // ── Creation rejects private destinations; delivery rechecks ────────────
  for (const url of [
    "http://127.0.0.1:5000/hook",
    "http://localhost:5000/hook",
    "http://[::1]:5000/hook",
    "ftp://appwrite.io/hook",
  ]) {
    const rejected = await api(projectA, "POST", "", {
      webhookId: "invalid-" + Math.random().toString(16).slice(2),
      name: "Invalid",
      events: ["users.*.create"],
      url,
    }, 400);
    assert.equal(rejected.type, "general_argument_invalid", url);
  }
  const sequence = (await get(
    "SELECT coalesce(max(sequence),0)+1 AS next FROM platform_webhooks WHERE project_id=?",
    projectA,
  )).next;
  await stmt(
    "INSERT INTO platform_webhooks"
      + "(project_id,id,sequence,name,description,url,events,enabled,tls,http_user,http_pass,secret,logs,attempts,"
      + "created_at,created_at_ms,updated_at,revision) VALUES (?,?,?,'private','',?,?,1,1,'','','sealed','',0,?,?,?,0)",
    projectA, "hook-private", sequence, "http://127.0.0.1:5000/private", '["users.private-user.create"]',
    stamp, Date.now(), stamp,
  ).run();
  await emit(projectA, "users.private-user.create", { $id: "private-user" });
  const privateDelivery = await settle(
    projectA, "hook-private", "users.private-user.create", (row) => row?.attempts >= 1,
  );
  assert.equal(privateDelivery.status, "pending");
  assert.match(privateDelivery.error, /Destination host is not a public webhook endpoint/);
  assert.equal(receiver.requests.some((request) => request.url.includes("/private")), false);
  await stmt("UPDATE platform_webhooks SET enabled=0 WHERE project_id=? AND id='hook-private'", projectA).run();
  passed("private_destination_recheck");

  // ── Disabled webhooks: no fan-out, and queued rows are skipped ──────────
  receiver.set("/disabled", { status: 200 });
  receiver.set("/disabled-race", { status: 200 });
  await createWebhook(projectA, "hook-disabled", ["users.disabled-user.create"], "/disabled", "disabled-secret", {
    enabled: false,
  });
  await emit(projectA, "users.disabled-user.create", { $id: "disabled-user" });
  await scheduled();
  assert.equal((await get(
    "SELECT count(*) AS total FROM platform_webhook_deliveries WHERE project_id=? AND webhook_id='hook-disabled'",
    projectA,
  )).total, 0);
  assert.equal(receiver.attempts("/disabled"), 0);
  await api(projectA, "PATCH", "/hook-disabled", {
    name: "hook-disabled",
    events: ["users.disabled-user.create"],
    url: "http://request-catcher-webhook:5000/disabled",
    enabled: true,
    tls: false,
  }, 200);
  await emit(projectA, "users.disabled-user.create", { $id: "disabled-user-2" });
  const enabledAgain = await settle(
    projectA, "hook-disabled", "users.disabled-user.create", (row) => row?.status === "delivered",
  );
  assert.equal(enabledAgain.status, "delivered");
  assert.equal(receiver.attempts("/disabled"), 1);

  await createWebhook(projectA, "hook-race", ["users.race-user.create"], "/disabled-race", "race-secret");
  await emit(projectA, "users.race-user.create", { $id: "race-user" });
  await api(projectA, "PATCH", "/hook-race", {
    name: "hook-race",
    events: ["users.race-user.create"],
    url: "http://request-catcher-webhook:5000/disabled-race",
    enabled: false,
    tls: false,
  }, 200);
  const skipped = await settle(projectA, "hook-race", "users.race-user.create", (row) => row?.status === "skipped");
  assert.equal(skipped.status, "skipped");
  assert.match(skipped.error, /disabled/);
  assert.equal(receiver.attempts("/disabled-race"), 0);
  passed("disabled_webhook_is_not_delivered");

  // ── Project isolation and the project-scoped alias scope ────────────────
  receiver.set("/neighbour", { status: 200 });
  await createWebhook(projectB, "hook-user", ["users.*.create"], "/neighbour", "neighbour-secret", {
    name: "Neighbour",
  });
  const aBefore = receiver.requests.length;
  await emit(projectB, "users.neighbour-user.create", { $id: "neighbour-user" });
  await settle(projectB, "hook-user", "users.neighbour-user.create", (row) => row?.status === "delivered");
  assert.equal(receiver.attempts("/neighbour"), 1);
  assert.equal(
    receiver.requests.slice(aBefore).some((request) => request.headers["x-appwrite-webhook-project-id"] === projectA),
    false,
    "a project B event reached a project A webhook",
  );
  assert.equal((await get(
    "SELECT count(*) AS total FROM platform_webhook_deliveries WHERE project_id=? AND event='users.neighbour-user.create'",
    projectA,
  )).total, 0);
  assert.equal((await api(projectB, "GET", "/hook-user", undefined, 200)).name, "Neighbour");
  assert.equal((await api(projectA, "GET", "/hook-user", undefined, 200)).name, "User deliveries");
  assert.equal((await dispatch(
    projectA, "GET", "/v1/projects/" + projectB + "/webhooks", { status: 404 },
  )).body.type, "project_not_found");
  assert.equal((await dispatch(
    projectA, "GET", "/v1/projects/" + projectA + "/webhooks", { status: 200 },
  )).body.webhooks.length > 0, true);
  // The project-scoped alias is the Console API shape: it is gated by the
  // project scope, so a `project.read` key may list the project's webhooks; the
  // canonical route below still requires `webhooks.read`.
  const aliasRead = await dispatch(
    projectA, "GET", "/v1/projects/" + projectA + "/webhooks", { status: 200, key: projectReadKey },
  );
  assert.ok(aliasRead.body.total > 0, "the project alias lists with project.read");
  assert.equal((await dispatch(
    projectA, "GET", "/v1/webhooks", { status: 401, key: projectReadKey },
  )).body.type, "general_unauthorized_scope");
  passed("project_isolation_and_alias_scope");

  // The same id in two projects must never share a delivery ledger row.
  assert.equal(await get(
    "SELECT count(*) AS total FROM platform_webhook_deliveries WHERE project_id=? AND webhook_id='hook-user'",
    projectA,
  ).then((row) => row.total > 0), true);
  assert.equal((await get(
    "SELECT secret FROM platform_webhooks WHERE project_id=? AND id='hook-user'",
    projectA,
  )).secret === (await get(
    "SELECT secret FROM platform_webhooks WHERE project_id=? AND id='hook-user'",
    projectB,
  )).secret, false);
  passed("same_id_project_scoped_secrets");
} catch (error) {
  console.error("webhooks-delivery-proof failed:", error);
  throw error;
} finally {
  await runtime.dispose().catch(() => {});
}

console.log("webhooks-delivery-proof:", scenarioResults.length, "scenarios passed");
for (const scenario of scenarioResults) {
  console.log(JSON.stringify(scenario));
}
await wait(10);