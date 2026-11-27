// Server-created session credential proof.
//
// `POST /v1/users/:userId/sessions` (reference
// src/Appwrite/Platform/Modules/Users/Http/Users/Sessions/Create.php at
// f5ceb0b92ad128b13f81110b85f63d044d426654) stores the SHA-256 hash of a fresh
// secret and returns `Store::encode()` of `{id: userId, secret}`: base64 of the
// JSON object, the same credential an email login puts in `a_session_<project>`.
// A client presents that value unchanged. This proof checks:
//   - the returned `secret` is the encoded store for the user, only the inner
//     secret's digest is stored, and the stored response carries neither;
//   - the credential authenticates `GET /v1/account` through
//     `X-Appwrite-Session`, the project cookie and its `_legacy` twin, and mints
//     a JWT through `POST /v1/account/jwts`;
//   - it is refused (401) in another project that has a user with the same ID,
//     when re-pointed at another user of the same project, as the bare inner
//     secret, when tampered, and after `DELETE /v1/users/:userId/sessions/:id`.
//
// Prerequisites: a built Worker bundle (`worker-build`) and the Worker's
// node_modules (Miniflare). No Cloudflare credential, PHP or network.
//
// Usage, after building the Worker bundle:
//
//   node crates/fullboard/migration/fixtures/users-sessions-proof.mjs \
//     crates/fullboard/worker/build /tmp/fullboard-users-sessions-state

import assert from "node:assert/strict";
import { rmSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { migrate, sha256, sessionCredential } from "./worker-harness.mjs";

const [bundle, dataDirectory] = process.argv.slice(2);
if (!bundle || !dataDirectory) {
  throw new Error("Usage: node users-sessions-proof.mjs <worker bundle> <local D1 persistence directory>");
}

const require = createRequire(new URL("../../worker/package.json", import.meta.url));
const { Miniflare, convertV4MiniflareOptions } = require("miniflare");
const here = dirname(fileURLToPath(import.meta.url));
const migrations = process.env.FULLBOARD_MIGRATIONS_DIR ?? resolve(here, "../../worker/migrations");

const projectA = "users-sessions-a";
const projectB = "users-sessions-b";
const keyA = "synthetic-users-sessions-key-a";
const keyB = "synthetic-users-sessions-key-b";
const scenarios = [];
const passed = (scenario) => {
  scenarios.push({ id: "users-sessions-proof:" + scenario, status: "passed" });
  console.log("ok", scenario);
};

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
    queueProducers: { EVENTS: "users-sessions-events" },
    queueConsumers: { "users-sessions-events": { maxBatchSize: 20, maxBatchTimeout: 1 } },
    durableObjects: { REALTIME: "Realtime", MQTT: "MqttBroker" },
    bindings: {
      APP_LOCALE: "en",
      _APP_OPENSSL_KEY_V1: "synthetic-users-sessions-proof-instance-key",
      _APP_OPENSSL_KEY_CURRENT: "1",
      _APP_OPTIONS_FORCE_HTTPS: "disabled",
      _APP_OPTIONS_ABUSE: "disabled",
    },
  }),
);

const decodeStore = (value) => JSON.parse(Buffer.from(value, "base64").toString("utf8"));

