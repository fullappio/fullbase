// Shared write-throughput proof.
//
// The reference declares a throughput limit on 85 non-account routes. The
// Worker applies one bounded counter in `access::require_project` for the
// route families that had none: database creates/updates (120/min), deletes
// (60/min), storage file writes and token writes (60/min). Teams memberships
// keep their existing `Kind::TeamInvitation` counter.
//
// This proof exercises the shared counter through the records routes:
//   - 120 session document creates are allowed, the 121st gets the reference
//     429 payload and X-RateLimit-* / Retry-After headers
//   - a second user and a second project keep independent counters
//   - a second IP keeps an independent guest counter
//   - deleting the window rows resets the counter (the `prune` boundary)
//   - project keys stay trusted with throughput, matching the reference
//
// Modules that own a route should replace the shared class with the reference
// route label and apply the reservation's success headers. See the integration
// lines reported with this change.
//
// Usage, after building the Worker bundle:
//
//   node crates/fullboard/migration/fixtures/abuse-writes-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-abuse-writes-state

import assert from "node:assert/strict";
import { rmSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { migrate, sha256, sessionCredential } from "./worker-harness.mjs";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node abuse-writes-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const migrations = process.env.FULLBOARD_MIGRATIONS_DIR ?? resolve(here, "../../worker/migrations");

const projectA = "writes-a";
const projectB = "writes-b";
const stamp = "2026-01-01T00:00:00.000+00:00";
const now = Date.now();
const database = "writes-db";
const collection = "writes-items";
const keySecret = "standard_writes_operator";
const limit = 120;
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "abuse-writes-proof:" + scenario, status: "passed" });

rmSync(dataDirectory, { recursive: true, force: true });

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
    queueProducers: { EVENTS: "abuse-writes-events" },
    queueConsumers: { "abuse-writes-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_OPENSSL_KEY_V1: "synthetic-writes-proof-instance-key",
      _APP_OPENSSL_KEY_CURRENT: "1",
      _APP_OPTIONS_FORCE_HTTPS: "disabled",
      _APP_OPTIONS_ABUSE: "enabled",
    },
  }),
);

