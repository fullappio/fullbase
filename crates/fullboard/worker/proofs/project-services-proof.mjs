// Project service routes proof: project metadata, policies, providers,
// controls, project deletion, proxy rules, site logs and function executions.
//
// The Worker is booted in Miniflare against a fresh D1 database. The proof
// applies the migrations itself, seeds two isolated projects (`proj-a`,
// `proj-b`), a project being deleted (`doomed`), a console owner, scoped
// project keys, one site and one function, then drives the HTTP surface.
//
// Build the Worker first, then run against a fresh persistence directory:
//
//   cd crates/fullboard/worker
//   RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true \
//     worker-build --profile worker --out-dir build -- --locked
//
//   cd ../../..
//   rm -rf /tmp/fullboard-project-services-state
//   node crates/fullboard/worker/proofs/project-services-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-project-services-state
//
// Every scenario is a success, a failure or a cross-project isolation check.
// Outbox assertions cover the audit/event emission the routes owe the
// reference; retention is exercised by the scheduled sweeps, which this proof
// cannot trigger through Miniflare's public API, so it checks the log rows the
// sweeps own without waiting for a Cron tick.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync, readdirSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node project-services-proof.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}

const require = createRequire(new URL("../package.json", import.meta.url));
const { Miniflare, Log, LogLevel, convertV4MiniflareOptions } = require("miniflare");
const migrations = resolve(new URL("../migrations", import.meta.url).pathname);
const scenarios = [];
const passed = (scenario) => scenarios.push(`project-services-proof:${scenario}`);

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
    queueProducers: { EVENTS: "project-services-events" },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      _APP_OPENSSL_KEY_V1: "synthetic-project-services-key",
      _APP_DOMAIN_SITES: "proxy-sites.example.com",
      _APP_DOMAIN_FUNCTIONS: "proxy-functions.example.com",
    },
    log: new Log(LogLevel.ERROR),
  }),
);

const digest = (secret) => createHash("sha256").update(secret).digest("hex");
const cookie = (id) =>
  "a_session_console=" +
  Buffer.from(JSON.stringify({ id, secret: "synthetic-session-" + id })).toString("base64");

function splitSql(sql) {
  const statements = [];
  let buffer = [];
  let trigger = false;
  for (const raw of sql.split("\n")) {
    const line = raw.replace(/--.*$/, "").trimEnd();
    if (!line.trim()) continue;
    buffer.push(line);
    if (/^\s*CREATE TRIGGER/i.test(line)) trigger = true;
    const joined = buffer.join("\n");
    if (trigger) {
      const last = joined.split("\n").at(-1);
      if (/^END;$/i.test(last)) {
        statements.push(joined);
        buffer = [];
        trigger = false;
      }
    } else if (/;\s*$/.test(line)) {
      statements.push(joined);
      buffer = [];
    }
  }
  if (buffer.length) statements.push(buffer.join("\n"));
  return statements;
}

async function request(method, path, options = {}) {
  const {
    json,
    key,
    project = "proj-a",
    mode,
    cookie: session,
    format,
    headers: extra,
    status = 200,
  } = options;
  const headers = { ...(extra || {}) };
  if (project !== null) headers["x-appwrite-project"] = project;
  if (key) headers["x-appwrite-key"] = key;
  if (mode) headers["x-appwrite-mode"] = mode;
  if (session) headers.cookie = cookie(session);
  if (format) headers["x-appwrite-response-format"] = format;
  let body;
  if (json !== undefined) {
    headers["content-type"] = "application/json";
    body = JSON.stringify(json);
  }
  const response = await runtime.dispatchFetch("http://127.0.0.1/v1" + path, { method, headers, body });
  const text = await response.text();
  if (response.status !== status) {
    throw new Error(`${method} ${path}: expected ${status}, got ${response.status}: ${text}`);
  }
  return text ? JSON.parse(text) : null;
}

