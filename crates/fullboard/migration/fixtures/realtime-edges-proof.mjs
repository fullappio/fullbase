// Realtime edge-case proof.
//
// Exercises the limits, guest policy, minimum-factor enforcement, subscription
// query validation, frame limits, presence release and the console live tail
// (authorization, event families, payload shape and termination) that
// docs/e2e-coverage.md lists as missing realtime scenarios.
//
// Usage, from the repository root:
//
//   cargo +1.99.1 build -p fullboard-migration --offline
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//   cd ../../..
//   node crates/fullboard/migration/fixtures/realtime-edges-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-realtime-edges-state
//
// The second argument is a scratch persistence directory: the proof recreates
// it, applies crates/fullboard/worker/migrations and the fixture state SQL, then
// boots Miniflare. Only Miniflare's local bindings are used; no network or
// third-party service is contacted.
//
// The manifests are executed with the real `fullboard-migration realtime-proof`
// runner against the seeded Miniflare origin. Behaviours the runner cannot
// express as a manifest step (invalid JSON, binary frames, the 120-message rate
// limit and the 128-guest cap) are checked directly below and reported as
// proof scenarios.

import assert from "node:assert/strict";
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { spawn } from "node:child_process";
import { setTimeout as wait } from "node:timers/promises";

const [bundle, stateArgument, runnerArgument] = process.argv.slice(2);
if (!bundle) {
  throw new Error(
    "Usage: node realtime-edges-proof.mjs <worker bundle> [scratch state directory] [migration binary]",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const repository = resolve(new URL("../../../../", import.meta.url).pathname);
const bundleDirectory = resolve(bundle);
const stateDirectory = stateArgument ? resolve(stateArgument) : mkdtempSync(join(tmpdir(), "realtime-edges-proof-"));
const migrationsDirectory = new URL("../../worker/migrations/", import.meta.url);
const stateSql = new URL("./realtime-edges-state.sql", import.meta.url);
const manifestDirectory = new URL("../scenarios/", import.meta.url);
const runner = runnerArgument ?? resolve(repository, "target/debug/fullboard-migration");
const databaseId = "00000000-0000-0000-0000-000000000000";
const eventsQueue = "realtime-edges-events";
const project = "parity-realtime-edges";
const denyProject = "parity-realtime-edges-deny";
const guestLimitProject = "parity-realtime-edges-guest-limit";
const key = "standard_parity_realtime_edges";
const session = (id, secret) => Buffer.from(JSON.stringify({ id, secret })).toString("base64");
const scenarioResults = [];
const passed = (scenario) => scenarioResults.push({ id: "realtime-edges-proof:" + scenario, status: "passed" });

if (!existsSync(runner)) {
  throw new Error(`missing migration runner at ${runner}; run cargo build -p fullboard-migration --offline first`);
}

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
    queueProducers: { EVENTS: eventsQueue },
    queueConsumers: { [eventsQueue]: { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime" },
    bindings: {
      _APP_OPENSSL_KEY_V1: "synthetic-realtime-edges-fixture-key",
      _APP_OPTIONS_ABUSE: "disabled",
    },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    outboundService() {
      return new Response("Outbound traffic disabled", { status: 503 });
    },
  });
}

/** Boot Miniflare on a migrated and seeded D1 database. */
async function start() {
  let runtime = new Miniflare(options());
  try {
    const db = await runtime.getD1Database("PLATFORM");
    const migrated = await db
      .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name='platform_presences'")
      .first();
    if (migrated) return runtime;
  } finally {
    await runtime.dispose();
  }

  const directory = resolve(stateDirectory, "d1/miniflare-D1DatabaseObject");
  const file = readdirSync(directory).find((name) => name.endsWith(".sqlite") && name !== "metadata.sqlite");
  assert.ok(file, "Miniflare did not create a D1 database file");
  const sqlite = new DatabaseSync(resolve(directory, file));
  try {
    sqlite.exec("PRAGMA foreign_keys=ON;");
    for (const name of readdirSync(migrationsDirectory).filter((name) => name.endsWith(".sql")).sort()) {
      sqlite.exec(readFileSync(new URL(name, migrationsDirectory), "utf8"));
    }
    sqlite.exec(readFileSync(stateSql, "utf8"));
  } finally {
    sqlite.close();
  }

  runtime = new Miniflare(options());
  const db = await runtime.getD1Database("PLATFORM");
  const seeded = await db.prepare("SELECT count(*) AS total FROM platform_projects WHERE id = ?").bind(project).first();
  assert.equal(seeded.total, 1, "the fixture state was not applied");
  return runtime;
}

/** Run one manifest through the real migration runner and collect its records. */
async function runManifest(name, baseUrl) {
  const manifest = new URL(name, manifestDirectory).pathname;
  const result = await new Promise((settle) => {
    const child = spawn(runner, ["realtime-proof", baseUrl, manifest], {
      stdio: ["ignore", "pipe", "pipe"],
      timeout: 300_000,
    });
    let stdout = "";
    let stderr = "";
    child.stdout.setEncoding("utf8");
    child.stderr.setEncoding("utf8");
    child.stdout.on("data", (chunk) => (stdout += chunk));
    child.stderr.on("data", (chunk) => (stderr += chunk));
    child.on("close", (status) => settle({ stdout, stderr, status }));
  });
  const records = result.stdout
    .split("\n")
    .filter((line) => line.trim() !== "")
    .map((line) => JSON.parse(line));
  const failed = records.filter((record) => record.state !== "passed");
  assert.equal(
    failed.length,
    0,
    `${name} failed: ${JSON.stringify(failed)}\n${result.stderr ?? ""}`,
  );
  assert.equal(result.status, 0, `${name} exited ${result.status}: ${result.stderr ?? ""}`);
  assert.ok(records.length > 0, `${name} produced no scenario record`);
  scenarioResults.push(...records.map((record) => ({ id: record.id, status: "passed" })));
}

function websocket(runtime, path, headers = {}) {
  return runtime.dispatchFetch("http://127.0.0.1" + path, {
    headers: { Upgrade: "websocket", ...headers },
  });
}

async function connect(runtime, path, headers = {}) {
  const response = await websocket(runtime, path, headers);
  assert.equal(response.status, 101, "WebSocket upgrade was refused");
  const socket = response.webSocket;
  assert.ok(socket);
  const inbox = [];
  const state = { closed: false, closeCode: null };
  socket.addEventListener("message", (event) => {
    inbox.push(typeof event.data === "string" ? JSON.parse(event.data) : event.data);
  });
  socket.addEventListener("close", (event) => {
    state.closed = true;
    state.closeCode = event.code;
  });
  socket.accept();
  return {
    socket,
    state,
    inbox,
    send: (value) => socket.send(typeof value === "string" ? value : JSON.stringify(value)),
    async next(predicate, timeout = 20_000) {
      const deadline = Date.now() + timeout;
      do {
        const index = inbox.findIndex(predicate);
        if (index >= 0) return inbox.splice(index, 1)[0];
        await wait(10);
      } while (Date.now() < deadline);
      throw new Error("expected realtime frame was not received");
    },
    async untilClosed(timeout = 10_000) {
      const deadline = Date.now() + timeout;
      while (!state.closed && Date.now() < deadline) await wait(10);
      assert.equal(state.closed, true, "realtime socket did not close");
    },
    close() {
      socket.close(1000);
    },
  };
}

rmSync(stateDirectory, { recursive: true, force: true });
const runtime = await start();
try {
  const url = await runtime.ready;
  const baseUrl = url.origin;
  const db = await runtime.getD1Database("PLATFORM");
  const stmt = (sql, ...values) => db.prepare(sql).bind(...values);
  const get = (sql, ...values) => stmt(sql, ...values).first();
  const all = (sql, ...values) => stmt(sql, ...values).all().then((page) => page.results);
  const api = async (projectId, method, path, body, status, headers = {}) => {
    const requestHeaders = { "x-appwrite-project": projectId, ...headers };
    if (body !== undefined) requestHeaders["content-type"] = "application/json";
    const response = await runtime.dispatchFetch("http://127.0.0.1" + path, {
      method,
      headers: requestHeaders,
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    const text = await response.text();
    assert.equal(response.status, status, method + " " + path + " -> " + response.status + " " + text);
    return text === "" ? null : JSON.parse(text);
  };
  const server = (method, path, body, status) =>
    api(project, method, path, body, status, { "x-appwrite-key": key });

  // -------------------------------------------------------------------------------------
  // Manifests: each one declares its expected frames, refusals and close codes.
  // -------------------------------------------------------------------------------------
  await runManifest("realtime-guest-policy.json", baseUrl);
  await runManifest("realtime-connection-limits.json", baseUrl);
  await runManifest("realtime-limits.json", baseUrl);
  await runManifest("realtime-subscription-limits-proof.json", baseUrl);
  await runManifest("realtime-frame-limits-proof.json", baseUrl);
  await runManifest("realtime-minimum-factors-proof.json", baseUrl);
  await runManifest("realtime-presence-release-proof.json", baseUrl);
  await runManifest("realtime-console-tail-proof.json", baseUrl);

  // -------------------------------------------------------------------------------------
  // Invalid JSON and binary frames cannot be expressed as a manifest step.
  // -------------------------------------------------------------------------------------
  const raw = await connect(runtime, "/v1/realtime?project=" + project);
  await raw.next((frame) => frame.type === "connected");
  raw.socket.send("{not json");
  const malformed = await raw.next((frame) => frame.type === "error");
  assert.equal(malformed.data.code, 1003);
  assert.equal(malformed.data.message, "Message format is not valid.");
  raw.socket.send(Buffer.from("binary frame"));
  const binary = await raw.next((frame) => frame.type === "error");
  assert.equal(binary.data.code, 1003);
  assert.equal(binary.data.message, "Message format is not valid.");
  raw.send({ type: "ping" });
  assert.equal((await raw.next((frame) => frame.type === "pong")).type, "pong");
  raw.close();
  passed("invalid_json_and_binary_frames");

  // -------------------------------------------------------------------------------------
  // The 120-message minute budget answers 1013 and closes the socket.
  // -------------------------------------------------------------------------------------
  const untilNextMinute = 60_000 - (Date.now() % 60_000);
  if (untilNextMinute < 5_000) await wait(untilNextMinute + 100);
  const limited = await connect(runtime, "/v1/realtime?project=" + project);
  await limited.next((frame) => frame.type === "connected");
  for (let index = 0; index < 130; index++) limited.send({ type: "ping" });
  const rateError = await limited.next(
    (frame) => frame.type === "error" && frame.data.code === 1013,
    20_000,
  );
  assert.equal(rateError.data.message, "Too many messages.");
  await limited.untilClosed();
  assert.equal(limited.state.closeCode, 1013);
  passed("message_rate_limit");

  // -------------------------------------------------------------------------------------
  // 128 guest sockets per address/project, and a closed socket frees its slot.
  // -------------------------------------------------------------------------------------
  const guests = [];
  for (let index = 0; index < 128; index++) {
    const guest = await connect(runtime, "/v1/realtime?project=" + guestLimitProject);
    await guest.next((frame) => frame.type === "connected");
    guests.push(guest);
  }
  const refused = await connect(runtime, "/v1/realtime?project=" + guestLimitProject);
  const guestRefusal = await refused.next((frame) => frame.type === "error");
  assert.equal(guestRefusal.data.code, 1008);
  assert.equal(
    guestRefusal.data.message,
    "Too many open connections. Close an existing connection and try again.",
  );
  await refused.untilClosed();
  guests.pop().close();
  let replacement = null;
  const deadline = Date.now() + 10_000;
  while (replacement === null && Date.now() < deadline) {
    const attempt = await connect(runtime, "/v1/realtime?project=" + guestLimitProject);
    const first = await attempt.next((frame) => frame.type === "connected" || frame.type === "error", 5_000);
    if (first.type === "connected") {
      replacement = attempt;
    } else {
      await attempt.untilClosed();
      await wait(50);
    }
  }
  assert.ok(replacement, "a closed guest connection did not free its slot");
  for (const guest of guests) guest.close();
  replacement.close();
  passed("guest_connection_limit_and_slot_reuse");

  // -------------------------------------------------------------------------------------
  // Presence rows and holds are gone after disconnect and after revocation.
  // -------------------------------------------------------------------------------------
  assert.equal(
    await get("SELECT 1 AS present FROM platform_presences WHERE (project_id,id)=(?,?)", project, "edge-presence-socket"),
    null,
  );
  assert.equal(
    await get("SELECT 1 AS present FROM platform_presences WHERE (project_id,id)=(?,?)", project, "edge-revoke-socket"),
    null,
  );
  assert.equal(
    (
      await get(
        "SELECT count(*) AS total FROM platform_presence_holds WHERE project_id=? AND presence_id IN (?,?)",
        project,
        "edge-presence-socket",
        "edge-revoke-socket",
      )
    ).total,
    0,
  );
  assert.equal(
    (
      await get(
        "SELECT count(*) AS total FROM platform_outbox WHERE project_id=? AND event IN (?,?)",
        project,
        "presences.edge-presence-socket.delete",
        "presences.edge-revoke-socket.delete",
      )
    ).total,
    2,
  );
  passed("presence_release_rows_and_events");

  // -------------------------------------------------------------------------------------
  // Raising the account's factor requirement ends a live session and releases presence.
  // -------------------------------------------------------------------------------------
  const raised = await connect(runtime, "/v1/realtime?project=" + project, {
    "x-appwrite-session": session("edge-raise", "edge-raise-secret"),
  });
  await raised.next((frame) => frame.type === "connected");
  raised.send({
    type: "presence",
    data: { presenceId: "edge-raise-socket", status: "online", permissions: ['read("any")'], metadata: {} },
  });
  await raised.next((frame) => frame.type === "response" && frame.data.to === "presence");
  await stmt(
    "UPDATE platform_users SET account_profile=json_set(account_profile, '$.mfa', json('true')) WHERE (project_id,id)=(?,?)",
    project,
    "edge-raise",
  ).run();
  await server("PATCH", "/v1/users/edge-raise/name", { name: "Edge Raise Updated" }, 200);
  assert.equal(
    (await get("SELECT minimum_factors AS factors FROM platform_users WHERE (project_id,id)=(?,?)", project, "edge-raise")).factors,
    2,
  );
  const raiseError = await raised.next((frame) => frame.type === "error", 20_000);
  assert.equal(raiseError.data.code, 401);
  await raised.untilClosed();
  assert.equal(
    await get("SELECT 1 AS present FROM platform_presences WHERE (project_id,id)=(?,?)", project, "edge-raise-socket"),
    null,
  );
  passed("minimum_factors_raised_mid_session");

  // -------------------------------------------------------------------------------------
  // Console live tail: metadata shape, event families, and termination when the
  // membership behind the admin-mode socket goes away. The manifests above prove
  // authorization, refusal and delivery; these checks need D1 mutations or frame
  // assertions the manifest runner cannot express.
  // -------------------------------------------------------------------------------------
  const tailProject = "parity-realtime-tail";
  const tailTeam = "parity-realtime-tail-org";
  const tailCookie = "a_session_console=" + session("edge-console", "edge-console-secret");
  const tailHeaders = { cookie: tailCookie, "x-appwrite-mode": "admin" };
  const openTail = async () => {
    const socket = await connect(runtime, "/v1/realtime?project=" + tailProject, tailHeaders);
    const connected = await socket.next((frame) => frame.type === "connected");
    assert.equal(connected.data.user.$id, "edge-console");
    socket.send({
      type: "subscribe",
      data: [{ subscriptionId: "tail", channels: ["console.tail." + tailProject] }],
    });
    const response = await socket.next((frame) => frame.type === "response" && frame.data.to === "subscribe");
    assert.equal(response.data.success, true);
    assert.deepEqual(response.data.subscriptions[0].channels, ["console.tail." + tailProject]);
    return socket;
  };
  const nextTail = (socket, event) =>
    socket.next(
      (frame) =>
        frame.type === "event" &&
        frame.data.events?.[0] === "console.tail" &&
        frame.data.payload?.some((entry) => entry.event === event),
    );
  const tailedEvent = (frame, event) =>
    frame.type === "event" &&
    frame.data.events?.[0] === "console.tail" &&
    frame.data.payload.some((entry) => entry.event === event);
  const createTailUser = async (id) =>
    api(
      tailProject,
      "POST",
      "/v1/users",
      { userId: id, email: id + "@parity.test", password: "password" },
      201,
      { "x-appwrite-key": key },
    );

  const tail = await openTail();
  await createTailUser("tail-shape-1");
  const shapeFrame = await nextTail(tail, "users.tail-shape-1.create");
  const shape = shapeFrame.data.payload.find((entry) => entry.event === "users.tail-shape-1.create");
  assert.deepEqual(Object.keys(shape).sort(), [
    "action",
    "event",
    "resourceId",
    "timestamp",
    "type",
    "userId",
  ]);
  assert.equal(shape.type, "users");
  assert.equal(shape.action, "create");
  assert.equal(shape.resourceId, "tail-shape-1");
  assert.equal(typeof shape.timestamp, "string");
  const shapeText = JSON.stringify(shapeFrame);
  for (const secret of ['"$permissions"', '"password"', '"hash"', '"secret"', '"email"']) {
    assert.equal(shapeText.includes(secret), false, "tail metadata leaked " + secret);
  }
  passed("console_tail_metadata_shape");

  await api(
    tailProject,
    "POST",
    "/v1/databases/tail-db/collections/tail-items/attributes/string",
    { key: "note", size: 64, required: false },
    202,
    { "x-appwrite-key": key },
  );
  const schemaFrame = await nextTail(
    tail,
    "databases.tail-db.collections.tail-items.attributes.note.create",
  );
  const schema = schemaFrame.data.payload.find(
    (entry) => entry.event === "databases.tail-db.collections.tail-items.attributes.note.create",
  );
  assert.equal(schema.type, "databases");
  assert.equal(schema.action, "create");
  assert.equal(schema.databaseId, "tail-db");
  assert.equal(schema.collectionId, "tail-items");
  assert.equal(schema.resourceId, null);
  assert.equal(JSON.stringify(schemaFrame).includes('"size"'), false, "tail metadata copied the definition");
  passed("console_tail_schema_family");
  tail.close();

  // A project transfer changes who may read it; the next delivery ends the tail.
  const transferred = await openTail();
  await stmt(
    "UPDATE platform_projects SET project_metadata=json_set(project_metadata, '$.teamId', 'parity-realtime-tail-other') WHERE id=?",
    tailProject,
  ).run();
  await createTailUser("tail-transfer-1");
  const transferError = await transferred.next((frame) => frame.type === "error", 20_000);
  assert.equal(transferError.data.code, 401);
  await transferred.untilClosed();
  assert.equal(transferred.state.closeCode, 1008);
  assert.equal(
    transferred.inbox.some((frame) => tailedEvent(frame, "users.tail-transfer-1.create")),
    false,
    "the tail kept streaming after the project was transferred",
  );
  await stmt(
    "UPDATE platform_projects SET project_metadata=json_set(project_metadata, '$.teamId', ?) WHERE id=?",
    tailTeam,
    tailProject,
  ).run();
  passed("console_tail_ends_on_project_transfer");

  // Removing the membership the admin-mode socket was granted for ends it too.
  const revoked = await openTail();
  await createTailUser("tail-revoke-1");
  await nextTail(revoked, "users.tail-revoke-1.create");
  await stmt(
    "DELETE FROM platform_memberships WHERE (project_id,team_id,user_id)=(?,?,?)",
    "console",
    tailTeam,
    "edge-console",
  ).run();
  await createTailUser("tail-revoke-2");
  const revokedError = await revoked.next((frame) => frame.type === "error", 20_000);
  assert.equal(revokedError.data.code, 401);
  await revoked.untilClosed();
  assert.equal(revoked.state.closeCode, 1008);
  assert.equal(
    revoked.inbox.some((frame) => tailedEvent(frame, "users.tail-revoke-2.create")),
    false,
    "the tail kept streaming after its membership was removed",
  );
  passed("console_tail_ends_on_membership_loss");

  process.stdout.write(
    JSON.stringify({
      suite: "realtime-edges-proof",
      scope: "candidate",
      status: "passed",
      scenarios: scenarioResults,
      residual: [
        "console tail sampling: the Worker streams every pending outbox row and does not implement the reference's per-tail token bucket or `console.tail.stats` frames",
      ],
    }) + "\n",
  );
} finally {
  await runtime.dispose();
}