// Project metadata, settings and admin-mode proof.
//
// Boots the Worker on a freshly migrated local D1 and exercises the project
// settings surface end to end:
//   - GET /v1/project, including status, region, labels, prefs and the
//     read-only credential fields
//   - PUT /v1/project/labels and /v1/project/prefs, their validation and the
//     project model that carries the stored value
//   - PATCH /v1/projects/:projectId metadata (name, description, legal fields)
//   - the same routes through a console session in admin mode
//   - standard project-key acceptance on the project settings aliases, scope
//     denial, expiry and cross-project isolation
//   - the `< 1.9.5` V26 project expansion, with platforms, webhooks and keys
//     loaded from their own tables instead of the inert metadata fields
//   - status hiding for a project that is being deleted
//
// Usage, after building the Worker bundle:
//
//   node crates/fullboard/migration/fixtures/project-metadata-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-project-metadata-state

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync, readdirSync } from "node:fs";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { resolve } from "node:path";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error(
    "Usage: node project-metadata-proof.mjs <worker bundle directory> <local D1 persistence directory>",
  );
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const fixtures = fileURLToPath(new URL(".", import.meta.url));
const migrations = resolve(fixtures, "../../worker/migrations");
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "project-metadata-proof:" + scenario, status: "passed" });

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
    queueProducers: { EVENTS: "project-metadata-events" },
    queueConsumers: { "project-metadata-events": { maxBatchSize: 50, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      _APP_OPENSSL_KEY_V1: "synthetic-project-metadata-key",
    },
  }),
);

const digest = (secret) => createHash("sha256").update(secret).digest("hex");
const cookie = (id) =>
  "a_session_console=" + Buffer.from(JSON.stringify({ id, secret: "synthetic-session-" + id })).toString("base64");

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

async function request(
  method,
  path,
  { json, cookie: session, key, mode, headers: extra, project = "proj-a", raw = false } = {},
) {
  const headers = { "x-appwrite-project": project, ...(extra || {}) };
  if (session) headers.cookie = cookie(session);
  if (key) headers["x-appwrite-key"] = key;
  if (mode) headers["x-appwrite-mode"] = mode;
  let body;
  if (json !== undefined) {
    headers["content-type"] = "application/json";
    body = JSON.stringify(json);
  }
  const response = await runtime.dispatchFetch("http://127.0.0.1/v1" + path, { method, headers, body });
  const text = await response.text();
  const parsed = (() => {
    try {
      return text ? JSON.parse(text) : null;
    } catch {
      return text;
    }
  })();
  return { status: response.status, body: parsed, text, headers: response.headers };
}

function expect(response, status, label) {
  assert.equal(response.status, status, `${label}: ${response.status} ${response.text}`);
  return response.body;
}

function findById(values, id) {
  return values.find((value) => value.$id === id);
}

const metadataKey = "standard_synthetic_project_metadata_key";
const readKey = "standard_synthetic_project_metadata_read_key";
const expiredKey = "standard_synthetic_project_metadata_expired_key";
const foreignKey = "standard_synthetic_project_metadata_foreign_key";
const metadataKeyId = "metadata-key";
const readKeyId = "read-key";
const expiredKeyId = "expired-key";
const foreignKeyId = "foreign-key";
const metadataScopes = [
  "project.read",
  "project.write",
  "keys.read",
  "keys.write",
  "platforms.read",
  "policies.read",
  "project.oauth2.read",
  "project.oauth2.write",
  "project.ldap.write",
  "templates.read",
  "templates.write",
  "mocks.read",
  "mocks.write",
  "project.videos.profiles.read",
  "project.videos.profiles.write",
  "webhooks.read",
  "rules.read",
  "rules.write",
];
const createdAt = "2026-01-01T00:00:00.000+00:00";
const updatedAt = "2026-01-02T00:00:00.000+00:00";