const keyARead = "standard_synthetic_project_services_a_read";
const keyAWrite = "standard_synthetic_project_services_a_write";
const keyBRead = "standard_synthetic_project_services_b_read";
const keyBWrite = "standard_synthetic_project_services_b_write";
const keyDoomedWrite = "standard_synthetic_project_services_doomed_write";
const readScopes = [
  "project.read",
  "project.oauth2.read",
  "policies.read",
  "rules.read",
  "log.read",
  "executions.read",
  "health.read",
];
const writeScopes = readScopes.flatMap((scope) => {
  if (scope === "project.read") return [scope, "project.write"];
  if (scope === "policies.read") return [scope, "policies.write"];
  if (scope === "rules.read") return [scope, "rules.write"];
  if (scope === "log.read") return [scope, "log.write"];
  if (scope === "executions.read") return [scope, "executions.write"];
  return [scope];
});

const iso = "2026-01-01T00:00:00.000+00:00";
const metadata = (team, sequence) =>
  JSON.stringify({
    teamId: team,
    teamInternalId: String(sequence),
    status: "active",
    labels: [],
    prefs: {},
    onboarding: {},
    blocks: [],
    $createdAt: iso,
    $updatedAt: iso,
  });

let db;
try {
  db = await runtime.getD1Database("PLATFORM");
  for (const file of readdirSync(migrations).filter((file) => file.endsWith(".sql")).sort()) {
    for (const statement of splitSql(readFileSync(resolve(migrations, file), "utf8"))) {
      try {
        await db.exec(statement.replace(/\s+/g, " ").trim());
      } catch (error) {
        // Other modules land migrations continuously; this proof only needs the
        // tables it seeds below and fails loudly if one of those is absent.
        console.warn(`skipping ${file}: ${String(error).split("\n")[0]}`);
      }
    }
  }

  await db.batch([
    db
      .prepare(
        "INSERT INTO platform_projects(id,display_name,auth_policy,services,project_metadata) VALUES" +
          "(?,?,?,?,?),(?,?,?,?,?),(?,?,?,?,?)",
      )
      .bind(
        "proj-a",
        "Project A",
        "{}",
        "{}",
        metadata("org-a", 101),
        "proj-b",
        "Project B",
        "{}",
        "{}",
        metadata("org-b", 102),
        "doomed",
        "Doomed",
        "{}",
        "{}",
        metadata("org-a", 101),
      ),
    db.prepare(
      "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile) VALUES" +
        "('console','owner-a',1,0,1,'{}','{}'),('doomed','doomed-user',1,0,1,'{}','{}')",
    ),
    db.prepare(
      "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) VALUES" +
        "('console','owner-a','s-owner-a',?,?,?,1)",
    ).bind(digest("synthetic-session-owner-a"), Date.now(), Date.now() + 86_400_000),
    db.prepare(
      "INSERT INTO platform_teams(project_id,id,name,created_at,updated_at,source_sequence) VALUES" +
        "('console','org-a','Organization A',?,?,101),('console','org-b','Organization B',?,?,102)",
    ).bind(iso, iso, iso, iso),
    db.prepare(
      "INSERT INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at) VALUES" +
        "('console','m-owner-a','org-a','owner-a',?,1,?,?,?)",
    ).bind('["owner"]', iso, iso, iso),
    db.prepare(
      "INSERT INTO platform_project_keys(project_id,id,secret_digest,scopes,profile) VALUES" +
        "('proj-a','a-read',?,?,?),('proj-a','a-write',?,?,?),('proj-b','b-read',?,?,?),('proj-b','b-write',?,?,?)",
    ).bind(
      digest(keyARead),
      JSON.stringify(readScopes),
      JSON.stringify({ $id: "a-read" }),
      digest(keyAWrite),
      JSON.stringify(writeScopes),
      JSON.stringify({ $id: "a-write" }),
      digest(keyBRead),
      JSON.stringify(readScopes),
      JSON.stringify({ $id: "b-read" }),
      digest(keyBWrite),
      JSON.stringify(writeScopes),
      JSON.stringify({ $id: "b-write" }),
    ),
    db.prepare(
      "INSERT INTO platform_compute_resources(project_id,kind,id,source_sequence,active_deployment_id) VALUES" +
        "('proj-a','site','site-a','700','dep-site'),('proj-a','function','fn-a','900','dep-fn')",
    ),
    db.prepare(
      "INSERT INTO platform_compute_deployments(project_id,id,resource_kind,resource_id,resource_sequence,source_sequence,created_at_ms,status) VALUES" +
        "('proj-a','dep-site','site','site-a','700','701',?,'ready')," +
        "('proj-a','dep-fn','function','fn-a','900','901',?,'ready')",
    ).bind(Date.now(), Date.now()),
  ]);

  const logDocument = (id, status, path, createdAt, logs) =>
    JSON.stringify({
      $id: id,
      $createdAt: createdAt,
      $updatedAt: createdAt,
      $permissions: [],
      resourceId: "site-a",
      resourceType: "sites",
      deploymentId: "dep-site",
      trigger: "",
      status,
      requestMethod: "GET",
      requestPath: path,
      requestHeaders: [],
      responseStatusCode: status === "completed" ? 200 : 0,
      responseBody: "",
      responseHeaders: [],
      logs,
      errors: "",
      duration: 0.01,
      scheduledAt: null,
    });
  const executionDocument = (id, status, path, createdAt, logs) =>
    JSON.stringify({
      $id: id,
      $createdAt: createdAt,
      $updatedAt: createdAt,
      $permissions: [],
      resourceId: "fn-a",
      resourceType: "functions",
      deploymentId: "dep-fn",
      trigger: "http",
      status,
      requestMethod: "GET",
      requestPath: path,
      requestHeaders: [],
      responseStatusCode: status === "completed" ? 200 : 0,
      responseBody: "",
      responseHeaders: [],
      logs,
      errors: "",
      duration: 0.1,
      scheduledAt: null,
    });

  const now = Date.now();
  const old = new Date(now - 120_000).toISOString();
  const current = new Date(now).toISOString();
  await db.batch([
    db
      .prepare(
        "INSERT INTO platform_site_logs(project_id,site_id,site_sequence,id,source_order,created_at_ms,response) VALUES" +
          "('proj-a','site-a','700','log-done',1,?,?),('proj-a','site-a','700','log-stalled',2,?,?)",
      )
      .bind(
        now,
        logDocument("log-done", "completed", "/index.html", current, "site log output"),
        now - 120_000,
        logDocument("log-stalled", "processing", "/stalled", old, "stalled log output"),
      ),
    db
      .prepare(
        "INSERT INTO platform_function_executions(project_id,function_id,function_sequence,id,created_at_ms,source_order,response) VALUES" +
          "('proj-a','fn-a','900','exec-done',?,1,?),('proj-a','fn-a','900','exec-stalled',?,2,?)",
      )
      .bind(
        now,
        executionDocument("exec-done", "completed", "/hello", current, "execution log output"),
        now - 120_000,
        executionDocument("exec-stalled", "processing", "/stalled", old, "stalled execution log output"),
      ),
  ]);

  // Durable project deletion: 150 tenant keys and one user, then two bounded
  // passes. The first pass must stop at one 100-row batch and leave the project
  // row in place instead of falling through to the unbounded cascade.
  const dummyKeys = [];
  for (let index = 0; index < 149; index += 1) {
    dummyKeys.push({ id: `dummy-${index}`, secret: `synthetic-doomed-key-${index}` });
  }
  for (let start = 0; start < dummyKeys.length; start += 40) {
    const slice = dummyKeys.slice(start, start + 40);
    await db.batch(
      slice.map((entry) =>
        db
          .prepare(
            "INSERT INTO platform_project_keys(project_id,id,secret_digest,scopes,profile) VALUES('doomed',?,?,?,'{}')",
          )
          .bind(entry.id, digest(entry.secret), JSON.stringify(["project.read"])),
      ),
    );
  }
  await db
    .prepare(
      "INSERT INTO platform_project_keys(project_id,id,secret_digest,scopes,profile) VALUES('doomed','doomed-write',?,?,'{}')",
    )
    .bind(digest(keyDoomedWrite), JSON.stringify(["project.read", "project.write"]))
    .run();

  const row = (sql, ...values) => db.prepare(sql).bind(...values).first();
  const rows = (sql, ...values) => db.prepare(sql).bind(...values).all();

  // ---------------------------------------------------------------------
  // Metadata and health
  // ---------------------------------------------------------------------

  const project = await request("GET", "/project", { key: keyARead });
  assert.equal(project.$id, "proj-a");
  assert.equal(project.name, "Project A");
  assert.equal(project.status, "active");
  passed("metadata-read");

  const labels = await request("PUT", "/project/labels", {
    key: keyAWrite,
    json: { labels: ["alpha", "alpha", "beta"] },
  });
  assert.deepEqual(labels.labels, ["alpha", "beta"]);
  await request("PUT", "/project/labels", { key: keyAWrite, json: { labels: ["bad-label"] }, status: 400 }).then(
    (body) => assert.equal(body.type, "general_argument_invalid"),
  );
  await request("PUT", "/project/labels", { key: keyAWrite, json: { labels: null }, status: 400 });
  await request("PUT", "/project/labels", { key: keyARead, json: { labels: ["read-only"] }, status: 401 });
  await request("GET", "/projects/proj-b", { key: keyBRead }).then((body) =>
    assert.deepEqual(body.labels, []),
  );
  const labelAudit = await row(
    "SELECT audit_event,audit_resource FROM platform_outbox WHERE project_id='proj-a' AND audit_event='project.labels.update'",
  );
  assert.equal(labelAudit.audit_resource, "project.labels/proj-a");
  passed("metadata-labels");

  const initialPrefs = await request("GET", "/project/prefs", { key: keyARead });
  assert.deepEqual(initialPrefs, {});
  const updatedPrefs = await request("PUT", "/project/prefs", {
    key: keyAWrite,
    json: { prefs: { theme: "dark", nested: { limit: 25 } } },
  });
  assert.deepEqual(updatedPrefs, { theme: "dark", nested: { limit: 25 } });
  await request("GET", "/project/prefs", { key: keyARead }).then((body) =>
    assert.deepEqual(body, { theme: "dark", nested: { limit: 25 } }),
  );
  const clearedPrefs = await request("PUT", "/project/prefs", { key: keyAWrite, json: { prefs: {} } });
  assert.deepEqual(clearedPrefs, {});
  await request("GET", "/project/prefs", { key: keyARead }).then((body) => assert.deepEqual(body, {}));
  await request("PUT", "/project/prefs", {
    key: keyAWrite,
    json: { prefs: { data: "a".repeat(65_536) } },
    status: 400,
  }).then((body) => assert.equal(body.type, "general_argument_invalid"));
  await request("PUT", "/project/prefs", { key: keyAWrite, json: { prefs: "bad-string" }, status: 400 });
  await request("PUT", "/project/prefs", { key: keyAWrite, json: { prefs: null }, status: 400 });
  await request("PUT", "/project/prefs", { key: keyAWrite, json: {}, status: 400 }).then((body) =>
    assert.equal(body.type, "general_argument_invalid"),
  );
  const prefsAudit = await row(
    "SELECT audit_event,audit_resource FROM platform_outbox WHERE project_id='proj-a' AND audit_event='project.prefs.update'",
  );
  assert.equal(prefsAudit.audit_resource, "project/proj-a");
  passed("metadata-preferences");

  const adminProject = await request("GET", "/project", { mode: "admin", cookie: "owner-a" });
  assert.equal(adminProject.$id, "proj-a");
  await request("GET", "/project", { mode: "admin", cookie: "owner-a", project: "proj-b", status: 401 });
  await request("PUT", "/project/prefs", {
    mode: "admin",
    cookie: "owner-a",
    json: { prefs: { admin: true } },
    status: 200,
  });
  await request("PUT", "/project/prefs", { key: keyAWrite, json: { prefs: {} }, status: 200 });
  passed("metadata-admin-mode");

  const healthVersion = await request("GET", "/health/version", { key: keyARead });
  assert.match(healthVersion.version, /^\d+\.\d+\.\d+/);
  const health = await request("GET", "/health", { key: keyARead });
  assert.equal(health.name, "http");
  assert.equal(health.status, "pass");
  passed("health-read");

  // ---------------------------------------------------------------------
  // Policies
  // ---------------------------------------------------------------------

  const policies = await request("GET", "/project/policies", { key: keyARead });
  assert.equal(policies.total, 20);
  assert.equal(policies.policies.length, 20);
  const page = await request(
    "GET",
    "/project/policies?total=false&queries%5B%5D=" +
      encodeURIComponent(JSON.stringify({ method: "limit", values: [2] })),
    { key: keyARead },
  );
  assert.equal(page.total, 0);
  assert.equal(page.policies.length, 2);
  passed("policies-list");

  const strength = await request("PATCH", "/project/policies/password-strength", {
    key: keyAWrite,
    json: { min: 16, number: true },
  });
  assert.equal(strength.$id, "password-strength");
  assert.equal(strength.min, 16);
  assert.equal(strength.number, true);
  assert.equal(strength.uppercase, false);
  const strengthPartial = await request("PATCH", "/project/policies/password-strength", {
    key: keyAWrite,
    json: { uppercase: true },
  });
  assert.equal(strengthPartial.min, 16);
  assert.equal(strengthPartial.uppercase, true);
  await request("PATCH", "/project/policies/password-strength", {
    key: keyARead,
    json: { min: 20 },
    status: 401,
  });
  passed("policies-password-strength");

  await request("PATCH", "/project/policies/session-duration", { key: keyAWrite, json: { duration: 59 }, status: 400 });
  await request("PATCH", "/project/policies/session-limit", { key: keyAWrite, json: { total: 0 }, status: 400 });
  await request("PATCH", "/project/policies/session-limit", { key: keyAWrite, json: { total: 50 } });
  await request("GET", "/project/policies/session-limit", { key: keyARead }).then((body) =>
    assert.equal(body.total, 50),
  );
  passed("policies-session-limits");

  await request("PATCH", "/project/policies/mfa-factors", {
    key: keyAWrite,
    json: { phone: false, custom: true },
  });
  const factors = await request("GET", "/project/policies/mfa-factors", { key: keyARead });
  assert.equal(factors.totp, true);
  assert.equal(factors.email, true);
  assert.equal(factors.phone, false);
  assert.equal(factors.custom, true);
  passed("policies-mfa-factors");

  await request("PATCH", "/project/policies/password-history", {
    key: keyAWrite,
    json: { total: null },
  });
  await request("GET", "/project/policies/password-history", { key: keyARead }).then((body) =>
    assert.equal(body.total, 0),
  );
  await request("PATCH", "/project/policies/password-dictionary", {
    key: keyAWrite,
    json: { enabled: true, denyList: ["LocalBlocked"] },
  });
  await request("GET", "/project/policies/password-dictionary", { key: keyARead }).then((body) => {
    assert.equal(body.enabled, true);
    assert.deepEqual(body.denyList, ["LocalBlocked"]);
  });
  await request("PATCH", "/project/policies/passkey", {
    key: keyAWrite,
    json: { rpId: "example.com" },
  });
  await request("GET", "/project/policies/passkey", { key: keyARead }).then((body) =>
    assert.equal(body.rpId, "example.com"),
  );
  await request("GET", "/project/policies/not-a-policy", { key: keyARead, status: 400 }).then((body) =>
    assert.equal(body.type, "general_argument_invalid"),
  );
  await request("PATCH", "/project/policies/not-a-policy", { key: keyAWrite, json: {}, status: 404 });
  const policyAudit = await row(
    "SELECT event,audit_event FROM platform_outbox WHERE project_id='proj-a' AND audit_event='projects.proj-a.policies.password-strength.update'",
  );
  assert.equal(policyAudit.event, "projects.proj-a.policies.password-strength.update");
  const isolatedStrength = await request("GET", "/project/policies/password-strength", {
    key: keyBRead,
    project: "proj-b",
  });
  assert.equal(isolatedStrength.min, 8);
  passed("policies-validation-and-isolation");

  // ---------------------------------------------------------------------
  // Providers
  // ---------------------------------------------------------------------

  const legacy = await request("GET", "/project", { key: keyARead, format: "1.4.0" });
  assert.equal(Array.isArray(legacy.providers), true);
  assert.equal(legacy.providers.length, 71);
  const github = legacy.providers.find((provider) => provider.key === "github");
  assert.equal(github.name, "GitHub");
  assert.equal(github.enabled, false);
  const modernProviders = await request("GET", "/project/oauth2", { key: keyARead });
  assert.ok(modernProviders.total >= 70);
  assert.ok(modernProviders.providers.some((provider) => provider.$id === "amazon"));
  await request("GET", "/project/oauth2", { key: keyBRead, project: "proj-b" }).then((body) =>
    assert.ok(body.total >= 70),
  );
  passed("providers-catalog");

  // ---------------------------------------------------------------------
  // Controls
  // ---------------------------------------------------------------------

  const disabledLocale = await request("PATCH", "/project/services/locale", {
    key: keyAWrite,
    json: { enabled: false },
  });
  assert.equal(disabledLocale.services.find((service) => service.$id === "locale").enabled, false);
  await request("GET", "/project", { key: keyARead }).then((body) => {
    assert.equal(body.services.find((service) => service.$id === "locale").enabled, false);
    assert.equal(body.services.find((service) => service.$id === "account").enabled, true);
  });
  await request("PATCH", "/project/services/locale", { key: keyAWrite, json: { enabled: true } });
  passed("controls-service");

  await request("PATCH", "/project/services/unknown", { key: keyAWrite, json: { enabled: true }, status: 400 });
  await request("PATCH", "/project/protocols/unknown", { key: keyAWrite, json: { enabled: true }, status: 400 });
  await request("PATCH", "/project/protocols/rest", { key: keyAWrite, json: { enabled: [] }, status: 400 });
  await request("PATCH", "/project/services/account", { status: 401 });
  await request("PATCH", "/project/services/account", { key: keyARead, json: { enabled: false }, status: 401 });
  await request("PATCH", "/project/auth-methods/ldap", {
    key: keyAWrite,
    json: { enabled: true },
    status: 400,
  }).then((body) => assert.equal(body.type, "project_ldap_config_invalid"));
  passed("controls-validation");

  await request("PATCH", "/project/protocols/graphql", { key: keyAWrite, json: { enabled: false } });
  await request("GET", "/project", { key: keyARead }).then((body) =>
    assert.equal(body.protocols.find((protocol) => protocol.$id === "graphql").enabled, false),
  );
  await request("PATCH", "/project/protocols/graphql", { key: keyAWrite, json: { enabled: true } });
  passed("controls-protocol");

  await request("PATCH", "/project/auth-methods/anonymous", { key: keyAWrite, json: { enabled: false } });
  await request("GET", "/project", { key: keyARead }).then((body) =>
    assert.equal(body.authMethods.find((method) => method.$id === "anonymous").enabled, false),
  );
  await request("PATCH", "/project/auth-methods/anonymous", { key: keyAWrite, json: { enabled: true } });
  passed("controls-auth-method");

  const legacyService = await request("PATCH", "/projects/proj-a/service", {
    key: keyAWrite,
    format: "1.9.0",
    json: { service: "avatars", status: false },
  });
  assert.equal(legacyService.serviceStatusForAvatars, false);
  await request("PATCH", "/project/services/avatars", { key: keyAWrite, json: { enabled: true } });
  passed("controls-legacy-service-alias");

  await request("GET", "/project", { key: keyBRead, project: "proj-b" }).then((body) => {
    assert.equal(body.services.find((service) => service.$id === "locale").enabled, true);
    assert.equal(body.authMethods.find((method) => method.$id === "anonymous").enabled, true);
  });
  const controlAudit = await row(
    "SELECT audit_event,audit_resource FROM platform_outbox WHERE project_id='proj-a' AND audit_event='project.services.locale.update'",
  );
  assert.equal(controlAudit.audit_resource, "project.services/proj-a");
  passed("controls-isolation-and-audit");

  // ---------------------------------------------------------------------
  // Project deletion (durable, bounded)
  // ---------------------------------------------------------------------

  await request("DELETE", "/project", { key: keyDoomedWrite, project: "doomed", status: 204 });
  const pending = await row(
    "SELECT stage,deleted_rows FROM platform_project_deletions WHERE project_id='doomed'",
  );
  assert.equal(pending.stage, "tenant");
  assert.equal(pending.deleted_rows, 100);
  const surviving = await row("SELECT json_extract(project_metadata,'$.status') AS status FROM platform_projects WHERE id='doomed'");
  assert.equal(surviving.status, "deleting");
  passed("deletions-bounded-first-batch");

  // Keep advancing with the console owner: the project key itself is tenant
  // data, so it disappears during the drain. A bounded job may need several
  // passes before every table is empty; none may skip straight to the cascade.
  for (let pass = 0; pass < 6; pass += 1) {
    if (!(await row("SELECT id FROM platform_projects WHERE id='doomed'"))) break;
    await request("DELETE", "/project", {
      mode: "admin",
      cookie: "owner-a",
      project: "doomed",
      status: 204,
    });
  }
  assert.ok(!(await row("SELECT id FROM platform_projects WHERE id='doomed'")));
  const finished = await row(
    "SELECT stage,deleted_rows FROM platform_project_deletions WHERE project_id='doomed'",
  );
  assert.equal(finished.stage, "done");
  assert.equal(finished.deleted_rows, 151);
  assert.ok(!(await row("SELECT id FROM platform_users WHERE project_id='doomed' AND id='doomed-user'")));
  const deletionAudit = await row(
    "SELECT audit_event,audit_resource FROM platform_outbox WHERE project_id='doomed' AND audit_event='project.delete'",
  );
  assert.equal(deletionAudit.audit_resource, "project/doomed");
  passed("deletions-complete-and-audit");

  // ---------------------------------------------------------------------
  // Proxy rules
  // ---------------------------------------------------------------------

  const rule = await request("POST", "/proxy/rules/api", {
    key: keyAWrite,
    json: { domain: "new.proxy-sites.example.com" },
    status: 201,
  });
  assert.equal(rule.domain, "new.proxy-sites.example.com");
  assert.equal(rule.type, "api");
  assert.equal(rule.status, "verified");
  assert.equal(rule.trigger, "manual");
  const ruleId = rule.$id;

  const fetchedRule = await request("GET", `/proxy/rules/${ruleId}`, { key: keyARead });
  assert.equal(fetchedRule.domain, "new.proxy-sites.example.com");
  const listedRules = await request(
    "GET",
    "/proxy/rules?total=false&queries%5B%5D=" +
      encodeURIComponent(JSON.stringify({ method: "limit", values: [10] })),
    { key: keyARead },
  );
  assert.equal(listedRules.total, 0);
  assert.ok(listedRules.rules.some((entry) => entry.$id === ruleId));
  passed("proxy-rules-create-list-get");

  await request("POST", "/proxy/rules/api", {
    key: keyAWrite,
    json: { domain: "new.proxy-sites.example.com" },
    status: 409,
  }).then((body) => assert.equal(body.type, "rule_already_exists"));
  await request("POST", "/proxy/rules/api", {
    key: keyAWrite,
    json: { domain: "branch-x.proxy-sites.example.com" },
    status: 400,
  });
  await request("POST", "/proxy/rules/api", { key: keyARead, json: { domain: "read.example.com" }, status: 401 });
  passed("proxy-rules-validation");

  const verified = await request("PATCH", `/proxy/rules/${ruleId}/status`, { key: keyAWrite });
  assert.equal(verified.status, "verified");
  const verifiedLegacy = await request("PATCH", `/proxy/rules/${ruleId}/verification`, { key: keyAWrite });
  assert.equal(verifiedLegacy.status, "verified");
  await request("GET", `/proxy/rules/${ruleId}`, { key: keyBWrite, project: "proj-b", status: 404 }).then((body) =>
    assert.equal(body.type, "rule_not_found"),
  );
  await request("PATCH", `/proxy/rules/${ruleId}/status`, {
    key: keyBWrite,
    project: "proj-b",
    status: 404,
  }).then((body) => assert.equal(body.type, "rule_not_found"));
  passed("proxy-rules-verification-and-isolation");

  await request("DELETE", `/proxy/rules/${ruleId}`, { key: keyARead, status: 401 });
  await request("DELETE", `/proxy/rules/${ruleId}`, { key: keyAWrite, status: 204 });
  await request("GET", `/proxy/rules/${ruleId}`, { key: keyARead, status: 404 });
  const ruleAudit = await row(
    "SELECT audit_event,audit_resource FROM platform_outbox WHERE project_id='proj-a' AND audit_event='rule.create'",
  );
  assert.equal(ruleAudit.audit_resource, `rule/${ruleId}`);
  passed("proxy-rules-delete-and-audit");

  // ---------------------------------------------------------------------
  // Site logs
  // ---------------------------------------------------------------------

  const logs = await request("GET", "/sites/site-a/logs", { key: keyARead });
  assert.equal(logs.total, 2);
  assert.equal(logs.executions.length, 2);
  const completedLog = await request("GET", "/sites/site-a/logs/log-done", { key: keyARead });
  assert.equal(completedLog.status, "completed");
  assert.equal(completedLog.logs, "site log output");
  const failedLogs = await request(
    "GET",
    "/sites/site-a/logs?queries%5B%5D=" +
      encodeURIComponent(
        JSON.stringify({ method: "equal", attribute: "status", values: ["failed"] }),
      ),
    { key: keyARead },
  );
  assert.equal(failedLogs.total, 1);
  assert.equal(failedLogs.executions[0].$id, "log-stalled");
  assert.equal(failedLogs.executions[0].status, "failed");
  const processingLogs = await request(
    "GET",
    "/sites/site-a/logs?queries%5B%5D=" +
      encodeURIComponent(
        JSON.stringify({ method: "equal", attribute: "status", values: ["processing"] }),
      ),
    { key: keyARead },
  );
  assert.equal(processingLogs.executions[0].status, "processing");
  await request("GET", "/sites/site-a/logs/log-done", {
    key: keyBRead,
    project: "proj-b",
    status: 404,
  }).then((body) => assert.equal(body.type, "site_not_found"));
  passed("site-logs-list-get-status-and-isolation");

  await request("DELETE", "/sites/site-a/logs/log-done", { key: keyARead, status: 401 });
  await request("DELETE", "/sites/site-a/logs/log-done", { key: keyAWrite, status: 204 });
  await request("GET", "/sites/site-a/logs/log-done", { key: keyARead, status: 404 }).then((body) =>
    assert.equal(body.type, "log_not_found"),
  );
  const logAudit = await row(
    "SELECT audit_event,audit_resource FROM platform_outbox WHERE project_id='proj-a' AND audit_event='logs.delete'",
  );
  assert.equal(logAudit.audit_resource, "site/site-a");
  passed("site-logs-delete-and-audit");

  // ---------------------------------------------------------------------
  // Function executions
  // ---------------------------------------------------------------------

  const executions = await request("GET", "/functions/fn-a/executions", { key: keyARead });
  assert.equal(executions.total, 2);
  const completedExecution = await request("GET", "/functions/fn-a/executions/exec-done", {
    key: keyARead,
  });
  assert.equal(completedExecution.status, "completed");
  assert.equal(completedExecution.logs, "execution log output");
  const filtered = await request(
    "GET",
    "/functions/fn-a/executions?queries%5B%5D=" +
      encodeURIComponent(
        JSON.stringify({ method: "equal", attribute: "requestPath", values: ["/hello"] }),
      ),
    { key: keyARead },
  );
  assert.equal(filtered.total, 1);
  assert.equal(filtered.executions[0].$id, "exec-done");
  const stalledExecution = await request("GET", "/functions/fn-a/executions/exec-stalled", {
    key: keyARead,
  });
  assert.equal(stalledExecution.status, "failed");
  await request("GET", "/functions/fn-a/executions/exec-done", {
    key: keyBRead,
    project: "proj-b",
    status: 404,
  }).then((body) => assert.equal(body.type, "function_not_found"));
  passed("function-executions-list-get-status-and-isolation");

  await request("DELETE", "/functions/fn-a/executions/exec-done", { key: keyARead, status: 401 });
  await request("DELETE", "/functions/fn-a/executions/exec-done", { key: keyAWrite, status: 204 });
  await request("GET", "/functions/fn-a/executions/exec-done", { key: keyARead, status: 404 }).then((body) =>
    assert.equal(body.type, "execution_not_found"),
  );
  const executionAudit = await row(
    "SELECT audit_event,audit_resource FROM platform_outbox WHERE project_id='proj-a' AND audit_event='executions.delete'",
  );
  assert.equal(executionAudit.audit_resource, "function/fn-a");
  passed("function-executions-delete-and-audit");

  const remainingLogs = await rows("SELECT id FROM platform_site_logs WHERE project_id='proj-a'");
  assert.equal(remainingLogs.results.length, 1);
  const remainingExecutions = await rows(
    "SELECT id FROM platform_function_executions WHERE project_id='proj-a'",
  );
  assert.equal(remainingExecutions.results.length, 1);
  passed("site-logs-and-executions-retention-rows");

  for (const scenario of scenarios) console.log(`ok ${scenario}`);
} finally {
  await runtime.dispose();
}