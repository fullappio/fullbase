// Account API-key proof.
//
// Boots the Worker on a freshly migrated local D1 and exercises the user-owned
// `account_…` credential end to end:
//   - create/list/get/update/delete over `/v1/account/keys`
//   - validation (missing name, unknown scope, malformed key ID) and conflict
//   - authentication through `x-appwrite-key` and `Authorization: Bearer`
//   - `keys.read`/`keys.write` scope enforcement and the `account` scope
//   - delegation: an account key only hands out a subset of itself
//   - expiry (`account_key_expired`), password/email revocation, user deletion
//   - user, project and service isolation
//
// Usage, after building the Worker bundle:
//
//   node crates/fullboard/migration/fixtures/account-keys-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-account-keys-state

import assert from "node:assert/strict";
import { rmSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { migrate, sessionCredential, sha256, signJwt } from "./worker-harness.mjs";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node account-keys-proof.mjs <worker bundle directory> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const migrations = process.env.FULLBOARD_MIGRATIONS_DIR ?? resolve(here, "../../worker/migrations");

const projectA = "account-keys-a";
const projectB = "account-keys-b";
const stamp = "2026-01-01T00:00:00.000+00:00";
const now = Date.now();
const signingKey = "synthetic-account-keys-instance-key";
const scenarios = [];
const passed = (scenario) => scenarios.push({ id: "account-keys-proof:" + scenario, status: "passed" });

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
    queueProducers: { EVENTS: "account-keys-events" },
    queueConsumers: { "account-keys-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    r2Buckets: ["FILES", "FUNCTIONS", "SITES", "BUILDS"],
    bindings: {
      APP_LOCALE: "en",
      APP_STORAGE_ANTIVIRUS: "disabled",
      APP_STORAGE_SIGNATURE: "local",
      _APP_OPENSSL_KEY_V1: signingKey,
      _APP_OPENSSL_KEY_CURRENT: "1",
      _APP_OPTIONS_FORCE_HTTPS: "disabled",
      // The shared abuse layer is proven separately; keep this proof focused.
      _APP_OPTIONS_ABUSE: "disabled",
    },
  }),
);