try {
  const db = await runtime.getD1Database("PLATFORM");
  await migrate(db, migrations);
  const exec = (sql, ...values) => db.prepare(sql).bind(...values).run();
  const scopes = JSON.stringify(["users.read", "users.write", "sessions.read", "sessions.write"]);
  for (const [project, key] of [
    [projectA, keyA],
    [projectB, keyB],
  ]) {
    await exec("INSERT INTO platform_projects(id) VALUES(?)", project);
    await exec("INSERT INTO platform_project_keys(project_id,secret_digest,scopes) VALUES(?,?,?)", project, sha256(key), scopes);
  }

  async function request(project, path, { key, session, cookie, method = "GET", body } = {}) {
    const headers = { "x-appwrite-project": project };
    if (key) headers["x-appwrite-key"] = key;
    if (session) headers["x-appwrite-session"] = session;
    if (cookie) headers.cookie = cookie;
    if (body !== undefined) headers["content-type"] = "application/json";
    const response = await runtime.dispatchFetch("http://127.0.0.1" + path, {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    const text = await response.text();
    return { status: response.status, body: text ? JSON.parse(text) : null };
  }

  const refused = async (project, options, label) => {
    const response = await request(project, "/v1/account", options);
    assert.equal(response.status, 401, label + ": " + JSON.stringify(response.body));
    assert.equal(response.body.type, "general_unauthorized_scope", label);
  };

  for (const [project, key, id] of [
    [projectA, keyA, "alpha"],
    [projectA, keyA, "bravo"],
    [projectB, keyB, "alpha"],
  ]) {
    const created = await request(project, "/v1/users", {
      key,
      method: "POST",
      body: { userId: id, email: `${id}@${project}.example.test`, name: `${id} ${project}` },
    });
    assert.equal(created.status, 201, JSON.stringify(created.body));
  }

  // 1. The returned secret is the encoded store; only the inner digest is kept.
  const issued = await request(projectA, "/v1/users/alpha/sessions", { key: keyA, method: "POST" });
  assert.equal(issued.status, 201, JSON.stringify(issued.body));
  assert.equal(issued.body.userId, "alpha");
  assert.equal(issued.body.provider, "server");
  assert.deepEqual(issued.body.factors, ["server"]);
  const credential = issued.body.secret;
  const store = decodeStore(credential);
  assert.deepEqual(Object.keys(store), ["id", "secret"], "the secret is Store::encode() of {id, secret}");
  assert.equal(store.id, "alpha", "the store names the user, not the session");
  assert.match(store.secret, /^[0-9a-f]{256}$/);
  assert.equal(credential, sessionCredential("alpha", store.secret), "standard base64 of the JSON object");
  const row = await db
    .prepare("SELECT secret_digest, response FROM platform_sessions WHERE project_id=? AND user_id=? AND id=?")
    .bind(projectA, "alpha", issued.body.$id)
    .first();
  assert.equal(row.secret_digest, sha256(store.secret), "the inner secret is stored as its SHA-256 digest");
  assert.ok(!row.response.includes(store.secret), "the stored response does not carry the secret");
  assert.ok(!row.response.includes(credential), "the stored response does not carry the credential");
  const listed = await request(projectA, "/v1/users/alpha/sessions", { key: keyA });
  assert.equal(listed.status, 200);
  assert.equal(listed.body.sessions.length, 1);
  // A key sees the `sensitive` stored secret, i.e. its digest, never the
  // credential (Model/Session.php:186-193, Response.php:669-677).
  assert.equal(listed.body.sessions[0].secret, row.secret_digest, "a key lists the stored digest");
  assert.ok(!JSON.stringify(listed.body).includes(store.secret), "the list never carries the raw secret");
  passed("secret_is_encoded_store_and_digest_at_rest");

  // 2. The credential authenticates as the client session.
  for (const [label, options] of [
    ["header", { session: credential }],
    ["cookie", { cookie: `a_session_${projectA}=${encodeURIComponent(credential)}` }],
    ["legacy_cookie", { cookie: `a_session_${projectA}_legacy=${encodeURIComponent(credential)}` }],
  ]) {
    const account = await request(projectA, "/v1/account", options);
    assert.equal(account.status, 200, label + ": " + JSON.stringify(account.body));
    assert.equal(account.body.$id, "alpha", label);
    assert.equal(account.body.email, `alpha@${projectA}.example.test`, label);
  }
  const current = await request(projectA, "/v1/account/sessions/current", { session: credential });
  assert.equal(current.status, 200, JSON.stringify(current.body));
  assert.equal(current.body.$id, issued.body.$id);
  assert.equal(current.body.current, true);
  const jwt = await request(projectA, "/v1/account/jwts", { session: credential, method: "POST", body: {} });
  assert.equal(jwt.status, 201, JSON.stringify(jwt.body));
  assert.equal(typeof jwt.body.jwt, "string");
  assert.ok(jwt.body.jwt.length > 0);
  passed("credential_authenticates_header_cookie_legacy_and_mints_jwt");

  // 3. Negative: another project, another user, the bare secret, a tampered one.
  await refused(projectB, { session: credential }, "same user ID in another project");
  await refused(projectB, { cookie: `a_session_${projectB}=${encodeURIComponent(credential)}` }, "foreign cookie");
  await refused(projectA, { session: sessionCredential("bravo", store.secret) }, "secret re-pointed at another user");
  await refused(projectA, { session: store.secret }, "bare inner secret");
  const tampered = store.secret.slice(0, -1) + (store.secret.endsWith("0") ? "1" : "0");
  await refused(projectA, { session: sessionCredential("alpha", tampered) }, "tampered secret");
  const other = await request(projectB, "/v1/users/alpha/sessions", { key: keyB, method: "POST" });
  assert.equal(other.status, 201, JSON.stringify(other.body));
  assert.notEqual(other.body.secret, credential);
  await refused(projectA, { session: other.body.secret }, "project B credential in project A");
  const otherAccount = await request(projectB, "/v1/account", { session: other.body.secret });
  assert.equal(otherAccount.status, 200, JSON.stringify(otherAccount.body));
  assert.equal(otherAccount.body.email, `alpha@${projectB}.example.test`);
  passed("foreign_project_other_user_bare_and_tampered_secrets_are_refused");

  // 4. Deleting the session through the Users API revokes the credential.
  const deleted = await request(projectA, `/v1/users/alpha/sessions/${issued.body.$id}`, {
    key: keyA,
    method: "DELETE",
  });
  assert.equal(deleted.status, 204, JSON.stringify(deleted.body));
  await refused(projectA, { session: credential }, "deleted session");
  passed("deleted_session_credential_is_refused");
} finally {
  await runtime.dispose();
  console.log(JSON.stringify({ proof: "users-sessions-proof", scenarios }));
}
