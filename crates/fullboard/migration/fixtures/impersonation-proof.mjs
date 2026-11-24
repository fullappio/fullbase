// HTTP impersonation proof.
//
// A console/app user carrying the `impersonator` flag can select a target with
// `X-Appwrite-Impersonate-User-Id`, `...-Email` or `...-Phone` (or the matching
// query parameters). The target replaces the actor for account reads and
// project roles; account/contact/password writes are refused read-only. An
// unknown, foreign or unauthorized selector leaves the actor in place, like the
// reference.
//
// Usage, after building the Worker bundle:
//
//   node crates/fullboard/migration/fixtures/impersonation-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-impersonation-state

import assert from "node:assert/strict";
import { rmSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { migrate, sha256, sessionCredential } from "./worker-harness.mjs";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node impersonation-proof.mjs <worker bundle> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const migrations = process.env.FULLBOARD_MIGRATIONS_DIR ?? resolve(here, "../../worker/migrations");

const projectA = "impersonation-a";
const projectB = "impersonation-b";
const stamp = "2026-01-01T00:00:00.000+00:00";
const now = Date.now();
const secrets = {
  actor: "synthetic-impersonator-session",
  plain: "synthetic-plain-actor-session",
};
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "impersonation-proof:" + scenario, status: "passed" });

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
    queueProducers: { EVENTS: "impersonation-events" },
    queueConsumers: { "impersonation-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      _APP_OPENSSL_KEY_V1: "synthetic-impersonation-proof-instance-key",
      _APP_OPENSSL_KEY_CURRENT: "1",
      _APP_OPTIONS_FORCE_HTTPS: "disabled",
      _APP_OPTIONS_ABUSE: "disabled",
    },
  }),
);

function profile(id, { impersonator = false, enabled = 1, email = `${id}@example.test`, phone = "" } = {}) {
  return {
    $id: id,
    $createdAt: stamp,
    $updatedAt: stamp,
    name: id,
    email,
    emailVerification: true,
    phone,
    phoneVerification: phone !== "",
    labels: [],
    status: enabled === 1,
    mfa: false,
    prefs: {},
    impersonator,
  };
}

try {
  const db = await runtime.getD1Database("PLATFORM");
  await migrate(db, migrations);
  const exec = (sql, ...values) => db.prepare(sql).bind(...values).run();

  for (const id of [projectA, projectB]) {
    await exec(
      "INSERT INTO platform_projects(id,rest_enabled,graphql_enabled,locale_enabled,account_enabled,services,auth_policy,project_metadata) VALUES(?,1,1,1,1,'{}','{}','{}')",
      id,
    );
  }

  const users = [
    [projectA, "actor", profile("actor", { impersonator: true })],
    [projectA, "target", profile("target", { email: "target@example.test", phone: "+12025550123" })],
    [projectA, "blocked-target", profile("blocked-target", { enabled: 0 })],
    [projectA, "plain-actor", profile("plain-actor")],
    [projectB, "cross-target", profile("cross-target")],
  ];
  for (const [project, id, value] of users) {
    await exec(
      "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile,email) VALUES(?,?,?,0,1,'{}',?,?)",
      project,
      id,
      value.status ? 1 : 0,
      JSON.stringify(value),
      value.email,
    );
  }
  for (const [project, id, secret] of [
    [projectA, "actor", secrets.actor],
    [projectA, "plain-actor", secrets.plain],
  ]) {
    await exec(
      "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) VALUES(?,?,?,?,?,?,1)",
      project,
      id,
      `${id}-session`,
      sha256(secret),
      now - 60_000,
      now + 86_400_000,
    );
  }

  const actorSession = sessionCredential("actor", secrets.actor);
  const plainSession = sessionCredential("plain-actor", secrets.plain);

  async function request(path, options = {}) {
    const { project = projectA, session, impersonate, method = "GET", body, ip = "198.51.100.98" } = options;
    const headers = { "x-appwrite-project": project, "cf-connecting-ip": ip };
    if (session) headers["x-appwrite-session"] = session;
    if (impersonate) headers[`x-appwrite-impersonate-user-${impersonate.kind}`] = impersonate.value;
    if (body !== undefined) headers["content-type"] = "application/json";
    const response = await runtime.dispatchFetch("http://127.0.0.1" + path, {
      method,
      headers,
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

  const byId = { kind: "id", value: "target" };

  // ---- target substitution ------------------------------------------------

  const asTarget = await request("/v1/account", { session: actorSession, impersonate: byId });
  expect(asTarget, 200, null, "account_read_returns_target");
  assert.equal(asTarget.json.$id, "target", "the account model carries the target");
  assert.equal(asTarget.json.impersonatorUserId, "actor", "the actor is reported on the model");

  const byEmail = await request("/v1/account", {
    session: actorSession,
    impersonate: { kind: "email", value: "target@example.test" },
  });
  expect(byEmail, 200, null, "account_read_by_email");
  assert.equal(byEmail.json.$id, "target");
  const byPhone = await request("/v1/account", {
    session: actorSession,
    impersonate: { kind: "phone", value: "+12025550123" },
  });
  expect(byPhone, 200, null, "account_read_by_phone");
  assert.equal(byPhone.json.$id, "target");

  // ---- read-only account writes ------------------------------------------

  expect(
    await request("/v1/account/name", {
      method: "PATCH",
      session: actorSession,
      impersonate: byId,
      body: { name: "Renamed" },
    }),
    403,
    "user_impersonation_read_only",
    "account_contact_write_refused",
  );
  expect(
    await request("/v1/account/password", {
      method: "PATCH",
      session: actorSession,
      impersonate: byId,
      body: { password: "Synthetic-pass-1234", oldPassword: "Synthetic-pass-1234" },
    }),
    403,
    "user_impersonation_read_only",
    "account_password_write_refused",
  );

  // ---- unknown, blocked and cross-project targets ------------------------

  const unknown = await request("/v1/account", {
    session: actorSession,
    impersonate: { kind: "id", value: "missing-target" },
  });
  expect(unknown, 200, null, "unknown_target_falls_back_to_actor");
  assert.equal(unknown.json.$id, "actor");

  expect(
    await request("/v1/account", {
      session: actorSession,
      impersonate: { kind: "id", value: "blocked-target" },
    }),
    403,
    "user_blocked",
    "blocked_target_refused",
  );

  const foreign = await request("/v1/account", {
    session: actorSession,
    impersonate: { kind: "id", value: "cross-target" },
  });
  expect(foreign, 200, null, "cross_project_target_falls_back_to_actor");
  assert.equal(foreign.json.$id, "actor");

  // ---- callers without the impersonator flag -----------------------------

  const plain = await request("/v1/account", { session: plainSession, impersonate: { kind: "id", value: "target" } });
  expect(plain, 200, null, "plain_actor_selector_ignored");
  assert.equal(plain.json.$id, "plain-actor");

  process.stdout.write(
    JSON.stringify({ suite: "impersonation-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} finally {
  await runtime.dispose();
}