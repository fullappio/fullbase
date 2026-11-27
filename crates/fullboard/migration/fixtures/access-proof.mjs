// Access-control proof.
//
// Boots the Worker on a freshly migrated local D1 and exercises the credential
// core end to end:
//   - standard key lifecycle (create through the console admin flow, use, revoke)
//   - scope denial, cross-project denial and expired keys
//   - the service/REST enablement gate: guests and sessions refused, project keys
//     let through like the reference (app/controllers/shared/api.php:538-555)
//   - the project scope catalog, including the rows.read and documents.read
//     entries a project key may now be created with
//   - ephemeral key delegation (scope and project boundaries)
//   - JWT and session invalidation (session removal, sessionsInvalidatedAt,
//     blocked, password reset, MFA)
//   - the permission-role matrix for read()/write() grants: any, guests, users,
//     users/verified, users/unverified, user:{id}, team:{id}, team:{id}/{role},
//     label:{label}, member:{id}
//
// Usage, after building the Worker bundle:
//
//   node crates/fullboard/migration/fixtures/access-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-access-state
//
// The fixtures directory is applied to the state before the Worker starts, so
// the run does not depend on a pre-populated database.

import assert from "node:assert/strict";
import { rmSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { migrate, sha256, sessionCredential, signJwt } from "./worker-harness.mjs";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node access-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const migrations = process.env.FULLBOARD_MIGRATIONS_DIR ?? resolve(here, "../../worker/migrations");

const projectA = "access-proof-a";
const projectB = "access-proof-b";
const projectC = "access-proof-c";
const stamp = "2026-01-01T00:00:00.000+00:00";
const now = Date.now();
const signingKey = "synthetic-access-proof-instance-key";
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "access-proof:" + scenario, status: "passed" });

// A separate state per run: a previous failure must not leak rows into this one.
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
    queueProducers: { EVENTS: "access-proof-events" },
    queueConsumers: { "access-proof-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_OPENSSL_KEY_V1: signingKey,
      _APP_OPENSSL_KEY_CURRENT: "1",
      _APP_OPTIONS_FORCE_HTTPS: "disabled",
      // The abuse layer is proven by abuse-proof.mjs; keep this proof focused.
      _APP_OPTIONS_ABUSE: "disabled",
    },
  }),
);

const keys = {
  operator: "standard_access_operator",
  narrow: "standard_access_narrow",
  expired: "standard_access_expired",
  revocable: "standard_access_revocable",
  manager: "standard_access_manager",
  neighbor: "standard_access_neighbor",
  disabledService: "standard_access_disabled_service",
  restOff: "standard_access_rest_off",
  webhooksOff: "standard_access_webhooks_off",
  webhooksOn: "standard_access_webhooks_on",
  org: "organization_access_proof_org",
};

const secrets = {
  verified: "synthetic-verified-session-secret",
  unverified: "synthetic-unverified-session-secret",
  console: "synthetic-console-session-secret",
  invalidate: "synthetic-invalidate-session-secret",
  legacy: "synthetic-legacy-session-secret",
  blocked: "synthetic-blocked-session-secret",
  reset: "synthetic-reset-session-secret",
  mfa: "synthetic-mfa-session-secret",
  disabled: "synthetic-disabled-session-secret",
};

function profile(id, { verified = false, labels = [], enabled = 1, impersonator = false, mfa = false } = {}) {
  return {
    $id: id,
    $createdAt: stamp,
    $updatedAt: stamp,
    name: id,
    email: `${id}@example.test`,
    emailVerification: verified,
    phone: "",
    phoneVerification: false,
    labels,
    status: enabled === 1,
    mfa: mfa,
    prefs: {},
    impersonator,
  };
}