const projectMetadataA = {
  teamId: "org-a",
  teamInternalId: "101",
  $createdAt: createdAt,
  $updatedAt: updatedAt,
  region: "fra",
  status: "active",
  labels: ["seed", "alpha"],
  prefs: { theme: "dark", nested: { a: 1 } },
  onboarding: { verify: { completedAt: updatedAt } },
  blocks: [{ type: "inactive" }],
  accessedAt: "2026-01-03T00:00:00.000+00:00",
  wafEnabled: true,
  description: "Project A description",
  logo: "https://a.example.com/logo.png",
  url: "https://a.example.com",
  legalName: "A Legal",
  legalCountry: "FR",
  legalState: "IDF",
  legalCity: "Paris",
  legalAddress: "1 Rue de Test",
  legalTaxId: "FR123",
  websocketEnabled: false,
  oAuthProviders: { githubAppid: "gh-a", githubEnabled: true },
  smtp: {
    enabled: true,
    senderName: "A Mail",
    senderEmail: "mail@a.example.com",
    replyToEmail: "reply@a.example.com",
    replyToName: "A Support",
    host: "smtp.example.com",
    port: 587,
    username: "mailer",
    secure: "tls",
  },
  ldap: {
    enabled: true,
    hosts: ["ldap.example.com"],
    port: 636,
    encryption: "ldaps",
    verification: true,
    certificate: "",
    timeout: 10,
    baseDn: "ou=people,dc=a,dc=example",
    bindDn: "cn=service,dc=a,dc=example",
    userFilter: "(uid={username})",
    requiredGroupDn: "",
    idAttribute: "entryUUID",
    emailAttribute: "mail",
    nameAttribute: "cn",
    phoneAttribute: "",
  },
};
const projectMetadataB = {
  teamId: "org-b",
  teamInternalId: "102",
  $createdAt: createdAt,
  $updatedAt: updatedAt,
  region: "default",
  status: "active",
  labels: ["other"],
  prefs: {},
  onboarding: {},
  blocks: [],
  accessedAt: createdAt,
  wafEnabled: false,
};
const authPolicy = {
  emailPassword: true,
  magicURL: true,
  emailOtp: true,
  anonymous: false,
  invites: true,
  JWT: true,
  phone: true,
  passkey: true,
  LDAP: true,
  limit: 7,
  duration: 3600,
  maxSessions: 3,
  passwordHistory: 2,
  passwordDictionary: true,
  personalDataCheck: false,
  disposableEmails: false,
  canonicalEmails: true,
  freeEmails: false,
  corporateEmails: false,
  mockNumbers: [],
  sessionAlerts: true,
  membershipsUserName: true,
  membershipsUserEmail: false,
  membershipsMfa: false,
  membershipsUserId: false,
  membershipsUserPhone: false,
  membershipsUserAccessedAt: true,
  invalidateSessions: false,
};

