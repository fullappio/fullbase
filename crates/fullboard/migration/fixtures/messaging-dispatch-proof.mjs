import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { setTimeout as wait } from "node:timers/promises";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node messaging-dispatch-proof.mjs <worker bundle> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const tenant = "parity-dispatch-a";
const other = "parity-dispatch-b";
const key = "standard_synthetic_parity_dispatch";
const stamp = "2026-01-01T00:00:00.000+00:00";
let outboundRequests = 0;
const runtime = new Miniflare(convertV4MiniflareOptions({
  host: "127.0.0.1",
  port: 0,
  modules: true,
  modulesRules: [{ type: "CompiledWasm", include: ["**/*.wasm"] }],
  scriptPath: resolve(bundle),
  compatibilityDate: "2026-11-19",
  compatibilityFlags: ["enable_ctx_exports"],
  d1Databases: { PLATFORM: "00000000-0000-0000-0000-000000000000" },
  resourcePersistencePath: resolve(dataDirectory),
  queueProducers: { EVENTS: "parity-dispatch-events" },
  queueConsumers: { "parity-dispatch-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
  durableObjects: { REALTIME: "Realtime" },
  r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
  outboundService() {
    outboundRequests += 1;
    return new Response("Outbound traffic disabled", { status: 503 });
  },
}));

try {
  const db = await runtime.getD1Database("PLATFORM");
  const queue = await runtime.getQueueProducer("EVENTS");
  const stmt = (sql, ...values) => db.prepare(sql).bind(...values);
  const get = (sql, ...values) => stmt(sql, ...values).first();
  const digest = createHash("sha256").update(key).digest("hex");

  const target = (id, providerId, expired = false) => ({
    $id: id, providerType: "push", providerId, identifier: "synthetic-" + id, expired,
  });
  const user = (id, targets, project = tenant) => stmt(
    "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile) VALUES(?,?,1,0,1,'{}',?)",
    project, id, JSON.stringify({ name: id, targets }),
  );
  const provider = (id, name, sequence, channel, enabled) => stmt(
    "INSERT INTO platform_messaging_provider_catalog(project_id,id,sequence,provider,name,channel,enabled,options,created_at,updated_at) VALUES(?,?,?,?,?,?,?,'{}',?,?)",
    tenant, id, sequence, name, name, channel, enabled, stamp, stamp,
  );

  await db.batch([
    stmt("INSERT INTO platform_projects(id) VALUES(?),(?)", tenant, other),
    stmt("INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?),(?,?,?)",
      tenant, digest, '["messages.read","messages.write"]', other, digest, '["messages.read","messages.write"]'),
    provider("apple", "apns", 1, "push", 1),
    provider("native", "appwrite", 2, "push", 1),
    provider("disabled", "fcm", 3, "push", 0),
    provider("email", "resend", 4, "email", 1),
    user("owner", [target("owner-mqtt", "native"), target("owner-apns", "apple"), target("owner-fallback", "disabled")]),
    user("neighbor", [target("neighbor-mqtt", "native"), target("neighbor-apns", "apple")]),
    user("no-device", []),
    user("neighbor", [target("neighbor-mqtt", "native")], other),
    stmt("INSERT INTO platform_messaging_topics(project_id,id,name,created_at,updated_at) VALUES(?,?,?,?,?)",
      tenant, "broadcast", "Broadcast", stamp, stamp),
  ]);

  const subscribe = (userId, id) => stmt(
    "INSERT INTO platform_messaging_subscribers(project_id,id,topic_id,target_id,user_id,provider_type,created_at,updated_at) VALUES(?,?,?,?,?,'push',?,?)",
    tenant, id, "broadcast", id, userId, stamp, stamp,
  );
  await db.batch([subscribe("neighbor", "neighbor-apns"), subscribe("neighbor", "neighbor-mqtt")]);
  for (let index = 0; index < 70; index += 1) {
    const id = "subscriber-" + String(index).padStart(3, "0");
    await db.batch([user(id, [target(id, "apple", index === 69)]), subscribe(id, id)]);
  }

  async function api(project, method, path, body, status) {
    const headers = { "x-appwrite-project": project, "x-appwrite-key": key };
    if (body !== undefined) {
      headers["content-type"] = "application/json";
    }
    const response = await runtime.dispatchFetch("http://127.0.0.1/v1/messaging/messages" + path, {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    assert.equal(response.status, status, method + " " + path);
    return status === 204 ? null : response.json();
  }

  const row = (project, id) => get(
    "SELECT m.status,CAST(m.sequence AS TEXT) AS sequence,p.phase,p.revision,m.delivery_errors FROM platform_messaging_messages m LEFT JOIN platform_messaging_delivery_plans p ON (p.project_id,p.message_id,p.message_sequence)=(m.project_id,m.id,m.sequence) WHERE (m.project_id,m.id)=(?,?)",
    project, id,
  );
  const wake = (project, id, sequence) => ({
    id: "",
    message_plan: { project_id: project, message_id: id, message_sequence: sequence },
  });
  async function terminal(project, id) {
    const deadline = Date.now() + 30_000;
    do {
      const message = await row(project, id);
      if (["ready", "failed"].includes(message.phase)) return message;
      await wait(100);
    } while (Date.now() < deadline);
    throw new Error("Delivery plan did not reach a terminal planning phase for " + id);
  }

  const due = new Date(Date.now() + 8_000).toISOString();
  const push = await api(tenant, "POST", "/push", {
    messageId: "push-plan", title: "Delivery proof", scheduledAt: due, topics: ["broadcast", "broadcast"],
    users: ["owner", "no-device", "unknown"], targets: ["owner-fallback"],
  }, 201);
  assert.equal(push.status, "scheduled");
  const job = wake(tenant, "push-plan", (await row(tenant, "push-plan")).sequence);
  await queue.sendBatch([{ body: job }, { body: job }]);
  await wait(2_000);
  assert.equal((await row(tenant, "push-plan")).phase, null, "early queue deliveries did not claim the message");

  const planned = await terminal(tenant, "push-plan");
  assert.equal(planned.status, "processing");
  assert.equal(planned.phase, "ready");
  assert.equal(planned.revision, 9, "topic preparation and APNs classification both crossed a page boundary");
  const counters = await stmt(
    "SELECT mode,count(*) AS total FROM platform_messaging_delivery_recipients WHERE project_id=? AND message_id=? GROUP BY mode ORDER BY mode",
    tenant, "push-plan",
  ).all();
  assert.deepEqual(counters.results, [
    { mode: "full", total: 72 },
    { mode: "suppressed", total: 3 },
    { mode: "wake", total: 3 },
  ]);
  assert.equal((await get(
    "SELECT count(*) AS total FROM platform_messaging_delivery_recipients WHERE project_id=? AND message_id=? AND kind='mqtt-topic'",
    tenant, "push-plan",
  )).total, 1);
  assert.equal((await get(
    "SELECT count(*) AS total FROM platform_messaging_delivery_recipients WHERE project_id=? AND message_id=? AND destination IN ('users/unknown','synthetic-subscriber-069')",
    tenant, "push-plan",
  )).total, 0);

  await api(other, "POST", "/push", { messageId: "push-plan", title: "Other project", users: ["neighbor"] }, 201);
  const noProvider = await terminal(other, "push-plan");
  assert.equal(noProvider.status, "failed");
  assert.deepEqual(JSON.parse(noProvider.delivery_errors), ["No enabled provider found."]);

  await api(tenant, "POST", "/email", {
    messageId: "email-plan", subject: "Email proof", content: "Local", emails: ["example@example.test", "example@example.test"],
  }, 201);
  assert.equal((await terminal(tenant, "email-plan")).phase, "ready");
  assert.equal((await get(
    "SELECT count(*) AS total FROM platform_messaging_delivery_recipients WHERE project_id=? AND message_id=? AND kind='email'",
    tenant, "email-plan",
  )).total, 1);

  await api(tenant, "POST", "/push", { messageId: "no-recipient", title: "Missing user", users: ["unknown"] }, 201);
  assert.deepEqual(JSON.parse((await terminal(tenant, "no-recipient")).delivery_errors), ["No valid recipients found."]);

  const later = new Date(Date.now() + 600_000).toISOString();
  const reused = { messageId: "reused", title: "New message", scheduledAt: later, users: ["owner"] };
  await api(tenant, "POST", "/push", reused, 201);
  const removed = await row(tenant, "reused");
  await api(tenant, "DELETE", "/reused", undefined, 204);
  await api(tenant, "POST", "/push", reused, 201);
  const replacement = await row(tenant, "reused");
  assert.notEqual(removed.sequence, replacement.sequence);
  await stmt("UPDATE platform_messaging_messages SET dispatch_due_at_ms=0 WHERE (project_id,id)=(?,?)", tenant, "reused").run();
  await queue.send(wake(tenant, "reused", removed.sequence));
  await queue.send(job);
  await wait(2_000);
  assert.equal((await row(tenant, "reused")).phase, null);
  assert.equal((await row(tenant, "push-plan")).revision, planned.revision);
  const cron = await runtime.dispatchFetch("http://127.0.0.1/cdn-cgi/local/scheduled?format=json");
  assert.equal(cron.status, 200);
  assert.equal((await cron.json()).outcome, "ok");
  assert.equal((await terminal(tenant, "reused")).phase, "ready");
  assert.equal((await row(tenant, "reused")).sequence, replacement.sequence);
  assert.equal(outboundRequests, 0);
  process.stdout.write("Messaging dispatch proof passed\n");
} finally {
  await runtime.dispose();
}