try {
  const db = await runtime.getD1Database("PLATFORM");
  await migrate(db, migrations);

  const stmt = (sql, ...values) => db.prepare(sql).bind(...values);
  const exec = (sql, ...values) => stmt(sql, ...values).run();
  const get = (sql, ...values) => stmt(sql, ...values).first();

  async function request(method, path, options = {}) {
    const { project = projectA, key, session, jwt, mode, ip, body, headers = {} } = options;
    const merged = { "x-appwrite-project": project, ...headers };
    if (key) merged["x-appwrite-key"] = key;
    if (session) merged["x-appwrite-session"] = session;
    if (jwt) merged["x-appwrite-jwt"] = jwt;
    if (mode) merged["x-appwrite-mode"] = mode;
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

  // ---- fixtures -----------------------------------------------------------

  for (const id of [projectA, projectB, projectC]) {
    await exec(
      "INSERT INTO platform_projects(id,rest_enabled,graphql_enabled,locale_enabled,account_enabled,services,auth_policy,project_metadata) VALUES(?,1,1,1,1,'{}','{}',?)",
      id,
      id === projectA ? JSON.stringify({ teamId: "access-console-team" }) : "{}",
    );
  }

  const disabledService = "access-proof-disabled";
  const restOff = "access-proof-rest-off";
  await exec(
    "INSERT INTO platform_projects(id,rest_enabled,graphql_enabled,locale_enabled,account_enabled,services,auth_policy,project_metadata) VALUES(?,1,1,1,1,?,'{}','{}')",
    disabledService,
    JSON.stringify({ databases: false }),
  );
  await exec(
    "INSERT INTO platform_projects(id,rest_enabled,graphql_enabled,locale_enabled,account_enabled,services,auth_policy,project_metadata) VALUES(?,0,1,1,1,'{}','{}','{}')",
    restOff,
  );

  async function seedKey(project, id, secret, scopes, expires = null) {
    await exec(
      "INSERT INTO platform_project_keys(project_id,secret_digest,scopes,expires_at_ms,id,profile,ephemeral) VALUES(?,?,?,?,?,?,0)",
      project,
      sha256(secret),
      JSON.stringify(scopes),
      expires,
      id,
      JSON.stringify({ $id: id, name: id, accessedAt: "", sdks: [] }),
    );
  }

  async function seedUser(project, id, options = {}) {
    const value = profile(id, options);
    await exec(
      "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile,email) VALUES(?,?,?,?,?,'{}',?,?)",
      project,
      id,
      options.enabled ?? 1,
      options.reset ?? 0,
      options.minimum ?? 1,
      JSON.stringify(value),
      `${project}.${id}@example.test`,
    );
  }

  async function seedSession(project, userId, sessionId, secret, factors = 1, createdAt = now - 60_000) {
    await exec(
      "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors,response) VALUES(?,?,?,?,?,?,?, '{}')",
      project,
      userId,
      sessionId,
      sha256(secret),
      createdAt,
      now + 86_400_000,
      factors,
    );
    return sessionCredential(userId, secret);
  }

  const operatorScopes = [
    "project.read",
    "locale.read",
    "health.read",
    "graphql",
    "databases.read",
    "databases.write",
    "collections.read",
    "collections.write",
    "documents.read",
    "documents.write",
    "tables.read",
    "tables.write",
    "rows.read",
    "rows.write",
    "users.read",
    "users.write",
    "teams.read",
    "teams.write",
    "sessions.write",
    "keys.read",
    "keys.write",
  ];
  await seedKey(projectA, "operator", keys.operator, operatorScopes);
  await seedKey(projectA, "narrow", keys.narrow, ["locale.read"]);
  await seedKey(projectA, "expired", keys.expired, ["project.read"], 1);
  await seedKey(projectA, "revocable", keys.revocable, ["project.read"]);
  await seedKey(projectA, "manager", keys.manager, ["keys.read", "keys.write", "project.read"]);
  await seedKey(projectB, "neighbor", keys.neighbor, [
    "project.read",
    "databases.read",
    "collections.read",
    "documents.read",
    "tables.read",
    "rows.read",
  ]);
  for (const [id, services] of [
    ["access-proof-webhooks-off", { webhooks: false }],
    ["access-proof-webhooks-on", { webhooks: true }],
    ["access-proof-org", {}],
  ]) {
    await exec(
      "INSERT INTO platform_projects(id,rest_enabled,graphql_enabled,locale_enabled,account_enabled,services,auth_policy,project_metadata) VALUES(?,1,1,1,1,?,'{}',?)",
      id,
      JSON.stringify(services),
      id === "access-proof-org" ? JSON.stringify({ teamId: "access-org-team" }) : "{}",
    );
  }
  await seedKey("access-proof-webhooks-off", "webhooks-off", keys.webhooksOff, ["webhooks.read"]);
  await seedKey("access-proof-webhooks-on", "webhooks-on", keys.webhooksOn, ["webhooks.read"]);
  await exec(
    "INSERT INTO platform_project_keys(project_id,secret_digest,scopes,expires_at_ms,id,profile,ephemeral) VALUES('console',?,?,NULL,?,?,0)",
    sha256(keys.org),
    JSON.stringify(["projects.read"]),
    "org-proof",
    JSON.stringify({ $id: "org-proof", name: "org-proof", teamId: "access-org-team", accessedAt: "", sdks: [] }),
  );
  await exec(
    "INSERT INTO platform_teams(project_id,id,name,created_at,updated_at) VALUES('console',?,?,?,?)",
    "access-org-team",
    "Access org team",
    stamp,
    stamp,
  );

  await seedUser(projectA, "access-verified", { verified: true, labels: ["admin"] });
  await seedUser(projectA, "access-unverified");
  await seedUser("console", "access-console-owner");
  await seedUser(projectC, "access-invalidate");
  await seedUser(projectC, "access-legacy");
  await seedUser(projectC, "access-blocked", { enabled: 0 });
  await seedUser(projectC, "access-reset", { reset: 1 });
  await seedUser(projectC, "access-mfa", { minimum: 2, mfa: true });

  const verified = await seedSession(projectA, "access-verified", "access-verified-session", secrets.verified);
  const unverified = await seedSession(projectA, "access-unverified", "access-unverified-session", secrets.unverified);
  const consoleSession = await seedSession("console", "access-console-owner", "access-console-session", secrets.console);
  const invalidate = await seedSession(projectC, "access-invalidate", "access-invalidate-session", secrets.invalidate);
  const legacy = await seedSession(projectC, "access-legacy", "access-legacy-session", secrets.legacy);
  const blocked = await seedSession(projectC, "access-blocked", "access-blocked-session", secrets.blocked);
  const reset = await seedSession(projectC, "access-reset", "access-reset-session", secrets.reset);
  const mfa = await seedSession(projectC, "access-mfa", "access-mfa-session", secrets.mfa, 1);

  await exec(
    "INSERT INTO platform_teams(project_id,id,name,created_at,updated_at) VALUES(?,?,?,?,?)",
    projectA,
    "access-team",
    "Access team",
    stamp,
    stamp,
  );
  await seedKey(disabledService, "disabled-service", keys.disabledService, [
    "project.read",
    "databases.read",
    "keys.read",
    "keys.write",
  ]);
  await seedKey(restOff, "rest-off", keys.restOff, ["project.read"]);
  await seedUser(disabledService, "access-disabled-user");
  const disabledSession = await seedSession(
    disabledService,
    "access-disabled-user",
    "access-disabled-session",
    secrets.disabled,
  );

  await exec(
    "INSERT INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at,joined_at) VALUES(?,?,?,?,?,1,?,?,?,?)",
    projectA,
    "access-membership",
    "access-team",
    "access-verified",
    JSON.stringify(["editor"]),
    stamp,
    stamp,
    stamp,
    stamp,
  );
  await exec(
    "INSERT INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at,joined_at) VALUES(?,?,?,?,?,1,?,?,?,?)",
    projectA,
    "access-membership-viewer",
    "access-team",
    "access-unverified",
    JSON.stringify(["viewer"]),
    stamp,
    stamp,
    stamp,
    stamp,
  );
  await exec(
    "INSERT INTO platform_teams(project_id,id,name,created_at,updated_at) VALUES(?,?,?,?,?)",
    "console",
    "access-console-team",
    "Access console team",
    stamp,
    stamp,
  );
  await exec(
    "INSERT INTO platform_memberships(project_id,id,team_id,user_id,roles,confirmed,created_at,updated_at,invited_at,joined_at) VALUES(?,?,?,?,?,1,?,?,?,?)",
    "console",
    "access-console-membership",
    "access-console-team",
    "access-console-owner",
    JSON.stringify(["owner"]),
    stamp,
    stamp,
    stamp,
    stamp,
  );

  // ---- the project scope catalog -----------------------------------------

  const catalog = await request("GET", "/v1/console/scopes/project", { project: "console" });
  assert.equal(catalog.status, 200, catalog.text);
  const catalogScopes = catalog.json.scopes;
  assert.ok(Array.isArray(catalogScopes) && catalogScopes.length > 100, "scope catalog is complete");
  for (const [id, description, category, deprecated] of [
    ["rows.read", "Access to read database table rows", "Databases", false],
    ["documents.read", "Access to read database collection documents", "Databases", true],
  ]) {
    const entry = catalogScopes.find((scope) => scope.$id === id);
    assert.ok(entry, `the project scope catalog is missing ${id}`);
    assert.equal(entry.description, description, `${id} description`);
    assert.equal(entry.category, category, `${id} category`);
    assert.equal(entry.deprecated, deprecated, `${id} deprecated flag`);
  }
  passed("scope_catalog_reference_entries");

  // ---- key lifecycle ------------------------------------------------------

  expect(await request("GET", "/v1/project", { key: keys.operator }), 200, null, "standard_key_authenticates");
  expect(
    await request("GET", "/v1/project", { key: keys.narrow }),
    401,
    "general_unauthorized_scope",
    "key_scope_denied",
  );
  expect(await request("GET", "/v1/locale/countries", { key: keys.narrow }), 200, null, "key_scope_allows_locale");
  expect(
    await request("GET", "/v1/project", { key: keys.expired }),
    401,
    "project_key_expired",
    "expired_key_refused",
  );
  expect(await request("GET", "/v1/project", { key: keys.revocable }), 200, null, "revocable_key_alive");
  expect(
    await request("DELETE", "/v1/project/keys/revocable", { key: keys.operator }),
    204,
    null,
    "key_revoked",
  );
  expect(
    await request("GET", "/v1/project", { key: keys.revocable }),
    401,
    "user_unauthorized",
    "revoked_key_refused",
  );

  // ---- schema and records -------------------------------------------------

  expect(
    await request("POST", "/v1/databases", { key: keys.operator, body: { databaseId: "access-db", name: "Access DB" } }),
    201,
    null,
    "database_created",
  );
  expect(
    await request("POST", "/v1/databases/access-db/collections", {
      key: keys.operator,
      body: {
        collectionId: "matrix",
        name: "Matrix",
        documentSecurity: true,
        permissions: ['create("any")'],
      },
    }),
    201,
    null,
    "collection_created",
  );
  expect(
    await request("POST", "/v1/tablesdb/access-db/tables", {
      key: keys.operator,
      body: { tableId: "matrix-rows", name: "Matrix rows", rowSecurity: true, permissions: ['create("any")'] },
    }),
    201,
    null,
    "table_created",
  );
  expect(
    await request("POST", "/v1/databases/access-db/collections/matrix/attributes/string", {
      key: keys.operator,
      body: { key: "name", size: 128, required: false },
    }),
    202,
    null,
    "collection_attribute_created",
  );
  expect(
    await request("POST", "/v1/tablesdb/access-db/tables/matrix-rows/columns/string", {
      key: keys.operator,
      body: { key: "name", size: 128, required: false },
    }),
    202,
    null,
    "table_column_created",
  );
  for (const [kind, path] of [
    ["attribute", "/v1/databases/access-db/collections/matrix/attributes/name"],
    ["column", "/v1/tablesdb/access-db/tables/matrix-rows/columns/name"],
  ]) {
    for (let attempt = 0; attempt < 120; attempt += 1) {
      const state = await request("GET", path, { key: keys.operator });
      if (state.json?.status === "available") break;
      if (state.json?.status === "failed") throw new Error(`${kind} failed: ${state.json?.error}`);
      await new Promise((resolve) => setTimeout(resolve, 100));
    }
  }
  expect(
    await request("POST", "/v1/tablesdb/access-db/tables/matrix-rows/rows", {
      key: keys.operator,
      body: { rowId: "row-any", data: { name: "row" }, permissions: ['read("any")'] },
    }),
    201,
    null,
    "row_created",
  );

  const documents = [
    { id: "doc-any", permissions: ['read("any")'], actor: "key" },
    { id: "doc-guests", permissions: ['read("guests")'], actor: "key" },
    { id: "doc-users", permissions: ['read("users")'], actor: "verified" },
    { id: "doc-verified", permissions: ['read("users/verified")'], actor: "verified" },
    { id: "doc-unverified", permissions: ['read("users/unverified")'], actor: "unverified" },
    { id: "doc-user-verified", permissions: ['read("user:access-verified")'], actor: "verified" },
    { id: "doc-user-unverified", permissions: ['read("user:access-unverified")'], actor: "unverified" },
    { id: "doc-team", permissions: ['read("team:access-team")'], actor: "verified" },
    { id: "doc-team-role", permissions: ['read("team:access-team/editor")'], actor: "verified" },
    { id: "doc-label", permissions: ['read("label:admin")'], actor: "verified" },
    { id: "doc-member", permissions: ['read("member:access-membership")'], actor: "verified" },
    { id: "doc-hidden", permissions: [], actor: "verified" },
    { id: "doc-key-bypass", permissions: ['read("user:access-verified")'], actor: "key" },
    { id: "doc-key-deny", permissions: ['read("user:nobody")'], actor: "key" },
  ];
  const actors = { key: { key: keys.operator }, verified: { session: verified }, unverified: { session: unverified } };
  for (const document of documents) {
    expect(
      await request("POST", "/v1/databases/access-db/collections/matrix/documents", {
        ...actors[document.actor],
        body: { documentId: document.id, data: { name: document.id }, permissions: document.permissions },
      }),
      201,
      null,
      `document_created_${document.id}`,
    );
  }

  const readDocument = (id, actor) =>
    request("GET", `/v1/databases/access-db/collections/matrix/documents/${id}`, actor);

  const guestsAllowed = new Set(["doc-any", "doc-guests"]);
  const verifiedAllowed = new Set([
    "doc-any",
    "doc-users",
    "doc-verified",
    "doc-user-verified",
    "doc-team",
    "doc-team-role",
    "doc-label",
    "doc-member",
    "doc-key-bypass",
  ]);
  const unverifiedAllowed = new Set(["doc-any", "doc-users", "doc-unverified", "doc-user-unverified", "doc-team"]);

  for (const document of documents) {
    const id = document.id;
    const guest = await readDocument(id, {});
    if (guestsAllowed.has(id)) {
      expect(guest, 200, null, `guest_reads_${id}`);
    } else {
      expect(guest, 404, "document_not_found", `guest_denied_${id}`);
    }
    const asVerified = await readDocument(id, { session: verified });
    if (verifiedAllowed.has(id)) {
      expect(asVerified, 200, null, `verified_reads_${id}`);
    } else {
      expect(asVerified, 404, "document_not_found", `verified_denied_${id}`);
    }
    const asUnverified = await readDocument(id, { session: unverified });
    if (unverifiedAllowed.has(id)) {
      expect(asUnverified, 200, null, `unverified_reads_${id}`);
    } else {
      expect(asUnverified, 404, "document_not_found", `unverified_denied_${id}`);
    }
  }

  const guestList = await request("GET", "/v1/databases/access-db/collections/matrix/documents");
  expect(guestList, 200, null, "guest_lists_public_documents");
  assert.deepEqual(
    guestList.json.documents.map((document) => document.$id).sort(),
    [...guestsAllowed].sort(),
    "the guest list contains exactly the public records",
  );
  assert.equal(guestList.json.total, 2, "the guest total counts only readable records");

  const verifiedList = await request("GET", "/v1/databases/access-db/collections/matrix/documents", {
    session: verified,
  });
  expect(verifiedList, 200, null, "verified_lists_own_documents");
  assert.deepEqual(
    verifiedList.json.documents.map((document) => document.$id).sort(),
    [...verifiedAllowed].sort(),
    "the verified list contains exactly the records its roles reach",
  );
  assert.equal(verifiedList.json.total, 9, "the verified total counts only readable records");

  const unverifiedList = await request("GET", "/v1/databases/access-db/collections/matrix/documents", {
    session: unverified,
  });
  expect(unverifiedList, 200, null, "unverified_lists_own_documents");
  assert.deepEqual(
    unverifiedList.json.documents.map((document) => document.$id).sort(),
    [...unverifiedAllowed].sort(),
    "the unverified list excludes verified-only records",
  );

  // A project key is the trusted server credential in the reference: it reads
  // a record whatever its ACL says, while guests/sessions still obey it.
  for (const id of ["doc-key-bypass", "doc-key-deny", "doc-hidden"]) {
    expect(await readDocument(id, { key: keys.operator }), 200, null, `key_bypasses_record_acl_${id}`);
  }
  expect(await readDocument("doc-key-deny", {}), 404, "document_not_found", "guest_still_denied_key_private");

  // A project key passes a disabled service: the reference exempts
  // `isKey($roles)` from the service switch (app/controllers/shared/api.php:538-545).
  expect(
    await request("GET", "/v1/webhooks", { project: "access-proof-webhooks-off", key: keys.webhooksOff }),
    200,
    null,
    "webhooks_service_disabled_key_passes",
  );
  expect(
    await request("GET", "/v1/webhooks", { project: "access-proof-webhooks-off" }),
    403,
    "general_service_disabled",
    "webhooks_service_disabled_for_guest",
  );
  expect(
    await request("GET", "/v1/webhooks", { project: "access-proof-webhooks-on", key: keys.webhooksOn }),
    200,
    null,
    "webhooks_service_enabled_for_key",
  );

  // Organization keys are decoded from the console key store; a missing
  // organization header is the reference 403, and a scope mismatch is 401.
  expect(
    await request("GET", "/v1/project", { project: "access-proof-org", key: keys.org }),
    403,
    "organization_id_missing",
    "organization_key_requires_header",
  );
  expect(
    await request("GET", "/v1/project", {
      project: "access-proof-org",
      key: keys.org,
      headers: { "x-appwrite-organization": "access-org-team" },
    }),
    401,
    "general_unauthorized_scope",
    "organization_key_scope_checked",
  );
  expect(
    await request("GET", "/v1/project", { key: "organization_unknown_secret" }),
    401,
    "user_unauthorized",
    "unknown_organization_key_reference_error",
  );
  expect(
    await request("GET", "/v1/project", { key: "account_unknown_secret" }),
    401,
    "user_unauthorized",
    "account_key_reference_error",
  );

  // read()/write() parsing: grants are validated against the owned roles and
  // write() expands to its update/delete parts.
  expect(
    await request("POST", "/v1/databases/access-db/collections/matrix/documents", {
      session: verified,
      body: { documentId: "doc-bad-label", data: { name: "bad-label" }, permissions: ['read("label:my-label")'] },
    }),
    400,
    "general_argument_invalid",
    "label_permission_requires_alphanumeric",
  );
  expect(
    await request("POST", "/v1/databases/access-db/collections/matrix/documents", {
      session: verified,
      body: { documentId: "doc-bad-wildcard", data: { name: "bad-wildcard" }, permissions: ['read("*")'] },
    }),
    400,
    "general_argument_invalid",
    "wildcard_permission_refused",
  );
  const aggregated = await request("POST", "/v1/databases/access-db/collections/matrix/documents", {
    session: verified,
    body: { documentId: "doc-write", data: { name: "write" }, permissions: ['write("users")'] },
  });
  expect(aggregated, 201, null, "write_permission_accepted");
  assert.deepEqual(
    aggregated.json.$permissions.slice().sort(),
    ['delete("users")', 'update("users")'].sort(),
    "write() expands to update() and delete()",
  );

  // ---- the new scope entries gate real reads -------------------------------

  const scoped = await request("POST", "/v1/project/keys", {
    mode: "admin",
    session: consoleSession,
    body: {
      keyId: "scoped-reader",
      name: "Scoped reader",
      scopes: ["project.read", "documents.read", "rows.read"],
    },
  });
  expect(scoped, 201, null, "key_created_with_documents_and_rows_read");
  const scopedSecret = scoped.json.secret;

  expect(await request("GET", "/v1/project", { key: scopedSecret }), 200, null, "scoped_key_reads_project");
  expect(
    await request("GET", "/v1/databases/access-db/collections/matrix/documents/doc-any", { key: scopedSecret }),
    200,
    null,
    "documents_read_key_reads_document",
  );
  expect(
    await request("GET", "/v1/tablesdb/access-db/tables/matrix-rows/rows/row-any", { key: scopedSecret }),
    200,
    null,
    "rows_read_key_reads_row",
  );
  expect(
    await request("POST", "/v1/project/keys", {
      mode: "admin",
      session: consoleSession,
      body: { keyId: "bad-scope", name: "Bad", scopes: ["not.a.scope"] },
    }),
    400,
    "general_argument_invalid",
    "unknown_scope_still_refused",
  );
  // The DocumentsDB/VectorsDB index write scopes are reference catalogue
  // entries; the key validator must accept their canonical names even when the
  // schema agent is the one exercising the index routes.
  const indexWriter = await request("POST", "/v1/project/keys", {
    mode: "admin",
    session: consoleSession,
    body: {
      keyId: "index-writer",
      name: "Index writer",
      scopes: ["documentsdb.indexes.write", "vectorsdb.indexes.write"],
    },
  });
  expect(indexWriter, 201, null, "key_created_with_index_write_scopes");
  expect(
    await request("DELETE", "/v1/project/keys/index-writer", { key: keys.operator }),
    204,
    null,
    "index_writer_key_revoked",
  );

  expect(
    await request("DELETE", "/v1/project/keys/scoped-reader", { key: keys.operator }),
    204,
    null,
    "scoped_key_revoked",
  );
  expect(
    await request("GET", "/v1/project", { key: scopedSecret }),
    401,
    "user_unauthorized",
    "revoked_scoped_key_refused",
  );

  // ---- cross-project isolation -------------------------------------------

  expect(
    await request("GET", "/v1/project", { project: projectB, key: keys.operator }),
    401,
    "user_unauthorized",
    "key_from_another_project_refused",
  );
  expect(
    await request("GET", "/v1/project", { project: projectA, key: keys.neighbor }),
    401,
    "user_unauthorized",
    "neighbor_key_refused_on_a",
  );
  expect(
    await request("GET", "/v1/databases/access-db/collections/matrix/documents/doc-any", {
      project: projectB,
      key: keys.neighbor,
    }),
    404,
    "database_not_found",
    "neighbor_cannot_read_a_records",
  );
  expect(
    await request("GET", "/v1/account", { project: projectB, session: verified }),
    401,
    "general_unauthorized_scope",
    "session_from_another_project_refused",
  );
  expect(
    await request("GET", "/v1/project", { key: keys.operator, headers: { "x-appwrite-project": "" } }),
    401,
    "user_unauthorized",
    "missing_project_header_refused",
  );
  expect(
    await request("GET", "/v1/project?project=access-proof-a", { key: keys.operator, headers: { "x-appwrite-project": "" } }),
    403,
    "project_id_missing",
    "key_requires_matching_project_header",
  );

  // ---- ephemeral keys -----------------------------------------------------

  const ephemeral = await request("POST", "/v1/project/keys/ephemeral", {
    key: keys.manager,
    body: { scopes: ["project.read"], duration: 600 },
  });
  expect(ephemeral, 201, null, "ephemeral_key_issued");
  expect(await request("GET", "/v1/project", { key: ephemeral.json.secret }), 200, null, "ephemeral_key_authenticates");
  expect(
    await request("GET", "/v1/project", { project: projectB, key: ephemeral.json.secret }),
    401,
    "user_unauthorized",
    "ephemeral_key_bound_to_its_project",
  );
  expect(
    await request("POST", "/v1/project/keys/ephemeral", {
      key: keys.manager,
      body: { scopes: ["users.read"], duration: 600 },
    }),
    403,
    "key_creation_denied",
    "ephemeral_cannot_exceed_key_grant",
  );

  const past = Math.floor(now / 1000);
  const expiredEphemeral = signJwt(
    {
      purpose: "key",
      projectId: projectA,
      scopes: ["project.read"],
      jti: "expired-ephemeral",
      iat: past - 7200,
      exp: past - 3600,
    },
    signingKey,
  );
  expect(
    await request("GET", "/v1/project", { key: `ephemeral_${expiredEphemeral}` }),
    401,
    "user_unauthorized",
    "expired_ephemeral_refused",
  );

  // ---- service and protocol enablement for standard keys ------------------

  // The reference lets a project key through a disabled service (step 8) and a
  // disabled REST protocol (step 8b): both gates exempt `isKey($roles)`
  // (app/controllers/shared/api.php:538-555). A session on the project is still
  // refused. Owner decision 1 in docs/product-decisions.md.
  expect(
    await request("GET", "/v1/databases", { project: disabledService, key: keys.disabledService }),
    200,
    null,
    "key_passes_disabled_service",
  );
  expect(
    await request("GET", "/v1/databases", { project: disabledService, session: disabledSession }),
    403,
    "general_service_disabled",
    "session_refused_on_disabled_service",
  );
  expect(
    await request("GET", "/v1/project", { project: disabledService, key: keys.disabledService }),
    200,
    null,
    "key_still_reaches_an_enabled_service",
  );
  expect(
    await request("GET", "/v1/project", { project: restOff, key: keys.restOff }),
    200,
    null,
    "key_passes_disabled_rest",
  );

  // Ephemeral keys are keys too: the same exemption applies.
  const disabledEphemeral = await request("POST", "/v1/project/keys/ephemeral", {
    project: disabledService,
    key: keys.disabledService,
    body: { scopes: ["databases.read"], duration: 600 },
  });
  expect(disabledEphemeral, 201, null, "ephemeral_issued_under_disabled_service");
  expect(
    await request("GET", "/v1/databases", { project: disabledService, key: disabledEphemeral.json.secret }),
    200,
    null,
    "ephemeral_key_keeps_runtime_exemption",
  );

  // ---- JWT and session invalidation --------------------------------------

  const account = await request("GET", "/v1/account", { session: verified });
  expect(account, 200, null, "session_authenticates");
  assert.equal(account.json.$id, "access-verified");

  const minted = await request("POST", "/v1/account/jwts", { session: verified, body: { duration: 900 } });
  expect(minted, 201, null, "jwt_minted");
  const jwt = minted.json.jwt;
  expect(await request("GET", "/v1/account", { jwt }), 200, null, "jwt_authenticates");
  expect(
    await request("GET", "/v1/account", { jwt, session: verified }),
    403,
    "user_jwt_and_cookie_set",
    "jwt_and_session_refused_together",
  );
  const forged = signJwt(
    { projectId: projectA, userId: "access-verified", sessionId: "access-verified-session", exp: past + 600 },
    "wrong-instance-key",
  );
  expect(
    await request("GET", "/v1/account", { jwt: forged }),
    401,
    "user_jwt_invalid",
    "forged_jwt_refused",
  );
  const future = signJwt(
    {
      projectId: projectA,
      userId: "access-verified",
      sessionId: "access-verified-session",
      iat: past + 600,
      exp: past + 1200,
    },
    signingKey,
  );
  expect(
    await request("GET", "/v1/account", { jwt: future }),
    401,
    "user_jwt_invalid",
    "future_jwt_refused",
  );
  const foreign = signJwt(
    { projectId: projectB, userId: "neighbor", sessionId: "neighbor-session", exp: past + 600 },
    signingKey,
  );
  expect(
    await request("GET", "/v1/account", { jwt: foreign }),
    401,
    "general_unauthorized_scope",
    "jwt_bound_to_another_project_refused",
  );

  const legacyToken = signJwt(
    { userId: "access-legacy", sessionId: "access-legacy-session", iat: past, exp: past + 600 },
    signingKey,
  );
  expect(
    await request("GET", "/v1/account", { project: projectC, jwt: legacyToken }),
    200,
    null,
    "legacy_jwt_with_owned_session",
  );
  expect(
    await request("DELETE", "/v1/account/sessions/access-legacy-session", { project: projectC, session: legacy }),
    204,
    null,
    "legacy_session_revoked",
  );
  expect(
    await request("GET", "/v1/account", { project: projectC, jwt: legacyToken }),
    401,
    "general_unauthorized_scope",
    "legacy_jwt_after_revoke_refused",
  );

  // A valid JWT plus a key is still a key request, but a JWT must not mint keys.
  expect(
    await request("POST", "/v1/project/keys/ephemeral", {
      key: keys.manager,
      jwt,
      body: { scopes: ["project.read"], duration: 600 },
    }),
    403,
    "key_creation_denied",
    "jwt_cannot_mint_ephemeral_key",
  );

  expect(
    await request("DELETE", "/v1/account/sessions/access-verified-session", { session: verified }),
    204,
    null,
    "jwt_session_revoked",
  );
  expect(
    await request("GET", "/v1/account", { jwt }),
    401,
    "general_unauthorized_scope",
    "jwt_after_session_revoke_refused",
  );

  expect(
    await request("GET", "/v1/account", { project: projectC, session: blocked }),
    403,
    "user_blocked",
    "blocked_user_refused",
  );
  expect(
    await request("GET", "/v1/account", { project: projectC, session: reset }),
    412,
    "user_password_reset_required",
    "password_reset_required",
  );
  expect(
    await request("GET", "/v1/account", { project: projectC, session: mfa }),
    401,
    "user_more_factors_required",
    "mfa_factors_required",
  );

  expect(
    await request("GET", "/v1/account", { project: projectC, session: invalidate }),
    200,
    null,
    "invalidation_session_initially_valid",
  );
  await exec("UPDATE platform_projects SET sessions_invalidated_at_ms=? WHERE id=?", now, projectC);
  expect(
    await request("GET", "/v1/account", { project: projectC, session: invalidate }),
    401,
    "general_unauthorized_scope",
    "session_after_invalidation_refused",
  );

  process.stdout.write(
    JSON.stringify({ suite: "access-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} finally {
  await runtime.dispose();
}