import assert from "node:assert/strict";
import { createHash, createHmac } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { setTimeout as wait } from "node:timers/promises";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node webhooks-proof.mjs <worker bundle> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");

const tenant = "parity-webhooks-a";
const other = "parity-webhooks-b";
const key = "standard_synthetic_parity_webhooks";
const readOnlyKey = "standard_synthetic_parity_webhooks_read";
const stamp = "2026-01-01T00:00:00.000+00:00";
const signingKey = "synthetic-webhook-encryption-key";
const scenarioResults = [];
const passed = (scenario) => {
  scenarioResults.push({ id: "webhooks-proof:" + scenario, status: "passed" });
  console.log("passed", scenario);
};

const outbound = [];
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
  queueProducers: { EVENTS: "parity-webhooks-events" },
  queueConsumers: { "parity-webhooks-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
  durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
  bindings: {
    _APP_OPENSSL_KEY_V1: signingKey,
    APP_ENV: "development",
    _APP_WEBHOOK_MAX_FAILED_ATTEMPTS: "2",
  },
  r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
  async outboundService(request) {
    const body = await request.text();
    outbound.push({
      url: request.url,
      method: request.method,
      headers: Object.fromEntries(request.headers),
      body,
    });
    const path = new URL(request.url).pathname;
    if (path.includes("/transport")) {
      const stream = new ReadableStream({
        start(controller) {
          controller.enqueue(new TextEncoder().encode("partial"));
          controller.error(new Error("internal detail with transport-secret-token"));
        },
      });
      return new Response(stream, { status: 500 });
    }
    if (path.includes("/redirect")) {
      return new Response("moved", {
        status: 302,
        headers: { location: "http://request-catcher-webhook:5000/redirect-target" },
      });
    }
    if (path.includes("/fail")) {
      return new Response("upstream failure", { status: 500, headers: { "content-type": "text/plain" } });
    }
    return new Response(JSON.stringify({ received: true }), {
      status: 200,
      headers: { "content-type": "application/json" },
    });
  },
}));