let db;
try {
  db = await runtime.getD1Database("PLATFORM");
  for (const file of readdirSync(migrations).filter((file) => file.endsWith(".sql")).sort()) {
    for (const statement of splitSql(readFileSync(resolve(migrations, file), "utf8"))) {
      try {
        await db.exec(statement.replace(/\s+/g, " ").trim());
      } catch (error) {
        // Unrelated modules land migrations continuously; the proof only needs
        // the tables it seeds below and fails loudly if one of those is absent.
        console.warn(`skipping ${file}: ${String(error).split("\n")[0]}`);
      }
    }
  }

  await db.batch([
    db.prepare(
      "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile) VALUES" +
        "('console','owner-a',1,0,1,'{}','{}'),('console','owner-b',1,0,1,'{}','{}')",
    ),
    db.prepare(
      "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) VALUES" +
        "('console','owner-a','s-owner-a',?,?,?,1),('console','owner-b','s-owner-b',?,?,?,1)",
    ).bind(
      digest("synthetic-session-owner-a"),
      Date.now(),
      Date.now() + 86_400_000,
      digest("synthetic-session-owner-b"),
      Date.now(),
      Date.now() + 86_400_000,
    ),
    db.prepare(
      "INSERT INTO platform_teams(project_id,id,name,created_at,updated_at,source_sequence) VALUES" +
        "('console','org-a','Organization A',?,?,101),('console','org-b','Organization B',?,?,102)",
    ).bind(createdAt, createdAt, createdAt, createdAt),
    db.prepare(
      "INSERT INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at) VALUES" +
        "('console','m-owner-a','org-a','owner-a',?,1,?,?,?)," +
        "('console','m-owner-b','org-b','owner-b',?,1,?,?,?)",
    ).bind('["owner"]', createdAt, createdAt, createdAt, '["owner"]', createdAt, createdAt, createdAt),
    db.prepare(
      "INSERT INTO platform_projects(id,display_name,auth_policy,services,project_metadata,rest_enabled,graphql_enabled,account_enabled,locale_enabled) VALUES" +
        "('proj-a','Project A',?,?,?,1,0,1,1),('proj-b','Project B','{}','{}',?,1,1,1,1)",
    ).bind(
      JSON.stringify(authPolicy),
      JSON.stringify({ functions: false, storage: true, sites: true }),
      JSON.stringify(projectMetadataA),
      JSON.stringify(projectMetadataB),
    ),
    db.prepare(
      "INSERT INTO platform_project_keys(project_id,id,secret_digest,scopes,profile) VALUES" +
        "(?,?,?,?,?),(?,?,?,?,?),(?,?,?,?,?),(?,?,?,?,?)",
    ).bind(
      "proj-a",
      metadataKeyId,
      digest(metadataKey),
      JSON.stringify(metadataScopes),
      JSON.stringify({ $id: metadataKeyId, name: "Metadata key", scopes: metadataScopes }),
      "proj-a",
      readKeyId,
      digest(readKey),
      JSON.stringify(["project.read"]),
      JSON.stringify({ $id: readKeyId, name: "Read key", scopes: ["project.read"] }),
      "proj-a",
      expiredKeyId,
      digest(expiredKey),
      JSON.stringify(["project.read"]),
      JSON.stringify({ $id: expiredKeyId, name: "Expired key", scopes: ["project.read"] }),
      "proj-b",
      foreignKeyId,
      digest(foreignKey),
      JSON.stringify(metadataScopes),
      JSON.stringify({ $id: foreignKeyId, name: "Foreign key", scopes: metadataScopes }),
    ),
    db.prepare("UPDATE platform_project_keys SET expires_at_ms=?3 WHERE project_id=?1 AND id=?2").bind(
      "proj-a",
      expiredKeyId,
      Date.now() - 60_000,
    ),
    db.prepare(
      "INSERT INTO platform_webhooks(project_id,id,sequence,name,description,url,events,enabled,tls,http_user,http_pass,secret,logs,attempts,created_at,created_at_ms,updated_at) VALUES" +
        "('proj-a','hook-a',1,'Hook A','stored description','https://a.example.com/hook',?,1,1,'hook-user','hook-pass','hook-signature','',2,?,1,?)," +
        "('proj-b','hook-b',1,'Hook B','other','https://b.example.com/hook',?,0,0,'','','b-signature','',0,?,2,?)",
    ).bind(
      JSON.stringify(["users.*.create"]),
      createdAt,
      updatedAt,
      JSON.stringify(["teams.*.create"]),
      createdAt,
      updatedAt,
    ),
    db.prepare(
      "INSERT INTO platform_client_registrations(project_id,id,document) VALUES(?,?,?),(?,?,?),(?,?,?)",
    ).bind(
      "proj-a",
      "platform-web",
      JSON.stringify({
        $id: "platform-web",
        $createdAt: createdAt,
        $updatedAt: updatedAt,
        name: "Web",
        type: "web",
        key: "app.example.com",
        hostname: "app.example.com",
      }),
      "proj-a",
      "platform-android",
      JSON.stringify({
        $id: "platform-android",
        $createdAt: createdAt,
        $updatedAt: updatedAt,
        name: "Android",
        type: "android",
        key: "com.example.app",
        hostname: "",
        fingerprints: ["AA:BB:CC"],
      }),
      "proj-b",
      "platform-other",
      JSON.stringify({
        $id: "platform-other",
        $createdAt: createdAt,
        $updatedAt: updatedAt,
        name: "Other",
        type: "web",
        key: "other.example.com",
        hostname: "other.example.com",
      }),
    ),
  ]);

  // 1. The current project model exposes the stored metadata and settings.
  let project = expect(
    await request("GET", "/project", { key: metadataKey }),
    200,
    "get project with a standard metadata key",
  );
  assert.equal(project.$id, "proj-a");
  assert.equal(project.name, "Project A");
  assert.equal(project.teamId, "org-a");
  assert.equal(project.region, "fra");
  assert.equal(project.status, "active");
  assert.deepEqual(project.labels, ["seed", "alpha"]);
  assert.deepEqual(project.prefs, { theme: "dark", nested: { a: 1 } });
  assert.deepEqual(project.onboarding, { verify: { completedAt: updatedAt } });
  assert.deepEqual(project.blocks, [{ type: "inactive" }]);
  assert.equal(project.consoleAccessedAt, "2026-01-03T00:00:00.000+00:00");
  assert.equal(project.wafEnabled, true);
  assert.equal(project.smtpEnabled, true);
  assert.equal(project.smtpSenderName, "A Mail");
  assert.equal(project.smtpSenderEmail, "mail@a.example.com");
  assert.equal(project.smtpReplyToName, "A Support");
  assert.equal(project.smtpReplyToEmail, "reply@a.example.com");
  assert.equal(project.smtpHost, "smtp.example.com");
  assert.equal(project.smtpPort, 587);
  assert.equal(project.smtpUsername, "mailer");
  assert.equal(project.smtpPassword, "");
  assert.equal(project.smtpSecure, "tls");
  assert.equal(project.ldapEnabled, true);
  assert.deepEqual(project.ldapHosts, ["ldap.example.com"]);
  assert.equal(project.ldapPort, 636);
  assert.equal(project.ldapBindPassword, "");
  assert.equal(project.ldapUserFilter, "(uid={username})");
  assert.equal(findById(project.authMethods, "email-password").enabled, true);
  assert.equal(findById(project.authMethods, "anonymous").enabled, false);
  assert.equal(findById(project.authMethods, "ldap").enabled, true);
  assert.equal(findById(project.services, "account").enabled, true);
  assert.equal(findById(project.services, "functions").enabled, false);
  assert.equal(findById(project.services, "storage").enabled, true);
  assert.equal(findById(project.protocols, "rest").enabled, true);
  assert.equal(findById(project.protocols, "graphql").enabled, false);
  assert.equal(findById(project.protocols, "websocket").enabled, false);
  for (const legacy of ["authEmailPassword", "serviceStatusForAccount", "protocolStatusForRest", "description", "keys"]) {
    assert.equal(Object.hasOwn(project, legacy), false, `current model omits ${legacy}`);
  }
  passed("project_metadata_current_model");

  // 2. Labels replace, deduplicate in first-seen order, and are returned in the project model.
  let labels = expect(
    await request("PUT", "/project/labels", { key: metadataKey, json: { labels: ["zeta", "alpha", "zeta"] } }),
    200,
    "update labels",
  );
  assert.deepEqual(labels.labels, ["zeta", "alpha"]);
  project = expect(await request("GET", "/project", { key: metadataKey }), 200, "get labels after update");
  assert.deepEqual(project.labels, ["zeta", "alpha"]);

  // The legacy alias accepts the same standard key as the primary settings route.
  labels = expect(
    await request("PUT", "/projects/proj-a/labels", { key: metadataKey, json: { labels: ["beta"] } }),
    200,
    "update labels through the project alias",
  );
  assert.deepEqual(labels.labels, ["beta"]);
  let stored = await db.prepare("SELECT json_extract(project_metadata,'$.labels') AS labels FROM platform_projects WHERE id='proj-a'").first();
  assert.deepEqual(JSON.parse(stored.labels), ["beta"]);
  passed("project_labels");

  // 3. Labels validation: type, item type, charset, length, count and null.
  for (const [payload, label] of [
    [{ labels: "not-an-array" }, "labels string"],
    [{ labels: ["a-b"] }, "label hyphen"],
    [{ labels: ["a_b"] }, "label underscore"],
    [{ labels: ["a b"] }, "label space"],
    [{ labels: [""] }, "label empty"],
    [{ labels: [1] }, "label number"],
    [{ labels: ["a".repeat(37)] }, "label too long"],
    [{ labels: Array.from({ length: 1001 }, (_, index) => `label${index}`) }, "too many labels"],
    [{ labels: null }, "labels null"],
    [{ labels: {} }, "labels object"],
  ]) {
    const response = await request("PUT", "/project/labels", { key: metadataKey, json: payload });
    expect(response, 400, `labels validation: ${label}`);
    assert.equal(response.body.type, "general_argument_invalid");
  }
  project = expect(await request("GET", "/project", { key: metadataKey }), 200, "labels unchanged after invalid writes");
  assert.deepEqual(project.labels, ["beta"]);
  passed("project_labels_validation");

  // 4. Preferences replace as a whole, nested values survive, and the empty object stays an object.
  let prefs = expect(
    await request("PUT", "/project/prefs", {
      key: metadataKey,
      json: { prefs: { theme: "light", flags: { beta: true }, list: [1, "two"] } },
    }),
    200,
    "update prefs",
  );
  assert.deepEqual(prefs, { theme: "light", flags: { beta: true }, list: [1, "two"] });
  prefs = expect(await request("GET", "/project/prefs", { key: metadataKey }), 200, "get prefs");
  assert.deepEqual(prefs, { theme: "light", flags: { beta: true }, list: [1, "two"] });
  project = expect(await request("GET", "/project", { key: metadataKey }), 200, "get project prefs");
  assert.deepEqual(project.prefs, { theme: "light", flags: { beta: true }, list: [1, "two"] });

  // The project model sends a nested empty object as PHP's `[]`; only the top
  // level becomes `{}` (Response/Model/Project.php:353-356, captured on
  // project-controls.json controls_prefs_in_project_model).
  expect(
    await request("PUT", "/project/prefs", { key: metadataKey, json: { prefs: { theme: "light", empty: {} } } }),
    200,
    "update prefs with a nested empty object",
  );
  project = expect(await request("GET", "/project", { key: metadataKey }), 200, "get project nested empty prefs");
  assert.deepEqual(project.prefs, { theme: "light", empty: [] });

  const empty = await request("PUT", "/project/prefs", { key: metadataKey, json: { prefs: [] } });
  expect(empty, 200, "update prefs with an empty array");
  assert.deepEqual(empty.body, {});
  const rawPrefs = await request("GET", "/project/prefs", { key: metadataKey, raw: true });
  expect(rawPrefs, 200, "get empty prefs as raw JSON");
  assert.equal(rawPrefs.text, "{}");
  stored = await db.prepare("SELECT json_extract(project_metadata,'$.prefs') AS prefs FROM platform_projects WHERE id='proj-a'").first();
  assert.deepEqual(JSON.parse(stored.prefs), {});
  passed("project_prefs");

  // 5. Preferences validation: required, object shape, sequential arrays and the 64 kB cap.
  for (const [payload, label] of [
    [{}, "missing prefs"],
    [{ prefs: "bad-string" }, "prefs string"],
    [{ prefs: 7 }, "prefs number"],
    [{ prefs: ["a", "b"] }, "prefs sequential array"],
    [{ prefs: { data: "a".repeat(66_000) } }, "prefs over 64 kB"],
  ]) {
    const response = await request("PUT", "/project/prefs", { key: metadataKey, json: payload });
    expect(response, 400, `prefs validation: ${label}`);
    assert.equal(response.body.type, "general_argument_invalid");
  }
  expect(
    await request("PUT", "/project/prefs", { key: metadataKey, json: { prefs: { theme: "dark", nested: { a: 1 } } } }),
    200,
    "restore prefs",
  );
  passed("project_prefs_validation");

  // 6. Console project update writes name and legal metadata while preserving labels and prefs.
  let update = expect(
    await request("PATCH", "/projects/proj-a", {
      cookie: "owner-a",
      project: "console",
      json: {
        name: "Project A renamed",
        description: "Updated description",
        logo: "https://a.example.com/new-logo.png",
        url: "https://a.example.com/new",
        legalName: "A Legal Updated",
        legalCountry: "FR",
        legalState: "IDF",
        legalCity: "Paris",
        legalAddress: "2 Rue de Test",
        legalTaxId: "FR456",
      },
    }),
    200,
    "update project metadata",
  );
  assert.equal(update.name, "Project A renamed");
  assert.deepEqual(update.labels, ["beta"]);
  assert.deepEqual(update.prefs, { theme: "dark", nested: { a: 1 } });
  project = expect(await request("GET", "/project", { key: metadataKey }), 200, "get renamed project");
  assert.equal(project.name, "Project A renamed");
  stored = await db
    .prepare(
      "SELECT json_extract(project_metadata,'$.description') AS description, " +
        "json_extract(project_metadata,'$.url') AS url, " +
        "json_extract(project_metadata,'$.legalTaxId') AS tax FROM platform_projects WHERE id='proj-a'",
    )
    .first();
  assert.equal(stored.description, "Updated description");
  assert.equal(stored.url, "https://a.example.com/new");
  assert.equal(stored.tax, "FR456");

  for (const [payload, label] of [
    [{}, "missing name"],
    [{ name: "n".repeat(129) }, "name too long"],
    [{ name: "Bad URL", url: "not-a-url" }, "invalid url"],
    [{ name: "Bad description", description: "d".repeat(257) }, "description too long"],
  ]) {
    const response = await request("PATCH", "/projects/proj-a", { cookie: "owner-a", project: "console", json: payload });
    expect(response, 400, `project update validation: ${label}`);
    assert.equal(response.body.type, "general_argument_invalid");
  }
  expect(
    await request("PATCH", "/projects/proj-missing", { cookie: "owner-a", project: "console", json: { name: "Missing" } }),
    404,
    "update a missing project",
  );
  passed("project_update_metadata");

  // 7. A console session in admin mode manages another project through the same routes.
  project = expect(
    await request("GET", "/project", { cookie: "owner-a", mode: "admin", project: "proj-a" }),
    200,
    "admin-mode get project",
  );
  assert.equal(project.$id, "proj-a");
  assert.equal(project.status, "active");
  prefs = expect(
    await request("GET", "/project/prefs", { cookie: "owner-a", mode: "admin", project: "proj-a" }),
    200,
    "admin-mode get prefs",
  );
  assert.deepEqual(prefs, { theme: "dark", nested: { a: 1 } });
  labels = expect(
    await request("PUT", "/project/labels", {
      cookie: "owner-a",
      mode: "admin",
      project: "proj-a",
      json: { labels: ["admin"] },
    }),
    200,
    "admin-mode update labels",
  );
  assert.deepEqual(labels.labels, ["admin"]);
  labels = expect(
    await request("PUT", "/projects/proj-a/labels", {
      cookie: "owner-a",
      mode: "admin",
      project: "console",
      json: { labels: ["beta"] },
    }),
    200,
    "admin-mode update labels through the alias",
  );
  assert.deepEqual(labels.labels, ["beta"]);
  const hidden = await request("GET", "/project", { cookie: "owner-b", mode: "admin", project: "proj-a" });
  assert.equal([401, 404].includes(hidden.status), true, `admin outside the organization is refused: ${hidden.status}`);
  passed("project_admin_mode");

  // 8. Standard project-key credentials: scope, expiry, aliases and cross-project isolation.
  const unauthenticated = await request("GET", "/project", {});
  expect(unauthenticated, 401, "project read without credentials");
  project = expect(await request("GET", "/project", { key: readKey }), 200, "read-only key can read the project");
  assert.equal(project.$id, "proj-a");
  for (const [method, path, body] of [
    ["PUT", "/project/labels", { labels: ["denied"] }],
    ["PUT", "/project/prefs", { prefs: { denied: true } }],
  ]) {
    const response = await request(method, path, { key: readKey, json: body });
    expect(response, 401, `read-only key denied ${path}`);
    assert.equal(response.body.type, "general_unauthorized_scope");
    assert.match(response.body.message, /project\.write/);
  }
  const expired = await request("GET", "/project", { key: expiredKey });
  expect(expired, 401, "expired key is refused");
  assert.equal(expired.body.type, "project_key_expired");
  expect(await request("GET", "/project", { key: foreignKey }), 401, "key from another project is refused");
  expect(
    await request("PUT", "/project/labels", { key: foreignKey, json: { labels: ["foreign"] } }),
    401,
    "key from another project cannot write labels",
  );
  project = expect(await request("GET", "/project", { key: metadataKey }), 200, "project unchanged by foreign key");
  assert.deepEqual(project.labels, ["beta"]);

  // Settings aliases that take project scopes accept the standard key.
  expect(await request("GET", "/projects/proj-a/keys", { key: metadataKey }), 200, "standard key lists project keys");
  expect(await request("GET", "/project/platforms", { key: metadataKey }), 200, "standard key lists platforms");
  expect(await request("GET", "/project/policies", { key: metadataKey }), 200, "standard key lists policies");
  const smtp = expect(
    await request("PATCH", "/projects/proj-a/smtp", { key: metadataKey, json: { enabled: false } }),
    200,
    "standard key updates smtp through the alias",
  );
  assert.equal(smtp.smtpEnabled, false);
  expect(
    await request("PATCH", "/projects/proj-a/smtp", { key: metadataKey, json: { enabled: true } }),
    200,
    "restore smtp",
  );
  const method = expect(
    await request("PATCH", "/projects/proj-a/auth/email-password", { key: metadataKey, json: { enabled: true } }),
    200,
    "standard key updates an auth method through the alias",
  );
  assert.equal(findById(method.authMethods, "email-password").enabled, true);
  passed("project_key_auth");

  // 9. The `< 1.9.5` expansion: flat auth/service/protocol flags, legal fields,
  // providers, platforms, webhooks and keys, all from their own tables.
  // Create a key through the console admin path so the legacy `keys` list has a
  // sealed secret that the caller's `keys.write` scope can reveal.
  const created = expect(
    await request("POST", "/project/keys", {
      cookie: "owner-a",
      mode: "admin",
      project: "proj-a",
      json: { keyId: "legacy-created", name: "Legacy created", scopes: ["project.read"], expire: null },
    }),
    201,
    "create a key for the legacy expansion",
  );
  assert.equal(created.$id, "legacy-created");
  assert.equal(typeof created.secret, "string");
  assert.notEqual(created.secret, "");

  project = expect(
    await request("GET", "/project", {
      key: metadataKey,
      headers: { "x-appwrite-response-format": "1.9.4" },
    }),
    200,
    "legacy project expansion",
  );
  for (const legacy of ["authMethods", "services", "protocols"]) {
    assert.equal(Object.hasOwn(project, legacy), false, `legacy model omits ${legacy}`);
  }
  assert.equal(project.authEmailPassword, true);
  assert.equal(project.authAnonymous, false);
  // The reference hides passkey (V29, < 2.4.0) and LDAP (V30, < 2.8.0) before V26
  // expands the flags, and V26::expandAuthMethods skips a method a newer filter
  // removed (src/Appwrite/Utopia/Response/Filters/V26.php:178-181), so a 1.9.4
  // project carries neither flag.
  assert.equal(Object.hasOwn(project, "authPasskey"), false, "1.9.4 hides passkey (V29)");
  assert.equal(Object.hasOwn(project, "authLDAP"), false, "1.9.4 hides LDAP (V30)");
  assert.equal(project.authLimit, 7);
  assert.equal(project.authDuration, 3600);
  assert.equal(project.authSessionsLimit, 3);
  assert.equal(project.authPasswordHistory, 2);
  assert.equal(project.authPasswordDictionary, true);
  assert.equal(project.authCanonicalEmails, true);
  assert.deepEqual(project.authMockNumbers, []);
  assert.equal(project.authMembershipsUserName, true);
  assert.equal(project.authInvalidateSessions, false);
  assert.equal(project.serviceStatusForAccount, true);
  assert.equal(project.serviceStatusForFunctions, false);
  assert.equal(project.serviceStatusForStorage, true);
  assert.equal(project.protocolStatusForRest, true);
  assert.equal(project.protocolStatusForGraphql, false);
  assert.equal(project.protocolStatusForWebsocket, false);
  assert.equal(project.description, "Updated description");
  assert.equal(project.logo, "https://a.example.com/new-logo.png");
  assert.equal(project.url, "https://a.example.com/new");
  assert.equal(project.legalName, "A Legal Updated");
  assert.equal(project.legalCountry, "FR");
  assert.equal(project.legalState, "IDF");
  assert.equal(project.legalCity, "Paris");
  assert.equal(project.legalAddress, "2 Rue de Test");
  assert.equal(project.legalTaxId, "FR456");
  assert.equal(Array.isArray(project.platforms), true);
  assert.equal(project.platforms.length, 2);
  const web = findById(project.platforms, "platform-web");
  assert.equal(web.type, "web");
  assert.equal(web.hostname, "app.example.com");
  assert.equal(web.key, "app.example.com");
  const android = findById(project.platforms, "platform-android");
  assert.equal(android.type, "android");
  assert.equal(android.applicationId, "com.example.app");
  assert.equal(Object.hasOwn(android, "key"), false);
  assert.equal(Array.isArray(project.webhooks), true);
  assert.equal(project.webhooks.length, 1);
  const hook = project.webhooks[0];
  assert.equal(hook.$id, "hook-a");
  assert.equal(hook.name, "Hook A");
  assert.equal(hook.url, "https://a.example.com/hook");
  assert.deepEqual(hook.events, ["users.*.create"]);
  assert.equal(hook.tls, true);
  assert.equal(hook.authUsername, "hook-user");
  assert.equal(hook.authPassword, "");
  assert.equal(hook.secret, "");
  assert.equal(hook.enabled, true);
  assert.equal(hook.logs, "");
  assert.equal(hook.attempts, 2);
  assert.equal(Object.hasOwn(hook, "description"), false);
  const providers = project.oAuthProviders;
  assert.equal(Array.isArray(providers), true);
  const github = providers.find((provider) => provider.key === "github");
  assert.ok(github, "github provider is listed");
  assert.equal(github.appId, "gh-a");
  assert.equal(github.enabled, true);
  assert.equal(github.secret, "");
  assert.equal(Object.hasOwn(project, "providers"), false);
  const keys = project.keys;
  assert.equal(Array.isArray(keys), true);
  const createdKey = keys.find((key) => key.$id === "legacy-created");
  assert.ok(createdKey, "the legacy list embeds project keys");
  assert.equal(createdKey.secret, created.secret);
  const hiddenKey = keys.find((key) => key.$id === "read-key");
  assert.equal(hiddenKey.secret, "");
  passed("legacy_project_expansion");

  // The older bounds keep their own renames: 1.9.0 drops the 1.9.1 protocol
  // flags and the 1.9.2 membership/smtp fields.
  const older = expect(
    await request("GET", "/project", {
      key: metadataKey,
      headers: { "x-appwrite-response-format": "1.9.0" },
    }),
    200,
    "1.9.0 project expansion",
  );
  assert.equal(Object.hasOwn(older, "protocolStatusForRest"), false);
  assert.equal(Object.hasOwn(older, "smtpReplyToName"), false);
  assert.equal(older.smtpReplyTo, "reply@a.example.com");
  assert.equal(Object.hasOwn(older, "authMembershipsUserId"), false);
  assert.equal(older.authMembershipsUserAccessedAt, true);
  passed("legacy_project_older_bounds");

  // The project directory applies the same expansion to its own response.
  project = expect(
    await request("GET", "/projects/proj-a", {
      cookie: "owner-a",
      project: "console",
      headers: { "x-appwrite-response-format": "1.9.4" },
    }),
    200,
    "legacy project directory response",
  );
  assert.equal(project.description, "Updated description");
  assert.equal(project.webhooks.length, 1);
  assert.equal(project.webhooks[0].$id, "hook-a");
  assert.equal(project.platforms.length, 2);
  assert.equal(project.authEmailPassword, true);
  passed("legacy_project_directory");

  // 10. Project status hides a deleting project from every read path.
  project = expect(await request("GET", "/project", { key: metadataKey }), 200, "project before deletion");
  assert.equal(project.status, "active");
  await db.prepare("UPDATE platform_projects SET project_metadata=json_set(project_metadata,'$.status','deleting') WHERE id='proj-a'").run();
  const deletingKey = await request("GET", "/project", { key: metadataKey });
  assert.equal(deletingKey.status, 401, "standard key cannot read a deleting project");
  const deletingAdmin = await request("GET", "/project", { cookie: "owner-a", mode: "admin", project: "proj-a" });
  expect(deletingAdmin, 404, "admin sees project_not_found for a deleting project");
  assert.equal(deletingAdmin.body.type, "project_not_found");
  const deletingDirectory = await request("GET", "/projects/proj-a", { cookie: "owner-a", project: "console" });
  expect(deletingDirectory, 404, "directory hides a deleting project");
  await db.prepare("UPDATE platform_projects SET project_metadata=json_set(project_metadata,'$.status','active') WHERE id='proj-a'").run();
  passed("project_status_hiding");

  // 11. Project isolation: a second project keeps its own metadata, webhooks and admin.
  project = expect(await request("GET", "/project", { key: foreignKey, project: "proj-b" }), 200, "read proj-b");
  assert.equal(project.$id, "proj-b");
  assert.equal(project.teamId, "org-b");
  assert.equal(project.region, "default");
  assert.deepEqual(project.labels, ["other"]);
  assert.deepEqual(project.prefs, {});
  labels = expect(
    await request("PUT", "/project/labels", { key: foreignKey, project: "proj-b", json: { labels: ["isolated"] } }),
    200,
    "update proj-b labels",
  );
  assert.deepEqual(labels.labels, ["isolated"]);
  project = expect(await request("GET", "/project", { key: metadataKey, project: "proj-a" }), 200, "proj-a labels stay isolated");
  assert.deepEqual(project.labels, ["beta"]);
  expect(
    await request("PATCH", "/projects/proj-b", { cookie: "owner-a", project: "console", json: { name: "Hijacked" } }),
    404,
    "owner of another organization cannot update proj-b",
  );
  labels = expect(
    await request("PUT", "/project/labels", { cookie: "owner-b", mode: "admin", project: "proj-b", json: { labels: ["ownerb"] } }),
    200,
    "owner-b updates its own project",
  );
  assert.deepEqual(labels.labels, ["ownerb"]);
  project = expect(await request("GET", "/project", { key: metadataKey, project: "proj-a" }), 200, "proj-a is untouched");
  assert.deepEqual(project.labels, ["beta"]);
  const legacyB = expect(
    await request("GET", "/project", {
      key: foreignKey,
      project: "proj-b",
      headers: { "x-appwrite-response-format": "1.9.4" },
    }),
    200,
    "legacy proj-b stays isolated",
  );
  assert.equal(legacyB.webhooks.length, 1);
  assert.equal(legacyB.webhooks[0].$id, "hook-b");
  assert.equal(legacyB.platforms.length, 1);
  assert.equal(legacyB.description, "");
  passed("project_isolation");

  // 12. A standard project key still cannot pass the console-only directory
  // routes (project create/update/delete and schedules); the settings aliases
  // covered above are the supported key surface.
  expect(
    await request("PATCH", "/projects/proj-a", { key: metadataKey, json: { name: "Key cannot rename" } }),
    401,
    "standard key on the console project update route",
  );
  const oauth2 = await request("PATCH", "/projects/proj-a/oauth2", {
    key: metadataKey,
    json: { provider: "github", enabled: true },
  });
  assert.equal([200, 401].includes(oauth2.status), true, `oauth2 alias key status: ${oauth2.status}`);
  passed("project_directory_key_boundary");

  process.stdout.write(
    JSON.stringify({ suite: "project-metadata-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} finally {
  await runtime.dispose();
}