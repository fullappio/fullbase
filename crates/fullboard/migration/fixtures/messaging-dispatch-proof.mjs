// Usage: node crates/fullboard/migration/fixtures/messaging-dispatch-proof.mjs <worker bundle directory> <migrated local D1 state directory>; apply every Worker migration to the state before running.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { once } from "node:events";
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
const legacyWebSocketPort = 8084;
const scenarioResults = [];
const passed = (scenario) => scenarioResults.push({ id: "messaging-dispatch-proof:" + scenario, status: "passed" });
let outboundRequests = 0;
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
  connectHandlers: [
    { protocol: "tcp", address: "127.0.0.1", port: 0 },
    { protocol: "tcp", address: "127.0.0.1", port: legacyWebSocketPort },
  ],
  queueProducers: { EVENTS: "parity-dispatch-events" },
  queueConsumers: { "parity-dispatch-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
  durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
  bindings: {
    _APP_OPENSSL_KEY_V1: "synthetic-mqtt-fixture-key",
    _APP_LIMIT_MQTT_CONNECTIONS: "2",
    _APP_LIMIT_MQTT_FILTERS: "6",
  },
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
  const provider = (id, name, sequence, channel, enabled, options = {}) => stmt(
    "INSERT INTO platform_messaging_provider_catalog(project_id,id,sequence,provider,name,channel,enabled,options,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?)",
    tenant, id, sequence, name, name, channel, enabled, JSON.stringify(options), stamp, stamp,
  );

  await db.batch([
    stmt("INSERT INTO platform_projects(id) VALUES(?),(?)", tenant, other),
    stmt("INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?),(?,?,?)",
      tenant, digest, '["messages.read","messages.write"]', other, digest, '["messages.read","messages.write"]'),
    provider("apple", "apns", 1, "push", 1),
    provider("native", "appwrite", 2, "push", 1, { qos: 0 }),
    provider("disabled", "fcm", 3, "push", 0),
    provider("email", "resend", 4, "email", 1),
    user("owner", [target("owner-mqtt", "native"), target("owner-apns", "apple"), target("owner-fallback", "disabled")]),
    user("neighbor", [target("neighbor-mqtt", "native"), target("neighbor-apns", "apple")]),
    user("no-device", []),
    user("collision", []),
    user("neighbor", [target("neighbor-mqtt", "native")], other),
    stmt("INSERT INTO platform_messaging_topics(project_id,id,name,created_at,updated_at) VALUES(?,?,?,?,?)",
      tenant, "broadcast", "Broadcast", stamp, stamp),
  ]);

  const topic = (id) => get(
    "SELECT CAST(sequence AS TEXT) AS sequence,delivery_sequence,name FROM platform_messaging_topics WHERE project_id=? AND id=?",
    tenant, id,
  );
  const broadcast = await topic("broadcast");
  const collisionId = createHash("md5").update("users/collision").digest("hex");
  await db.batch([
    stmt("INSERT INTO platform_messaging_topics(project_id,id,name,created_at,updated_at) VALUES(?,?,?,?,?)",
      tenant, collisionId, "Existing developer topic", stamp, stamp),
    stmt("INSERT INTO platform_messaging_topics(project_id,id,name,created_at,updated_at) VALUES(?,?,?,?,?)",
      tenant, "expired-topic", "Retention fixture", stamp, stamp),
    stmt(
      "INSERT INTO platform_messaging_push_ledger(project_id,id,topic_id,topic_sequence,delivery_sequence,message_id,payload,created_at,updated_at,created_at_ms) VALUES(?,?,?,CAST(? AS INTEGER),5,?,?,?,?,?)",
      tenant, "historic-broadcast", "broadcast", broadcast.sequence, "historic-campaign",
      '{"messageId":"historic-campaign","notification":{"title":"Past"}}', new Date().toISOString(),
      new Date().toISOString(), Date.now(),
    ),
  ]);
  assert.equal((await topic("broadcast")).delivery_sequence, 5);
  const expired = await topic("expired-topic");
  const expiredAt = Date.now() - 8 * 24 * 60 * 60 * 1000;
  await stmt(
    "INSERT INTO platform_messaging_push_ledger(project_id,id,topic_id,topic_sequence,delivery_sequence,message_id,payload,created_at,updated_at,created_at_ms) VALUES(?,?,?,CAST(? AS INTEGER),2,?,?,?,?,?)",
    tenant, "expired", "expired-topic", expired.sequence, "expired-campaign", '{"messageId":"expired-campaign"}',
    new Date(expiredAt).toISOString(), new Date(expiredAt).toISOString(), expiredAt,
  ).run();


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
    "SELECT m.status,CAST(m.sequence AS TEXT) AS sequence,p.phase,p.revision,m.revision AS message_revision,m.delivery_errors FROM platform_messaging_messages m LEFT JOIN platform_messaging_delivery_plans p ON (p.project_id,p.message_id,p.message_sequence)=(m.project_id,m.id,m.sequence) WHERE (m.project_id,m.id)=(?,?)",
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

  const mqttPublications = (project, id) => stmt(
    "SELECT o.wire_topic,o.qos,o.payload,l.delivery_sequence,o.published_at_ms FROM platform_messaging_mqtt_publications o JOIN platform_messaging_push_ledger l ON (l.project_id,l.id)=(o.project_id,o.ledger_id) WHERE o.project_id=? AND o.message_id=? ORDER BY o.wire_topic",
    project, id,
  ).all();
  async function mqttSettled(id) {
    const deadline = Date.now() + 30_000;
    do {
      const state = await get(
        "SELECT count(*) AS pending FROM platform_messaging_delivery_recipients WHERE project_id=? AND message_id=? AND kind IN ('mqtt-topic','mqtt-user') AND mqtt_state='pending'",
        tenant, id,
      );
      if (state.pending === 0) return;
      await wait(100);
    } while (Date.now() < deadline);
    throw new Error("MQTT ledger was not settled for " + id);
  }

  async function delivery(id) {
    const deadline = Date.now() + 30_000;
    do {
      const result = await api(tenant, "GET", "/" + id, undefined, 200);
      if (["sent", "failed"].includes(result.status)) return result;
      await wait(100);
    } while (Date.now() < deadline);
    throw new Error("Message did not reach a final delivery state for " + id);
  }

  const due = new Date(Date.now() + 8_000).toISOString();
  const push = await api(tenant, "POST", "/push", {
    messageId: "push-plan", title: "Delivery proof", scheduledAt: due, topics: ["broadcast", "broadcast"],
    users: ["owner", "no-device", "unknown"], targets: ["owner-fallback"], body: "Contenu de la notification",
    data: { meta: { nested: {} } }, mutableContent: true, badge: 0,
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

  await mqttSettled("push-plan");
  const published = (await mqttPublications(tenant, "push-plan")).results;
  assert.deepEqual(published.map((row) => [row.wire_topic, row.qos, row.delivery_sequence]), [
    ["broadcast", 0, 6], ["users/no-device", 0, 1], ["users/owner", 0, 1],
  ]);
  assert.equal((await topic("broadcast")).delivery_sequence, 6);
  assert.ok(published.every((row) => row.published_at_ms >= Date.parse(due)));
  for (const row of published) {
    assert.deepEqual(JSON.parse(row.payload), {
      messageId: "push-plan",
      notification: { title: "Delivery proof", body: "Contenu de la notification", badge: 0 },
      data: { meta: { nested: {} } },
      priority: "high",
    });
  }

  await api(tenant, "POST", "/push", { messageId: "topic-collision", title: "Collision", users: ["collision"] }, 201);
  await terminal(tenant, "topic-collision");
  await mqttSettled("topic-collision");
  const collision = await get(
    "SELECT mqtt_state,mqtt_error FROM platform_messaging_delivery_recipients WHERE project_id=? AND message_id=?",
    tenant, "topic-collision",
  );
  assert.equal(collision.mqtt_state, "failed");
  assert.match(collision.mqtt_error, /collides with an existing topic$/);
  assert.equal((await topic(collisionId)).delivery_sequence, 0);
  assert.equal((await mqttPublications(tenant, "topic-collision")).results.length, 0);
  const failed = await delivery("topic-collision");
  assert.equal(failed.status, "failed");
  assert.equal(failed.deliveredTotal, 0);
  assert.ok(Number.isFinite(Date.parse(failed.deliveredAt)));
  assert.deepEqual(failed.deliveryErrors, [
    "Failed sending to target users/collision with error: " + collision.mqtt_error,
  ]);

  await api(tenant, "POST", "/push", { messageId: "native-only", title: "MQTT", users: ["no-device"] }, 201);
  const sent = await delivery("native-only");
  assert.equal(sent.status, "sent");
  assert.equal(sent.deliveredTotal, 1);
  assert.ok(Number.isFinite(Date.parse(sent.deliveredAt)));
  assert.deepEqual(sent.deliveryErrors, []);
  const beforeRecovery = (await mqttPublications(tenant, "native-only")).results;
  assert.equal(beforeRecovery.length, 1);
  const nativeWake = wake(tenant, "native-only", (await row(tenant, "native-only")).sequence);
  // Restore the state left by an interruption after publication, before the summary write.
  await stmt("UPDATE platform_messaging_messages SET status='processing',delivered_at=NULL,delivered_total=0,delivery_errors=NULL WHERE (project_id,id)=(?,?)",
    tenant, "native-only").run();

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
  assert.deepEqual((await mqttPublications(tenant, "push-plan")).results, published);
  assert.equal((await topic("broadcast")).delivery_sequence, 6);
  const cron = await (await runtime.getWorker()).scheduled({ scheduledTime: Date.now(), cron: "* * * * *" });
  assert.equal(cron.outcome, "ok");
  assert.equal((await delivery("native-only")).deliveredTotal, 1);
  const recoveredRevision = (await row(tenant, "native-only")).message_revision;
  await queue.sendBatch([{ body: nativeWake }, { body: nativeWake }]);
  assert.equal((await terminal(tenant, "reused")).phase, "ready");
  assert.equal((await row(tenant, "reused")).sequence, replacement.sequence);
  await mqttSettled("reused");
  assert.deepEqual((await mqttPublications(tenant, "native-only")).results, beforeRecovery);
  assert.equal((await row(tenant, "native-only")).message_revision, recoveredRevision);
  passed("native_delivery_result_and_recovery");

  // A recipient reached over MQTT plus wake-only APNs devices is delivered: wake signals
  // stay out of the totals, so the message finalizes instead of remaining processing.
  await api(tenant, "POST", "/push", { messageId: "wake-delivery", title: "Wake delivery", users: ["owner"] }, 201);
  const wakePlan = await terminal(tenant, "wake-delivery");
  assert.equal(wakePlan.phase, "ready");
  await mqttSettled("wake-delivery");
  const wakeSent = await delivery("wake-delivery");
  assert.equal(wakeSent.status, "sent");
  assert.equal(wakeSent.deliveredTotal, 1);
  assert.deepEqual(wakeSent.deliveryErrors, []);
  assert.ok(Number.isFinite(Date.parse(wakeSent.deliveredAt)));
  assert.deepEqual((await stmt(
    "SELECT kind,mode,count(*) AS total FROM platform_messaging_delivery_recipients WHERE project_id=? AND message_id=? GROUP BY kind,mode ORDER BY kind,mode",
    tenant, "wake-delivery",
  ).all()).results, [
    { kind: "mqtt-user", mode: "full", total: 1 },
    { kind: "target", mode: "suppressed", total: 2 },
    { kind: "target", mode: "wake", total: 2 },
  ]);
  const providerTerms = () => get(
    "SELECT provider_terms FROM platform_messaging_messages WHERE (project_id,id)=(?,?)", tenant, "wake-delivery",
  ).then((result) => result.provider_terms);
  assert.equal(await providerTerms(), "appwrite appwrite push");
  assert.equal((await get(
    "SELECT count(*) AS total FROM platform_messaging_message_search WHERE rowid=(" +
    "SELECT rowid FROM platform_messaging_messages WHERE (project_id,id)=(?,?)) AND platform_messaging_message_search MATCH 'appwrite'",
    tenant, "wake-delivery",
  )).total, 1);
  const providerSearch = await api(tenant, "GET", "?search=appwrite&total=true", undefined, 200);
  assert.ok(providerSearch.messages.some((message) => message.$id === "wake-delivery"));

  // Interrupted finalization is reconciled from the ready plan by the next wake.
  const beforeReconcile = (await row(tenant, "wake-delivery")).message_revision;
  await stmt(
    "UPDATE platform_messaging_messages SET status='processing',delivered_at=NULL,delivered_total=0,delivery_errors=NULL,provider_terms='' WHERE (project_id,id)=(?,?)",
    tenant, "wake-delivery",
  ).run();
  assert.equal(await providerTerms(), "");
  const reconcile = wake(tenant, "wake-delivery", wakePlan.sequence);
  await queue.sendBatch([{ body: reconcile }, { body: reconcile }]);
  const reconciled = await delivery("wake-delivery");
  assert.equal(reconciled.status, "sent");
  assert.equal(reconciled.deliveredTotal, 1);
  assert.deepEqual(reconciled.deliveryErrors, []);
  assert.equal(await providerTerms(), "appwrite appwrite push");
  const reconciledRevision = (await row(tenant, "wake-delivery")).message_revision;
  assert.ok(reconciledRevision > beforeReconcile);
  await queue.send(reconcile);
  await wait(500);
  assert.equal((await row(tenant, "wake-delivery")).message_revision, reconciledRevision);

  assert.equal((await get(
    "SELECT provider_terms FROM platform_messaging_messages WHERE (project_id,id)=(?,?)", tenant, "topic-collision",
  )).provider_terms, "appwrite appwrite push");

  assert.equal((await get(
    "SELECT count(*) AS total FROM platform_messaging_push_ledger WHERE (project_id,id)=(?,?)", tenant, "expired",
  )).total, 0);
  assert.equal((await topic("expired-topic")).delivery_sequence, 2);

  // Recipients follow the project-wide target order of the reference, across users and pages.
  // Creation is interleaved so grouping by user would produce a different list.
  const profile = (id, targets) => stmt(
    "UPDATE platform_users SET account_profile=? WHERE (project_id,id)=(?,?)",
    JSON.stringify({ name: id, targets }), tenant, id,
  ).run();
  const apns = (id) => target(id, "apple");
  await user("order-a", [apns("order-a-1")]).run();
  await user("order-b", [apns("order-b-1")]).run();
  await profile("order-a", [apns("order-a-1"), apns("order-a-2")]);
  await profile("order-b", [apns("order-b-1"), apns("order-b-2")]);
  await profile("order-a", [apns("order-a-1"), apns("order-a-2"), apns("order-a-3")]);
  // An expired target keeps its place in the order but is not delivered.
  await profile("order-b", [apns("order-b-1"), apns("order-b-2"), target("order-b-expired", "apple", true)]);
  const recipientsOf = (id) => stmt(
    "SELECT destination FROM platform_messaging_delivery_recipients WHERE (project_id,message_id)=(?,?) AND kind='target' ORDER BY rowid",
    tenant, id,
  ).all().then((page) => page.results.map((entry) => entry.destination));

  await api(tenant, "POST", "/push", { messageId: "sequence-order", title: "Sequence order",
    users: ["order-a", "order-b"] }, 201);
  assert.equal((await terminal(tenant, "sequence-order")).phase, "ready");
  assert.deepEqual(await recipientsOf("sequence-order"), [
    "synthetic-order-a-1", "synthetic-order-b-1", "synthetic-order-a-2", "synthetic-order-b-2",
    "synthetic-order-a-3",
  ]);

  const paged = Array.from({ length: 64 }, (_, index) => apns("page-a-" + String(index).padStart(3, "0")));
  await user("page-a", paged).run();
  await user("page-b", [apns("page-b-000")]).run();
  assert.equal((await get(
    "SELECT count(DISTINCT id) AS total FROM platform_messaging_targets WHERE project_id=? AND user_id='page-a'",
    tenant,
  )).total, 64);

  // The first page holds the 64 targets of page-a; the second page starts with page-b's target.
  await api(tenant, "POST", "/push", { messageId: "sequence-pages", title: "Sequence pages",
    users: ["page-a", "page-b"] }, 201);
  assert.equal((await terminal(tenant, "sequence-pages")).phase, "ready");
  const pages = await recipientsOf("sequence-pages");
  assert.equal(pages.length, 65);
  assert.deepEqual(pages.slice(0, 64), paged.map((entry) => "synthetic-" + entry.$id));
  assert.deepEqual(pages.slice(64), ["synthetic-page-b-000"]);

  // Resuming from the last target of the first page must skip it and its 63 siblings.
  const boundary = (await get(
    "SELECT printf('%020d',sequence)||':'||user_id||':'||id AS cursor FROM platform_messaging_targets WHERE (project_id,user_id,id)=(?,?,?)",
    tenant, "page-a", "page-a-063",
  )).cursor;
  await stmt("DELETE FROM platform_messaging_delivery_recipients WHERE (project_id,message_id)=(?,?)",
    tenant, "sequence-pages").run();
  const seeded = (await stmt(
    "UPDATE platform_messaging_delivery_plans SET phase='users',cursor=?,revision=revision+1 WHERE (project_id,message_id)=(?,?) RETURNING revision",
    boundary, tenant, "sequence-pages",
  ).all()).results[0].revision;
  await queue.send(wake(tenant, "sequence-pages", (await row(tenant, "sequence-pages")).sequence));
  const deadline = Date.now() + 30_000;
  while (Date.now() < deadline) {
    const state = await row(tenant, "sequence-pages");
    if (state.phase === "ready" && state.revision > seeded) break;
    await wait(100);
  }
  assert.equal((await row(tenant, "sequence-pages")).phase, "ready");
  assert.deepEqual(await recipientsOf("sequence-pages"), ["synthetic-page-b-000"]);
  passed("recipient_sequence_order");


  await stmt("UPDATE platform_messaging_provider_catalog SET options=json_object('qos',1) WHERE (project_id,id)=(?,?)",
    tenant, "native").run();
  const sessionSecret = "local-synthetic-mqtt-session";
  const sessionDigest = createHash("sha256").update(sessionSecret).digest("hex");
  await stmt(
    "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) VALUES(?,?,?,?,?,?,1)",
    tenant, "owner", "mqtt-proof-session", sessionDigest, Date.now(), Date.now() + 120_000,
  ).run();
  const credential = Buffer.from(JSON.stringify({ id: "owner", secret: sessionSecret })).toString("base64");

  const pack = (header, ...values) => {
    const body = Buffer.concat(values.map((value) => Buffer.from(value)));
    return Buffer.concat([Buffer.from([header, ...length(body.length)]), body]);
  };
  function length(value) {
    const digits = [];
    do {
      const digit = value & 127;
      value >>>= 7;
      digits.push(digit | (value > 0 ? 128 : 0));
    } while (value > 0);
    return digits;
  }
  function text(value) {
    const content = Buffer.from(value);
    return Buffer.concat([Buffer.from([content.length >>> 8, content.length & 255]), content]);
  }
  function packetBody(data) {
    let offset = 1;
    while ((data[offset++] & 128) !== 0) {
      assert.ok(offset <= 5, "invalid MQTT length");
    }
    return data.subarray(offset);
  }

  const unauthorized = "The current user is not authorized to perform the requested action.";
  const rateLimited = "Rate limit for the current endpoint has been exceeded. Please try again after some time.";

  function connectFrame(project, client, clean, keepAlive) {
    const properties = Buffer.concat([
      Buffer.from([0x26]), text("projectId"), text(project),
      Buffer.from([0x15]), text("appwrite-session"),
      Buffer.from([0x16]), text(credential),
    ]);
    return pack(0x10, text("MQTT"), [5, clean ? 2 : 0, keepAlive >>> 8, keepAlive & 255, ...length(properties.length)],
      properties, text(client));
  }

  const disconnect = (reason, diagnostic) => {
    const properties = Buffer.concat([Buffer.from([0x1f]), text(diagnostic)]);
    return pack(0xe0, [reason, ...length(properties.length)], properties);
  };

  function receiver(inbox, closed = () => false) {
    return async (type) => {
      const deadline = Date.now() + 20_000;
      do {
        const frame = inbox.shift();
        if (frame) {
          assert.equal(frame[0] >> 4, type, "unexpected MQTT packet");
          return frame;
        }
        assert.equal(closed(), false, "MQTT connection closed before receiving packet " + type);
        await wait(50);
      } while (Date.now() < deadline);
      throw new Error("MQTT packet was not received: " + type);
    };
  }

  async function handshake(peer, project, client, clean, fragmented, { reason = 0, diagnostic, keepAlive = 60 } = {}) {
    const connect = connectFrame(project, client, clean, keepAlive);
    if (fragmented) {
      await peer.send(connect.subarray(0, 5));
      await wait(80);
      await peer.send(connect.subarray(5));
    } else {
      await peer.send(connect);
    }
    const properties = [Buffer.from([0x15]), text("appwrite-session")];
    if (reason === 0x87 && diagnostic === undefined) diagnostic = unauthorized;
    if (diagnostic !== undefined) properties.push(Buffer.from([0x1f]), text(diagnostic));
    if (reason === 0 && (keepAlive === 0 || keepAlive > 1200)) properties.push(Buffer.from([0x13, 4, 176]));
    const expected = Buffer.concat(properties);
    assert.deepEqual(await peer.receive(2), pack(0x20, [0, reason, ...length(expected.length)], expected), "MQTT CONNACK");
    return peer;
  }

  async function socket(project, client, clean, fragmented, options) {
    const response = await runtime.dispatchFetch("http://127.0.0.1/v1/mqtt", {
      headers: { Upgrade: "websocket", "Sec-WebSocket-Protocol": "mqtt" },
    });
    assert.equal(response.status, 101);
    assert.equal(response.headers.get("Sec-WebSocket-Protocol"), "mqtt");
    const ws = response.webSocket;
    assert.ok(ws);
    const inbox = [];
    ws.addEventListener("message", (event) => inbox.push(Buffer.from(event.data)));
    ws.accept();
    const peer = { ws, send: (bytes) => ws.send(bytes), receive: receiver(inbox) };
    return handshake(peer, project, client, clean, fragmented, options);
  }

  async function tcpSocket(project, client, clean, options) {
    const stream = await runtime.dispatchConnect({ protocol: "tcp", port: 0 });
    stream.setNoDelay(true);
    const inbox = [];
    let pending = Buffer.alloc(0);
    let closed = false;
    let failure;
    stream.on("error", (error) => { failure = error; });
    stream.on("close", () => { closed = true; });
    stream.on("data", (bytes) => {
      pending = Buffer.concat([pending, bytes]);
      while (pending.length >= 2) {
        let size = 0;
        let offset = 1;
        let digit;
        do {
          if (offset >= pending.length) return;
          assert.ok(offset <= 4, "invalid remaining length on TCP");
          digit = pending[offset];
          size += (digit & 127) * 128 ** (offset++ - 1);
        } while ((digit & 128) !== 0);
        if (pending.length < offset + size) return;
        inbox.push(pending.subarray(0, offset + size));
        pending = pending.subarray(offset + size);
      }
    });
    const peer = {
      send: (bytes) => new Promise((resolveWrite, reject) =>
        stream.write(bytes, (error) => error ? reject(error) : resolveWrite())),
      receive: receiver(inbox, () => {
        if (failure) throw failure;
        return closed;
      }),
      async waitClosed() {
        const deadline = Date.now() + 5_000;
        while (!closed && Date.now() < deadline) await wait(50);
        assert.equal(closed, true, "MQTT broker did not close the TCP connection");
        assert.equal(pending.length, 0, "TCP connection closed with an incomplete MQTT packet");
      },
    };
    return handshake(peer, project, client, clean, true, options);
  }

  async function legacySocket(project, client) {
    const ws = new WebSocket("ws://127.0.0.1:" + legacyWebSocketPort + "/", ["unrelated", "mqtt"]);
    ws.binaryType = "arraybuffer";
    const inbox = [];
    let closed = false;
    ws.addEventListener("message", (event) => inbox.push(Buffer.from(event.data)));
    ws.addEventListener("close", () => { closed = true; });
    await once(ws, "open", { signal: AbortSignal.timeout(10_000) });
    assert.equal(ws.protocol, "mqtt");
    return handshake({
      send: (bytes) => ws.send(bytes),
      receive: receiver(inbox, () => closed),
      async waitClosed() {
        if (!closed) await once(ws, "close", { signal: AbortSignal.timeout(5_000) });
      },
    }, project, client, true, true);
  }

  function sendSubscribe(peer, filters) {
    const parts = filters.flatMap((filter) => [text(filter), [1]]);
    return peer.send(pack(0x82, [0, 1, 0], ...parts));
  }

  async function subscribeReply(peer) {
    const reply = packetBody(await peer.receive(9));
    assert.deepEqual([...reply.subarray(0, 3)], [0, 1, 0]);
    return [...reply.subarray(3)];
  }
  function decodePublish(frame) {
    const body = packetBody(frame);
    const end = 2 + body.readUInt16BE(0);
    assert.equal((frame[0] >> 1) & 3, 1);
    assert.equal(body[end + 2], 0);
    return {
      id: body.readUInt16BE(end), topic: body.toString("utf8", 2, end), dup: (frame[0] & 8) !== 0,
      value: JSON.parse(body.subarray(end + 3)),
    };
  }
  async function ack(peer, id) {
    await peer.send(pack(0x40, [id >>> 8, id & 255]));
    await peer.send(pack(0xc0));
    assert.deepEqual(await peer.receive(13), Buffer.from([0xd0, 0]));
  }
  const wire = "users/owner";
  const device = "mqtt-proof-device";
  await socket(other, device, true, false, { reason: 0x87 });
  const refused = await tcpSocket(other, device, true, { reason: 0x87 });
  await refused.waitClosed();
  const first = await socket(tenant, device, true, true);
  const bounded = await tcpSocket(tenant, "mqtt-proof-quota", true, { keepAlive: 0 });
  const full = await tcpSocket(tenant, "mqtt-proof-over-quota", true, {
    reason: 0x97,
    diagnostic: "Too many open connections. Close an existing connection and try again.",
  });
  await full.waitClosed();
  const excess = Array(7).fill(wire);
  await sendSubscribe(bounded, excess);
  assert.deepEqual(await bounded.receive(14), disconnect(0x97, "SUBSCRIBE must contain at most 6 topic filters."));
  await bounded.waitClosed();

  await stmt(
    "INSERT INTO platform_mqtt_rates(project_id,user_id,action,minute,events) SELECT ?,?,'connect',unixepoch()/60+delta,128 FROM (SELECT 0 AS delta UNION ALL SELECT 1) WHERE 1 ON CONFLICT(project_id,user_id,action,minute) DO UPDATE SET events=excluded.events",
    tenant, "owner",
  ).run();
  const limited = await tcpSocket(tenant, "mqtt-proof-rate", true, { reason: 0x97, diagnostic: rateLimited });
  await limited.waitClosed();
  await stmt("DELETE FROM platform_mqtt_rates WHERE (project_id,user_id,action)=(?,?,'connect')", tenant, "owner").run();

  await first.send(pack(0xa2, [0, 2, 0], ...excess.map(text)));
  assert.deepEqual(await first.receive(11), pack(0xb0, [0, 2, 0], Array(7).fill(0)));
  await sendSubscribe(first, [wire, "users/neighbor", "users/+", "#", "broadcast",
    createHash("md5").update(wire).digest("hex")]);
  assert.deepEqual(await subscribeReply(first), [1, 0x80, 0x80, 0x80, 0x80, 0x80]);
  passed("websocket_subprotocol");
  await first.send(Buffer.concat([pack(0x32, text(wire), [0, 42, 0], "ignored"), pack(0xc0)]));
  assert.deepEqual(
    await first.receive(4),
    Buffer.from([0x40, 4, 0, 42, 0x10, 0]),
    "a client QoS 1 publish is acknowledged when no subscriber matches",
  );
  assert.deepEqual(await first.receive(13), Buffer.from([0xd0, 0]));
  passed("wire_responses_and_quotas");
  const cursor = () => get(
    "SELECT delivery_sequence FROM platform_mqtt_cursors WHERE (project_id,user_id,client_id,topic)=(?,?,?,?)",
    tenant, "owner", device, wire,
  );
  const before = (await cursor()).delivery_sequence;
  const incoming = [];
  for (let index = 1; index <= 3; index += 1) {
    const messageId = "mqtt-wire-" + index;
    await api(tenant, "POST", "/push", { messageId, title: "MQTT", users: ["owner"] }, 201);
    const packet = decodePublish(await first.receive(3));
    assert.equal(packet.value.messageId, messageId);
    assert.equal(packet.topic, wire);
    assert.equal(packet.dup, false);
    incoming.push(packet);
  }
  await ack(first, incoming[1].id);
  assert.equal((await cursor()).delivery_sequence, before, "an out-of-order ACK cannot skip its predecessor");
  await ack(first, incoming[0].id);
  assert.equal((await cursor()).delivery_sequence, before + 2);
  first.ws.close(1000);
  const second = await tcpSocket(tenant, device, false);
  await sendSubscribe(second, [wire, "users/neighbor"]);
  const replay = decodePublish(await second.receive(3));
  assert.deepEqual(await subscribeReply(second), [1, 0x80]);
  assert.equal(replay.value.messageId, incoming[2].value.messageId);
  assert.equal(replay.dup, true);
  await second.send(Buffer.concat([pack(0x40, [replay.id >>> 8, replay.id & 255]), pack(0xc0), pack(0xc0)]));
  assert.deepEqual(await second.receive(13), Buffer.from([0xd0, 0]));
  assert.deepEqual(await second.receive(13), Buffer.from([0xd0, 0]));
  assert.equal((await cursor()).delivery_sequence, before + 3);
  passed("qos1_cross_transport_replay");

  const openLeases = async () => (await get(
    "SELECT count(*) AS total FROM platform_mqtt_connections WHERE (project_id,user_id)=(?,?)",
    tenant, "owner",
  )).total;
  const leaseDeadline = Date.now() + 5_000;
  while (await openLeases() !== 1 && Date.now() < leaseDeadline) await wait(50);
  assert.equal(await openLeases(), 1, "the closed transports did not release their connection slots");
  const legacy = await legacySocket(tenant, "mqtt-proof-legacy-port");
  await sendSubscribe(legacy, [wire]);
  assert.deepEqual(await subscribeReply(legacy), [1]);
  await api(tenant, "POST", "/push", { messageId: "mqtt-legacy-port", title: "Legacy MQTT", users: ["owner"] }, 201);
  const [legacyPush, tcpPush] = await Promise.all([legacy.receive(3), second.receive(3)]);
  const legacyDelivery = decodePublish(legacyPush);
  const tcpDelivery = decodePublish(tcpPush);
  assert.equal(legacyDelivery.value.messageId, "mqtt-legacy-port");
  assert.deepEqual(legacyDelivery.value, tcpDelivery.value);
  assert.equal(legacyDelivery.dup, false);
  await Promise.all([ack(legacy, legacyDelivery.id), ack(second, tcpDelivery.id)]);

  await stmt("DELETE FROM platform_sessions WHERE (project_id,id)=(?,?)", tenant, "mqtt-proof-session").run();
  assert.deepEqual(await second.receive(14), disconnect(0x87, unauthorized), "revoked TCP session was disconnected");
  await second.waitClosed();
  assert.deepEqual(await legacy.receive(14), disconnect(0x87, unauthorized), "revoked port 8084 session was disconnected");
  await legacy.waitClosed();
  passed("legacy_websocket_port");
  passed("tcp_stream");
  passed("session_isolation_and_revocation");

  await stmt("DELETE FROM platform_messaging_topics WHERE (project_id,id)=(?,?)", tenant, "broadcast").run();
  await stmt("INSERT INTO platform_messaging_topics(project_id,id,name,created_at,updated_at) VALUES(?,?,?,?,?)",
    tenant, "broadcast", "Recreated", stamp, stamp).run();
  const fresh = await topic("broadcast");
  assert.notEqual(fresh.sequence, broadcast.sequence);
  assert.equal(fresh.delivery_sequence, 0);
  assert.equal((await get(
    "SELECT count(*) AS total FROM platform_messaging_push_ledger WHERE project_id=? AND topic_id=?",
    tenant, "broadcast",
  )).total, 0);
  assert.deepEqual((await mqttPublications(tenant, "push-plan")).results.map((row) => row.wire_topic),
    ["users/no-device", "users/owner"]);
  assert.equal(outboundRequests, 0);
  process.stdout.write(JSON.stringify({
    suite: "messaging-dispatch-proof",
    scope: "candidate",
    status: "passed",
    scenarios: scenarioResults,
  }) + "\n");
} finally {
  await runtime.dispose();
}