try {
  const db = await runtime.getD1Database("PLATFORM");
  await migrate(db, migrations);
  const exec = (sql, ...values) => db.prepare(sql).bind(...values).run();

  for (const project of [projectA, projectB]) {
    await exec(
      "INSERT INTO platform_projects(id,rest_enabled,graphql_enabled,locale_enabled,account_enabled,services,auth_policy,project_metadata) VALUES(?,1,1,1,1,'{}','{}','{}')",
      project,
    );
    await exec(
      "INSERT INTO platform_project_keys(project_id,secret_digest,scopes,expires_at_ms,id,profile,ephemeral) VALUES(?,?,?,?,?,?,0)",
      project,
      sha256(keySecret),
      JSON.stringify([
        "databases.read",
        "databases.write",
        "collections.read",
        "collections.write",
        "documents.read",
        "documents.write",
      ]),
      null,
      `operator-${project}`,
      JSON.stringify({ $id: `operator-${project}`, name: "operator", accessedAt: "", sdks: [] }),
    );
  }

  const users = [
    [projectA, "writes-user-one"],
    [projectA, "writes-user-two"],
    [projectB, "writes-user-one"],
  ];
  const sessions = {};
  for (const [project, id] of users) {
    const profile = {
      $id: id,
      $createdAt: stamp,
      $updatedAt: stamp,
      name: id,
      email: `${id}@example.test`,
      emailVerification: true,
      phone: "",
      phoneVerification: false,
      labels: [],
      status: true,
      mfa: false,
      prefs: {},
    };
    await exec(
      "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile,email) VALUES(?,?,1,0,1,'{}',?,?)",
      project,
      id,
      JSON.stringify(profile),
      `${project}.${id}@example.test`,
    );
    const secret = `synthetic-${project}-${id}-secret`;
    await exec(
      "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) VALUES(?,?,?,?,?,?,1)",
      project,
      id,
      `${id}-session`,
      sha256(secret),
      now - 60_000,
      now + 86_400_000,
    );
    sessions[`${project}/${id}`] = sessionCredential(id, secret);
  }

  async function request(method, path, options = {}) {
    const { project = projectA, key, session, ip, body, headers = {} } = options;
    const merged = { "x-appwrite-project": project, ...headers };
    if (key) merged["x-appwrite-key"] = key;
    if (session) merged["x-appwrite-session"] = session;
    if (ip) merged["cf-connecting-ip"] = ip;
    if (body !== undefined) merged["content-type"] = "application/json";
    const response = await runtime.dispatchFetch("http://127.0.0.1" + path, {
      method,
      headers: merged,
      body: body === undefined ? undefined : JSON.stringify(body),
      redirect: "manual",
    });
    const text = await response.text();
    let json = null;
    try {
      json = text ? JSON.parse(text) : null;
    } catch {
      json = null;
    }
    return { status: response.status, headers: response.headers, text, json };
  }

  function expect(response, status, type, label) {
    assert.equal(response.status, status, `${label}: expected ${status}, got ${response.status}: ${response.text}`);
    if (type) {
      assert.equal(response.json?.type, type, `${label}: expected type ${type}, got ${JSON.stringify(response.json)}`);
    }
    passed(label);
    return response;
  }

  function limitedResponse(response, label) {
    expect(response, 429, "general_rate_limit_exceeded", label);
    assert.equal(
      response.json.message,
      "Rate limit for the current endpoint has been exceeded. Please try again after some time.",
      `${label}: reference message`,
    );
    assert.equal(response.json.code, 429, `${label}: code`);
    assert.equal(response.headers.get("x-ratelimit-limit"), String(limit), `${label}: limit header`);
    assert.equal(response.headers.get("x-ratelimit-remaining"), "0", `${label}: remaining header`);
    const retry = Number(response.headers.get("retry-after"));
    assert.ok(Number.isInteger(retry) && retry > 0 && retry <= 60, `${label}: retry-after ${retry}`);
    const reset = Number(response.headers.get("x-ratelimit-reset"));
    const seconds = Math.floor(Date.now() / 1000);
    assert.ok(Number.isInteger(reset) && reset >= seconds && reset <= seconds + 65, `${label}: reset ${reset}`);
  }

  async function createDatabase(project) {
    expect(
      await request("POST", "/v1/databases", {
        project,
        key: keySecret,
        body: { databaseId: database, name: "Writes" },
      }),
      201,
      null,
      `database_created_${project}`,
    );
    expect(
      await request("POST", `/v1/databases/${database}/collections`, {
        project,
        key: keySecret,
        body: {
          collectionId: collection,
          name: "Writes",
          documentSecurity: true,
          permissions: ['create("any")'],
        },
      }),
      201,
      null,
      `collection_created_${project}`,
    );
    expect(
      await request("POST", `/v1/databases/${database}/collections/${collection}/attributes/string`, {
        project,
        key: keySecret,
        body: { key: "n", size: 128, required: true },
      }),
      202,
      null,
      `attribute_created_${project}`,
    );
    for (let attempt = 0; attempt < 120; attempt += 1) {
      const attribute = await request("GET", `/v1/databases/${database}/collections/${collection}/attributes/n`, {
        project,
        key: keySecret,
      });
      if (attribute.json?.status === "available") break;
      if (attribute.json?.status === "failed") throw new Error(`attribute failed: ${attribute.json?.error}`);
      await new Promise((resolve) => setTimeout(resolve, 100));
    }
  }

  const documentPath = `/v1/databases/${database}/collections/${collection}/documents`;
  const createDocument = (project, id, actor, ip) =>
    request("POST", documentPath, {
      project,
      ...actor,
      ip,
      body: { documentId: id, data: { n: id }, permissions: actor.key ? [] : ['read("any")'] },
    });

  await createDatabase(projectA);
  await createDatabase(projectB);

  const userOneA = { session: sessions[`${projectA}/writes-user-one`] };
  const userTwoA = { session: sessions[`${projectA}/writes-user-two`] };
  const userOneB = { session: sessions[`${projectB}/writes-user-one`] };
  const sessionIp = "198.51.100.70";

  // The counters use fixed 60 s windows aligned to the epoch (`account/abuse.rs`:
  // expiry = (now / window + 1) * window). A burst that straddles a boundary
  // restarts its counter half-way and the overflow request is let through, so
  // each burst below starts with at least 50 s left in its window.
  const freshWindow = async () => {
    const left = 60_000 - (Date.now() % 60_000);
    if (left < 50_000) await new Promise((resolve) => setTimeout(resolve, left + 50));
  };

  // ---- allowed / refused --------------------------------------------------

  await freshWindow();
  let last = null;
  for (let index = 0; index < limit; index += 1) {
    last = await createDocument(projectA, `session-${index}`, userOneA, sessionIp);
    assert.equal(last.status, 201, `session create ${index + 1} stays within the limit: ${last.text}`);
  }
  passed("session_writes_allowed");
  limitedResponse(
    await createDocument(projectA, "session-overflow", userOneA, sessionIp),
    "session_write_refused",
  );

  // ---- per user and per project -------------------------------------------

  expect(
    await createDocument(projectA, "other-user", userTwoA, sessionIp),
    201,
    null,
    "second_user_has_its_own_counter",
  );
  expect(
    await createDocument(projectB, "other-project", userOneB, sessionIp),
    201,
    null,
    "second_project_has_its_own_counter",
  );

  // ---- reset --------------------------------------------------------------

  // The window boundary (and `prune`) removes the rows, so the next request
  // opens a fresh counter. Deleting them models the boundary without waiting.
  await exec("DELETE FROM platform_auth_attempts WHERE project_id=?", projectA);
  expect(
    await createDocument(projectA, "after-reset", userOneA, sessionIp),
    201,
    null,
    "window_reset_allows_again",
  );

  // ---- per IP for a guest -------------------------------------------------

  const guestIp = "198.51.100.80";
  await freshWindow();
  for (let index = 0; index < limit; index += 1) {
    const guest = await createDocument(projectA, `guest-${index}`, {}, guestIp);
    assert.equal(guest.status, 201, `guest create ${index + 1} stays within the limit: ${guest.text}`);
  }
  passed("guest_writes_allowed");
  limitedResponse(
    await createDocument(projectA, "guest-overflow", {}, guestIp),
    "guest_write_refused",
  );
  expect(
    await createDocument(projectA, "guest-other-ip", {}, "198.51.100.81"),
    201,
    null,
    "second_ip_has_its_own_counter",
  );

  // ---- project keys stay trusted -----------------------------------------

  let keyed = null;
  for (let index = 0; index < limit + 1; index += 1) {
    keyed = await createDocument(projectA, `keyed-${index}`, { key: keySecret }, "198.51.100.90");
    assert.equal(keyed.status, 201, `key create ${index + 1} is trusted: ${keyed.text}`);
  }
  passed("project_key_trusted_with_throughput");

  process.stdout.write(
    JSON.stringify({ suite: "abuse-writes-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} finally {
  await runtime.dispose();
}