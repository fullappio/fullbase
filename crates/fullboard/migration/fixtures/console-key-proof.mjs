// Console project-key proof for `/v1/console/variables` and
// `/v1/console/resources`.
//
// The reference declares both routes with `scope: projects.read`. A console
// project key holding it is the server-side path; a console session keeps the
// browser path. This proof covers:
//   - a valid console key with projects.read (200 / 204)
//   - the same console key against both console routes
//   - an insufficient console key without projects.read (401 scope)
//   - a foreign project key (401 for a console-header request and for its own
//     project, where the route guard refuses the tenant)
//   - the console session path (unchanged)
//   - a guest (401)
//
// Usage, after building the Worker bundle:
//
//   node crates/fullboard/migration/fixtures/console-key-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-console-key-state

import assert from "node:assert/strict";
import { rmSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { migrate, sha256, sessionCredential } from "./worker-harness.mjs";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node console-key-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const migrations = process.env.FULLBOARD_MIGRATIONS_DIR ?? resolve(here, "../../worker/migrations");

const foreign = "console-key-foreign";
const stamp = "2026-01-01T00:00:00.000+00:00";
const now = Date.now();
const secrets = {
  valid: "standard_console_key_projects_read",
  insufficient: "standard_console_key_project_read",
  foreign: "standard_console_key_foreign_project",
  session: "synthetic-console-key-session-secret",
};
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "console-key-proof:" + scenario, status: "passed" });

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
    queueProducers: { EVENTS: "console-key-events" },
    queueConsumers: { "console-key-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      _APP_OPENSSL_KEY_V1: "synthetic-console-key-proof-instance-key",
      _APP_OPENSSL_KEY_CURRENT: "1",
      _APP_OPTIONS_FORCE_HTTPS: "disabled",
      _APP_OPTIONS_ABUSE: "disabled",
    },
  }),
);

try {
  const db = await runtime.getD1Database("PLATFORM");
  await migrate(db, migrations);
  const exec = (sql, ...values) => db.prepare(sql).bind(...values).run();

  await exec(
    "INSERT INTO platform_projects(id,rest_enabled,graphql_enabled,locale_enabled,account_enabled,services,auth_policy,project_metadata) VALUES(?,1,1,1,1,'{}','{}','{}')",
    foreign,
  );

  async function seedKey(project, id, secret, scopes) {
    await exec(
      "INSERT INTO platform_project_keys(project_id,secret_digest,scopes,expires_at_ms,id,profile,ephemeral) VALUES(?,?,?,?,?,?,0)",
      project,
      sha256(secret),
      JSON.stringify(scopes),
      null,
      id,
      JSON.stringify({ $id: id, name: id, accessedAt: "", sdks: [] }),
    );
  }

  await seedKey("console", "console-valid", secrets.valid, ["projects.read"]);
  await seedKey("console", "console-insufficient", secrets.insufficient, ["project.read"]);
  await seedKey(foreign, "console-foreign", secrets.foreign, ["projects.read"]);

  const profile = {
    $id: "console-key-user",
    $createdAt: stamp,
    $updatedAt: stamp,
    name: "Console key user",
    email: "console-key-user@example.test",
    emailVerification: true,
    phone: "",
    phoneVerification: false,
    labels: [],
    status: true,
    mfa: false,
    prefs: {},
  };
  await exec(
    "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile,email) VALUES('console',?,1,0,1,'{}',?,?)",
    "console-key-user",
    JSON.stringify(profile),
    "console-key-user@example.test",
  );
  await exec(
    "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) VALUES('console',?,?,?,?,?,1)",
    "console-key-user",
    "console-key-session",
    sha256(secrets.session),
    now - 60_000,
    now + 86_400_000,
  );
  const session = sessionCredential("console-key-user", secrets.session);

  async function request(path, options = {}) {
    const { project = "console", key, session: credential, ip = "198.51.100.95", headers = {} } = options;
    const merged = { "x-appwrite-project": project, ...headers };
    if (key) merged["x-appwrite-key"] = key;
    if (credential) merged["x-appwrite-session"] = credential;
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

  // ---- no credential ------------------------------------------------------

  expect(
    await request("/v1/console/variables", { ip: "198.51.100.96" }),
    401,
    "general_unauthorized_scope",
    "guest_variables_refused",
  );

  // ---- console session ----------------------------------------------------

  const sessionVariables = await request("/v1/console/variables", { session });
  expect(sessionVariables, 200, null, "session_reads_variables");
  assert.ok(sessionVariables.json && "_APP_DOMAIN_TARGET_CNAME" in sessionVariables.json, "variables payload");
  expect(
    await request("/v1/console/resources?type=rules&value=available.contract.example.com", { session }),
    204,
    null,
    "session_checks_resource",
  );

  // ---- a console key with projects.read -----------------------------------

  const keyVariables = await request("/v1/console/variables", { key: secrets.valid });
  expect(keyVariables, 200, null, "valid_console_key_reads_variables");
  assert.ok(keyVariables.json && "_APP_DOMAIN_TARGET_CNAME" in keyVariables.json, "variables payload");
  expect(
    await request("/v1/console/resources?type=rules&value=available.contract.example.com", {
      key: secrets.valid,
    }),
    204,
    null,
    "valid_console_key_checks_resource",
  );

  // ---- a console key without projects.read -------------------------------

  const insufficient = await request("/v1/console/variables", { key: secrets.insufficient });
  expect(insufficient, 401, "general_unauthorized_scope", "insufficient_console_key_refused");
  assert.match(insufficient.json.message, /projects\.read/, "the denial names projects.read");
  expect(
    await request("/v1/console/resources?type=rules&value=available.contract.example.com", {
      key: secrets.insufficient,
    }),
    401,
    "general_unauthorized_scope",
    "insufficient_console_key_resource_refused",
  );

  // ---- a foreign project key ---------------------------------------------

  expect(
    await request("/v1/console/variables", { key: secrets.foreign }),
    401,
    "user_unauthorized",
    "foreign_key_on_console_header_refused",
  );
  expect(
    await request("/v1/console/variables", { project: foreign, key: secrets.foreign }),
    401,
    "general_access_forbidden",
    "console_route_refuses_another_tenant",
  );

  process.stdout.write(
    JSON.stringify({ suite: "console-key-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} finally {
  await runtime.dispose();
}