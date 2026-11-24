// Console admin access proof.
//
// `mode=admin` used to return 501 from `access::require_project` on every
// project route. A console session now resolves through the same `GRANTED`
// predicate the console/admin module grants use: a confirmed organization
// membership on the project's team, a role allowed to manage the project, and
// the project's own read permission. The proof covers:
//   - a console owner reading a project's users (200)
//   - the same admin against a project their organization does not own (401)
//   - a plain project user sending `mode=admin` without a console session (401)
//   - an ordinary project session still using the ordinary path (200)
//
// Usage, after building the Worker bundle:
//
//   node crates/fullboard/migration/fixtures/console-admin-access-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-console-admin-state

import assert from "node:assert/strict";
import { rmSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { migrate, sha256, sessionCredential } from "./worker-harness.mjs";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node console-admin-access-proof.mjs <worker bundle> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const migrations = process.env.FULLBOARD_MIGRATIONS_DIR ?? resolve(here, "../../worker/migrations");

const projectA = "console-admin-a";
const projectB = "console-admin-b";
const stamp = "2026-01-01T00:00:00.000+00:00";
const now = Date.now();
const consoleSecret = "synthetic-console-admin-session";
const plainSecret = "synthetic-console-plain-user-session";
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "console-admin-access-proof:" + scenario, status: "passed" });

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
    queueProducers: { EVENTS: "console-admin-events" },
    queueConsumers: { "console-admin-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      _APP_OPENSSL_KEY_V1: "synthetic-console-admin-proof-instance-key",
      _APP_OPENSSL_KEY_CURRENT: "1",
      _APP_OPTIONS_FORCE_HTTPS: "disabled",
      _APP_OPTIONS_ABUSE: "disabled",
    },
  }),
);

function profile(id) {
  return {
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
}

try {
  const db = await runtime.getD1Database("PLATFORM");
  await migrate(db, migrations);
  const exec = (sql, ...values) => db.prepare(sql).bind(...values).run();

  await exec(
    "INSERT INTO platform_projects(id,rest_enabled,graphql_enabled,locale_enabled,account_enabled,services,auth_policy,project_metadata) VALUES(?,1,1,1,1,'{}','{}',?)",
    projectA,
    JSON.stringify({ teamId: "console-admin-team" }),
  );
  await exec(
    "INSERT INTO platform_projects(id,rest_enabled,graphql_enabled,locale_enabled,account_enabled,services,auth_policy,project_metadata) VALUES(?,1,1,1,1,'{}','{}',?)",
    projectB,
    JSON.stringify({ teamId: "console-other-team" }),
  );

  for (const [project, id, secret] of [
    ["console", "console-admin", consoleSecret],
    [projectA, "project-plain", plainSecret],
  ]) {
    await exec(
      "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile,email) VALUES(?,?,1,0,1,'{}',?,?)",
      project,
      id,
      JSON.stringify(profile(id)),
      `${project}.${id}@example.test`,
    );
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

  await exec(
    "INSERT INTO platform_teams(project_id,id,name,created_at,updated_at) VALUES('console',?,?,?,?)",
    "console-admin-team",
    "Console admin team",
    stamp,
    stamp,
  );
  await exec(
    "INSERT INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at,joined_at) VALUES('console',?,?,?,?,1,?,?,?,?)",
    "console-admin-membership",
    "console-admin-team",
    "console-admin",
    JSON.stringify(["owner"]),
    stamp,
    stamp,
    stamp,
    stamp,
  );

  const consoleSession = sessionCredential("console-admin", consoleSecret);
  const plainSession = sessionCredential("project-plain", plainSecret);

  async function request(path, options = {}) {
    const { project = projectA, session, mode, ip = "198.51.100.97", headers = {} } = options;
    const merged = { "x-appwrite-project": project, ...headers };
    if (session) merged["x-appwrite-session"] = session;
    if (mode) merged["x-appwrite-mode"] = mode;
    if (ip) merged["cf-connecting-ip"] = ip;
    const response = await runtime.dispatchFetch("http://127.0.0.1" + path, {
      method: "GET",
      headers: merged,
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

  // ---- console admin ------------------------------------------------------

  const adminUsers = await request("/v1/users", { mode: "admin", session: consoleSession });
  expect(adminUsers, 200, null, "console_admin_reads_project_users");
  assert.ok(Array.isArray(adminUsers.json.users), "users payload");

  // The same console session has no membership on project B's team.
  expect(
    await request("/v1/users", { project: projectB, mode: "admin", session: consoleSession }),
    401,
    "user_unauthorized",
    "foreign_project_admin_refused",
  );

  // ---- plain project user -------------------------------------------------

  expect(
    await request("/v1/users", { mode: "admin", session: plainSession }),
    401,
    "user_unauthorized",
    "plain_user_admin_mode_refused",
  );
  expect(
    await request("/v1/account", { session: plainSession }),
    200,
    null,
    "plain_user_ordinary_path_unchanged",
  );

  process.stdout.write(
    JSON.stringify({ suite: "console-admin-access-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} finally {
  await runtime.dispose();
}