function profile(id, email) {
  return {
    $id: id,
    $createdAt: stamp,
    $updatedAt: stamp,
    name: id,
    email,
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

  const stmt = (sql, ...values) => db.prepare(sql).bind(...values);
  const exec = (sql, ...values) => stmt(sql, ...values).run();

  async function request(method, path, options = {}) {
    const { project = projectA, key, session, jwt, body, headers = {}, ip = "198.51.100.80" } = options;
    const merged = { "x-appwrite-project": project, ...headers };
    if (key) merged["x-appwrite-key"] = key;
    if (session) merged["x-appwrite-session"] = session;
    if (jwt) merged["x-appwrite-jwt"] = jwt;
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

  for (const project of [projectA, projectB]) {
    await exec(
      "INSERT INTO platform_projects(id,rest_enabled,graphql_enabled,locale_enabled,account_enabled,services,auth_policy,project_metadata) VALUES(?,1,1,1,1,'{}','{}','{}')",
      project,
    );
  }

  async function seedUser(project, id) {
    const email = `${project}.${id}@example.test`;
    await exec(
      "INSERT INTO platform_users(project_id,id,enabled,password_reset_required,minimum_factors,prefs,account_profile,email) VALUES(?,?,1,0,1,'{}',?,?)",
      project,
      id,
      JSON.stringify(profile(id, email)),
      email,
    );
  }

  async function seedSession(project, userId, sessionId, secret) {
    await exec(
      "INSERT INTO platform_sessions(project_id,user_id,id,secret_digest,created_at_ms,expires_at_ms,factors) VALUES(?,?,?,?,?,?,1)",
      project,
      userId,
      sessionId,
      sha256(secret),
      now - 60_000,
      now + 86_400_000,
    );
    return sessionCredential(userId, secret);
  }

  await seedUser(projectA, "owner");
  await seedUser(projectA, "other");
  await seedUser(projectB, "foreign");
  const ownerSession = await seedSession(projectA, "owner", "owner-session", "account-keys-owner-secret");
  const otherSession = await seedSession(projectA, "other", "other-session", "account-keys-other-secret");
  const foreignSession = await seedSession(projectB, "foreign", "foreign-session", "account-keys-foreign-secret");

  async function createKey(session, keyId, scopes, extra = {}) {
    return request("POST", "/v1/account/keys", {
      session,
      body: { keyId, name: keyId, scopes, ...extra },
    });
  }

  // ---- create -------------------------------------------------------------

  const primary = await createKey(ownerSession, "primary", ["account", "keys.read", "keys.write"]);
  expect(primary, 201, null, "create_primary_key");
  assert.equal(primary.json?.$id, "primary", "created key carries its ID");
  assert.deepEqual(primary.json?.scopes, ["account", "keys.read", "keys.write"], "created key carries its scopes");
  assert.equal(primary.json?.expire, "", "a key without an expiry renders an empty expire");
  assert.match(primary.json?.secret ?? "", /^account_[0-9a-f]{256}$/, "created key carries a secret");
  const primarySecret = primary.json.secret;

  expect(await createKey(ownerSession, "primary", ["account"]), 409, "key_already_exists", "duplicate_key_id_refused");
  expect(
    await request("POST", "/v1/account/keys", { session: ownerSession, body: { keyId: "no-name", scopes: [] } }),
    400,
    "general_argument_invalid",
    "missing_name_refused",
  );
  expect(
    await request("POST", "/v1/account/keys", {
      session: ownerSession,
      body: { keyId: "bad-scope", name: "Bad scope", scopes: ["projects.read"] },
    }),
    400,
    "general_argument_invalid",
    "unknown_scope_refused",
  );
  expect(
    await request("POST", "/v1/account/keys", {
      session: ownerSession,
      body: { keyId: "bad/id", name: "Bad id", scopes: [] },
    }),
    400,
    "general_argument_invalid",
    "malformed_key_id_refused",
  );

  // ---- list, get, update --------------------------------------------------

  const listed = await request("GET", "/v1/account/keys", { session: ownerSession });
  expect(listed, 200, null, "list_keys");
  assert.ok(listed.json?.total >= 1, "list carries a total");
  const listedPrimary = listed.json.keys.find((key) => key.$id === "primary");
  assert.ok(listedPrimary, "list contains the created key");
  assert.equal(listedPrimary.secret, "", "list never repeats a stored secret");

  const fetched = await request("GET", "/v1/account/keys/primary", { session: ownerSession });
  expect(fetched, 200, null, "get_key");
  assert.equal(fetched.json?.name, "primary", "get returns the key");
  assert.equal(fetched.json?.secret, "", "get never repeats a stored secret");

  const updated = await request("PUT", "/v1/account/keys/primary", {
    session: ownerSession,
    body: { name: "Primary renamed", scopes: ["account", "keys.read", "keys.write"], expire: null },
  });
  expect(updated, 200, null, "update_key");
  assert.equal(updated.json?.name, "Primary renamed", "update changes the name");
  assert.equal(updated.json?.secret, "", "update never repeats a stored secret");

  expect(
    await request("GET", "/v1/account/keys/does-not-exist", { session: ownerSession }),
    404,
    "key_not_found",
    "unknown_key_not_found",
  );

  // ---- authentication -----------------------------------------------------

  const account = await request("GET", "/v1/account", { key: primarySecret });
  expect(account, 200, null, "account_key_authenticates");
  assert.equal(account.json?.$id, "owner", "the key acts as its owner");

  const bearer = await request("GET", "/v1/account", {
    headers: { authorization: `Bearer ${primarySecret}` },
  });
  expect(bearer, 200, null, "account_key_bearer_authenticates");
  assert.equal(bearer.json?.$id, "owner", "the bearer credential acts as its owner");

  expect(
    await request("GET", "/v1/account", { key: primarySecret, headers: { "x-appwrite-user": "owner" } }),
    200,
    null,
    "x_appwrite_user_binds_the_owner",
  );
  expect(
    await request("GET", "/v1/account", { key: primarySecret, headers: { "x-appwrite-user": "other" } }),
    401,
    "user_unauthorized",
    "x_appwrite_user_mismatch_refused",
  );

  expect(
    await request("GET", "/v1/account", { project: projectB, key: primarySecret }),
    401,
    "user_unauthorized",
    "account_key_refused_on_another_project",
  );
  expect(
    await request("GET", "/v1/project", { key: primarySecret }),
    401,
    "user_unauthorized",
    "account_key_does_not_reach_project_keys",
  );

  // ---- scopes -------------------------------------------------------------

  const readonly = await createKey(ownerSession, "readonly", ["keys.read"]);
  expect(readonly, 201, null, "create_read_only_key");
  expect(
    await request("GET", "/v1/account", { key: readonly.json.secret }),
    401,
    "general_unauthorized_scope",
    "keys_read_does_not_grant_account",
  );
  expect(
    await request("GET", "/v1/account/keys", { key: readonly.json.secret }),
    200,
    null,
    "keys_read_lists_keys",
  );
  expect(
    await request("POST", "/v1/account/keys", {
      key: readonly.json.secret,
      body: { keyId: "readonly-child", name: "Read-only child", scopes: [] },
    }),
    401,
    "general_unauthorized_scope",
    "keys_read_cannot_create",
  );
  expect(
    await request("DELETE", "/v1/account/keys/readonly", { key: readonly.json.secret }),
    401,
    "general_unauthorized_scope",
    "keys_read_cannot_delete",
  );

  // ---- delegation ---------------------------------------------------------

  const delegated = await request("POST", "/v1/account/keys", {
    key: primarySecret,
    body: { keyId: "delegated", name: "Delegated", scopes: ["keys.read"] },
  });
  expect(delegated, 201, null, "account_key_delegates_a_subset");

  const keysOnly = await createKey(ownerSession, "keys-only", ["keys.read", "keys.write"]);
  expect(keysOnly, 201, null, "create_keys_only_key");
  expect(
    await request("POST", "/v1/account/keys", {
      key: keysOnly.json.secret,
      body: { keyId: "escalated", name: "Escalated", scopes: ["account"] },
    }),
    403,
    "key_creation_denied",
    "account_key_cannot_grant_a_scope_it_lacks",
  );
  expect(
    await request("PUT", "/v1/account/keys/delegated", {
      key: keysOnly.json.secret,
      body: { name: "Escalated", scopes: ["account", "keys.read"] },
    }),
    403,
    "key_creation_denied",
    "account_key_cannot_broaden_on_update",
  );

  const shortLived = await createKey(ownerSession, "short-lived", ["keys.read", "keys.write"], {
    expire: new Date(now + 3_600_000).toISOString(),
  });
  expect(shortLived, 201, null, "create_expiring_key");
  expect(
    await request("POST", "/v1/account/keys", {
      key: shortLived.json.secret,
      body: {
        keyId: "outlives",
        name: "Outlives",
        scopes: ["keys.read"],
        expire: new Date(now + 7_200_000).toISOString(),
      },
    }),
    403,
    "key_creation_denied",
    "account_key_cannot_outlive_its_issuer",
  );

  const jwt = signJwt(
    {
      projectId: projectA,
      userId: "owner",
      sessionId: "",
      iat: Math.floor(now / 1000),
      exp: Math.floor(now / 1000) + 600,
    },
    signingKey,
  );
  expect(
    await request("POST", "/v1/account/keys", {
      jwt,
      body: { keyId: "jwt-child", name: "JWT child", scopes: [] },
    }),
    403,
    "key_creation_denied",
    "jwt_cannot_create_a_stored_key",
  );

  // ---- expiry -------------------------------------------------------------

  const expired = await createKey(ownerSession, "expired", ["account"], {
    expire: new Date(now - 60_000).toISOString(),
  });
  expect(expired, 201, null, "create_expired_key");
  expect(
    await request("GET", "/v1/account", { key: expired.json.secret }),
    401,
    "account_key_expired",
    "expired_key_refused",
  );

  // ---- isolation ----------------------------------------------------------

  const otherKey = await createKey(otherSession, "other-key", ["account", "keys.read", "keys.write"]);
  expect(otherKey, 201, null, "create_key_for_another_user");
  expect(
    await request("GET", "/v1/account", { key: otherKey.json.secret }),
    200,
    null,
    "another_users_key_authenticates_its_owner",
  );
  expect(
    await request("GET", "/v1/account/keys/other-key", { session: ownerSession }),
    404,
    "key_not_found",
    "another_users_key_is_not_listable",
  );
  expect(
    await request("DELETE", "/v1/account/keys/other-key", { session: ownerSession }),
    404,
    "key_not_found",
    "another_users_key_is_not_deletable",
  );
  expect(
    await request("GET", "/v1/account", { project: projectB, key: otherKey.json.secret }),
    401,
    "user_unauthorized",
    "another_project_refuses_the_key",
  );

  const foreignKey = await createKey(foreignSession, "foreign-key", ["account"]);
  expect(foreignKey, 201, null, "create_foreign_key");
  expect(
    await request("GET", "/v1/account", { key: foreignKey.json.secret }),
    401,
    "user_unauthorized",
    "foreign_project_key_refused",
  );

  // ---- delete -------------------------------------------------------------

  const temp = await createKey(ownerSession, "temp", ["account"]);
  expect(temp, 201, null, "create_deletable_key");
  expect(
    await request("DELETE", "/v1/account/keys/temp", { session: ownerSession }),
    204,
    null,
    "delete_key",
  );
  expect(
    await request("GET", "/v1/account/keys/temp", { session: ownerSession }),
    404,
    "key_not_found",
    "deleted_key_gone",
  );
  expect(
    await request("GET", "/v1/account", { key: temp.json.secret }),
    401,
    "user_unauthorized",
    "deleted_key_no_longer_authenticates",
  );

  // ---- password/email revocation -----------------------------------------

  const emailRevoked = await createKey(ownerSession, "email-revoked", ["account"]);
  expect(emailRevoked, 201, null, "create_key_before_email_change");
  expect(
    await request("PATCH", "/v1/account/email", {
      session: ownerSession,
      body: { email: "owner-new@example.test", password: "Strong-Password-123!" },
    }),
    200,
    null,
    "email_and_password_change",
  );
  expect(
    await request("GET", "/v1/account", { key: primarySecret }),
    401,
    "user_unauthorized",
    "email_change_revokes_account_keys",
  );
  expect(
    await request("GET", "/v1/account", { key: emailRevoked.json.secret }),
    401,
    "user_unauthorized",
    "email_change_revokes_every_key",
  );
  // Another user's key is untouched by the owner's credential change.
  expect(
    await request("GET", "/v1/account", { key: otherKey.json.secret }),
    200,
    null,
    "revocation_is_scoped_to_the_user",
  );

  // ---- user deletion revocation ------------------------------------------

  const deleted = await createKey(ownerSession, "deleted", ["account"]);
  expect(deleted, 201, null, "create_key_before_account_delete");
  expect(await request("DELETE", "/v1/account", { session: ownerSession }), 204, null, "delete_account");
  expect(
    await request("GET", "/v1/account", { key: deleted.json.secret }),
    401,
    "user_unauthorized",
    "account_deletion_revokes_account_keys",
  );

  process.stdout.write(
    JSON.stringify({ suite: "account-keys-proof", scope: "candidate", status: "passed", scenarios }) + "\n",
  );
} finally {
  await runtime.dispose();
}