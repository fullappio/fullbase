// Presences and MQTT proof.
//
// Exercises the presence HTTP surface (create/upsert, list, update, delete, expiry, permission
// audience, realtime-socket rows and their lease) and the MQTT broker (connect, subscribe,
// QoS 0/1 delivery, durable replay of a message retained while offline, disconnect, quotas,
// cross-project denial, session revocation and the client-publish/retain policy of the
// reference handler).
//
// Usage, from the repository root:
//
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//   cd ../../..
//   node crates/fullboard/migration/fixtures/presences-mqtt-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-presence-mqtt-state
//
// The second argument is a scratch persistence directory: the proof recreates it, applies
// crates/fullboard/worker/migrations with node:sqlite when it does not hold a migrated D1
// database, then boots Miniflare. Only Miniflare's local bindings are used; no network or
// third-party service is contacted.
//
// Scenario ids, in execution order:
//   presence_create_get_list_update, presence_permission_audience,
//   realtime_presence_lease_and_orphan_cleanup, presence_expiry_disappears, presence_delete,
//   mqtt_connect_and_cross_project_denial, mqtt_subscribe_authorization_and_quotas,
//   mqtt_qos0_qos1_delivery, mqtt_retained_replay_and_client_publish_policy,
//   mqtt_cross_project_subscription_denial, mqtt_disconnect_and_resume,
//   mqtt_session_revocation, presence_join_leave_and_state_updates,
//   mqtt_inbound_publish_acknowledgement, mqtt_puback_failure_keeps_message,
//   mqtt_oversize_packet_close, device_revocation_closes_sessions.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { setTimeout as wait } from "node:timers/promises";