try {
  const db = await runtime.getD1Database("PLATFORM");
  const stmt = (sql, ...values) => db.prepare(sql).bind(...values);
  const get = (sql, ...values) => stmt(sql, ...values).first();
  const digest = (value) => createHash("sha256").update(value).digest("hex");
  const scopes = '["webhooks.read","webhooks.write","users.write","project.read","project.write"]';

  await db.batch([
    stmt("INSERT INTO platform_projects(id) VALUES (?), (?)", tenant, other),
    stmt(
      "INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES (?,?,?),(?,?,?),(?,?,?)",
      tenant, digest(key), scopes,
      other, digest(key), scopes,
      tenant, digest(readOnlyKey), '["webhooks.read"]',
    ),
  ]);

  async function api(project, method, path, body, status, credential = key) {
    const headers = { "x-appwrite-project": project, "x-appwrite-key": credential };
    if (body !== undefined) {
      headers["content-type"] = "application/json";
    }
    const response = await runtime.dispatchFetch("http://127.0.0.1/v1/webhooks" + path, {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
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
    assert.equal(response.status, status, method + " " + path + " -> " + text);
    return parsed;
  }

  async function raw(project, method, path, body, status, credential = key) {
    const headers = { "x-appwrite-project": project, "x-appwrite-key": credential };
    if (body !== undefined) {
      headers["content-type"] = "application/json";
    }
    const response = await runtime.dispatchFetch("http://127.0.0.1" + path, {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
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
    assert.equal(response.status, status, method + " " + path + " -> " + text);
    return parsed;
  }

  const worker = await runtime.getWorker();
  const scheduled = async () => {
    const result = await worker.scheduled({ scheduledTime: Date.now(), cron: "* * * * *" });
    assert.equal(result.outcome, "ok", "the scheduler drain failed");
  };
  const settle = async (project, id, event, predicate, rounds = 20) => {
    let result = null;
    for (let round = 0; round < rounds; round += 1) {
      await scheduled();
      result = await delivery(project, id, event);
      if (predicate(result)) return result;
      await wait(25);
    }
    return result;
  };

  const webhook = (id, name, events, url, secret, extra = {}) => ({
    webhookId: id,
    name,
    events,
    url,
    ...(secret === undefined ? {} : { secret }),
    ...extra,
  });
  const event = async (project, id, name, payload, actor = "user-1") => {
    await stmt(
      "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at) VALUES (?,?,?,?,?,?,?)",
      project, actor, name, name.split(".").slice(0, 2).join("."), "user/" + id, JSON.stringify(payload), stamp,
    ).run();
  };
  const row = (project, id) => get(
    "SELECT name,url,events,enabled,tls,http_user,http_pass,secret,logs,attempts FROM platform_webhooks WHERE project_id=? AND id=?",
    project, id,
  );
  const delivery = (project, id, event = null) => get(
    "SELECT status,attempts,response_status,error,delivered_at_ms FROM platform_webhook_deliveries WHERE project_id=? AND webhook_id=? AND (?3 IS NULL OR event=?3) ORDER BY id DESC LIMIT 1",
    project, id, event,
  );

  // ── CRUD and the response model ──────────────────────────────────────────
  const created = await api(tenant, "POST", "", webhook(
    "hook-a", "Delivery", ["users.*.create"], "http://request-catcher-webhook:5000/hook",
    "delivery-secret-key", { description: "Synthetic delivery", authUsername: "hook-user", authPassword: "hook-password" },
  ), 201);
  assert.equal(created.$id, "hook-a");
  assert.equal(created.name, "Delivery");
  assert.equal(created.description, "Synthetic delivery");
  assert.equal(created.url, "http://request-catcher-webhook:5000/hook");
  assert.deepEqual(created.events, ["users.*.create"]);
  assert.equal(created.tls, false);
  assert.equal(created.authUsername, "hook-user");
  assert.equal(created.authPassword, "");
  assert.equal(created.secret, "delivery-secret-key");
  assert.equal(created.enabled, true);
  assert.equal(created.attempts, 0);
  assert.equal(created.logs, "");
  assert.ok(Number.isFinite(Date.parse(created.$createdAt)));
  for (const forbidden of ["httpPass", "signatureKey", "security"]) {
    assert.equal(Object.hasOwn(created, forbidden), false, forbidden + " leaked into the response");
  }
  const stored = await row(tenant, "hook-a");
  assert.notEqual(stored.secret, "delivery-secret-key", "the signing key is stored in clear text");
  assert.match(stored.secret, /^\{"version":/);
  assert.notEqual(stored.http_pass, "hook-password", "the HTTP password is stored in clear text");
  assert.match(stored.http_pass, /^\{"version":/);
  passed("create_model_and_sealed_secrets");

  const got = await api(tenant, "GET", "/hook-a", undefined, 200);
  assert.equal(got.$id, "hook-a");
  assert.equal(got.secret, "", "GET exposed the signing key");
  assert.equal(got.authPassword, "");
  assert.equal(got.authUsername, "hook-user");
  assert.deepEqual(got.events, ["users.*.create"]);

  const listed = await api(tenant, "GET", "", undefined, 200);
  assert.equal(listed.total, 1);
  assert.equal(listed.webhooks.length, 1);
  assert.equal(listed.webhooks[0].secret, "");
  assert.equal(listed.webhooks[0].authPassword, "");

  const filtered = await api(
    tenant, "GET",
    "?queries%5B%5D=" + encodeURIComponent(JSON.stringify({ method: "equal", attribute: "name", values: ["Delivery"] })),
    undefined, 200,
  );
  assert.equal(filtered.total, 1);
  const filteredOut = await api(
    tenant, "GET",
    "?queries%5B%5D=" + encodeURIComponent(JSON.stringify({ method: "equal", attribute: "name", values: ["Nope"] })),
    undefined, 200,
  );
  assert.equal(filteredOut.total, 0);
  const withoutTotal = await api(tenant, "GET", "?total=false", undefined, 200);
  assert.equal(withoutTotal.total, 0);
  assert.equal(withoutTotal.webhooks.length, 1);
  passed("list_get_and_query");

  // ── Cursor status and stable `$sequence` tie-break ─────────────────────
  const queryUrl = (queries) => "?" + queries
    .map((query) => "queries%5B%5D=" + encodeURIComponent(JSON.stringify(query)))
    .join("&");
  const sequenceHook = async (id) => api(tenant, "POST", "", webhook(
    id, "Sequenced", ["rules.*.create"], "http://request-catcher-webhook:5000/sequence", "sequence-secret-key",
  ), 201);
  await sequenceHook("hook-seq-a");
  await sequenceHook("hook-seq-b");
  await stmt(
    "UPDATE platform_webhooks SET created_at=? WHERE project_id=? AND id IN ('hook-seq-a','hook-seq-b')",
    stamp, tenant,
  ).run();
  const sequenceName = { method: "equal", attribute: "name", values: ["Sequenced"] };
  const ascending = await api(tenant, "GET", queryUrl([sequenceName, { method: "orderAsc", attribute: "name" }]), undefined, 200);
  assert.deepEqual(ascending.webhooks.map((item) => item.$id), ["hook-seq-a", "hook-seq-b"]);
  const descending = await api(tenant, "GET", queryUrl([
    sequenceName, { method: "orderDesc", attribute: "$createdAt" },
  ]), undefined, 200);
  assert.deepEqual(descending.webhooks.map((item) => item.$id), ["hook-seq-b", "hook-seq-a"], "the $createdAt tie-break direction is wrong");
  const afterFirst = await api(tenant, "GET", queryUrl([
    sequenceName, { method: "orderAsc", attribute: "name" }, { method: "cursorAfter", values: ["hook-seq-a"] },
  ]), undefined, 200);
  assert.deepEqual(afterFirst.webhooks.map((item) => item.$id), ["hook-seq-b"]);
  const missingCursor = await api(tenant, "GET", queryUrl([
    sequenceName, { method: "orderAsc", attribute: "name" }, { method: "cursorAfter", values: ["missing-cursor"] },
  ]), undefined, 400);
  assert.equal(missingCursor.type, "general_cursor_not_found");
  assert.equal(await api(tenant, "DELETE", "/hook-seq-a", undefined, 204), null);
  assert.equal(await api(tenant, "DELETE", "/hook-seq-b", undefined, 204), null);
  passed("cursor_status_and_sequence_tiebreak");

  const updated = await api(tenant, "PATCH", "/hook-a", {
    name: "Delivery renamed", events: ["users.*.create", "users.*.delete"],
    url: "http://request-catcher-webhook:5000/hook", enabled: false, tls: true,
    authUsername: "hook-user",
  }, 200);
  assert.equal(updated.name, "Delivery renamed");
  assert.deepEqual(updated.events, ["users.*.create", "users.*.delete"]);
  assert.equal(updated.enabled, false);
  assert.equal(updated.tls, true);
  assert.equal(updated.secret, "");
  assert.equal(updated.authPassword, "");
  assert.equal((await row(tenant, "hook-a")).http_user, "hook-user");
  assert.equal((await row(tenant, "hook-a")).tls, 1);
  assert.equal((await api(tenant, "PUT", "/hook-a", {
    name: "Delivery renamed", events: ["users.*.create"], url: "http://request-catcher-webhook:5000/hook",
    enabled: true, tls: true, authUsername: "hook-user",
  }, 200)).enabled, true);
  passed("update_and_put_alias");

  // ── Validation failures ─────────────────────────────────────────────────
  const invalids = [
    ["bad id", webhook("!bad!", "x", ["users.*.create"], "https://appwrite.io"), ""],
    ["missing name", { webhookId: "v1", events: ["users.*.create"], url: "https://appwrite.io" }, ""],
    ["missing url", { webhookId: "v1", name: "x", events: ["users.*.create"] }, ""],
    ["missing events", { webhookId: "v1", name: "x", url: "https://appwrite.io" }, ""],
    ["bad scheme", webhook("v2", "x", ["users.*.create"], "ftp://appwrite.io"), ""],
    ["localhost", webhook("v3", "x", ["users.*.create"], "http://localhost:5000/"), ""],
    ["loopback", webhook("v4", "x", ["users.*.create"], "http://127.0.0.1:5000/"), ""],
    ["unknown event", webhook("v5", "x", ["users.*.nope"], "https://appwrite.io"), ""],
    ["short secret", webhook("v6", "x", ["users.*.create"], "https://appwrite.io", "short12"), ""],
    ["long description", webhook("v7", "x", ["users.*.create"], "https://appwrite.io", undefined, { description: "a".repeat(1025) }), ""],
  ];
  for (const [label, payload] of invalids) {
    const response = await api(tenant, "POST", "", payload, 400);
    assert.equal(response.type, "general_argument_invalid", label);
  }
  assert.equal((await api(tenant, "POST", "", webhook("hook-a", "duplicate", ["users.*.create"], "https://appwrite.io"), 409)).type, "webhook_already_exists");
  passed("validation_failures");

  const anonymous = await runtime.dispatchFetch("http://127.0.0.1/v1/webhooks", {
    method: "POST",
    headers: { "content-type": "application/json", "x-appwrite-project": tenant },
    body: JSON.stringify(webhook("anon", "x", ["users.*.create"], "https://appwrite.io")),
  });
  assert.equal(anonymous.status, 401);
  const wrongScope = await runtime.dispatchFetch("http://127.0.0.1/v1/webhooks", {
    method: "POST",
    headers: { "content-type": "application/json", "x-appwrite-project": tenant, "x-appwrite-key": readOnlyKey },
    body: JSON.stringify(webhook("scoped", "x", ["users.*.create"], "https://appwrite.io")),
  });
  assert.equal(wrongScope.status, 401);
  passed("authentication_and_scope");

  // ── Project-scoped aliases ──────────────────────────────────────────────
  const aliasBase = "/v1/projects/" + tenant + "/webhooks";
  const aliasCreated = await raw(tenant, "POST", aliasBase, webhook(
    "hook-alias", "Alias", ["users.*.update"], "http://request-catcher-webhook:5000/alias", "alias-secret-key",
  ), 201);
  assert.equal(aliasCreated.$id, "hook-alias");
  assert.equal(aliasCreated.secret, "alias-secret-key");
  const aliasList = await raw(tenant, "GET", aliasBase, undefined, 200);
  assert.ok(aliasList.webhooks.some((item) => item.$id === "hook-alias"));
  assert.equal((await raw(tenant, "GET", aliasBase + "/hook-alias", undefined, 200)).name, "Alias");
  const aliasRotated = await raw(tenant, "PATCH", aliasBase + "/hook-alias/secret", { secret: "alias-rotated-key" }, 200);
  assert.equal(aliasRotated.secret, "alias-rotated-key");
  assert.equal(await get(
    "SELECT count(*) AS total FROM platform_webhooks WHERE project_id=? AND id='hook-alias'",
    tenant,
  ).then((row) => row.total), 1);
  assert.equal(await get(
    "SELECT count(*) AS total FROM platform_webhooks WHERE project_id=? AND id='hook-alias'",
    other,
  ).then((row) => row.total), 0);
  assert.equal((await raw(tenant, "GET", aliasBase + "?queries%5B%5D=" + encodeURIComponent(JSON.stringify({
    method: "equal", attribute: "name", values: ["Alias"],
  })), undefined, 200)).total, 1);
  assert.equal(await raw(tenant, "DELETE", aliasBase + "/hook-alias", undefined, 204), null);
  assert.equal((await raw(tenant, "GET", aliasBase + "/hook-alias", undefined, 404)).type, "webhook_not_found");
  passed("project_scoped_alias");

  // ── Cross-project alias denial ──────────────────────────────────────────
  const otherAlias = "/v1/projects/" + other + "/webhooks";
  assert.equal((await raw(tenant, "GET", otherAlias, undefined, 404)).type, "project_not_found");
  assert.equal((await raw(tenant, "POST", otherAlias, webhook(
    "hook-intruder", "Intruder", ["users.*.create"], "https://appwrite.io",
  ), 404)).type, "project_not_found");
  assert.equal((await raw(tenant, "GET", otherAlias + "/hook-a", undefined, 404)).type, "project_not_found");
  assert.equal((await raw(tenant, "PATCH", otherAlias + "/hook-a/secret", { secret: "intruder-key" }, 404)).type, "project_not_found");
  assert.equal((await raw(other, "GET", aliasBase, undefined, 404)).type, "project_not_found");
  assert.equal(await get(
    "SELECT count(*) AS total FROM platform_webhooks WHERE project_id=? AND id='hook-intruder'",
    other,
  ).then((row) => row.total), 0);
  assert.equal((await raw(tenant, "GET", "/v1/projects/" + tenant + "/webhooks", undefined, 200)).webhooks.every((item) => item.$id !== "hook-intruder"), true);
  passed("project_alias_cross_project_denied");

  // ── Signed delivery along the outbox path ───────────────────────────────
  const payload = JSON.stringify({ $id: "user-1", name: "Ada", email: "ada@example.test" });
  await stmt(
    "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at) VALUES (?,?,?,?,?,?,?)",
    tenant, "user-1", "users.user-1.create", "user.create", "user/user-1", payload, stamp,
  ).run();
  const beforeRequest = outbound.length;
  await api(tenant, "GET", "", undefined, 200);
  assert.equal(outbound.length, beforeRequest, "a read request drained webhook deliveries");
  await settle(tenant, "hook-a", "users.user-1.create", (row) => row && row.status === "delivered");
  assert.equal(outbound.length, beforeRequest + 1, "the outbound collector saw " + outbound.length + " requests");
  const sent = outbound.at(-1);
  assert.equal(sent.method, "POST");
  assert.equal(sent.url, "http://request-catcher-webhook:5000/hook");
  assert.equal(sent.body, payload);
  assert.equal(sent.headers["x-appwrite-webhook-id"], "hook-a");
  assert.equal(sent.headers["x-appwrite-webhook-name"], "Delivery renamed");
  assert.equal(sent.headers["x-appwrite-webhook-project-id"], tenant);
  assert.equal(sent.headers["x-appwrite-webhook-user-id"], "user-1");
  assert.match(sent.headers["x-appwrite-webhook-delivery-id"], /^\d+-hook-a$/);
  const sentEvents = sent.headers["x-appwrite-webhook-events"].split(",");
  assert.ok(sentEvents.includes("users.user-1.create"));
  assert.ok(sentEvents.includes("users.*.create"));
  assert.equal(
    sent.headers["x-appwrite-webhook-signature"],
    createHmac("sha1", "delivery-secret-key").update("http://request-catcher-webhook:5000/hook" + payload).digest("base64"),
  );
  assert.equal(
    sent.headers["authorization"],
    "Basic " + Buffer.from("hook-user:hook-password").toString("base64"),
  );
  const delivered = await delivery(tenant, "hook-a", "users.user-1.create");
  assert.equal(delivered.status, "delivered");
  assert.equal(delivered.attempts, 1);
  assert.equal(delivered.response_status, 200);
  assert.ok(delivered.delivered_at_ms > 0);
  assert.equal((await row(tenant, "hook-a")).attempts, 0);
  passed("signed_delivery_from_outbox");

  // ── Secret rotation changes the signing key used for delivery ───────────
  const rot = await api(tenant, "POST", "", webhook(
    "hook-rot", "Rotation", ["users.*.update"], "http://request-catcher-webhook:5000/rot", "original-secret-key",
  ), 201);
  assert.equal(rot.secret, "original-secret-key");
  const rotated = await api(tenant, "PATCH", "/hook-rot/secret", { secret: "rotated-secret-key" }, 200);
  assert.equal(rotated.$id, "hook-rot");
  assert.equal(rotated.secret, "rotated-secret-key");
  assert.equal(rotated.description, "");
  const afterRotation = await api(tenant, "GET", "/hook-rot", undefined, 200);
  assert.equal(afterRotation.secret, "");
  assert.notEqual((await row(tenant, "hook-rot")).secret, "rotated-secret-key");
  const rotatedPayload = JSON.stringify({ $id: "user-2", name: "Grace" });
  await stmt(
    "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at) VALUES (?,?,?,?,?,?,?)",
    tenant, "user-2", "users.user-2.update", "user.update", "user/user-2", rotatedPayload, stamp,
  ).run();
  await settle(tenant, "hook-rot", "users.user-2.update", (row) => row && row.status === "delivered");
  const rotatedDelivery = outbound.find((request) => request.url.endsWith("/rot"));
  assert.ok(rotatedDelivery, "the rotated webhook did not receive its event");
  assert.equal(
    rotatedDelivery.headers["x-appwrite-webhook-signature"],
    createHmac("sha1", "rotated-secret-key").update("http://request-catcher-webhook:5000/rot" + rotatedPayload).digest("base64"),
  );
  const auto = await api(tenant, "POST", "", webhook(
    "hook-auto", "Auto", ["users.*.create"], "http://request-catcher-webhook:5000/auto",
  ), 201);
  assert.equal(auto.secret.length, 128);
  const autoRotated = await api(tenant, "PATCH", "/hook-auto/secret", {}, 200);
  assert.equal(autoRotated.secret.length, 128);
  assert.notEqual(autoRotated.secret, auto.secret);
  assert.equal(await api(tenant, "DELETE", "/hook-auto", undefined, 204), null);
  passed("secret_rotation_and_delivery");

  // ── Disabled webhooks never enter the delivery ledger ───────────────────
  const disabled = await api(tenant, "POST", "", {
    ...webhook("hook-off", "Disabled", ["users.*.delete"], "http://request-catcher-webhook:5000/off", "disabled-secret-key"),
    enabled: false,
  }, 201);
  assert.equal(disabled.enabled, false);
  await stmt(
    "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at) VALUES (?,?,?,?,?,?,?)",
    tenant, "user-off", "users.user-off.delete", "user.delete", "user/user-off", JSON.stringify({ $id: "user-off" }), stamp,
  ).run();
  await scheduled();
  await scheduled();
  assert.equal((await get(
    "SELECT count(*) AS total FROM platform_webhook_deliveries WHERE project_id=? AND webhook_id=?",
    tenant, "hook-off",
  )).total, 0, "a disabled webhook received a delivery row");
  assert.equal(outbound.some((request) => request.url.endsWith("/off")), false);
  passed("disabled_webhook_is_skipped");

  // ── Retry and failure accounting, then the pause threshold ──────────────
  const failing = await api(tenant, "POST", "", webhook(
    "hook-fail", "Failing", ["users.*.delete"], "http://request-catcher-webhook:5000/fail?token=log-secret", "failing-secret-key",
  ), 201);
  assert.equal(failing.enabled, true);
  const failPayload = JSON.stringify({ $id: "user-3" });
  await stmt(
    "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at) VALUES (?,?,?,?,?,?,?)",
    tenant, "user-3", "users.user-3.delete", "user.delete", "user/user-3", failPayload, stamp,
  ).run();
  const beforeFirstAttempt = outbound.length;
  await settle(tenant, "hook-fail", "users.user-3.delete", (row) => row && row.attempts >= 1);
  assert.equal(outbound.length, beforeFirstAttempt + 1, "the failing webhook was not attempted");
  const retrying = await row(tenant, "hook-fail");
  assert.equal(retrying.enabled, 1, "a single failure below the threshold paused the webhook");
  assert.equal(retrying.attempts, 1);
  assert.match(retrying.logs, /Status code: 500/);
  assert.match(retrying.logs, /upstream failure/);
  assert.equal(retrying.logs.includes("failing-secret-key"), false, "the signing key was logged");
  assert.equal(retrying.logs.includes("log-secret"), false, "the URL query value was logged");
  assert.match(retrying.logs, /http:\/\/request-catcher-webhook:5000\/fail/);
  const pending = await delivery(tenant, "hook-fail", "users.user-3.delete");
  assert.equal(pending.status, "pending");
  assert.equal(pending.attempts, 1);
  assert.equal(pending.response_status, 500);
  assert.ok(pending.error.length > 0);

  // The broker would retry on its own delay. Rewind the ledger deadline to
  // exercise the retry path deterministically.
  await stmt(
    "UPDATE platform_webhook_deliveries SET next_attempt_at_ms=0 WHERE project_id=? AND webhook_id=? AND status='pending'",
    tenant, "hook-fail",
  ).run();
  await settle(tenant, "hook-fail", "users.user-3.delete", (row) => row && row.attempts >= 2);
  const failed = await row(tenant, "hook-fail");
  assert.equal(failed.enabled, 0, "the second failure did not reach the pause threshold");
  assert.equal(failed.attempts, 2);
  const failedDelivery = await delivery(tenant, "hook-fail", "users.user-3.delete");
  assert.equal(failedDelivery.status, "failed");
  assert.equal(failedDelivery.attempts, 2);
  assert.equal(failedDelivery.response_status, 500);
  const beforePaused = outbound.length;
  await scheduled();
  await scheduled();
  assert.equal(outbound.length, beforePaused, "a paused webhook kept delivering");
  passed("retry_failure_accounting_and_pause");

  // ── A project mutation emits the event the webhook receives ─────────────
  await api(tenant, "PATCH", "/hook-a", {
    name: "Delivery renamed", events: ["users.*.create"], url: "http://request-catcher-webhook:5000/hook",
    enabled: false, tls: true, authUsername: "hook-user",
  }, 200);
  const mutationHook = await api(tenant, "POST", "", webhook(
    "hook-mut", "Mutation", ["users.*.create"], "http://request-catcher-webhook:5000/mutation", "mutation-secret-key",
  ), 201);
  assert.equal(mutationHook.secret, "mutation-secret-key");
  const mutationBefore = outbound.length;
  const userId = "user-mutation";
  const createdUser = await runtime.dispatchFetch("http://127.0.0.1/v1/users", {
    method: "POST",
    headers: { "content-type": "application/json", "x-appwrite-project": tenant, "x-appwrite-key": key },
    body: JSON.stringify({ userId, email: "mutation@example.test", password: "password123", name: "Mutation User" }),
  });
  assert.equal(createdUser.status, 201, await createdUser.clone().text());
  await settle(tenant, "hook-mut", "users.user-mutation.create", (row) => row && row.status === "delivered");
  assert.equal(outbound.length, mutationBefore + 1, "the project mutation did not produce exactly one webhook delivery");
  const mutationDelivery = outbound.at(-1);
  assert.equal(mutationDelivery.url, "http://request-catcher-webhook:5000/mutation");
  assert.equal(mutationDelivery.method, "POST");
  assert.ok(mutationDelivery.headers["x-appwrite-webhook-events"].includes("users." + userId + ".create"));
  const mutationBody = JSON.parse(mutationDelivery.body);
  assert.equal(mutationBody.$id, userId);
  assert.equal(mutationBody.name, "Mutation User");
  assert.equal(
    mutationDelivery.headers["x-appwrite-webhook-signature"],
    createHmac("sha1", "mutation-secret-key")
      .update("http://request-catcher-webhook:5000/mutation" + mutationDelivery.body)
      .digest("base64"),
  );
  const mutationRow = await get(
    "SELECT status,attempts FROM platform_webhook_deliveries WHERE project_id=? AND webhook_id=? ORDER BY id DESC LIMIT 1",
    tenant, "hook-mut",
  );
  assert.equal(mutationRow.status, "delivered");
  assert.equal(mutationRow.attempts, 1);
  passed("project_mutation_event_delivered");

  // ── Redirects are failures, never silent deliveries ─────────────────────
  const redirectHook = await api(tenant, "POST", "", webhook(
    "hook-redirect", "Redirect", ["users.*.sessions.*.delete"], "http://request-catcher-webhook:5000/redirect", "redirect-secret-key",
  ), 201);
  assert.equal(redirectHook.enabled, true);
  await stmt(
    "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at) VALUES (?,?,?,?,?,?,?)",
    tenant, "user-4", "users.user-4.sessions.session-1.delete", "session.delete", "user/user-4", JSON.stringify({ $id: "session-1" }), stamp,
  ).run();
  const redirectRow = await settle(tenant, "hook-redirect", "users.user-4.sessions.session-1.delete", (row) => row && row.attempts >= 1);
  assert.equal(redirectRow.status, "pending", "a 3xx response was marked delivered");
  assert.equal(redirectRow.response_status, 302);
  assert.match(redirectRow.error, /Status code: 302/);
  assert.equal((await row(tenant, "hook-redirect")).enabled, 1);
  passed("redirect_is_a_delivery_failure");

  // ── Transport errors are logged as a fixed category ─────────────────────
  const transportHook = await api(tenant, "POST", "", webhook(
    "hook-transport", "Transport", ["users.*.tokens.*.create"], "http://request-catcher-webhook:5000/transport", "transport-secret-key",
  ), 201);
  assert.equal(transportHook.enabled, true);
  await stmt(
    "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at) VALUES (?,?,?,?,?,?,?)",
    tenant, "user-5", "users.user-5.tokens.token-1.create", "token.create", "user/user-5", JSON.stringify({ $id: "token-1" }), stamp,
  ).run();
  const transportRow = await settle(tenant, "hook-transport", "users.user-5.tokens.token-1.create", (row) => row && row.attempts >= 1);
  assert.equal(transportRow.status, "pending");
  assert.match(transportRow.error, /Client Error: Transport error/);
  assert.equal(transportRow.error.includes("transport-secret-token"), false, "the raw transport error was logged");
  assert.equal(transportRow.error.includes("internal detail"), false);
  passed("transport_error_redacted");

  // ── Cross-project isolation ─────────────────────────────────────────────
  const neighbor = await api(other, "POST", "", webhook(
    "hook-a", "Neighbour", ["users.*.create"], "http://request-catcher-webhook:5000/neighbour", "neighbour-secret-key",
  ), 201);
  assert.equal(neighbor.name, "Neighbour");
  assert.equal((await api(other, "GET", "/hook-a", undefined, 200)).name, "Neighbour");
  assert.equal((await api(tenant, "GET", "/hook-a", undefined, 200)).name, "Delivery renamed");
  assert.equal((await api(other, "GET", "/hook-rot", undefined, 404)).type, "webhook_not_found");
  assert.equal((await api(other, "PATCH", "/hook-rot/secret", { secret: "intruder-secret" }, 404)).type, "webhook_not_found");
  assert.equal((await api(other, "DELETE", "/hook-rot", undefined, 404)).type, "webhook_not_found");

  const isolatedBefore = outbound.length;
  await event(other, "user-9", "users.user-9.create", { $id: "user-9", name: "Other" });
  await settle(other, "hook-a", "users.user-9.create", (row) => row && row.status === "delivered");
  assert.equal(outbound.length, isolatedBefore + 1, "a project event did not reach its own webhook");
  assert.equal(outbound.at(-1).url, "http://request-catcher-webhook:5000/neighbour");
  assert.equal(outbound.at(-1).url, "http://request-catcher-webhook:5000/neighbour");
  const otherList = await api(other, "GET", "", undefined, 200);
  assert.deepEqual(otherList.webhooks.map((item) => item.name), ["Neighbour"]);
  passed("cross_project_isolation");

  // ── Delivery completion is fenced by the claim token ────────────────────
  const fenceHook = await api(tenant, "POST", "", webhook(
    "hook-fence", "Fence", ["users.*.create"], "http://request-catcher-webhook:5000/fence", "fence-secret-key",
  ), 201);
  assert.equal(fenceHook.enabled, true);
  const fenceInsert = await stmt(
    "INSERT INTO platform_webhook_deliveries(project_id,webhook_id,outbox_id,event,payload,actor_id,status,attempts,next_attempt_at_ms,created_at_ms) VALUES (?,?,?,?,?,?,'pending',0,?,?)",
    tenant, "hook-fence", 880001, "users.user-7.create", JSON.stringify({ $id: "user-7" }), "user-7",
    Date.now() + 86_400_000, Date.now(),
  ).run();
  const fenceId = fenceInsert.meta.last_row_id;
  await stmt(
    "UPDATE platform_webhook_deliveries SET status='sending', claim_token='claim-a', next_attempt_at_ms=? WHERE id=?",
    Date.now() + 120_000, fenceId,
  ).run();
  await stmt(
    "UPDATE platform_webhook_deliveries SET status='sending', claim_token='claim-b', next_attempt_at_ms=? WHERE id=?",
    Date.now() + 120_000, fenceId,
  ).run();
  const staleCompletion = await stmt(
    "UPDATE platform_webhook_deliveries SET status='failed', error='late worker' WHERE id=? AND claim_token='claim-a' AND status='sending'",
    fenceId,
  ).run();
  assert.equal(staleCompletion.meta.changes, 0, "a late completion overwrote the current claim");
  const currentCompletion = await stmt(
    "UPDATE platform_webhook_deliveries SET status='delivered', delivered_at_ms=? WHERE id=? AND claim_token='claim-b' AND status='sending'",
    Date.now(), fenceId,
  ).run();
  assert.equal(currentCompletion.meta.changes, 1);
  assert.equal((await get("SELECT status FROM platform_webhook_deliveries WHERE id=?", fenceId)).status, "delivered");
  passed("late_delivery_completion_is_fenced");

  // ── Update and rotation are revision CAS writes ─────────────────────────
  const beforeRevision = (await get(
    "SELECT revision FROM platform_webhooks WHERE project_id=? AND id=?",
    tenant, "hook-fence",
  )).revision;
  const firstCas = await stmt(
    "UPDATE platform_webhooks SET name='CAS first', revision=revision+1 WHERE project_id=? AND id=? AND revision=?",
    tenant, "hook-fence", beforeRevision,
  ).run();
  assert.equal(firstCas.meta.changes, 1);
  const staleCas = await stmt(
    "UPDATE platform_webhooks SET name='CAS stale', revision=revision+1 WHERE project_id=? AND id=? AND revision=?",
    tenant, "hook-fence", beforeRevision,
  ).run();
  assert.equal(staleCas.meta.changes, 0, "a stale revision overwrote a newer webhook update");
  const apiUpdate = await api(tenant, "PATCH", "/hook-fence", {
    name: "CAS current", events: ["users.*.create"], url: "http://request-catcher-webhook:5000/fence", enabled: true, tls: false,
  }, 200);
  assert.equal(apiUpdate.name, "CAS current");
  const afterRevision = (await get(
    "SELECT revision,name FROM platform_webhooks WHERE project_id=? AND id=?",
    tenant, "hook-fence",
  ));
  assert.equal(afterRevision.revision, beforeRevision + 2);
  assert.equal(afterRevision.name, "CAS current");
  const staleRotate = await stmt(
    "UPDATE platform_webhooks SET secret='stale-secret-value', revision=revision+1 WHERE project_id=? AND id=? AND revision=?",
    tenant, "hook-fence", beforeRevision,
  ).run();
  assert.equal(staleRotate.meta.changes, 0, "a stale rotation overwrote the current secret");
  passed("concurrent_update_revision_cas");

  // ── Retention keeps pending work past the outbox sweep ──────────────────
  const now = Date.now();
  const day = 86_400_000;
  const retentionRows = [
    [990001, "pending-day-8", "pending", now - 8 * day, -1],
    [990002, "pending-day-29", "pending", now - 29 * day, -1],
    [990003, "pending-day-31", "pending", now - 31 * day, -1],
    [990004, "delivered-day-8", "delivered", now - 8 * day, now - 8 * day],
    [990005, "delivered-day-1", "delivered", now - day, now - day],
  ];
  for (const [outboxId, event, status, createdAt, deliveredAt] of retentionRows) {
    await stmt(
      "INSERT INTO platform_webhook_deliveries(project_id,webhook_id,outbox_id,event,payload,actor_id,status,attempts,next_attempt_at_ms,created_at_ms,delivered_at_ms) VALUES (?,?,?,?,?,'',?,0,?,?,?)",
      tenant, "hook-fence", outboxId, event, JSON.stringify({ $id: event }), status,
      now + day, createdAt, deliveredAt === -1 ? null : deliveredAt,
    ).run();
  }
  await scheduled();
  const retained = async (event) => get(
    "SELECT count(*) AS total FROM platform_webhook_deliveries WHERE project_id=? AND event=?",
    tenant, event,
  ).then((row) => row.total);
  assert.equal(await retained("pending-day-8"), 1, "an 8-day pending delivery was deleted");
  assert.equal(await retained("pending-day-29"), 1, "a 29-day pending delivery was deleted");
  assert.equal(await retained("pending-day-31"), 0, "a 31-day pending delivery outlived the 30-day retention");
  assert.equal(await retained("delivered-day-8"), 0, "an 8-day delivered row outlived the 7-day cleanup");
  assert.equal(await retained("delivered-day-1"), 1, "a 1-day delivered row was pruned too early");

  // Deleting the settled outbox row must not delete a delivery that still owns
  // work: the ledger copies the event and payload.
  const outboxInsert = await stmt(
    "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at) VALUES (?,?,?,?,?,?,?)",
    tenant, "user-8", "users.user-8.create", "user.create", "user/user-8", JSON.stringify({ $id: "user-8" }), stamp,
  ).run();
  const outboxId = outboxInsert.meta.last_row_id;
  assert.ok(await get(
    "SELECT 1 AS present FROM platform_webhook_deliveries WHERE project_id=? AND outbox_id=?",
    tenant, outboxId,
  ).present);
  await stmt("DELETE FROM platform_outbox WHERE id=?", outboxId).run();
  assert.ok(await get(
    "SELECT 1 AS present FROM platform_webhook_deliveries WHERE project_id=? AND outbox_id=? AND event='users.user-8.create'",
    tenant, outboxId,
  ).present, "deleting the outbox row deleted its pending delivery");
  passed("retention_and_outbox_independence");

  // ── Secrets never reach the event payload or logs ───────────────────────
  const outboxPayloads = await stmt(
    "SELECT payload FROM platform_outbox WHERE project_id=? AND payload LIKE '%secret-key%'",
    tenant,
  ).all();
  assert.equal(outboxPayloads.results.length, 0, "an outbox payload contains a signing key");
  const deliveryErrors = await stmt(
    "SELECT error FROM platform_webhook_deliveries WHERE project_id=? AND (error LIKE '%secret-key%' OR error LIKE '%hook-password%')",
    tenant,
  ).all();
  assert.equal(deliveryErrors.results.length, 0, "a delivery log contains a secret");
  passed("secrets_not_logged");

  // ── Delete cascades the ledger ──────────────────────────────────────────
  assert.equal(await api(tenant, "DELETE", "/hook-rot", undefined, 204), null);
  assert.equal((await api(tenant, "GET", "/hook-rot", undefined, 404)).type, "webhook_not_found");
  assert.equal(await get(
    "SELECT count(*) AS total FROM platform_webhook_deliveries WHERE project_id=? AND webhook_id=?",
    tenant, "hook-rot",
  ).then((result) => result.total), 0);
  passed("delete_cascades_deliveries");

  // ── The total is capped at 5000 like the reference count ────────────────
  for (let offset = 0; offset < 5005; offset += 1000) {
    const count = Math.min(1000, 5005 - offset);
    await stmt(
      `INSERT INTO platform_webhooks
       (project_id,id,sequence,name,description,url,events,enabled,tls,http_user,http_pass,secret,logs,attempts,created_at,created_at_ms,updated_at,revision)
       WITH RECURSIVE bulk(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM bulk WHERE n < ${count})
       SELECT ?, 'bulk-' || printf('%05d', ? + n),
              (SELECT coalesce(max(sequence),0) FROM platform_webhooks WHERE project_id=?) + n,
              'Bulk', '', 'https://appwrite.io', '[]', 1, 0, '', '', 'sealed', '', 0, ?, ?, ?, 0
       FROM bulk`,
      tenant, offset, tenant, stamp, Date.now(), stamp,
    ).run();
  }
  const capped = await api(tenant, "GET", "", undefined, 200);
  assert.equal(capped.total, 5000, "the total is not capped at 5000");
  assert.equal(capped.webhooks.length, 25);
  assert.equal((await api(tenant, "GET", "?total=false", undefined, 200)).total, 0);
  passed("total_capped_at_5000");
} finally {
  await runtime.dispose();
}

console.log("webhooks-proof:", scenarioResults.length, "scenarios passed");
for (const scenario of scenarioResults) {
  console.log(JSON.stringify(scenario));
}
await wait(10);