const [bundle, stateArgument] = process.argv.slice(2);
if (!bundle) {
  throw new Error("Usage: node presences-mqtt-proof.mjs <worker bundle> [scratch state directory]");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const bundleDirectory = resolve(bundle);
const stateDirectory = stateArgument ? resolve(stateArgument) : mkdtempSync(join(tmpdir(), "presences-mqtt-proof-"));
const migrationsDirectory = new URL("../../worker/migrations/", import.meta.url);
const databaseId = "00000000-0000-0000-0000-000000000000";
const tenant = "parity-presence-a";
const other = "parity-presence-b";
const key = "standard_presence_proof";
const stamp = "2026-01-01T00:00:00.000+00:00";
const sessionSecret = "presence-proof-session";
const sessionCredential = Buffer.from(JSON.stringify({ id: "owner", secret: sessionSecret })).toString("base64");
const encodedCookie = "a_session_" + tenant + "=" + sessionCredential;
const neighborSecret = "presence-proof-neighbor";
const neighborCredential = Buffer.from(JSON.stringify({ id: "neighbor", secret: neighborSecret })).toString("base64");
const neighborCookie = "a_session_" + tenant + "=" + neighborCredential;
const revokeSecret = "presence-proof-revoke";
const revokeCredential = Buffer.from(JSON.stringify({ id: "owner", secret: revokeSecret })).toString("base64");
const otherSessionSecret = "presence-proof-other";
const otherSessionCredential = Buffer.from(JSON.stringify({ id: "owner-b", secret: otherSessionSecret })).toString("base64");
const otherSessionCookie = "a_session_" + other + "=" + otherSessionCredential;
const deviceSessionSecret = "presence-proof-device-session";
const deviceSessionCredential = Buffer.from(JSON.stringify({ id: "deviceowner", secret: deviceSessionSecret })).toString("base64");
const deviceSessionCookie = "a_session_" + tenant + "=" + deviceSessionCredential;
const scenarioResults = [];
const passed = (scenario) => scenarioResults.push({ id: "presences-mqtt-proof:" + scenario, status: "passed" });

function options() {
  return convertV4MiniflareOptions({
    host: "127.0.0.1",
    port: 0,
    modules: [
      { type: "ESModule", path: resolve(bundleDirectory, "index.js") },
      { type: "CompiledWasm", path: resolve(bundleDirectory, "index_bg.wasm") },
    ],
    modulesRoot: bundleDirectory,
    compatibilityDate: "2026-11-19",
    compatibilityFlags: ["enable_ctx_exports"],
    d1Databases: { PLATFORM: databaseId },
    resourcePersistencePath: stateDirectory,
    connectHandlers: [{ protocol: "tcp", address: "127.0.0.1", port: 0 }],
    queueProducers: { EVENTS: "presence-mqtt-proof-events" },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    bindings: {
      APP_LOCALE: "en",
      _APP_OPENSSL_KEY_V1: "synthetic-presence-mqtt-fixture-key",
      _APP_OPTIONS_ABUSE: "enabled",
      _APP_LIMIT_MQTT_CONNECTIONS: "4",
      _APP_LIMIT_MQTT_FILTERS: "8",
    },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    outboundService() {
      return new Response("Outbound traffic disabled", { status: 503 });
    },
  });
}

/** Boot Miniflare on a migrated database, applying the worker migrations on first use. */
async function start() {
  let runtime = new Miniflare(options());
  const probe = await runtime.getD1Database("PLATFORM");
  const migrated = await probe
    .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name='platform_presences'")
    .first();
  if (migrated) return runtime;
  await runtime.dispose();

  const directory = resolve(stateDirectory, "d1/miniflare-D1DatabaseObject");
  const file = readdirSync(directory).find((name) => name.endsWith(".sqlite") && name !== "metadata.sqlite");
  assert.ok(file, "Miniflare did not create a D1 database file");
  const sqlite = new DatabaseSync(resolve(directory, file));
  try {
    sqlite.exec("PRAGMA foreign_keys=ON;");
    for (const name of readdirSync(migrationsDirectory).filter((name) => name.endsWith(".sql")).sort()) {
      sqlite.exec(readFileSync(new URL(name, migrationsDirectory), "utf8"));
    }
  } finally {
    sqlite.close();
  }

  runtime = new Miniflare(options());
  const db = await runtime.getD1Database("PLATFORM");
  const table = await db
    .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name='platform_presences'")
    .first();
  assert.ok(table, "worker migrations did not create platform_presences");
  return runtime;
}

rmSync(stateDirectory, { recursive: true, force: true });
const runtime = await start();
try {
  const db = await runtime.getD1Database("PLATFORM");
  const stmt = (sql, ...values) => db.prepare(sql).bind(...values);
  const get = (sql, ...values) => stmt(sql, ...values).first();
  const all = (sql, ...values) => stmt(sql, ...values).all().then((page) => page.results);
  const digest = (value) => createHash("sha256").update(value).digest("hex");

  const user = (project, id) => stmt(
    "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile,membership_roles) VALUES(?,?,1,0,1,'{}',?,'[]')",
    project, id, JSON.stringify({ name: id, emailVerification: false }),
  );
  const topic = (project, id, name, qos) => stmt(
    "INSERT INTO platform_messaging_topics(project_id,id,name,qos,created_at,updated_at) VALUES(?,?,?,?,?,?)",
    project, id, name, qos, stamp, stamp,
  );
  const subscriber = (project, id, topicId, userId) => stmt(
    "INSERT INTO platform_messaging_subscribers(project_id,id,topic_id,target_id,user_id,provider_type,created_at,updated_at) VALUES(?,?,?,?,?,'push',?,?)",
    project, id, topicId, "target-" + userId, userId, stamp, stamp,
  );

  await db.batch([
    stmt("INSERT INTO platform_projects(id,services) VALUES(?,?),(?,?)",
      tenant, JSON.stringify({ presences: true, realtime: true, messaging: true }),
      other, JSON.stringify({ presences: true, realtime: true, messaging: true })),
    stmt("INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)",
      tenant, digest(key), '["presences.read","presences.write"]'),
    user(tenant, "owner"),
    user(tenant, "neighbor"),
    user(tenant, "deviceowner"),
    user(other, "owner"),
    user(other, "owner-b"),
    stmt("INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) VALUES(?,?,?,?,?,?,1)",
      tenant, "owner", "presence-proof-session", digest(sessionSecret), Date.now(), Date.now() + 3_600_000),
    stmt("INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) VALUES(?,?,?,?,?,?,1)",
      tenant, "neighbor", "presence-proof-neighbor-session", digest(neighborSecret), Date.now(), Date.now() + 3_600_000),
    stmt("INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) VALUES(?,?,?,?,?,?,1)",
      tenant, "owner", "presence-proof-revoke-session", digest(revokeSecret), Date.now(), Date.now() + 3_600_000),
    stmt("INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) VALUES(?,?,?,?,?,?,1)",
      other, "owner-b", "presence-proof-other-session", digest(otherSessionSecret), Date.now(), Date.now() + 3_600_000),
    stmt("INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) VALUES(?,?,?,?,?,?,1)",
      tenant, "deviceowner", "presence-proof-device-session", digest(deviceSessionSecret), Date.now(), Date.now() + 3_600_000),
    topic(tenant, "presence-qos0", "QoS zero", 0),
    topic(tenant, "presence-qos1", "QoS one", 1),
    topic(tenant, "presence-nack", "Negative acknowledgement target", 1),
    topic(tenant, "presence-neighbor", "Neighbor only", null),
    topic(tenant, "presence-wildcard", "Wildcard target", 1),
    topic(other, "presence-qos1", "Other project QoS one", 1),
    topic(other, "presence-other", "Other project topic", 1),
    subscriber(tenant, "sub-owner-qos0", "presence-qos0", "owner"),
    subscriber(tenant, "sub-owner-qos1", "presence-qos1", "owner"),
    subscriber(tenant, "sub-owner-nack", "presence-nack", "owner"),
    subscriber(tenant, "sub-owner-wildcard", "presence-wildcard", "owner"),
    subscriber(tenant, "sub-neighbor", "presence-neighbor", "neighbor"),
    subscriber(other, "sub-owner-qos1-b", "presence-qos1", "owner-b"),
    subscriber(other, "sub-owner-other", "presence-other", "owner-b"),
  ]);

  async function api(project, method, path, body, status, headers = {}) {
    const requestHeaders = { "x-appwrite-project": project, ...headers };
    if (body !== undefined) requestHeaders["content-type"] = "application/json";
    const response = await runtime.dispatchFetch("http://127.0.0.1" + path, {
      method,
      headers: requestHeaders,
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    const text = await response.text();
    assert.equal(response.status, status, method + " " + path + " -> " + response.status + " " + text);
    return text === "" ? null : JSON.parse(text);
  }
  const server = (method, path, body, status) =>
    api(tenant, method, path, body, status, { "x-appwrite-key": key });
  const client = (method, path, body, status) =>
    api(tenant, method, path, body, status, { cookie: encodedCookie });
  const neighbor = (method, path, body, status) =>
    api(tenant, method, path, body, status, { cookie: neighborCookie });
  const otherClient = (method, path, body, status) =>
    api(other, method, path, body, status, { cookie: otherSessionCookie });
  const listFor = (userId) => "/v1/presences?queries%5B%5D=" + encodeURIComponent(
    JSON.stringify({ method: "equal", attribute: "userId", values: [userId] }),
  );
  const listForOwner = () => listFor("owner");

  // ---------------------------------------------------------------------------------------
  // Presence create, get, list and update.
  // ---------------------------------------------------------------------------------------
  const created = await server("PUT", "/v1/presences/presence-rest", {
    userId: "owner",
    status: "online",
    metadata: { device: { kind: "web" }, tags: [] },
    permissions: ['read("user:owner")', 'update("user:owner")', 'delete("user:owner")'],
  }, 200);
  assert.equal(created.$id, "presence-rest");
  assert.equal(created.userId, "owner");
  assert.equal(created.status, "online");
  assert.equal(created.source, "rest");
  assert.deepEqual(created.metadata, { device: { kind: "web" }, tags: [] });
  assert.ok(Date.parse(created.expiresAt) > Date.now());
  assert.deepEqual(created.$permissions, ['delete("user:owner")', 'read("user:owner")', 'update("user:owner")']);

  const got = await server("GET", "/v1/presences/presence-rest", undefined, 200);
  assert.equal(got.$id, "presence-rest");
  assert.equal(got.status, "online");
  assert.equal(got.source, "rest");

  const listed = await server("GET", listForOwner(), undefined, 200);
  assert.equal(listed.total, 1);
  assert.equal(listed.presences[0].$id, "presence-rest");

  const updated = await server("PATCH", "/v1/presences/presence-rest", { status: "away", metadata: { source: "patch" } }, 200);
  assert.equal(updated.status, "away");
  assert.deepEqual(updated.metadata, { source: "patch" });
  assert.equal(updated.$createdAt, created.$createdAt, "PATCH keeps the creation date");

  // A second upsert for the same user keeps the user's row and its first id.
  const second = await server("PUT", "/v1/presences/presence-other-id", {
    userId: "owner",
    status: "online",
    metadata: { source: "second" },
  }, 200);
  assert.equal(second.$id, "presence-rest");
  assert.equal(second.status, "online");
  assert.equal(second.$permissions.length, 4, "a key upsert re-applies the owner default");
  assert.equal((await server("GET", "/v1/presences/presence-other-id", undefined, 404)).code, 404);
  passed("presence_create_get_list_update");

  // ---------------------------------------------------------------------------------------
  // Presence audience: a row is visible only to roles its read permission names.
  // ---------------------------------------------------------------------------------------
  assert.equal((await neighbor("GET", "/v1/presences/presence-rest", undefined, 404)).code, 404);
  const deniedList = await neighbor("GET", listForOwner(), undefined, 200);
  assert.equal(deniedList.total, 0);
  assert.deepEqual(deniedList.presences, []);

  await server("PATCH", "/v1/presences/presence-rest", {
    permissions: ['read("users")', 'update("users")', 'delete("users")'],
  }, 200);
  assert.equal((await neighbor("GET", "/v1/presences/presence-rest", undefined, 200)).$id, "presence-rest");

  // A key is project-scoped: the same secret against another project does not resolve.
  assert.equal((await api(other, "GET", "/v1/presences/presence-rest", undefined, 401, { "x-appwrite-key": key })).code, 401);

  // Start the realtime part from a clean user: one presence row per user means the socket
  // would otherwise adopt the REST row and its id.
  await server("DELETE", "/v1/presences/presence-rest", undefined, 204);
  assert.equal((await server("GET", "/v1/presences/presence-rest", undefined, 404)).code, 404);
  passed("presence_permission_audience");

  // ---------------------------------------------------------------------------------------
  // Realtime presence row, its socket lease and deterministic expiry.
  // ---------------------------------------------------------------------------------------
  const realtimeResponse = await runtime.dispatchFetch(
    "http://127.0.0.1/v1/realtime?project=" + tenant,
    { headers: { Upgrade: "websocket", cookie: encodedCookie } },
  );
  assert.equal(realtimeResponse.status, 101);
  const realtime = realtimeResponse.webSocket;
  assert.ok(realtime);
  const realtimeInbox = [];
  let realtimeClosed = false;
  realtime.addEventListener("message", (event) => realtimeInbox.push(JSON.parse(event.data)));
  realtime.addEventListener("close", () => { realtimeClosed = true; });
  realtime.accept();
  const realtimeReceive = async (predicate) => {
    const deadline = Date.now() + 15_000;
    do {
      const index = realtimeInbox.findIndex(predicate);
      if (index >= 0) return realtimeInbox.splice(index, 1)[0];
      assert.equal(realtimeClosed, false, "realtime socket closed before the expected frame");
      await wait(25);
    } while (Date.now() < deadline);
    throw new Error("realtime frame was not received");
  };

  realtime.send(JSON.stringify({ type: "presence", data: { presenceId: "presence-socket", metadata: {} } }));
  const missingStatus = await realtimeReceive((frame) => frame.type === "error");
  assert.match(missingStatus.data.message, /Payload is not valid\. Status is required/);

  realtime.send(JSON.stringify({
    type: "presence",
    data: { presenceId: "presence-socket", status: "online", metadata: ["not", "an", "object"] },
  }));
  const invalidMetadata = await realtimeReceive((frame) => frame.type === "error");
  assert.match(invalidMetadata.data.message, /metadata: Value must be a valid JSON object/);

  realtime.send(JSON.stringify({
    type: "presence",
    data: { presenceId: "presence-socket", status: "online", permissions: ['read("users")'], metadata: { device: "web" } },
  }));
  const presenceResponse = await realtimeReceive((frame) => frame.type === "response" && frame.data.to === "presence");
  assert.equal(presenceResponse.data.presence.$id, "presence-socket");
  assert.equal(presenceResponse.data.presence.userId, "owner");
  assert.equal(presenceResponse.data.presence.source, "realtime");
  assert.equal((await client("GET", "/v1/presences/presence-socket", undefined, 200)).status, "online");
  assert.ok((await all(
    "SELECT event FROM platform_outbox WHERE (project_id,event)=(?,?)",
    tenant, "presences.presence-socket.upsert",
  )).length === 1);
  // The realtime audience is captured next to the event, from the row's read roles.
  const acl = await get(
    "SELECT a.parent_acl FROM platform_realtime_acl a JOIN platform_outbox e ON e.id=a.outbox_id WHERE (e.project_id,e.event)=(?,?)",
    tenant, "presences.presence-socket.upsert",
  );
  assert.ok(acl, "the presence event carries a realtime ACL");
  assert.ok(acl.parent_acl.includes("read") && acl.parent_acl.includes("users"));

  const hold = await get(
    "SELECT generation,expires_at_ms FROM platform_presence_holds WHERE (project_id,presence_id)=(?,?)",
    tenant, "presence-socket",
  );
  assert.ok(hold);
  const socketPresence = await get(
    "SELECT generation FROM platform_presences WHERE (project_id,id)=(?,?)",
    tenant, "presence-socket",
  );
  assert.equal(hold.generation, socketPresence.generation);
  assert.ok(hold.expires_at_ms > Date.now());

  // Closing the socket releases the lease and deletes the realtime row, as the reference does.
  realtime.close(1000);
  const released = Date.now() + 5_000;
  while (await get("SELECT 1 AS present FROM platform_presences WHERE (project_id,id)=(?,?)", tenant, "presence-socket") && Date.now() < released) {
    await wait(25);
  }
  assert.equal(await get("SELECT 1 AS present FROM platform_presences WHERE (project_id,id)=(?,?)", tenant, "presence-socket"), null);

  // A broker that stops without releasing its hold leaves a realtime row whose lease has
  // lapsed. Reads hide it at once and maintenance deletes it, without waiting 30 days.
  await db.batch([
    stmt(
      "INSERT INTO platform_presences(project_id,id,user_id,generation,revision,expires_at_ms,response) VALUES(?,?,?,?,?,?,?)",
      tenant, "presence-orphan", "neighbor", "orphan-generation", "orphan-revision", Date.now() + 30 * 86_400_000,
      JSON.stringify({
        $id: "presence-orphan", $createdAt: stamp, $updatedAt: stamp,
        $permissions: ['read("user:neighbor")'], userId: "neighbor", source: "realtime",
        status: "online", expiresAt: new Date(Date.now() + 30 * 86_400_000).toISOString(), metadata: {},
      }),
    ),
    stmt(
      "INSERT INTO platform_presence_holds(project_id,socket_id,presence_id,generation,expires_at_ms) VALUES(?,?,?,?,?)",
      tenant, "dead-socket", "presence-orphan", "orphan-generation", Date.now() - 1,
    ),
  ]);
  assert.equal((await server("GET", "/v1/presences/presence-orphan", undefined, 404)).code, 404);
  assert.equal((await server("GET", listFor("neighbor"), undefined, 200)).total, 0, "the orphan is not listed");
  assert.equal((await server("GET", listForOwner(), undefined, 200)).total, 0);
  await (await runtime.getWorker()).scheduled({ scheduledTime: Date.now(), cron: "* * * * *" });
  assert.equal(await get("SELECT 1 AS present FROM platform_presences WHERE (project_id,id)=(?,?)", tenant, "presence-orphan"), null);
  assert.ok((await all(
    "SELECT event FROM platform_outbox WHERE (project_id,event)=(?,?)",
    tenant, "presences.presence-orphan.delete",
  )).length > 0);
  passed("realtime_presence_lease_and_orphan_cleanup");

  // Expiry set through the API removes the presence from reads the moment it lapses, before
  // maintenance runs, and maintenance then deletes the row and emits its delete event.
  const expiresAt = new Date(Date.now() + 4_000).toISOString();
  const expiring = await server("PUT", "/v1/presences/presence-expiring", {
    userId: "owner",
    status: "online",
    expiresAt,
    permissions: ['read("user:owner")'],
  }, 200);
  assert.equal(Date.parse(expiring.expiresAt), Date.parse(expiresAt));
  assert.equal((await server("GET", "/v1/presences/presence-expiring", undefined, 200)).status, "online");
  while (Date.now() <= Date.parse(expiresAt)) await wait(50);
  assert.equal((await server("GET", "/v1/presences/presence-expiring", undefined, 404)).code, 404);
  assert.equal((await server("GET", listForOwner(), undefined, 200)).total, 0);
  await (await runtime.getWorker()).scheduled({ scheduledTime: Date.now(), cron: "* * * * *" });
  assert.equal(await get("SELECT 1 AS present FROM platform_presences WHERE (project_id,id)=(?,?)", tenant, "presence-expiring"), null);
  assert.ok((await all(
    "SELECT event FROM platform_outbox WHERE (project_id,event)=(?,?)",
    tenant, "presences.presence-expiring.delete",
  )).length > 0);
  passed("presence_expiry_disappears");

  // Presence delete through the API returns no content and emits the delete event.
  await server("PUT", "/v1/presences/presence-delete", {
    userId: "owner",
    status: "online",
    permissions: ['read("user:owner")'],
  }, 200);
  await server("DELETE", "/v1/presences/presence-delete", undefined, 204);
  assert.equal((await server("GET", "/v1/presences/presence-delete", undefined, 404)).code, 404);
  assert.equal((await all(
    "SELECT event FROM platform_outbox WHERE (project_id,event)=(?,?)",
    tenant, "presences.presence-delete.delete",
  )).length, 1);
  passed("presence_delete");

  // ---------------------------------------------------------------------------------------
  // MQTT frame helpers.
  // ---------------------------------------------------------------------------------------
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
  function connectFrame(project, client, clean, keepAlive = 60, version = 5, credential = sessionCredential) {
    if (version < 5) {
      return pack(0x10, text("MQTT"), [version, clean ? 2 : 0, keepAlive >>> 8, keepAlive & 255], text(client));
    }
    const properties = Buffer.concat([
      Buffer.from([0x26]), text("projectId"), text(project),
      Buffer.from([0x15]), text("appwrite-session"),
      Buffer.from([0x16]), text(credential),
    ]);
    return pack(0x10, text("MQTT"), [version, clean ? 2 : 0, keepAlive >>> 8, keepAlive & 255, ...length(properties.length)],
      properties, text(client));
  }
  const unauthorized = "The current user is not authorized to perform the requested action.";

  async function connectMqtt(project, clientId, clean, { version = 5, keepAlive = 60, credential = sessionCredential } = {}) {
    const response = await runtime.dispatchFetch("http://127.0.0.1/v1/mqtt", {
      headers: { Upgrade: "websocket", "Sec-WebSocket-Protocol": "mqtt" },
    });
    assert.equal(response.status, 101);
    assert.equal(response.headers.get("Sec-WebSocket-Protocol"), "mqtt");
    const ws = response.webSocket;
    assert.ok(ws);
    const inbox = [];
    const state = { closed: false };
    ws.addEventListener("message", (event) => inbox.push(Buffer.from(event.data)));
    ws.addEventListener("close", () => { state.closed = true; });
    ws.accept();
    const peer = {
      ws,
      state,
      inbox,
      send: (bytes) => ws.send(bytes),
      async next(type, timeout = 20_000) {
        const deadline = Date.now() + timeout;
        do {
          const frame = inbox.shift();
          if (frame) {
            if (type !== undefined) assert.equal(frame[0] >> 4, type, "unexpected MQTT packet");
            return frame;
          }
          assert.equal(state.closed, false, "MQTT connection closed before receiving packet " + type);
          await wait(25);
        } while (Date.now() < deadline);
        throw new Error("MQTT packet was not received: " + type);
      },
      async until(type, timeout = 20_000) {
        const frames = [];
        const deadline = Date.now() + timeout;
        do {
          const frame = inbox.shift();
          if (frame) {
            frames.push(frame);
            if (frame[0] >> 4 === type) return frames;
          } else {
            assert.equal(state.closed, false, "MQTT connection closed before receiving packet " + type);
            await wait(25);
          }
        } while (Date.now() < deadline);
        throw new Error("MQTT packet was not received: " + type);
      },
      async waitClosed() {
        const deadline = Date.now() + 5_000;
        while (!state.closed && Date.now() < deadline) await wait(25);
        assert.equal(state.closed, true, "MQTT broker did not close the connection");
      },
    };
    await peer.send(connectFrame(project, clientId, clean, keepAlive, version, credential));
    return peer;
  }

  async function connectRealtime(cookie, project = tenant) {
    const response = await runtime.dispatchFetch("http://127.0.0.1/v1/realtime?project=" + project, {
      headers: { Upgrade: "websocket", cookie },
    });
    assert.equal(response.status, 101, "realtime upgrade was refused");
    const ws = response.webSocket;
    assert.ok(ws);
    const inbox = [];
    const state = { closed: false };
    ws.addEventListener("message", (event) => inbox.push(JSON.parse(event.data)));
    ws.addEventListener("close", () => { state.closed = true; });
    ws.accept();
    return {
      ws,
      state,
      inbox,
      send: (data) => ws.send(JSON.stringify(data)),
      async receive(predicate, timeout = 15_000) {
        const deadline = Date.now() + timeout;
        do {
          const index = inbox.findIndex(predicate);
          if (index >= 0) return inbox.splice(index, 1)[0];
          assert.equal(state.closed, false, "realtime socket closed before the expected frame");
          await wait(25);
        } while (Date.now() < deadline);
        throw new Error("realtime frame was not received");
      },
      async waitClosed(timeout = 10_000) {
        const deadline = Date.now() + timeout;
        while (!state.closed && Date.now() < deadline) await wait(25);
        assert.equal(state.closed, true, "realtime socket did not close");
      },
    };
  }

  async function waitFor(check, timeout = 5_000) {
    const deadline = Date.now() + timeout;
    while (Date.now() < deadline) {
      if (await check()) return true;
      await wait(25);
    }
    return false;
  }

  const presenceRow = (project, id) =>
    get("SELECT 1 AS present FROM platform_presences WHERE (project_id,id)=(?,?)", project, id);
  const holdCount = (project, id) =>
    get("SELECT count(*) AS total FROM platform_presence_holds WHERE (project_id,presence_id)=(?,?)", project, id);
  const internalPresenceFields = ["hostname", "permissionsHash", "userInternalId", "connections", "secret"];
  const assertPublicPresence = (presence) => {
    for (const field of internalPresenceFields) {
      assert.equal(field in presence, false, "presence payload leaked " + field);
    }
  };

  function connack(reason) {
    const properties = [Buffer.from([0x15]), text("appwrite-session")];
    if (reason === 0x87) properties.push(Buffer.from([0x1f]), text(unauthorized));
    const merged = Buffer.concat(properties);
    return pack(0x20, [0, reason, ...length(merged.length)], merged);
  }

  async function subscribe(peer, filters, packetId) {
    const parts = filters.flatMap(([filter, qos]) => [text(filter), [qos]]);
    await peer.send(pack(0x82, [packetId >>> 8, packetId & 255, 0], ...parts));
  }

  function decodePublish(frame) {
    const body = packetBody(frame);
    const end = 2 + body.readUInt16BE(0);
    const topic = body.toString("utf8", 2, end);
    const qos = (frame[0] >> 1) & 3;
    const dup = (frame[0] & 8) !== 0;
    let offset = end;
    let id = null;
    if (qos > 0) {
      id = body.readUInt16BE(offset);
      offset += 2;
    }
    assert.equal(body[offset], 0, "server PUBLISH carries no properties");
    return { topic, qos, dup, id, value: JSON.parse(body.subarray(offset + 1)) };
  }
  const ping = async (connection) => {
    await connection.send(pack(0xc0));
    return (await connection.until(13)).filter((frame) => frame[0] >> 4 === 3);
  };
  const delivered = async (connection, frames) =>
    frames.length > 0 ? decodePublish(frames[0]) : decodePublish(await connection.next(3));

  // ---------------------------------------------------------------------------------------
  // MQTT connect, cross-project denial and protocol version handling.
  // ---------------------------------------------------------------------------------------
  const crossProject = await connectMqtt(other, "cross-project", true);
  assert.deepEqual(await crossProject.next(2), connack(0x87));
  await crossProject.waitClosed();

  // MQTT 3.1.1 has no enhanced authentication properties, so the reference handler refuses it
  // with the 3.1.1 "not authorized" CONNACK return code (5), not a v5 property block.
  const legacy = await connectMqtt(tenant, "legacy-v4", true, { version: 4 });
  assert.deepEqual(await legacy.next(2), Buffer.from([0x20, 0x02, 0x00, 0x05]));
  await legacy.waitClosed();
  passed("mqtt_connect_and_cross_project_denial");

  const peer = await connectMqtt(tenant, "presence-proof-device", true);
  assert.deepEqual(await peer.next(2), connack(0));

  await subscribe(peer, [
    ["presence-qos0", 1],
    ["presence-qos1", 1],
    ["presence-neighbor", 1],
    ["presence-wildcard", 1],
    ["presence-other", 1],
    ["users/neighbor", 1],
    ["users/owner", 1],
  ], 1);
  let reply = packetBody(await peer.next(9));
  assert.deepEqual([...reply.subarray(0, 3)], [0x00, 0x01, 0x00]);
  assert.deepEqual([...reply.subarray(3)], [0, 1, 0x80, 1, 0x80, 0x80, 1]);

  // A wildcard filter would reach the reserved users/ namespace, so the broker denies it.
  await subscribe(peer, [["#", 1], ["users/+", 1]], 2);
  assert.deepEqual([...packetBody(await peer.next(9)).subarray(3)], [0x80, 0x80]);

  // A QoS 2 request is granted at the topic's QoS 1.
  await subscribe(peer, [["presence-qos1", 2]], 3);
  assert.deepEqual([...packetBody(await peer.next(9)).subarray(3)], [1]);

  // A SUBSCRIBE over the filter quota is refused with the broker's quota diagnostic.
  const quota = await connectMqtt(tenant, "presence-proof-quota", true);
  assert.deepEqual(await quota.next(2), connack(0));
  await subscribe(
    quota,
    Array.from({ length: 9 }, (_, index) => ["presence-qos1-" + index, 1]),
    4,
  );
  const quotaClose = packetBody(await quota.next(14));
  assert.equal(quotaClose[0], 0x97);
  assert.match(quotaClose.toString("utf8"), /at most 8 topic filters/);
  await quota.waitClosed();
  passed("mqtt_subscribe_authorization_and_quotas");

  // ---------------------------------------------------------------------------------------
  // QoS 0 and QoS 1 delivery from the durable publication stream. These are the ledger and
  // publication rows the messaging producer writes (see messaging-dispatch-proof.mjs); inserting
  // them here isolates the broker wire contract from message planning.
  // ---------------------------------------------------------------------------------------
  async function publish({ project = tenant, topicId, messageId, qos, payload }) {
    const row = await get(
      "SELECT CAST(sequence AS TEXT) AS sequence,delivery_sequence FROM platform_messaging_topics WHERE (project_id,id)=(?,?)",
      project, topicId,
    );
    assert.ok(row, "topic must exist before publishing");
    const ledger = "ledger-" + project + "-" + messageId;
    const delivery = row.delivery_sequence + 1;
    await db.batch([
      stmt(
        "INSERT INTO platform_messaging_push_ledger(project_id,id,topic_id,topic_sequence,delivery_sequence,message_id,message_sequence,payload,created_at,updated_at,created_at_ms) VALUES(?,?,?,CAST(? AS INTEGER),?,?,1,?,?,?,?)",
        project, ledger, topicId, row.sequence, delivery, messageId, payload, stamp, stamp, Date.now(),
      ),
      stmt(
        "INSERT INTO platform_messaging_mqtt_publications(project_id,message_id,message_sequence,delivery_key,ledger_id,wire_topic,qos,payload,published_at_ms) VALUES(?,?,1,?,?,?,?,?,?)",
        project, messageId, "delivery-" + messageId, ledger, topicId, qos, payload, Date.now(),
      ),
    ]);
    return delivery;
  }

  await publish({ topicId: "presence-qos0", messageId: "qos0", qos: 0, payload: JSON.stringify({ messageId: "qos0" }) });
  const qos0 = await delivered(peer, await ping(peer));
  assert.equal(qos0.topic, "presence-qos0");
  assert.equal(qos0.qos, 0);
  assert.equal(qos0.id, null);
  assert.equal(qos0.dup, false);
  assert.equal(qos0.value.messageId, "qos0");

  await publish({ topicId: "presence-qos1", messageId: "qos1-a", qos: 1, payload: JSON.stringify({ messageId: "qos1-a" }) });
  const qos1 = await delivered(peer, await ping(peer));
  assert.equal(qos1.topic, "presence-qos1");
  assert.equal(qos1.qos, 1);
  assert.ok(qos1.id > 0);
  assert.equal(qos1.dup, false);
  assert.equal(qos1.value.messageId, "qos1-a");
  await peer.send(pack(0x40, [qos1.id >>> 8, qos1.id & 255]));
  await ping(peer);
  const cursor = () => get(
    "SELECT delivery_sequence FROM platform_mqtt_cursors WHERE (project_id,user_id,client_id,topic)=(?,?,?,?)",
    tenant, "owner", "presence-proof-device", "presence-qos1",
  );
  assert.equal((await cursor()).delivery_sequence, 1);
  passed("mqtt_qos0_qos1_delivery");

  // ---------------------------------------------------------------------------------------
  // Retained delivery: a QoS 1 message published while the device is offline is kept in the
  // push ledger and replayed (DUP set) when the same client id reconnects without a clean
  // start. The reference has no MQTT RETAIN store; this ledger is its retained delivery.
  // ---------------------------------------------------------------------------------------
  peer.ws.close(1000);
  const releasedAt = Date.now() + 5_000;
  while (
    await get("SELECT 1 AS present FROM platform_mqtt_connections WHERE (project_id,user_id,id)=(?,?,?)", tenant, "owner", "presence-proof-device")
    && Date.now() < releasedAt
  ) {
    await wait(25);
  }
  assert.equal(
    await get("SELECT 1 AS present FROM platform_mqtt_connections WHERE (project_id,user_id,id)=(?,?,?)", tenant, "owner", "presence-proof-device"),
    null,
  );

  await publish({ topicId: "presence-qos1", messageId: "qos1-retained", qos: 1, payload: JSON.stringify({ messageId: "qos1-retained" }) });
  const resumed = await connectMqtt(tenant, "presence-proof-device", false);
  assert.deepEqual(await resumed.next(2), connack(0));
  await subscribe(resumed, [["presence-qos1", 1]], 5);
  const replayFrames = [];
  const replayDeadline = Date.now() + 10_000;
  while (
    (!replayFrames.some((frame) => frame[0] >> 4 === 3) || !replayFrames.some((frame) => frame[0] >> 4 === 9))
    && Date.now() < replayDeadline
  ) {
    replayFrames.push(await resumed.next());
  }
  const suback = replayFrames.find((frame) => frame[0] >> 4 === 9);
  const replayedFrame = replayFrames.find((frame) => frame[0] >> 4 === 3);
  assert.ok(suback && replayedFrame, "SUBACK and retained PUBLISH were both received");
  assert.deepEqual([...packetBody(suback).subarray(3)], [1]);
  const replayed = decodePublish(replayedFrame);
  assert.equal(replayed.value.messageId, "qos1-retained");
  assert.equal(replayed.qos, 1);
  assert.equal(replayed.dup, true, "a retained replay is marked DUP");
  await resumed.send(pack(0x40, [replayed.id >>> 8, replayed.id & 255]));
  await ping(resumed);
  assert.equal((await cursor()).delivery_sequence, 2);

  // A PUBLISH from a client is ignored by the reference handler, including its RETAIN flag:
  // nothing is stored and nothing is fanned out.
  const publications = await get("SELECT count(*) AS total FROM platform_messaging_mqtt_publications WHERE project_id=?", tenant);
  await resumed.send(pack(0x31, text("presence-qos1"), [0], "client-retained"));
  const inboundFrames = await ping(resumed);
  await wait(500);
  assert.equal(inboundFrames.length, 0, "an inbound PUBLISH is not fanned out");
  assert.equal(resumed.inbox.length, 0, "an inbound PUBLISH is not fanned out");
  assert.equal(
    (await get("SELECT count(*) AS total FROM platform_messaging_mqtt_publications WHERE project_id=?", tenant)).total,
    publications.total,
  );
  passed("mqtt_retained_replay_and_client_publish_policy");

  // Cross-project denial: each project's subscribers only see that project's topics and
  // publications, and a topic that only exists in the other project is denied by SUBSCRIBE.
  const otherPeer = await connectMqtt(other, "presence-proof-device-b", true, { credential: otherSessionCredential });
  assert.deepEqual(await otherPeer.next(2), connack(0));
  await subscribe(otherPeer, [["presence-qos1", 1]], 8);
  assert.deepEqual([...packetBody(await otherPeer.next(9)).subarray(3)], [1]);

  await publish({ project: other, topicId: "presence-qos1", messageId: "qos1-other-project", qos: 1, payload: JSON.stringify({ messageId: "qos1-other-project" }) });
  const otherDelivery = await delivered(otherPeer, await ping(otherPeer));
  assert.equal(otherDelivery.value.messageId, "qos1-other-project");
  await otherPeer.send(pack(0x40, [otherDelivery.id >>> 8, otherDelivery.id & 255]));
  await ping(otherPeer);

  // The publication above must never reach the project A subscriber, even though both use the
  // same wire topic and both users are subscribers of a topic with that id in their project.
  await ping(resumed);
  await wait(500);
  assert.equal(resumed.inbox.length, 0, "a foreign project publication is not delivered");

  await subscribe(resumed, [["presence-other", 1]], 6);
  assert.deepEqual([...packetBody(await resumed.next(9)).subarray(3)], [0x80]);
  await subscribe(otherPeer, [["presence-wildcard", 1]], 9);
  assert.deepEqual([...packetBody(await otherPeer.next(9)).subarray(3)], [0x80]);

  await publish({ topicId: "presence-qos1", messageId: "qos1-local", qos: 1, payload: JSON.stringify({ messageId: "qos1-local" }) });
  const local = await delivered(resumed, await ping(resumed));
  assert.equal(local.value.messageId, "qos1-local");
  await resumed.send(pack(0x40, [local.id >>> 8, local.id & 255]));
  await ping(resumed);
  await otherPeer.send(pack(0xe0));
  await otherPeer.waitClosed();
  passed("mqtt_cross_project_subscription_denial");

  // ---------------------------------------------------------------------------------------
  // Disconnect keeps the durable session cursor for a later non-clean reconnect.
  // ---------------------------------------------------------------------------------------
  await resumed.send(pack(0xe0));
  await resumed.waitClosed();
  const closedAt = Date.now() + 5_000;
  while (
    await get("SELECT 1 AS present FROM platform_mqtt_connections WHERE (project_id,user_id,id)=(?,?,?)", tenant, "owner", "presence-proof-device")
    && Date.now() < closedAt
  ) {
    await wait(25);
  }
  assert.equal(
    await get("SELECT 1 AS present FROM platform_mqtt_connections WHERE (project_id,user_id,id)=(?,?,?)", tenant, "owner", "presence-proof-device"),
    null,
  );
  assert.equal((await cursor()).delivery_sequence, 3);
  const reconnected = await connectMqtt(tenant, "presence-proof-device", false);
  assert.deepEqual(await reconnected.next(2), connack(0));
  await subscribe(reconnected, [["presence-qos1", 1]], 7);
  assert.deepEqual([...packetBody(await reconnected.next(9)).subarray(3)], [1]);
  await wait(300);
  assert.equal(reconnected.inbox.length, 0, "an acknowledged backlog is not replayed again");
  await reconnected.send(pack(0xe0));
  await reconnected.waitClosed();
  passed("mqtt_disconnect_and_resume");

  // ---------------------------------------------------------------------------------------
  // Session revocation: deleting the credential's session ends its connection at the next
  // packet, stops delivery at once and refuses a reconnect with the same credential.
  // ---------------------------------------------------------------------------------------
  const revoked = await connectMqtt(tenant, "presence-proof-revoked", true, { credential: revokeCredential });
  assert.deepEqual(await revoked.next(2), connack(0));
  await subscribe(revoked, [["presence-wildcard", 1]], 10);
  assert.deepEqual([...packetBody(await revoked.next(9)).subarray(3)], [1]);
  await publish({ topicId: "presence-wildcard", messageId: "revoked-before", qos: 1, payload: JSON.stringify({ messageId: "revoked-before" }) });
  const beforeRevocation = await delivered(revoked, await ping(revoked));
  assert.equal(beforeRevocation.value.messageId, "revoked-before");
  await revoked.send(pack(0x40, [beforeRevocation.id >>> 8, beforeRevocation.id & 255]));
  await ping(revoked);

  await stmt(
    "DELETE FROM platform_sessions WHERE (project_id,user_id,id)=(?,?,?)",
    tenant, "owner", "presence-proof-revoke-session",
  ).run();

  // The first packet after revocation is refused with NOT_AUTHORIZED: a SUBSCRIBE is never
  // acknowledged, so the connection loses its subscription right away.
  try {
    await subscribe(revoked, [["presence-qos1", 1]], 11);
  } catch {
    // The broker may already have closed the socket on its keep-alive pass.
  }
  const revokedFrames = [];
  const revocationDeadline = Date.now() + 10_000;
  while (Date.now() < revocationDeadline) {
    const frame = revoked.inbox.shift();
    if (frame) {
      revokedFrames.push(frame);
    } else if (revoked.state.closed) {
      break;
    } else {
      await wait(25);
    }
  }
  assert.equal(revoked.state.closed, true, "the revoked session's connection was closed");
  assert.equal(
    revokedFrames.some((frame) => frame[0] >> 4 === 9),
    false,
    "a revoked session cannot subscribe",
  );
  const disconnect = revokedFrames.find((frame) => frame[0] >> 4 === 14);
  assert.ok(disconnect, "the revoked session received a DISCONNECT");
  const disconnectBody = packetBody(disconnect);
  assert.equal(disconnectBody[0], 0x87);
  assert.match(disconnectBody.toString("utf8"), /not authorized/);

  // Nothing published after the revocation reaches the closed connection either.
  await publish({ topicId: "presence-wildcard", messageId: "revoked-after", qos: 1, payload: JSON.stringify({ messageId: "revoked-after" }) });
  await wait(300);
  assert.equal(revoked.inbox.length, 0, "a message published after revocation was not delivered");

  const refused = await connectMqtt(tenant, "presence-proof-revoked", false, { credential: revokeCredential });
  assert.deepEqual(await refused.next(2), connack(0x87));
  await refused.waitClosed();
  passed("mqtt_session_revocation");

  // ---------------------------------------------------------------------------------------
  // Presence join, state update and leave across two sockets of one user. The row is keyed by
  // user: a second socket joins it without changing its id or creation date, a state update
  // rewrites it in place, and it disappears only when the last socket leaves. Every payload
  // that leaves the broker is the realtime event shape, without the row's bookkeeping fields.
  // ---------------------------------------------------------------------------------------
  const socketA = await connectRealtime(encodedCookie);
  socketA.send({
    type: "presence",
    data: { presenceId: "presence-join", status: "online", metadata: { device: "web" } },
  });
  const joined = (await socketA.receive((frame) => frame.type === "response" && frame.data.to === "presence"))
    .data.presence;
  assert.equal(joined.$id, "presence-join");
  assert.equal(joined.userId, "owner");
  assert.equal(joined.source, "realtime");
  assert.equal(joined.status, "online");
  assert.deepEqual(joined.metadata, { device: "web" });
  assert.deepEqual(Object.keys(joined).sort(), [
    "$createdAt", "$id", "$permissions", "$updatedAt", "expiresAt", "metadata", "source", "status", "userId",
  ]);
  assertPublicPresence(joined);
  // A realtime presence keeps the reference's 30-day life, not the REST 15-minute default.
  assert.ok(Date.parse(joined.expiresAt) - Date.now() > 29 * 86_400_000);
  assert.deepEqual(joined.$permissions, ['delete("user:owner")', 'read("user:owner")', 'update("user:owner")', 'write("user:owner")']);

  const socketB = await connectRealtime(encodedCookie);
  socketB.send({
    type: "presence",
    data: { presenceId: "presence-join-b", status: "online", metadata: { device: "mobile" } },
  });
  const secondJoin = (await socketB.receive((frame) => frame.type === "response" && frame.data.to === "presence"))
    .data.presence;
  assert.equal(secondJoin.$id, "presence-join", "a second socket joins the user's existing row");
  assert.equal(secondJoin.$createdAt, joined.$createdAt);
  assert.deepEqual(secondJoin.metadata, { device: "mobile" });
  assertPublicPresence(secondJoin);
  assert.equal(
    (await get("SELECT count(*) AS total FROM platform_presences WHERE (project_id,user_id)=(?,?)", tenant, "owner")).total,
    1,
    "one presence row per user",
  );
  assert.equal((await holdCount(tenant, "presence-join")).total, 2, "both sockets hold the row");

  socketA.send({
    type: "presence",
    data: { presenceId: "presence-join", status: "away", metadata: { device: "web", step: 2 } },
  });
  const updatedJoin = (
    await socketA.receive(
      (frame) => frame.type === "response" && frame.data.to === "presence" && frame.data.presence.status === "away",
    )
  ).data.presence;
  assert.equal(updatedJoin.$id, "presence-join", "a state update keeps the row id");
  assert.equal(updatedJoin.$createdAt, joined.$createdAt, "a state update keeps the creation date");
  assert.deepEqual(updatedJoin.metadata, { device: "web", step: 2 });
  assertPublicPresence(updatedJoin);

  // Join and update events are the same payload, and the audience is captured beside each one.
  const upserts = await all(
    "SELECT payload FROM platform_outbox WHERE (project_id,event)=(?,?) ORDER BY id",
    tenant,
    "presences.presence-join.upsert",
  );
  assert.equal(upserts.length, 3, "a join, a second socket and a state update each publish an upsert");
  for (const row of upserts) assertPublicPresence(JSON.parse(row.payload));
  assert.equal(JSON.parse(upserts[2].payload).status, "away");

  // Presence rows are project-scoped: another project's session cannot read or list them.
  assert.equal((await otherClient("GET", "/v1/presences/presence-join", undefined, 404)).code, 404);
  assert.equal((await otherClient("GET", listFor("owner"), undefined, 200)).total, 0);

  // Leaving: the first socket releases its hold, the row survives; the last one takes it away
  // and publishes exactly one delete event carrying the last state.
  socketB.ws.close(1000);
  assert.ok(
    await waitFor(async () => (await holdCount(tenant, "presence-join")).total === 1),
    "a closed socket releases only its own hold",
  );
  assert.ok(await presenceRow(tenant, "presence-join"), "the row survives while another socket holds it");
  assert.equal((await server("GET", "/v1/presences/presence-join", undefined, 200)).status, "away");

  socketA.ws.close(1000);
  assert.ok(
    await waitFor(async () => (await presenceRow(tenant, "presence-join")) === null),
    "the last socket leaving deletes the row",
  );
  assert.equal((await holdCount(tenant, "presence-join")).total, 0);
  const deletedEvent = await get(
    "SELECT payload FROM platform_outbox WHERE (project_id,event)=(?,?)",
    tenant,
    "presences.presence-join.delete",
  );
  assert.ok(deletedEvent, "leaving publishes a delete event");
  const deletedPresence = JSON.parse(deletedEvent.payload);
  assert.equal(deletedPresence.$id, "presence-join");
  assert.equal(deletedPresence.status, "away");
  assertPublicPresence(deletedPresence);
  assert.equal((await server("GET", "/v1/presences/presence-join", undefined, 404)).code, 404);
  passed("presence_join_leave_and_state_updates");

  // ---------------------------------------------------------------------------------------
  // Inbound publish policy: the broker is push-only. QoS 0 is discarded, QoS 1 is acknowledged
  // as having no subscribers so the client stops retrying, and QoS 2 is refused with a
  // DISCONNECT because the broker grants at most QoS 1. Nothing is stored and nothing fans out.
  // ---------------------------------------------------------------------------------------
  const publicationCount = () =>
    get("SELECT count(*) AS total FROM platform_messaging_mqtt_publications WHERE project_id=?", tenant);
  const publicationsBefore = await publicationCount();
  const inbound = await connectMqtt(tenant, "presence-proof-inbound", true);
  assert.deepEqual(await inbound.next(2), connack(0));
  await subscribe(inbound, [["presence-qos0", 1]], 30);
  assert.deepEqual(
    [...packetBody(await inbound.next(9)).subarray(3)],
    [0],
    "a QoS 0 topic grants QoS 0 even when the client asks for QoS 1",
  );
  // A subscription can deliver frames for the topic it just joined; the inbound
  // publish assertions below only concern what the broker does with the client's
  // own publish.
  await wait(200);
  inbound.inbox.length = 0;

  await inbound.send(pack(0x32, text("presence-qos0"), [0, 77, 0], "inbound-qos1"));
  const ackFrames = await inbound.until(4);
  const inboundAck = packetBody(ackFrames.at(-1));
  assert.equal(inboundAck.readUInt16BE(0), 77);
  assert.equal(inboundAck[2], 0x10, "no matching subscribers");
  assert.equal(inboundAck[3], 0, "the acknowledgement carries an empty property block");
  await ping(inbound);
  await wait(300);
  assert.equal(inbound.inbox.length, 0, "an inbound QoS 1 publish is not routed");
  assert.equal((await publicationCount()).total, publicationsBefore.total, "an inbound publish stores nothing");

  await inbound.send(pack(0x34, text("presence-qos1"), [0, 78, 0], "inbound-qos2"));
  const qos2Frames = [];
  const qos2Deadline = Date.now() + 10_000;
  while (Date.now() < qos2Deadline) {
    const frame = inbound.inbox.shift();
    if (frame) {
      qos2Frames.push(frame);
    } else if (inbound.state.closed) {
      break;
    } else {
      await wait(25);
    }
  }
  assert.equal(inbound.state.closed, true, "a QoS 2 publish closes the connection");
  assert.equal(qos2Frames.some((frame) => frame[0] >> 4 === 4), false, "QoS 2 is not acknowledged as delivered");
  const qos2Close = qos2Frames.find((frame) => frame[0] >> 4 === 14);
  assert.ok(qos2Close, "QoS 2 receives a DISCONNECT");
  assert.equal(packetBody(qos2Close)[0], 0x9b);
  assert.match(packetBody(qos2Close).toString("utf8"), /at most QoS 1/);
  passed("mqtt_inbound_publish_acknowledgement");

  // ---------------------------------------------------------------------------------------
  // A QoS 1 PUBACK carrying a failure reason is a negative acknowledgement: the cursor stays
  // below the refused message so the next session replays it (DUP) instead of losing it.
  // ---------------------------------------------------------------------------------------
  const nackCursor = () =>
    get(
      "SELECT delivery_sequence FROM platform_mqtt_cursors WHERE (project_id,user_id,client_id,topic)=(?,?,?,?)",
      tenant,
      "owner",
      "presence-proof-nack",
      "presence-nack",
    );
  const nack = await connectMqtt(tenant, "presence-proof-nack", true);
  assert.deepEqual(await nack.next(2), connack(0));
  await subscribe(nack, [["presence-nack", 1]], 31);
  assert.deepEqual([...packetBody(await nack.next(9)).subarray(3)], [1]);

  await publish({ topicId: "presence-nack", messageId: "nack-1", qos: 1, payload: JSON.stringify({ messageId: "nack-1" }) });
  const refusedDelivery = await delivered(nack, await ping(nack));
  assert.equal(refusedDelivery.qos, 1);
  await nack.send(pack(0x40, [refusedDelivery.id >>> 8, refusedDelivery.id & 255, 0x80, 0]));
  await ping(nack);
  assert.equal((await nackCursor()).delivery_sequence, 0, "a refused delivery does not advance the cursor");
  await nack.send(pack(0xe0));
  await nack.waitClosed();

  await publish({ topicId: "presence-nack", messageId: "nack-2", qos: 1, payload: JSON.stringify({ messageId: "nack-2" }) });
  const nackResumed = await connectMqtt(tenant, "presence-proof-nack", false);
  assert.deepEqual(await nackResumed.next(2), connack(0));
  await subscribe(nackResumed, [["presence-nack", 1]], 32);
  const nackFrames = [];
  const nackDeadline = Date.now() + 10_000;
  while (
    (nackFrames.filter((frame) => frame[0] >> 4 === 3).length < 2
      || !nackFrames.some((frame) => frame[0] >> 4 === 9))
    && Date.now() < nackDeadline
  ) {
    nackFrames.push(await nackResumed.next());
  }
  const replayedNack = nackFrames.filter((frame) => frame[0] >> 4 === 3).map(decodePublish);
  assert.deepEqual(
    replayedNack.map((frame) => frame.value.messageId),
    ["nack-1", "nack-2"],
    "the refused message is replayed before the one that followed it",
  );
  assert.equal(replayedNack[0].dup, true, "a replayed delivery is marked DUP");
  for (const frame of replayedNack) await nackResumed.send(pack(0x40, [frame.id >>> 8, frame.id & 255]));
  await ping(nackResumed);
  assert.equal((await nackCursor()).delivery_sequence, 2, "an accepted replay advances the cursor");
  await nackResumed.send(pack(0xe0));
  await nackResumed.waitClosed();
  passed("mqtt_puback_failure_keeps_message");

  // ---------------------------------------------------------------------------------------
  // A frame whose declared remaining length exceeds the 64,000-byte server maximum is
  // PKT_TOO_LARGE (0x95), not a malformed packet (0x81).
  // ---------------------------------------------------------------------------------------
  const oversize = await connectMqtt(tenant, "presence-proof-oversize", true);
  assert.deepEqual(await oversize.next(2), connack(0));
  await oversize.send(Buffer.from([0x30, 0xe9, 0xfb, 0x03]));
  const oversizeFrames = [];
  const oversizeDeadline = Date.now() + 10_000;
  while (Date.now() < oversizeDeadline) {
    const frame = oversize.inbox.shift();
    if (frame) {
      oversizeFrames.push(frame);
    } else if (oversize.state.closed) {
      break;
    } else {
      await wait(25);
    }
  }
  assert.equal(oversize.state.closed, true);
  const oversizeClose = oversizeFrames.find((frame) => frame[0] >> 4 === 14);
  assert.ok(oversizeClose, "the oversize frame receives a DISCONNECT");
  assert.equal(packetBody(oversizeClose)[0], 0x95, "packet too large, not malformed");
  passed("mqtt_oversize_packet_close");

  // ---------------------------------------------------------------------------------------
  // Device revocation. Deleting the account device deletes the sessions it holds; a live MQTT
  // connection on that session is closed at its next PINGREQ, a reconnect is refused, and the
  // realtime socket on the same session closes and releases its presence row.
  // ---------------------------------------------------------------------------------------
  const deviceResponse = await runtime.dispatchFetch("http://127.0.0.1/v1/account/devices", {
    method: "POST",
    headers: { "x-appwrite-project": tenant, cookie: deviceSessionCookie },
  });
  const deviceText = await deviceResponse.text();
  assert.equal(deviceResponse.status, 201, "POST /v1/account/devices -> " + deviceResponse.status + " " + deviceText);
  const device = JSON.parse(deviceText);
  const deviceCredential = JSON.parse(deviceResponse.headers.get("x-fallback-cookies"))["a_device_" + tenant];
  assert.ok(deviceCredential, "the device credential was issued");
  assert.equal(
    (await get(
      "SELECT device_id FROM platform_sessions WHERE (project_id,user_id,id)=(?,?,?)",
      tenant,
      "deviceowner",
      "presence-proof-device-session",
    )).device_id,
    device.$id,
    "the device adopts the session it was created with",
  );

  const deviceSocket = await connectRealtime(deviceSessionCookie);
  deviceSocket.send({ type: "presence", data: { presenceId: "presence-device", status: "online" } });
  const devicePresence = (
    await deviceSocket.receive((frame) => frame.type === "response" && frame.data.to === "presence")
  ).data.presence;
  assert.equal(devicePresence.userId, "deviceowner");
  assert.equal((await holdCount(tenant, "presence-device")).total, 1);

  const deviceMqtt = await connectMqtt(tenant, "presence-proof-device-revoked", true, {
    credential: deviceSessionCredential,
  });
  assert.deepEqual(await deviceMqtt.next(2), connack(0));
  await subscribe(deviceMqtt, [["users/deviceowner", 1]], 33);
  assert.deepEqual([...packetBody(await deviceMqtt.next(9)).subarray(3)], [1]);
  await ping(deviceMqtt);

  const deletedDevice = await runtime.dispatchFetch(
    "http://127.0.0.1/v1/account/devices/" + device.$id,
    { method: "DELETE", headers: { "x-appwrite-project": tenant, cookie: "a_device_" + tenant + "=" + deviceCredential } },
  );
  assert.equal(deletedDevice.status, 204, "DELETE /v1/account/devices -> " + deletedDevice.status);
  await deletedDevice.text();
  assert.equal(
    await get(
      "SELECT 1 AS present FROM platform_sessions WHERE (project_id,user_id,id)=(?,?,?)",
      tenant,
      "deviceowner",
      "presence-proof-device-session",
    ),
    null,
    "revoking the device deletes its session",
  );

  // The PINGREQ is refused instead of answered: a revoked credential never gets a PINGRESP.
  try {
    await deviceMqtt.send(pack(0xc0));
  } catch {
    // The revocation pass may have closed the socket before the ping was sent.
  }
  const deviceFrames = [];
  const deviceDeadline = Date.now() + 10_000;
  while (Date.now() < deviceDeadline) {
    const frame = deviceMqtt.inbox.shift();
    if (frame) {
      deviceFrames.push(frame);
    } else if (deviceMqtt.state.closed) {
      break;
    } else {
      await wait(25);
    }
  }
  assert.equal(deviceMqtt.state.closed, true, "the revoked device's MQTT connection was closed");
  assert.equal(
    deviceFrames.some((frame) => frame[0] >> 4 === 13),
    false,
    "a revoked credential receives no PINGRESP",
  );
  const deviceClose = deviceFrames.find((frame) => frame[0] >> 4 === 14);
  assert.ok(deviceClose, "the revoked device receives a DISCONNECT");
  assert.equal(packetBody(deviceClose)[0], 0x87);

  const refusedDevice = await connectMqtt(tenant, "presence-proof-device-refused", false, {
    credential: deviceSessionCredential,
  });
  assert.deepEqual(await refusedDevice.next(2), connack(0x87));
  await refusedDevice.waitClosed();

  // The realtime socket on the revoked session is closed by the broker on its next pass, and
  // closing it releases the presence hold and publishes the offline delete event.
  const deviceError = await deviceSocket.receive((frame) => frame.type === "error", 25_000);
  assert.equal(deviceError.data.code, 401);
  await deviceSocket.waitClosed();
  assert.ok(
    await waitFor(async () => (await presenceRow(tenant, "presence-device")) === null, 10_000),
    "the revoked session's presence row was released",
  );
  assert.equal((await holdCount(tenant, "presence-device")).total, 0);
  const deviceDeleteEvent = await get(
    "SELECT payload FROM platform_outbox WHERE (project_id,event)=(?,?)",
    tenant,
    "presences.presence-device.delete",
  );
  assert.ok(deviceDeleteEvent, "the revoked session's presence delete event was published");
  assertPublicPresence(JSON.parse(deviceDeleteEvent.payload));
  assert.equal((await server("GET", "/v1/presences/presence-device", undefined, 404)).code, 404);
  passed("device_revocation_closes_sessions");

  process.stdout.write(JSON.stringify({
    suite: "presences-mqtt-proof",
    scope: "candidate",
    status: "passed",
    scenarios: scenarioResults,
  }) + "\n");
} finally {
  await runtime.dispose();
}